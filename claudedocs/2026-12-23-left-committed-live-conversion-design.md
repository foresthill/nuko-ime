# 左確定型ライブ変換 設計ドキュメント（#229 Stage 2）

> 作成 2026-12-23。現代 IME の中核テーマの一つ。「軽く流さず、しっかり取り組む」ための設計の芯を残す。
> 関連: [`2026-12-22-felt-lag-onchip-measurement.md`](2026-12-22-felt-lag-onchip-measurement.md)（felt lag 計測＝本テーマの動機）、
> memory [[nuko-ime-live-conversion]]（#229 v1）、[[nuko-ime-nn-alternate-latency]]（変換レイテンシ）。

## 1. なぜこれが「大きなテーマ」なのか

日本語入力の体感速度は、変換エンジンの生の速さだけでは決まらない。**いつ・どれだけの単位で変換するか**という「変換の粒度とタイミング」が、同じエンジンでも体感を大きく変える。

nuko の felt lag 実機計測（2026-12-22）で分かったこと:
- 遅さは **100% 変換**（表示・パネル描画は ~1ms で無実）。
- `convert_segmented` は**入力長に比例**（1-4字 4.7ms → 11字+ 131ms、実機中央値）。
- ユーザーは**文を丸ごと打ってから Space** する → 文全体の Viterbi を一発でやる → 130〜540ms の停止が見える。

ことえり/Google 日本語入力が「軽い」のは、変換エンジンが速いからというより、**打ちながら逐次変換し、Space を押す時点では変換が終わっている**から（観察ベース）。つまり体感改善の本命は「エンジンを速くする」ではなく「**変換の粒度を小さく・前倒しにする**」アーキテクチャ側にある。

## 2. 現状（#229 v1）の限界

`live_convert`（PR #239、opt-in・既定 OFF）は打鍵中に推測を inline 表示するが、**未確定の読み全体を毎打鍵フル再デコード**する:

```
打鍵のたびに:  live_convert(未確定の読み全体)  →  O(読み長) の Viterbi
```

この素朴実装には3つの問題がある:

1. **どんどん重くなる**: 読みが伸びるほど毎打鍵のコストが増える（長文で特に）。これを避けるため `LIVE_CONVERT_MAX_READING_CHARS = 24` 超は生かな素通しにしている＝**一定長で推測が効かなくなる**。
2. **churn（ちらつき）**: 毎打鍵で**全体を変換し直す**ので、確定前の左側（例「私の名前」）が後続入力で別の区切りにパッと化ける。見た目が落ち着かない。
3. **上限の存在そのもの**: 1 と 2 の対症療法として入れた 24 字上限が、長文でライブを無効化する。

## 3. 解法：左確定型（committed-prefix）ライブ変換

macOS 標準/Google 日本語入力が採る方式（観察ベース）。**左の安定した文節を確定（コミット）していき、末尾の未確定窓だけをライブ変換する。**

```
［確定済み（真のテキスト）］［未確定窓（marked・ライブ変換対象）］
    私の名前は                    なかの↩
    ↑ insertText 済み・凍結        ↑ ここだけ毎打鍵デコード
```

これで3つが同時に解ける:
- **軽い**: デコード対象が末尾の未確定窓だけ（閾値で長さを bound）。読みが伸びても毎打鍵コストが一定。
- **churn 消える**: 確定済みの左は凍結。もう変換し直さない。
- **長さ上限が不要**: 未確定窓が常に短く保たれるので、文がどれだけ長くなっても成立する。

## 4. 3つの難所（ここが「一番難しい部分」）

### 難所 A: いつ・どこで確定するか（commit trigger）

早すぎる確定は**誤確定**（まだ境界が動くのに固定してしまう）を生み、遅すぎると窓が伸びて重くなる。トレードオフ。

- Stage 1（長さのみ）: **未確定窓の読みが閾値を超えたら、超過分の先頭文節を確定**する。閾値は調整可能（既定 8 字）。純粋関数 `plan_live_commit(segments, threshold)`。
- 不変条件: **最後の1文節は必ずライブに残す**（まだ打鍵中＝最も境界が動く）。全文が閾値以内なら確定しない。
- 「どこで確定するか」のロジックを IMK から分離し、**モデル不要で CI テスト可能**にした（閾値ごとの確定数を pin）のが肝。

**再設計（N打鍵安定ゲート・2026-12-24、難所Cの崩壊＋「1打鍵は early すぎ」メンテナ指摘を受けて）**: 長さだけでは「まだ形成途中で境界が動いている文節」も超過しただけで確定し、①誤確定になり ②重いアプリで insertText が打鍵中に割り込む。そこで**長さ条件に「N打鍵連続で境界が変わらない＝確度の高い単語」条件を重ねる**:

- `update_stability(cur, prev, prev_streak, n) -> (streak, n_stable)`（純粋関数・CI テスト済）。各先頭文節が「同じ読み境界で何打鍵連続したか」(`streak`) を更新し、**N 打鍵以上安定した先頭長** (`n_stable`) を返す。
  - `streak[i]` = 先頭から連続一致したまま続いた回数。境界が変わった位置以降は 0（未安定）。まだ打鍵中の末尾文節は読みが毎回伸びて一致しないので 0 に留まる。
- `plan_live_commit_capped(segments, threshold, n_stable)` で、長さ条件と `n_stable` の**小さい方**まで確定（最後の 1 文節は常に残す）。
- **N = 確度のつまみ**: N=1 は「直前打鍵と一致しただけで確定」＝従来の 1打鍵安定（early すぎ＝「いきなり確定」）。N を大きくするほど「境界が固まった確度の高い単語だけ」確定。既定 **2**（`state.rs::live_commit_stability()`、`LIVE_COMMIT_STABILITY` ファイルで調整可）。
- 効果: ①境界が落ち着いた所だけ確定＝**誤確定が減る** ②確定(insertText)の発火が N 打鍵安定まで**遅れる**＝重いアプリでの marked/insert 割り込みが減る ③**「確度の高い単語ごとに 1 文節ずつ」確定**（`live_commit_commits_one_segment_at_a_time` テストで pin）。
- controller は `state.prev_live_readings` ＋ `state.prev_live_stable`（streak）を毎打鍵更新（確定後に残った窓のぶんを前へシフト）。`reset` で空に。
- **さらなる改良余地**: 「時間（pause）ベース」の確定（打鍵が止まったら確定）。現状は打鍵数ベース。要実測・smoke。

### 難所 B: 誤確定を Backspace で戻せるか（境界越え復帰）

確定＝真のテキスト挿入なので、間違って確定したら取り消したい。ここが実装の最難関。

- **Stage 2a（今回）= 確定は最終**。確定済みの左は普通のテキストと同じ。Backspace は未確定窓だけに効き、窓が空なら通常の client backspace（確定済みは1文字ずつ消して打ち直し）。シンプルで壊れにくい。
- **Stage 2b（follow-up）= Backspace で引き戻し**。直近に確定した文節を Backspace で未確定窓に**戻して再変換**できるようにする。macOS に近い使い勝手だが、確定済み文節の追跡＋marked への再注入が必要で、IMK 境界で最も壊れやすい。**A を実機で確かめてから B** という順で合意（メンテナ 2026-12-23）。

### 難所 C: marked text の反映（Electron/Chromium 問題）— ★観測済みブロッカー

左確定型は「insertText（確定）→ setMarkedText（残り窓）」を毎打鍵行う。marked text の更新はネイティブと Chromium/Electron で挙動が割れる既知問題（CLAUDE.md 落とし穴 #10、[[nuko-ime-setmarkedtext-chromium]]）。

**2026-12-23、Stage 2a を実機投入したメンテナが重いアプリ（メール系・Electron 系と思われる）で崩壊を観測**:
- 「ちなみに、はっちゅうばん izanootiaknnezaguogn」のように、**生ローマ字がかなにすらならず残る**＝コンポジション同期の崩壊。ことえりでは起きない。
- 仮説（**未確定・要切り分け**）: Stage 2a は**打鍵ごとに insertText（確定）を追加**するため、IMK ラウンドトリップが増える。遅い/重いアプリでは setMarkedText と insertText の往復が詰まり、未確定の marked text が壊れて生入力が漏れる可能性。
- 当面の安全弁: `commit_live_prefix` は `live_conversion_enabled()` でゲートされているので、**ライブ変換 OFF で新経路は一切走らない**（＝従来挙動に戻る）。まず OFF で同じ重いアプリで再現するかを切り分け（再現する＝既存のアプリ/IMK 問題、しない＝Stage 2a が原因）。
- **切り分け結果（2026-12-23、メンテナ）: 同じ重いアプリでライブ OFF にすると崩壊は起きなかった（本人談「と思う」＝1回の観察・100%確定ではない）。** ライブ OFF = `commit_live_prefix` が1行も走らない＝Stage 2a 投入前と同じ状態。∴ **崩壊の引き金は Stage 2a（毎打鍵の insertText）である可能性が高い**。断定はしない（再現1回・本人も不確実と明言）が、設計を進めるには十分な信号。
- 設計含意（上の結果を受けて確度上昇）: 「**毎打鍵 insertText**」は重いアプリに厳しい。確定トリガを「毎打鍵」でなく **pause/区切り/一定打鍵ごと**にして insertText の頻度を下げる（難所 A の再設計）を本線とする。PR #286 は Draft 保留のまま、この再設計を入れてから smoke → 出荷。

- 確定（insertText）で marked が一旦クリアされ、新しい窓を setMarkedText で置くので、v1 の「縮小更新が反映されない」系の症状は出にくいと**予想していたが、上記で崩壊を観測**。予想は外れた可能性が高く、実機ログ採取で事象列を確認する必要がある。
- **WYSIWYG 不変条件**（#239 の教訓）: 「Enter は見えているプレビューをそのまま確定する」。左確定後も、残り窓の Enter 確定＝表示通り、を保つこと。

## 5. 実装構成

| 層 | 物 | smoke |
|---|---|---|
| nuko-core engine.rs | `plan_live_commit`（長さのみ）/ `update_stability`（N打鍵安定・難所A本線）/ `plan_live_commit_capped`（長さ＋cap）/ `LiveCommitPlan` / `LIVE_COMMIT_THRESHOLD_CHARS_DEFAULT`（純粋・テスト済） | 不要 |
| nuko-macos state.rs | `live_commit_threshold()`（`LIVE_COMMIT_THRESHOLD`）/ `live_commit_stability()`（`LIVE_COMMIT_STABILITY`・既定2）/ `InputState.prev_live_readings`＋`prev_live_stable`（安定判定の直前窓＋streak） | 不要 |
| nuko-macos controller.rs | `commit_live_prefix(client, state)`（`update_stability`→`plan_live_commit_capped` で確定＋composition トリム＋prev_live_readings/stable 更新） | **必須** |

- 確定計画（純粋・どこで確定するか）と IMK 配線（確定の副作用）を分離。難所 A のロジックは CI でテスト、controller は薄く。
- 閾値は**再ビルド無しで調整**: `echo 5 > ~/Library/Application\ Support/nuko-ime/LIVE_COMMIT_THRESHOLD`。計測・チューニング前提（メンテナ要望）。
- ライブ変換は **opt-in 既定 OFF** を維持。OFF 時は完全に従来どおり。

## 6. テスト戦略

- **純粋ロジック（CI）**: `plan_live_commit_*` / `update_stability_*` / `live_commit_commits_one_segment_at_a_time`。閾値で確定数が変わる／最後の1文節は残す／1文節以下は確定しない／streak が連続一致で増え境界変化で 0 に戻る／N=1 は 1打鍵一致に一致／**確度順に 1 文節ずつ確定**、を pin。
- **実機 smoke（必須）**: ①長文で左が確度の高い単語ごとに 1 つずつ確定されていく ②churn 減・軽くなった ③Space/Enter が残り窓に正しく効く ④Backspace が窓を正しく削る・クラッシュしない ⑤ライブ OFF で従来どおり ⑥ネイティブ & Electron 両方で表示ずれ・#287 崩壊が無いか。
- **つまみスイープ**: `LIVE_COMMIT_THRESHOLD`（3〜12）と `LIVE_COMMIT_STABILITY`（1〜4）を変えて体感・誤確定・崩壊の有無を見る。将来は felt lag の lat_log（常設・gated）で実機レイテンシも採取可能。

## 7. 未解決・将来

- **Stage 2b**: Backspace 境界越え復帰（難所 B）。
- **時間(pause)ベースの commit trigger**（難所 A のさらなる改良）: 打鍵数でなく「打鍵が止まったら確定」。現状は N打鍵安定（打鍵数ベース）。
- **確定粒度と学習**: 確定した文節は確定イベントとして学習へ流すか（v1 の Enter 確定学習と整合を取る）。
- **誤確定率の計測**: 閾値ごとに「確定後に打ち直した」率を lat_log 同様の gated 計器で採れると、チューニングが逸話でなく数値になる。

## 8. 一次情報・根拠の区別（推測禁止の実践）

- **実測**: felt lag 計測（2026-12-22、実機 522 件）、`plan_live_commit` の CI テスト、eval 無回帰。
- **観察ベース（他 IME の挙動）**: 「macOS/Google は左確定型で軽い」はブラックボックスの観察であり、内部実装の一次ソースは未確認。**設計の着想**として扱い、断定しない。
- **推測（要実機確認）**: 「insertText→setMarkedText の順なら Chromium の縮小更新問題を踏みにくい」は未検証。smoke で確かめる。

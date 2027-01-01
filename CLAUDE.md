# CLAUDE.md — nuko-ime プロジェクト開発ノート

> AI 開発エージェント (Claude 等) と人間の開発者が、コードを読むだけでは分からない
> プロジェクト固有の決定事項・落とし穴・運用手順を共有するためのドキュメント。
>
> 2026-05〜06 の集中開発で得た知見の集約。コードの WHAT は読めば分かる、ここには WHY と HOW を残す。

## プロジェクト概要

- macOS 向け日本語 IME (将来 Linux / Windows 対応予定)
- 変換エンジン: **libakaza** (Path B、MIT) + 静的辞書 + 個人頻度学習
- ライセンス: Apache-2.0 OR MIT
- 詳しくは [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) / [`docs/ROADMAP.md`](docs/ROADMAP.md)

## ビルド・テスト・デプロイの 4 つのコマンド

開発中に最も頻繁に走らせるもの:

```bash
# 1. ユニットテスト + lint (毎コミット前)
#    ★ clippy は必ず CI と同じ条件 (--workspace --all-targets) で回すこと。
#      --all-targets はテストコードも lint 対象にする。省くとローカルで通って CI で落ちる
#      (2026-09-19、observation テストの clippy でこれをやらかした)。
cargo test --workspace --features akaza                                     # CI: Test と同等
cargo clippy --workspace --all-targets -- -D warnings                       # CI: clippy-macos と同じ
cargo clippy --workspace --exclude nuko-macos --all-targets -- -D warnings  # CI: clippy (ubuntu) と同じ
cargo clippy --workspace --all-targets --features akaza -- -D warnings      # akaza gated も確認
cargo fmt --check

# 2. .app をビルドしてインストール (Rust コード変更時)
FEATURES=akaza ./nuko-macos/scripts/install.sh

# 3. libakaza モデルを再生成 (model-pipeline/ 変更時)
cd model-pipeline && make all PROFILE=min   # 数分
cd model-pipeline && make all PROFILE=full  # 数十分〜数時間 (epochs 10000)

# 4. 生成したモデルを反映 (= ファイルコピー + プロセス再起動)
MODEL_DIR="$HOME/Library/Application Support/nuko-ime/akaza-model"
cp -v model-pipeline/data/SKK-JISYO.akaza \
      model-pipeline/data/unigram.model \
      model-pipeline/data/bigram.model \
      model-pipeline/data/bigram.model.scores \
      model-pipeline/data/skip_bigram.model \
      model-pipeline/data/skip_bigram.model.scores \
      "$MODEL_DIR/"
killall NukoIME
```

### 2 種類の「更新」を混同しないこと (重要)

| 何を変えたか | 反映方法 |
|------------|---------|
| **Rust コード** (`nuko-core` / `nuko-macos` の `*.rs`) | `install.sh` で `.app` 再ビルド |
| **libakaza モデル** (`*.model` / `*.scores` / `SKK-JISYO.akaza`) | `cp` で配置 + `killall NukoIME` |

両者は別物。「静的辞書 (`system.rs`) を変えたのに反映されない」と思ったら、それは Rust コードなので **`install.sh` が要る**。逆に libakaza モデル更新時に `install.sh` を走らせる必要はない。

`*.scores` ファイル (`bigram.model.scores` / `skip_bigram.model.scores`) も**必須 6 ファイル**。漏らすと libakaza が silent fail して静的辞書フォールバックになる (= 「ガリガリした候補しか出ない」症状)。

## 実機 smoke test (`controller.rs` を触ったら**必須**)

**ユニットテストも CI も実機の IMK 経由入力を一切検証しない。** `commit.rs` の純粋関数テストが全部緑でも「打てるか」は保証されない。IMK の FFI 境界・方式違反 (落とし穴 #9) のバグは緑のまま main に潜伏し、実機投入で初めて発覚する (2026-06-20 の #51/#52 大デグレが実例)。

**ルール: `nuko-macos/src/controller.rs` (= IMK 境界) を変更した PR は、マージ前に実機 smoke test を必須とする。**

ヘルパースクリプトで build → install → 再起動まで自動化し、チェックリストを表示する:

```bash
./nuko-macos/scripts/smoke-test.sh        # release ビルドで install + 再起動 + チェックリスト
./nuko-macos/scripts/smoke-test.sh --debug # debug ビルド (panic=unwind+シンボル) で /tmp にログ採取
```

手で打って確認する最低項目 (スクリプトが表示):

0. **★ まず入力ソースを「ことえり等に切替 → NukoIME に戻す」。** 再インストール直後は、
   既に起動中のアプリが**古い IME 接続を掴んだまま**で新ビルドが反映されない。`killall`+`open`
   だけでは不十分で、入力ソースを切替→戻すと macOS が新バイナリに繋ぎ直す
   (2026-06-25 に「修正したのに反映されない」で 2 回ハマった)。
1. 「にほんご」打鍵 → **ローマ字がかなに変換される** (打てる)
2. Space → 変換、Enter → 確定、Backspace → 1 文字削除
3. 数キー打鍵しても **プロセスが crash しない** (`pgrep NukoIME` が生きている)
4. (segmented 変換時) ←→ で文節移動 / **Shift+←→ で文節の右端を伸縮** (右端だけ動く、下記仕様)
5. 候補が多い変換で**パネルが 1 ページ (9 候補) に収まり**、ページ送りできる

`--debug` モードは謎 crash の調査用。`panic=abort`+`strip` のリリースと違い、objc2 の `panic_verify` と `RUST_BACKTRACE=full` が panic 箇所を `file:line` で吐く。crash 後 `/tmp/nuko_smoke_debug.log` を読む。

### 「追加済みなのに打てない」= imklaunchagent の異常終了 BAN（予防＝SIGTERM を SIGKILL へ変換）

「再インストール後、入力ソースに ぬこIME は居るのに日本語が打てない。ソース切替も PID kill も
`pkill -x imklaunchagent` も `TISRegisterInputSource` も効かない」= **imklaunchagent の異常終了
カウントによる BAN** が最有力（二次ソース [msime #11231](https://github.com/metasequoiaime/msime/pull/11231)：
短時間に閾値回 異常終了すると以後全アプリが IME を拒否。再インストールでは消えず**ログアウト／
再起動でのみ解除**。クラッシュ/SIGTERM/exit(0) はカウント、**SIGKILL(signal 9) だけ非カウント**）。

- **予防（実装済）**: NukoIME は起動時に SIGTERM を捕捉し**自プロセスに SIGKILL**して非カウント終了にする
  （`main.rs::install_noncounted_sigterm`）。→ 開発の `install.sh`(`killall`=SIGTERM) 再反映でカウントが
  積み上がらない。install.sh は SIGTERM のままでよい（外から `kill -9` は #278 遅延保存の flush 拡張余地を潰す）。
  flush はハンドラ内では async-signal-unsafe なので行わない（idle flush 済みが前提）。
- **診断の罠**: 入力ソースの有効判定は **System Settings の GUI が正**。`defaults read … AppleEnabledInputSources`
  は cfprefsd キャッシュで古いことがある（これで「消えた」と誤診した）。`nuko-*.ips` は `nuko` **CLI** の
  debug panic で IME 本体とは別物。2つの失敗モード（A: stale マッピング＝`pkill -x imklaunchagent` で no-logout 回復 /
  B: 異常終了 BAN＝ログアウト/再起動のみ）を混同しない。
- ⚠️ nuko-macos の終了処理＝IMK ライフサイクルに触れる。**実機 smoke 必須**（復旧後に install → 打てる /
  再インストールを繰り返しても打てなくならない を確認するまで v を上げない）。詳細・一次/二次ソース区別・
  復旧手順は [`claudedocs/2027-01-01-imk-abnormal-death-ban.md`](claudedocs/2027-01-01-imk-abnormal-death-ban.md)、
  memory [[nuko-ime-imklaunchagent-ban]]。関連 memory [[nuko-ime-never-manual-open-ime]] / [[nuko-ime-install-reregister]]。

## 確定した技術的落とし穴 (一次ソース確認済)

### 1. IMKCandidates は使えない

`IMKCandidates` (Apple 純正の IMK 候補ウィンドウ) は実機で動作不安定。Shiki Suen (vChewing 作者) が ["ancient rubbish, still stinking to this day"](https://shikisuen.medium.com/macos-input-method-development-guidelines-for-2026-5123461fa53b) と評価する程度の framework バグを抱える。

**採用したアプローチ**: 自前の `NSPanel` + `NSTextField` 描画 (= `CustomCandidatePanel`、`nuko-macos/src/candidate_panel.rs`)。

経緯詳細: PR #29 (per-controller IMKCandidates) → revert PR #30 → PR #31 (singleton IMKCandidates) → PR #32 (sync_panel_selection) → PR #33 (自前 NSPanel に移行) → PR #34 / #36 / #37 / #38 (NSPanel が出ない問題の段階的修正)。

### 2. NSPanel に必要な必須フラグ

`Borderless` だけで NSPanel を生成すると **IME プロセスは non-active なので表示されない**。必須:

```rust
let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;  // ★ NonactivatingPanel が必須
panel.setFloatingPanel(true);
panel.setBecomesKeyOnlyIfNeeded(true);
panel.setLevel(NSPopUpMenuWindowLevel);
panel.setHidesOnDeactivate(false);
panel.orderFrontRegardless();  // ★ orderFront ではダメ
```

### 3. `firstRectForCharacterRange:` は当てにならない

カーソル位置を取るための API だが、クライアントによって `(0,0,0,0)` を返す (= 「該当無し」のシグナルらしい)。`msg_send!` 経由の NSRect (32B struct) ABI 不整合の可能性もあり要再調査。

**暫定アプローチ**: マウスカーソル位置 (`NSEvent::mouseLocation()`) を使って、そのスクリーン内にパネルを置く。`controller.rs::caret_screen_point` 参照。マルチスクリーン対応のため全 NSScreen 走査でマウスのある screen を特定。

### 4. `IMKInputController` セッションが複数生成され得る

ブラウザのタブ切替・別アプリへのフォーカス移動などで `initWithServer:` が複数回呼ばれる。状態を per-controller ivars で持つと session 間で消失するため、`ConversionEngine` や `CustomCandidatePanel` は **thread_local singleton** で持つ。詳細は `state.rs` の方針コメント。

### 5. libakaza `convert` vs `convert_k_best`

旧コード (PR #28 ~ #39) は `convert()` で 1 候補 (最良パス連結) のみ返していた → 複数文節入力で代替が出ない。

PR #40 で `convert_k_best(reading, None, k=9)` に切替。各 `KBestPath` が「文全体の代替読み解き」を表し、「わたしのなまえ」→ 「私の名前 / 渡しの名前 / ワタシのなまえ」のような並びが手に入る。

### 6. `make-dict` の SudachiDict フィルタ

`akaza-data` の `make_sudachi_dict` は **名詞-固有名詞** OR **名詞-普通名詞-全カタカナ** しか拾わない。「既読 / 既得 / 危篤」のような **漢字の普通名詞** は dict に入らない。

**回避策** (PR #42): SudachiDict CSV から漢字普通名詞を抽出 → `surface/yomi` 形式の corpus にして make-dict の `--corpus` で渡す。`make_corpus_dict` は filter なしで全 word を追加する仕様を利用。

スクリプト: `model-pipeline/scripts/sudachi_to_corpus.py`。

### 7. 数字 `0-9` は IME 変換対象外にする

旧コードは ASCII graphic char を全部 romaji buffer に放り込んでいた → 「1tu」入力で buffer="1tu" → flush で composition に「1tu」注入 → engine.convert に「1tu」を渡して「統治体のに」のような変な変換になっていた (PR #35 で修正)。

**現在の挙動**: 候補表示なし & 数字 1 文字なら、composition があれば commit + 数字を直接 insertText でパススルー。

### 8. 候補リスト dedup は全パスで必要

`ConversionEngine::convert` には:
1. 学習データ
2. libakaza
3. 静的辞書
4. かなそのまま
5. カタカナ
6. 半角カタカナ

の 6 パスがあり、surface 一致 dedup を **全パスで**しないと「ニホンゴ」×3 のような重複が並ぶ (PR #39)。

### 9. IMK のイベント受信は 3 方式の排他 — `handleEvent:client:` を方式 1 に被せない

`IMKServerInput` のイベント受信には **3 方式**あり、入力メソッドは**そのうち 1 つだけ**を選んで実装する設計 (Apple 一次ソース: `IMKInputController.h` / [objc2-input-method-kit の doc コメント](https://docs.rs/objc2-input-method-kit) — *"This is not a formal protocol by choice. … An input method should choose one of those ways and implement the appropriate methods."*):

1. `inputText:client:` + `didCommandBySelector:client:` (キーバインド方式) ← **nuko はこれ**
2. `inputText:key:modifiers:client:`
3. `handleEvent:client:` (生 NSEvent を直接受信)

**方式を混ぜると壊れる:**

- 方式 1 を実装済みのところに方式 3 (`handleEvent:client:`) を**追加で被せる**と、IMK は `inputText:` を呼ばなくなり **日本語が全く打てなくなる** (PR #51 の大デグレ)。
- さらに `IMKInputController` は `handleEvent:client:` の**実装を持たない** (ヘッダに宣言はあるが実体は IMKServer 側)。なので「処理しないキーを super に流す」つもりで `msg_send![super(self), handleEvent:client:]` を呼ぶと **`invalid message send … method not found` で abort (crash)** する (PR #52)。

経緯: PR #51 (方式 3 を被せる) → PR #52 (super 呼出で直そうとして crash) → **PR #60 で `handleEvent:client:` override を完全撤去し方式 1 単独へ戻して根治** (2026-06-20、実機初投入で発覚)。矢印キーは方式 1 の `didCommandBySelector:` (`moveLeft:`/`moveRight:`) で受ける。

**デバッグのコツ**: リリースは `panic=abort` + `strip` で crash 箇所が見えない。`msg_send!` の型/セレクタ不整合は **デバッグビルド (`cargo build`、`panic=unwind` + シンボル付き) の objc2 `panic_verify`** が炙り出す。リリースで謎 crash したら、debug バイナリを `.app` に差し込んで `RUST_BACKTRACE=full ./NukoIME 2>log` で再現するのが最短 (詳細は下記「実機 smoke test」)。

### 10. `setMarkedText:` の `replacementRange` は Chromium/Electron で効く効かないが分かれる

未確定 (marked text) の更新は `setMarkedText:selectionRange:replacementRange:` で行うが、`replacementRange` の渡し方で **ネイティブ vs Chromium/Electron (Claude Code / VS Code / Slack 等)** の挙動が割れる (2026-09、実機ログで確認)。

- **`replacementRange = {NSNotFound, 0}`** (「現在のマーク範囲を置換」): ネイティブ (メモ/テキストエディット等) は正しく更新する。だが **Chromium 系は縮小更新 (Backspace で marked が短くなる) を画面に反映しない**ことがあり、「Backspace で消えない」症状になる。
  - 対策: **クライアントの `markedRange` を取得して明示的な `replacementRange` として渡す** (取得不能なら `NSNotFound` に fallback)。ネイティブでは両者同義なので回帰しない。`set_marked_text_with_selection` 参照。
- **未確定が空になる瞬間** (最後の 1 文字を Backspace で消す等) に `insertText("")` で終了すると、一部クライアントがマーク末尾を消さず **「最後の 1 文字だけ消えない (2 回押しが要る)」** になる。
  - 対策: 空になるケースは `insertText("")` でなく **`setMarkedText("")`** (実マーク範囲を空に置換) で確実にクリアする。`do_backspace` の `*EndComposing` 系参照。

**切り分け方**: `deleteBackward:` は Claude Code でも IME に届く (ログで確認済み)。nuko の `do_backspace` は composition を正しく削っている。問題は marked text の**反映側**。「Electron のせい」と断じる前に、ネイティブと Chromium 系の**両方で実機確認**し、`setMarkedText` の引数を詰めること。

**同型の症状「表示≠確定」(2026-12-08 決着)**: 「候補に見えた表層と別物が確定される」(例 `されるので` 表示 → `サレルノで` 確定) も**この #10**。`do_commit` に診断ログを仕込み実機採取したところ、**全 246 件で commit_text と segmented 連結の不一致 0 件** = **確定ロジックは常に正しい**。発生は Electron のみ (ネイティブでは出ない) = marked text 更新が画面に反映されず古い表示が残るだけ。∴「表示≠確定」を見たら、まず**ロジックを疑う前にアプリが Electron か確認**し、実機ログ (`NUKO_DEBUG_LOG`/`/tmp/nuko-ime-debug.on` → `do_commit:` 行) で commit_text が内部状態と一致するか実測する (推測で controller.rs を触らない)。詳細は memory [[nuko-ime-shown-not-committed]]。

> 注: 落とし穴 #7「数字 0-9 は変換対象外」は **PR #92/#94 で方針変更済み**。現在は数字も記号と同じ統一処理で、入力中は composition に足し (Space で全角/漢数字に変換)、先頭は composition に入れて未確定にする (即挿入をやめた)。「数字キーで候補選択 (digit-select)」は廃止。

### 11. 候補パネルの併記テキストは「表層文字列に混ぜず、別経路＋範囲記録」で描く

候補行にスコアや出所バッジを添えるとき、**表層文字列に混ぜてはいけない**。混ぜると後からその部分だけに別フォント/色を付けられない (範囲が分からない)。

- ❌ `panel_items` が `format!("{} {}", surface, score)` で item 文字列に混ぜる (スコア可視化 #196 初版)。→ score 部分の属性付与が不可能だった。
- ✅ **構造化して別経路で渡す** (スコア美化 #197 / 出所バッジ #188): controller は `panel_items`(surface のみ) と `panel_scores(c, on) -> Option<Vec<i32>>` を別々に作る。`candidate_panel::build_attributed_string` が surface の後に併記しつつ **utf16 範囲を記録** (`score_ranges` / `badge_ranges`) → ループ後に `addAttributes_range` で**その範囲だけ**にフォント/色を付与する。
- 透明化 UI 3種はすべて **既定 OFF の opt-in** (入力メニューのトグル＋`~/Library/Application Support/nuko-ime/` のマーカーファイル方式＝旧字体トグル #kyujitai と同型)。**表示専用で変換結果・順位・エンジンには一切影響しない**。
- 現行の panel API: `set_candidates(items, selected, badges, scores)` / `set_candidates_segmented(items, selected, segs, focused, badges, scores)`。行の並び＝ `▶ 1. 私  200010(正=systemGreen/負=systemOrange, 小さい等幅数字)  学習(淡色)` = marker→番号→surface→score→badge。
- 詳細・配色方針は memory [[nuko-ime-candidate-source-badge]]。

## 文節伸縮の仕様 (Shift+←→) — **右端だけを動かす**

**確定した重要仕様 (ユーザー要望 2026-06-25)。変更するときは必ずこの方針を守ること。**

文節境界の手動調整 (`Shift+←` / `Shift+→`) は、**常に「focused 文節の右端だけ」を動かす**。左端は決して動かさない。

| キー | 操作 | 挙動 |
|------|------|------|
| **Shift+→** | focused の右端を 1 文字 **右** へ | focused を**伸ばす**。右隣から 1 文字もらう |
| **Shift+←** | focused の右端を 1 文字 **左** へ | focused を**縮める**。末尾 1 文字を右隣に渡す (末尾文節なら新文節を作る) |

これは Google 日本語入力等の標準。**「いま自分がどこの区切りを調整しているか」が直感的**になる。

**やってはいけないこと**: focused が 2 番目以降のとき `Shift+←` で**左端**を動かす (左隣を縮めて自分を左に伸ばす) のは禁止。「左が増えるとどこを調整しているか分からなくなって混乱する」とユーザーから明確に指摘されている。akaza 由来の `extend_clause.rs` の旧実装はこれをやっていたので、`extend_left` を「右端のみ動かす」に作り替えた。

実装: [`nuko-core/src/conversion/extend_clause.rs`](nuko-core/src/conversion/extend_clause.rs) の `extend_right` / `extend_left` (純粋関数、テスト付き) → `ConversionEngine::resize_segment` → controller の `handle_segment_resize`。

### 右側スナップ再フロー (PR #273・v1、メンテナ要望 2026-12-14)

**文節を 1 つ伸縮したら、focused より右の (まだ手を付けていない) 区間は libakaza に自由再分割させて「カチッと嵌める」。左＋focused は固定＝自分で調整した所はぶらさない。** 従来 `resize_segment` は全境界を `force_ranges` で凍結していたため「1 箇所動かすと他の文節が嵌らない」状態だった。

- 分割点は `extend_clause::split_for_reflow(force, focused)` (純粋関数・テスト付き) が計算: 前半 = `force[0..=focused]` を強制境界で固定、後半 = focused 右端から自由再分割。
- focused の**左端は不変**なので「右端だけ動かす」上記仕様と両立する。後半の文節数が変わっても focused は前半側なので index はずれない。
- **v1 の射程**: 右側を手で調整した後に左へ戻ると右の調整は再フローで流れる。全境界のピン追跡 (`SegmentedConversion` にピン集合を持ち resize 間で保持) は controller.rs を触るため **smoke test 必須の v2** (別 PR)。
- ⚠️ resize は IMK 駆動で自動 eval が無い → **実機 smoke test が受け入れゲート** (落とし穴 #9 の smoke ルール項目 4)。

## 静的辞書とモデル辞書の補完関係

`nuko-core/src/dictionary/system.rs` は **ハードコードの静的辞書** (現在約 230 エントリ)。libakaza モデルの dict (SKK-JISYO.akaza、~1M エントリ) が大規模だが、まだ拾いきれない日常頻出語が出てくる。

- 即効性 fix: 静的辞書に追記して PR (例: PR #41, #43)
- 抜本対応: model-pipeline で再訓練 (PR #42 の corpus 拡張 + Phase 2-E)
- 個人最適: BYOK + persona + dreaming (将来、計画は [`memory`](#) 参照)

### ⚠️ エッジケースは「個別追記」でなく「クラスをどの層で直すか」で考える

誤変換を見たら、**この1件を静的辞書に足す**のではなく、**どの種類か**を判定して適切な層で直す。
個別ハードコードは無限に増えて破綻する（グローバル規約「個別対応は破綻する」）。

- **規則クラス**（ローマ字 nn、助数詞の音便、数の読み…）→ **ルールエンジン**で生成（助数詞音便＝`dictionary/counter.rs`、一般数詞のアラビア形 百→100/ひゃくえん→100円＝`dictionary/numeral.rs`、ローマ字＝`input/romaji.rs`）。規則は数十でもインスタンスは数千、規則を直せば一網打尽。アラビア形は**到達可能にするだけで漢数字既定・学習で昇格**（#256/#260、arabic を #1 に強制しない＝回帰なし）
- **一般品質**（同音異義のランキング）→ **モデル**（`model-pipeline` の訓練コーパス）
- **個人・固有**（名前・専門語・区切り）→ **学習**（correction / segmentation / 複合語）
- **ロングテール** → **AI dreaming**

全体方針の表は [`docs/ARCHITECTURE.md` §3.4](docs/ARCHITECTURE.md)。規則/生成器を変えるときは
**壊してはいけない既存ケースを回帰テストで固定してから**直す。

### ⭐ 変換品質は「潰した感」でなく `nuko eval` の数値で進める（精度 KPI・2026-12-08 合意）

「数千のエッジケース」は**1件ずつ潰すのでなく、語彙/モデルを一撃で底上げして%で測る**のが正攻法。
メンテナと合意した**進め方の KPI**:

- **指標**: `nuko eval --libakaza` の **Top-1 正解率**（＋MRR / Purity@5）。Golden Set [`eval/golden.tsv`](eval/golden.tsv) に対する回帰ゲート。baseline (2026-12-08) = **Top-1 80.65%**（[[nuko-ime-accuracy-bench]]）。
- **本命レバー**: **語彙を一気に底上げ**（Mozc 語彙ブレンド #224/#225/#226、`model-pipeline`）。「数日」単体でなく同種の複合語を**まとめて**拾う。
  - ⚠️ **効果は要実測**。「ブレンドすれば必ず上がる」とは**断言しない**（推測禁止）。入れたら必ず `nuko eval` で before/after を数値で出す。
- **進捗の見せ方**: 「潰した感」でなく「**何%上がったか**」。悪化ゼロ（既存 Golden を割らない）を守りながら積み上げる。
- **土台（最優先）**: Golden Set は 31 件では長い尻尾を測れない。**#231 で数百件へ拡充**してからレバーを引く（でないと逸話ベースになる）。
- **着手順（メンテナ指示 2026-12-08）**: ①#231 評価セット拡充 → ②一般数詞→アラビア生成器（`百→100`、`ひゃくえん→100円`。#256 は 1-10+何 のみ）→ ③#230 モデル層（同音異義 `かんじ→漢字`）。

> 規則クラスの coverage 修正（例 #256 助数詞アラビア形）も、Golden に該当ケースを足して
> 「悪化ゼロ＋該当%上昇」で効果を固定する。数値の主張はテスト/ベンチで裏付ける（[[nuko-ime-comment-code-drift]] と同じ思想）。

### 万スケールの数+ねん は円へ収束（にまんえん→2万年 の調査→修正・2026-12-15）

「にまんえん（二万円）と打ちたいのに 2万年」は **ローマ字でも代替生成でもなくランキング**の問題。`nimannen`→`にまんねん` は設計どおり（`nn`→ん 直後の母音が な行＝`kanna`→かんな 互換、`input/romaji.rs`。Google/ことえりも同じ＝**アポストロフィを勧めない**／[[nuko-ime-romaji-nni-shinni]]）。変換層は #192 で代替読み `にまんえん` を生成済（円候補は出る）が、リテラル `にまんねん→年` が代替 `にまんえん→円` を僅差で上回り #1 になっていた。

- `engine.rs::boost_manscale_yen_over_year`（規則クラス）: 読みが `<数>まんねん`（素の `まんねん`=万年 は除外・億 `おくねん` は 46億年 等が本命なので除外）のとき、**最上位の円候補 1 件だけ**を その場の最上位 年候補の 1 つ上へ（記号ブースト #204 と同型）。
- **学習は壊さない**: 年/円 が学習帯（`MANSCALE_LEARNING_FLOOR` 以上＝Layer0頻度/訂正/crown/ユーザー辞書）に居れば無変化＝ユーザーが `二万年` を教えたら尊重。flat/segmented **両経路**に配線（#178/#184）。
- 「年 vs 円」は数の大小で素直に逆転しない（三年/六年/百年 は年が本命・千年も曖昧）ので**一律 円>年 は危険**＝万スケール限定が肝。
- 計器 `eval/numcounter.tsv`（[owner] 確認＋[guard]）で **Top-1 50%→100%**。既存 eval に `まんねん` 終わりの読みは 0 件＝golden/golden_seg/homophone は構造的に no-op（悪化ゼロ）。

### 落とし穴: 規則クラス後処理は「手動スコア調整(#228)で触った表層」を上書きするな（#279・2026-12-17）

手動スコア調整（⌥←→, #228）は「全学習帯より強い明示操作」（`MANUAL_SCORE_MAX` ±2,000,000）。なのに **規則クラス後処理が manual apply の後に走り、ユーザーが上げた候補を潰していた**バグ（実機報告「飢餓 と 気が が同時にスコアが変わる」）。

- 真因（**推測でなく `nuko convert きが --personal` を計器化した段階実測**で特定）: `engine.rs::demote_low_quality_splits`（#232 低品質分割の相対降格）が、ユーザーが ⌥→ で上げた分割候補「気が」を低品質分割とみなし、単一語 anchor「飢餓」の **anchor-1** へ降格。手動ブースト(+100000)が消え、さらに降格先が anchor に連動するので **飢餓を ⌥← すると気がも一緒に下がる**（＝「同時に変わる」の正体）。
- 根治: `demote_low_quality_splits` に `protected`（ユーザーが bias≠0 で触った表層＝`manual_protected_surfaces`）を渡し **降格対象から外す**。flat / segmented **両経路**に配線（#178/#184 の両経路トラップ）。
- 一般則: **manual apply の後ろに新しい規則クラス後処理を足すときは、必ず protected（手動で触った表層）を除外する**。manscale #274 が `MANSCALE_LEARNING_FLOOR` 以上を据え置くのと同じ「明示操作・学習帯は規則で壊さない」思想。
- 回帰テスト: `demote_spares_manually_boosted_split`（手動で上げた分割が降格されず anchor にも連動しない）/ `demote_still_sinks_unprotected_split_when_other_is_protected`（protected 外は従来どおり降格）。

### 日付/時刻は「リテラルは学習しない・フォーマットは学習する」

「きょう/あした/いま/…」の日付時刻候補（`conversion/datetime.rs`、生成器＝規則クラス）は**リテラル**（`2026/11/18`）を頻度学習しない（翌日以降に古い日付が固定される害を防ぐ＝`is_datetime_surface` で commit スキップ）。だが**どの形式を選んだか**（`ymd_slash` 等）は安定した選好なので `DateFormatStore`（`date_format.json`・常時ON・ローカル非共有）に記録し、日付候補グループ内で選好形式を上位に出す。

- 形式分類は `classify_datetime_format(surface)→format_id`（単一の真実源）。**生成器と分類器の乖離は束縛テスト** `every_generated_surface_classifies_to_some_format` で防ぐ（フォーマットを足したら分類器も更新せよ＝赤で検知。CODE_COMMENT_DISCIPLINE の実践）。
- 記録は `engine.commit` の datetime 分岐（リテラルは return、形式は record）。反映は flat convert の datetime 注入ブロックで `count × DATE_FORMAT_PREFERENCE_STEP`（上限 `DATE_FORMAT_PREFERENCE_MAX_BOOST`、datetime.rs の 2 定数）を加点。低スコア帯 base 50 ＋上限込みでも libakaza 帯(+100_000)を超えないので既定の `今日`(漢字) 等は上位に残る（＝「日付グループ内の並べ替え」専用。`今日`より上には出さない設計）。加点幅は `date_format_boost_is_step_times_count_and_stays_below_libakaza_band` テストで pin。検証は `nuko convert きょう --count 40 --personal --explain`（実測: ×1→100 / ×2→150 と上がり、多用形式が日付先頭へ）。
- ⚠️ 「+1/回では上がった気がしない」で `STEP=1`→`50` に変更済（2026-11-18）。並び替えだけなら +1 でも足りるが体感で上がらないため。それでも日付帯に封じ込め（`今日`超えは別設計）。
- 「どの層で直すか」の実例: これは**規則/生成器＋形式の選好学習**であり、個別の日付を辞書に足すのではない。
- 残: 「学習を忘れる」UI からの `forget_date_formats` 配線（API は在る）。

### 落とし穴: nn 曖昧性の「代替読み候補」は学習キーを入力読みにする (#159 / PR #160)

`しんに⇄しんい(真意)` / `たんに⇄たんい(単位)` は **全IME共通で `shinni→しんに` が正しいローマ字**（ソース: シャープ ローマ字ガイド / Mozc `romanji-hiragana.tsv`。romaji 層では解決不可、`おんな=onna` と同型）。nuko は `nn_alternate_readings` で `しんに→しんい` の**代替読みも変換してマージ**し、真意 を候補に出す（＝Google/ATOK が変換層でやる曖昧一致と同方式）。

- **罠**: 代替読み由来候補の `candidate.reading` を代替読み（しんい）のままにすると、ユーザーが `しんに` と打って真意を選んでも **Layer0 頻度学習が しんい でキーされ**、次回 `しんに` で引けず「選んでも一生効かない」。観察ログ(Layer1/2)はオプトインなので未有効ユーザーでは訂正経路も働かない。
- **ルール**: 代替読み候補は `candidate.reading` を**入力(文節)読みに付け替える**（`candidate.reading` は表示に使われず学習キー専用。controller は `seg.reading` を使う）。`engine.rs` の `convert()` / `merge_nn_alternates_into_segments()` 参照。これで一度選べば Layer0 (score 200_010 > libakaza 100_000) で次回先頭。
- 初回ランキング（真意 を初手で上位）は未対応の follow-up（#159）。

### 落とし穴: 学習は flat / segmented の **両経路** に配線する (#178 / PR #178)

変換経路は 2 つある。**両方に同じ個人重みを効かせること。** 片方だけだと「単体では学習が効くのに、文中の語では永遠に勝てない」という再現しにくいバグになる。

- `convert()`（flat・単文節/静的辞書）は Layer0 頻度＋Layer2 訂正を合成する。
- `convert_segmented()`（libakaza の複数文節＝**文の大半**）は当初 **Layer0 頻度を未適用**で、Layer2（観察ログ **opt-in** 前提）しか効かせていなかった。→ 観察ログ未有効ユーザーでは文中の語に学習が一つも効かず、`ほう→法`・`よう→用` 等 libakaza 既定が永遠に 1 位に戻った（2026-11「砲→方 / 用→様 が何度直しても勝てない。勝って欲しい」）。
- **根治**: `engine.rs` に `apply_segment_frequency(segmented, learning)` を追加し `convert_segmented` の nn マージ後に適用（読み完全一致のみ・接尾/分割流用なし＝「学習 over-generalization」PR #106 の教訓）。opt-in 不要の常時 ON なので「一度選び直せば次回勝つ」が成立。
- **検証は `--release`**（debug は rsmarisa 再帰で try_new パニック）。一時 HOME に `learning.json` を仕込み、本番学習を汚さず `nuko convert --libakaza --personal` で before/after を実測した（ほうがいい 法→方 / このよう 用→様）。
- 残件: 間違った表層も確定済みだと Layer0 が重み投票になり tie で負け得る。「打ち直し＝間違い降格」の決定的機構は follow-up。思想は [`docs/LEARNING_ARCHITECTURE.md` の「個人重みの合成」](docs/LEARNING_ARCHITECTURE.md) を正とする。

### 落とし穴: segmented の Layer0 反映は「加算」でなく **`max(基礎, Layer0)`** (#184 / PR #184)

`apply_segment_frequency` が Layer0 頻度を候補へ効かせるとき、**既存候補も注入候補も「純 Layer0」に揃える**こと（`c.score = c.score.max(lc.score)`）。加算は禁止。

- **罠**: libakaza の文節候補スコアは**ログ確率ベースで多くは負値**。既存候補に `基礎 + Layer0` と加算すると、負の基礎に沈んだ高 count 表層が、候補に無く**純 Layer0** で注入される低 count 表層に**逆転**される。
- 実測（`--explain`・`--release`・実 `learning.json`、読み `ように`）: BEFORE 加算 → `用に(×4) 200040` が `ように(×36) −1408+200360=198952` に勝って 1位（＝ユーザー報告「文中で 用に になる」）。AFTER `max` → `ように 200360` が 1位、count 順（36>5>4）に整列。
- flat `convert()` は元々「置換」で正しく count 順。壊れていたのは **segmented だけ**。
- **検証手順の定石**: ① 誤変換を見たら `nuko convert <読み> --libakaza --personal --explain`（#183、`--release` 必須）で内訳を撮る → ② 失敗ケースをユニットテスト化（旧 `add` で落ちることを実測）→ ③ `max` 等の修正後に before/after を再度 `--explain` で実測。推測で辞書/スコアを弄らない。
- 残件（③ 降格 / 文脈）: `そこ(×28 底 > ×27 そこ)` は count どおりで `max` では覆らない。降格機構 or `context_hash` が要る。詳細と設計思想は [`docs/LEARNING_ARCHITECTURE.md` §1.6（スコア透明化）/ §個人重みの合成](docs/LEARNING_ARCHITECTURE.md) を正とする。

### 規約: コメントに式・値を複製しない（コメント乖離の防止）

**実装＝コード。コメントは why を語るもので、実装そのものではない。** コメントに式・値を書き写すと真実の源が 2 つになり、コードだけ変わってコメントが腐る（＝嘘をつくドキュメント）。2026-11、engine.rs のコメントがスコアを `count*50` と誤記（実体は `count*10`）し、別ドキュメント執筆時に書き手がその誤コメントを信じて伝播した。

- スコア式・しきい値等の**挙動を決める数値**は `const` に名前を付け、他所のコメントは**値でなく定数名で参照**する。
- **数値の主張はテストで pin**（実行可能ドキュメント＝腐れば赤くなる）。例 [`frequency.rs::score_formula_is_pinned_count_times_10`](nuko-core/src/learning/frequency.rs)。
- 手計算の worked example を焼き込まない（例を出すならテストで**実測値**を使う）。式を変えたら旧値を `grep` で追従。
- 詳細・根本原因分析・リーダブルコードの位置づけは [`docs/CODE_COMMENT_DISCIPLINE.md`](docs/CODE_COMMENT_DISCIPLINE.md)。スコア透明化（§1.6）と同じ「数値は実測/test で裏付ける」思想。

### 打ち直し訂正は「常時ON」で捉える（観察ログ opt-in と独立） (retype.json / PR #211)

「誤変換を同じ読みで別の表層へ打ち直す」= 最も痛い瞬間＝最大の学習機会（メンテナ 2026-11-15）。**検知** `note_commit_detect_correction`（[state.rs](nuko-macos/src/state.rs)）は以前から常時動いていたが、**記録先が観察ログ（Layer 1, opt-in 既定 OFF）だけ**だったので、既定ユーザーでは打ち直しを丸ごと捨てていた（=「把捉されてない感」の正体）。

- **根治**: 常時ONの `RetypeStore`（`retype.json`、`phrase.rs` と同クラス＝ローカル・非共有）に `(読み, 誤, 正)` を溜める（[retype.rs](nuko-core/src/learning/retype.rs)）。`as_correction_events()`→既存 `extract_corrections`→`CorrectionStore` へ畳み込む。**新しい変換層は足さない**（flat `convert` / segmented `apply_segment_corrections` は既に CorrectionStore を消費。#178/#184 の両経路再配線トラップを回避）。
- **降格は決定的**: `CORRECTION_BOOST=300_000 > Layer0 200_000`。実測（`--release` 実機モデル・temp HOME）: `いしみね` が baseline 石嶺→打ち直し後 **石峰 score=394825** で1位（石嶺 −1486 / 石峯 −5128）。これが残件③「打ち直し＝間違い降格の決定的機構」の解。
- **配線は state.rs/CLI のみ（controller.rs = IMK 境界は不触）**: 記録は controller が既に呼ぶ `note_commit_detect_correction` の中、反映は `auto_relearn_after_commit`（観察 OFF でも打ち直しがあれば既存 corrections を尊重して upsert）/ `setup_corrections`（起動時畳み込み）/ `relearn_now`（観察∪打ち直し）。**忘れる**（設定窓＋`nuko learn forget`）も retype.json を purge（でないと次の確定で復活）。
- 設計思想は [`docs/LEARNING_ARCHITECTURE.md`](docs/LEARNING_ARCHITECTURE.md)（個人重みの合成）を正とする。残: `×N`（打ち直し回数）をビューアに出す v2 / 文中の複数文節打ち直し（whole-reading 選好の既存制約）。

### 確定ブーストの暴走 → 「王冠モデル」で根治＋モード選択（既定が Strong→**Crown** に変更）

追い越しブースト（単調増加）が `用`/`様` の交互確定で 500k〜800k まで膨張し、打ち直し訂正(300k)でも勝てない悪循環になっていた（メンテナ報告）。**「確定した候補が一気に1位へ来る」思想は保持し、値の暴走だけを断つ**のが王冠モデル。

- **既定 `LearningStrength` を `Strong`→`Crown` に変更**（`frequency.rs`）。`set_strength` は現状どこからも呼ばれず常に既定なので、実質「全ユーザーが Crown になる」= 暴走の根治。
- **王冠** = 1つの読みにつき「最後に確定した1つ」だけが**上限付き**ブーストを持つ。確定時に他表層の boost は剥奪（0）。**非単調**だが順位は常に1位（「戻った!?」は起きない）／**訂正tier(`correction::CORRECTION_BOOST`)未満にクランプ**（打ち直し訂正は王冠より強い階層を保持。天井の値の真実源は correction.rs）。`convert` 不要で ratchet しない。
- 実装: `FrequencyEntry::set_crown` / `LearningManager::apply_crown_boost`、`engine.commit` がモードで振り分け。end-to-end pin = `crown_commit_puts_last_committed_on_top_and_stays_bounded`。
- **モードは4つから選べる**（Weak=頻度のみ / Crown=既定 / Strong=累積・集合知/従来 / Medium=中）。メンテナ「集合知として上がるパターンも選べると良い」。
- **残（別PR）**: ①モード選択UI＋`LearningStrength`永続化 ②Shift+Enter=教える/Ctrl+Enter=降格（controller.rs＝**smoke必須**）③←→スコア増減（文節移動と衝突、文脈分離要）④手動スコア調整 ⑤全イベントログ化（**肥大注意**＝#152 prune踏襲）⑥平仮名ライブ変換。
- 設計思想・ロードマップは [`docs/LEARNING_ARCHITECTURE.md`](docs/LEARNING_ARCHITECTURE.md)（§追い越しの暴走→王冠モデル）を正とする。

### 落とし穴: 確定後 relearn は重い同期処理 → background（#276）→ 集計カウント store で有界化（#277）→ 毎確定 save を idle へ遅延（#278/②）

「すごく重い・カクカク」の主因は、確定後 relearn（`auto_relearn_after_commit`）が **observations.jsonl を毎回メインスレッドで全 read+parse → `extract_corrections`**（実機 27MB/14万件で **実測 ~228ms**）していたこと。推測（「文脈学習の O(n) 走査が重い」）は実測 0.04ms で棄却 → 計器で真因に到達。

- **#276（応急・background 化）**: 重い I/O+計算を `std::thread::spawn` で bg 実行 → `dispatch2::DispatchQueue::main()` で戻って `set_corrections`/`demote_frequency` だけ反映（dreaming の `start_ai_dreaming_async` と同型）。`RELEARN_RUNNING: AtomicBool` で多重発火抑止。bg へ渡す入力（`obs_enabled`/`retype_events`/`avoided`）は thread_local なので**メインで採取してから** spawn。UI フリーズは消えたが**ログは縮まず** read/CPU は残った。
- **#277（恒久・集計カウント store `CountStore`）**: `extract_corrections` が内部で作る tally `読み→表層→(生回数,重み合計)` を**そのまま永続化**（`counts.json`）。確定回数でなく **unique (読み,表層) ペア数で頭打ち＝有界**、回数は **exact のまま**。relearn は前回オフセット（`counts.offset`）以降の**新規分だけ** `ObservationLog::read_from` で読み増分 fold → 集計から導出（27MB 全件 read が消える）。初回だけ offset=0 で全件移行（bg）。「忘れる」操作は counts を無効化（復活防止）。
  - **drift 防止**: `extract_corrections` は `CountStore` へ**委譲**＝ fold ロジックの真実源は 1 つ。既存 extract テストが等価性を兼ねる（二重実装なし）。
  - **学習は数学的に同一**: 増分 fold == 全件 fold（`incremental_equals_bulk_fold` / `to_corrections_matches_extract_corrections` / `read_from_*` で pin）。実測（`bench_relearn`・実機 14万件）**244ms → 2.5ms（~100×）**、選好数 5209 で旧新一致、counts 40k ペアで有界。
- **（#277 で否定された旧案の記録）** raw ログのロスレス自動圧縮は不可と実証済（恒等ガードが `Preference{weight,seen}` の正確な回数を要求し、per-(読み,表層) cap=50 でも勝者表層が 6 読み変化）。= 「縮めず、集計へ移す」が正解だった。
- **#278（②・毎確定 save を idle へ遅延）**: `engine.commit` が毎確定で同期実行していた `context_freq.save`（実機 4.7MB）＋`learning.save`（1.9MB）を**ホットパスから外す**。実測 **context_freq 12.0ms ＋ learning 4.3ms ＝ 16.3ms/確定**（`bench_save`・実データ 33015 エントリ）。
  - **仕組み**: `ConversionEngine` に `DeferredSaves{enabled, context_freq_dirty}` を持ち、`set_defer_persistent_saves(true)`（macOS 版が build_engine で ON）だと commit は**即 save せず dirty を立てるだけ**。確定バーストが `RELEARN_DEBOUNCE_MS`(400ms) 途切れた idle 時に `flush_pending_saves()` を 1 回呼んでまとめて書く（`schedule_auto_relearn` の debounce closure から＝#276 の仕組みに相乗り）。learning は既存の `LearningManager::is_dirty()` を真実源に、context_freq は engine 側 dirty を使う。
  - **durability トレードオフ**: クラッシュで失う学習は**最大でも直近バースト分（idle 400ms 未満）**。in-memory は即更新なので「選んだら次から上位」は従来どおり効く（save はあくまで永続化）。`commit_teach`/`demote`/「忘れる」は低頻度なので従来どおり同期 save（durability 不変）。
  - **既定 OFF で不変**: CLI / テストは `defer` OFF なので commit で即 save（従来どおり）。end-to-end pin = `deferred_saves_skip_hot_path_until_flush` / `immediate_mode_saves_on_commit`。
- **速度をテストに**: `correction.rs::extract_corrections_stays_fast_on_large_log`（委譲で CountStore も検証）＋ `count_store.rs::to_corrections_stays_fast_on_many_pairs`（40k ペア<2s）＋ 手動計器 `nuko-core/examples/bench_{relearn,context,save}.rs`（`bench_save` は #278 で learning.save も計測するよう拡張）。
- observations.jsonl は dreaming 用に append 継続（relearn では全読みしない）。
- ⚠️ `state.rs` の relearn / save 経路変更（#276-#278）。**実機 smoke 推奨**（打鍵→重くないか＋学習が従来どおり効くか。`./nuko-macos/scripts/smoke-test.sh`）。詳細は [`claudedocs/2026-12-17-input-lag-relearn-mainthread.md`](claudedocs/2026-12-17-input-lag-relearn-mainthread.md)。

### 落とし穴: 入力メニュー組み立てでファイル I/O をするな（「固まる」主因・#288・2026-12-24）

「前は実用的だったのに今は固まる・重い（ライブ変換OFFでも・ことえりでは軽い）」の**主因**。IMK はフォーカス移動等で**入力メニューを高頻度に組み直す**が、その `_build_menu`（controller.rs）→ `menu_status_line`（state.rs）が **observations.jsonl（実機 30MB・15.5万件）を毎回メインスレッドで全件 parse**（`ObservationLog::count()` = `read_all().len()`）し、さらに `corrections.toml`（513KB）も毎回 `load` していた。用途はヘッダの「観察N件・学習N選好」表示だけ。1回約200msが繰り返しメインを止める＝入力全体が固まる。**退行の正体はデータ肥大**（observations.jsonl が使用とともに成長。昔は小さくて軽かった）。賢さの代償でなく「毎回ゼロから全件計算する冗長」。切り分け: 別セッションの CPU 診断で最重スタックが `IMKInputController menu → NukoIME`、`bench_relearn` の read_all 実測 ≈200ms、コードで経路確認。

- 根治: `ObservationLog` に件数キャッシュ `count_cache`。`count()` は初回だけ全件数→以後 **O(1)**、`record()` が書き込み毎に +1（真実源1つ＝ドリフトしない）、`rewrite()/clear()` も整合。`menu_status_line` は thread_local 観察ログのキャッシュ＋engine の `corrections_len`（メモリ内ストア）から取り、**メニュー組み立てでファイル I/O を一切しない**。pin=`count_is_cached_and_record_increments`。
- **一般則**: メニュー経路（controller.rs）で**全件 parse / ファイル I/O をしない**。件数等はメモリに持ち記録時に更新する。`learning_status_text`（クリック時のみ）は on-demand なので corrections の load は許容だが観察件数はキャッシュ経由に。
- ⚠️ controller.rs（メニュー組み立て）変更＝**マージ前 smoke 必須**（打鍵が軽いか・ヘッダ表示が正しいか）。
- 計器 `nuko-core/examples/bench_live.rs`（ライブ変換の1打鍵コスト）を追加。詳細は memory [[nuko-ime-menu-fullparse-freeze]]。

### 変換レイテンシ: 毎 Space の重さは libakaza でなく #192 の投機的フル文変換（#280・2026-12-18）

「ことえりより明らかに遅い・打つと止まる・他アプリも遅い」を**段階計測で特定**（推測せず `convert_segmented` の各段に時計を仕込んだ）。真因は **libakaza ではなく nuko の `pick_best_nn_alternate_segmentation`（#192 の「ん＋母音」文全体救済）**。13字で libakaza 本体 ~73ms に対し pick_best が ~290-535ms（本体の 4-7 倍）。

- 細胞レベル: `vowel_boundary_alternate_readings` が**パターン2（な行→ん+母音, 単一 n 崩れ回復）を な行文字ごと**に生成（MAX=8）し、各代替に**フル文変換 `backend.convert`（= `engine.convert` k=10 ＋ `convert_k_best` k=9 の 2 探索）**を回していた。
- 修正: 採否判定は「文全体スコア」だけ要るので、`backend.best_path_score`（**k=1 の 1 探索**）に置換。多文節読みでは `convert` の最大候補スコア = 最良 k-best パス = `best_path_score` と一致 → **選別の正しさ不変**。
- 検証（`--release`・実機モデル・before/after）: 13字 **587ms→127ms（~4.6倍速）**、`nuko eval` golden Top-1 89.09% / segment 85.71% / phrase 66.67% **全て BEFORE==AFTER**、救済バッテリ（にまんねん→にまんえん・ご確認・残念/案内 保全）も一致。
- **IME はキー/変換を自プロセスのメインスレッドで同期処理し、サーバは複数アプリで共有** → 変換が重いと入力が詰まり他アプリも待つ。レイテンシ修正は入力クリティカルパスに効く。**実機 smoke 推奨**（打鍵が軽いか）。詳細は memory [[nuko-ime-nn-alternate-latency]]。
- **follow-up（#281・な行数ゲート）**: パターン2のコストは「文字数」でなく**読み中の な行の数**に比例（な行1つにつきフル文変換1本）。救済が効くのは `れない→恋愛` のような**な行の少ない語・句**で、な行過多の文（わたしのなまえはなかのです=な行4）の各位置が生む代替はほぼ必ず原文に負ける＝無駄。∴パターン2は `vowel_boundary_alternate_readings` で **な行 ≤ `PATTERN2_NA_ROW_MAX`(=2) の読みに限定**（パターン1=本命 nn打ちは常時 ON）。実測: わたしのなまえはなかのです **127→46ms**、`れない→恋愛`・メンテナの単一n句テスト（`ごかくににただけ`=な行2）・eval 全て不変。トレードオフ: な行の多い文に埋もれた単一n崩れ救済は落ちる（稀・メンテナ選択）。閾値挙動は `vowel_boundary_pattern2_gated_by_narow_count` で pin。
- **follow-up（#283・apply の文節ループ）**: #280/#281 後に残るもたつきを段階計測（計器 `nuko-core/examples/bench_convert.rs`＝ウォーム engine を1回構築し `convert_segmented` を多数回計測）で切り分けたら、長文「あしたのかいぎはじゅうじからです」(253ms) の内訳は **backend 101ms（libakaza本体・外部）＋ pick_best 40ms（#192）＋ apply_segment_layers 113ms**。apply の 113ms は**丸ごと**「各文節×nn代替ごとの `whole_word_surfaces`（= convert + convert_k_best(16) の2フル探索）」＝ #232 `demote_low_quality_splits` 用の単一語集合。結果不変の2手で解消: ①`whole_word_surfaces` を**読みキーでメモ化**（backend 内 `Mutex<HashMap>`、`(model, reading)` 純関数なので結果不変。実機は共通文節 の/は/です/から が再出現し2回目以降ゼロ。上限 `WHOLE_WORD_CACHE_CAP`=16384 で丸ごとクリア）②demote は「漢字単一語 anchor＋漢字分割候補」の両方が要る＝**漢字候補<2なら構造的 no-op** なので whole_words 構築ごとスキップ（健全性 pin = `demote_is_noop_with_fewer_than_two_kanji_candidates`）。効果（bench_convert・**定常＝キャッシュ温**）: あした… 257→142ms / にほんごにゅう… 187→95ms / わたしの… 67→52ms / かんじ 9→3.7ms、apply 文節ループ 110→0.0ms。⚠️**まっさらな初回変換(cold)は設計上ほぼ不変**（メモ化は読みごとに初回で埋まる＝実機は数打鍵で温まる）。eval golden/segment/phrase は #281 と完全一致（無回帰）。**残レバー: backend 101ms（akaza本体）＋ pick_best 40ms は別 follow-up。** 計測で真因に到達→結果不変で解消＝#280/#281 と同じ思想（[[nuko-ime-nn-alternate-latency]]）。
- **follow-up（#284・backend 本体のメモ化＝「短文でも遅い」）**: メンテナ報告「長文でなく**短文でも遅い**」を bench_convert（cold 列を追加）で切り分けたら、真に短い読み（かんじ/へんかん）は warm 2-3ms で速い一方、**9 字程度の句**（きょうはいいてんき）が warm 42ms＝その **41ms が丸ごと `backend.convert_segmented`（libakaza Viterbi 全文復号）**（#283 で apply は 0.3-0.8ms に縮小済・残りは全て backend＋pick_best）。`backend.convert_segmented`（強制境界なし経路）を**読みキーでメモ化**（`segmented_cache: Mutex<HashMap<String, SegmentedConversion>>`、上限 `SEGMENTED_CACHE_CAP`=16384、#283 whole_word_cache 同型）。**結果不変の根拠**＝backend は `(model, reading)` の純関数（UserData は build 時 `default()` 固定・nuko は libakaza の学習/commit API を呼ばない・`engine.convert` は `&self`・学習/スコア層は後段 `apply_segment_layers` で乗る）。`clone` 返却で呼び出し側の後続ミューテーション（pick_best/apply）はキャッシュを汚さない。強制境界版（`convert_segmented_forced`＝Shift+←→）は範囲依存なので**キャッシュ対象外**。効果（bench_convert・warm median）: きょうはいいてんき 42→1.0ms / わたしの… 35→1.0ms / あした… 92→26.1ms（残は pick_best）/ 全体 41.4→1.8ms。**cold（初回=キャッシュ miss）は不変＝設計どおり**（同じ読みの2回目以降＝頻出語・打ち直し・再変換に効く）。eval 全指標（golden 89.09%/segment 85.71%/phrase 66.67%/numcounter 100%/homophone 78.95%）は #281 baseline 完全一致（キャッシュが誤/共有結果を返せば eval が割れる＝end-to-end の correctness 証拠）。**残: cold 初回の床（backend 本体）＋ pick_best 内部の alternate 探索（#192）** は外部エンジン寄りで別タスク。
- **follow-up（#285・実機 felt lag 計測 → 長文で pick_best を長さゲート）**: 「#284 後もことえりより遅い・短文でも遅い」を**実機 end-to-end 計時**で切り分け（controller.rs の `do_convert` 各段に `lat_log`＝`/tmp/nuko-ime-debug.on` で有効化・オフ時ゼロコストの**常設診断計器**。採取 522 件）。結果: **felt lag は 100% 変換・表示/パネル描画は ~1ms で無実**。実機 `convert_segmented` 中央値 **49ms（p95 257ms）**＝ベンチ warm 1.8ms と桁違い＝**実入力は毎回違う読み＝cold**（#284 メモ化は繰り返しonly）。遅さは**入力長に比例**（1-4字 4.7ms→11字+ 131ms）でユーザーは**文を丸ごと打って Space**＝文全体 Viterbi を一発。cold 段階分解で判明: **長文コストの過半は libakaza 本体でなく nuko 後処理**（35字で pick_best 472ms＞本体 264ms・apply whole_word 129ms）。pick_best(#192) は各 nn 位置で**文全体を再スコア**＝~O(文長×な行数)、長文では代替が原文を超えにくく**ほぼ不発でコストだけ**。修正: `pick_best_nn_alternate_segmentation` を **`NN_ALTERNATE_MAX_READING_CHARS`(=18字) 超でスキップ**（#281 の な行ゲートと同発想）。閾値は **eval 全データ最長 17字（golden_seg きしゃ…）を上回る**選定＝eval は構造的に無影響。効果（bench・同一マシン before/after）: しつもんに…(23字) cold 396→279ms・warm **106→2.2ms**／けんは…(35字) cold 870→387ms(**−55%**)・warm **169→4.3ms**（pick_best は従来 warm も毎回走っていたので warm 効果が特大）。13字以下は不変。eval 5指標（89.09/85.71/66.67/100/78.95）完全一致＝回帰ゼロ（#284 同様 model-gated なので eval が pin・閾値17は値複製を避け test に焼かない）。**残: cold の backend 本体 ＋ apply whole_word(cold一度きり・#283 で warm 済) ＋ 本命の逐次(ライブ)変換(#229, ことえり体感の源)** は別タスク。計器方針: end-to-end `lat_log`(controller.rs) は常設、engine 内部段階計時はテスト時のみ（本体を汚さない）。詳細 [`claudedocs/2026-12-22-felt-lag-onchip-measurement.md`](claudedocs/2026-12-22-felt-lag-onchip-measurement.md)。⚠️ controller.rs 触るので**実機 smoke 必須**。
- **follow-up（#291・語彙増加の速度影響 → best_path_score メモ化）**: メンテナ要望「語彙欠落を量で埋めたい、ただし速さ維持」。まず「語彙を増やすと遅くなるか」を実測（**辞書候補を 2x/4x 水増し・n-gram 固定で語彙だけ単離**。`scratchpad/inflate_dict.py`＋`NUKO_AKAZA_MODEL_DIR` 差し替え）。当初の仮説「trie 参照だから語彙はほぼ無料」は**実測で否定**＝warm median が full 1.9→2x 4.7→4x 14.4ms（p95 28→79→269）と候補数に**超線形**で膨張。ablation（env ゲートで段を切る）で**warm 膨張の 100% が `pick_best` の `best_path_score`**（未メモ化・lattice幅＝語彙密度に比例）と特定（merge_nn / per-seg は warm 無関係）。**素朴な「候補数ゲート」は不可**＝per-segment 候補は k で頭打ち（full 22 vs 4x 24）で語彙膨張を検知できない（信号が backend 内部に隠れる）。修正: `best_path_score` を `(model,reading)` 純関数として**メモ化**（#283 whole_word / #284 segmented と同型・`best_path_score_cache`）。効果（bench warm median）full/2x/4x = **1.0/1.1/1.6ms** と語彙量に平坦化、full 自体も 1.9→1.0ms。eval 全セット一致（golden 89.09/segment 85.71/phrase 66.67）＝結果不変。**射程は warm（打ち直し・再変換・共通代替の繰り返し）のみ。cold（初回=キャッシュ miss）は設計上不変**＝語彙増加の cold コストは残る。**残（本丸）: cold を語彙量から切り離すには backend の lattice 幅ビーム制限が要る（別タスク・eval ゲート付き）。** controller.rs 不触＝smoke 不要。

### 設計思想: 学習4層 ↔ 心の構造（意識/個人的無意識/集合的無意識/超意識）

個人学習は**共有しない**、集合知は**有益な分だけアップデートで配布**、AI(dreaming)は**意図推論**——この振り分けは心の構造のメタファで整理できる。長期の設計思想は [`docs/LEARNING_ARCHITECTURE.md` §1.5](docs/LEARNING_ARCHITECTURE.md)（長期記憶）。このCLAUDE.md（短期記憶）には運用規約だけ置き、思想は docs 側を正とする。

## 単語登録（ユーザー辞書）は既に在る — 新規に作らない

「候補に無い語をどう教えるか」は **順位問題でなく網羅問題**（追い越し #201 では解けない＝ブースト対象が無い）。ここは**単語登録＝ユーザー辞書**の担当で、機構は**既に全部そろっている**。新しい登録系を作る前に必ずこれを使う/直す。

- 実機が読む辞書は **`~/Library/Application Support/nuko-ime/user_dict.json` だけ**（起動時 `setup_user_dictionary` で load、`UserDictionary`、`USER_DICT_BOOST` で登録語は**変換1位**）。`nuko dict`（`nuko-cli/src/main.rs`）も同ファイルを編集。
- ⚠️ **`user.dict` は孤児**：`nuko-cli/src/bin/dict.rs` だけが書き込み、IME は読まない。ここに登録しても効かない（将来整理）。
- 登録導線は2つ:
  1. **設定ウィンドウ**【単語登録 / 学習の編集（読み→表層）】: 読み欄・表層欄・「辞書に登録」。即 `user_dict.json` に反映。IME 自前ウィンドウでも打てる（API キー欄と同系の `editable_field`）。
  2. **メニュー「単語登録:「A」→「B」」(Tab)**: 直近2確定から「1つ前の読み→直前の表層」を提案（`registration_candidate`）。例『こまや→駒屋(誤)→こまたに→駒谷(正)』直後に登録。
  3. **メニュー「📝「<読み>」を単語登録…」(入力中のみ)**: いま入力中の読みを**事前入力**して設定の登録セクションを開く（表層だけ打てば済む＝「読みを打ち直す手間」を解消）。読みは composition 確定で消えるので**メニュー構築時に退避**して使う（`set_pending_reg_reading`/`take_pending_reg_reading`→`show_settings_with_reading`→`set_reading_prefill`）。
- 「`け→家` が出ない」系は**この単語登録で一発**（`USER_DICT_BOOST` で即1位）。静的辞書 `system.rs` への個別追記で散らさない（グローバル規約「個別対応は破綻する」）。

### 落とし穴: 登録/学習は「文節読みの完全一致」でのみ効く → 文中の癒着で死ぬ。登録読みを分割ヒントにする（構造修正・2026-12-28）

**「単体はいけるが文でダメ」の構造的正体**（メンテナが長く報告）。登録語（`apply_segment_user_dict`）も頻度学習（`apply_segment_frequency`）も**文節の読みが完全一致したときだけ**効く（#178/#184/#208）。だが文中の自動分割は不安定で、`みもとさまにれんらく` が `みもと｜様似(さまに)｜連絡` と**癒着**すると登録キー `みもとさま` に一致する文節が生まれず、**登録が文中で丸ごと死ぬ**（単体 `みもとさま→御本様` は #1 なのに文中で「身元さまに連絡」。実機 `--explain` で特定）。per-word 登録が徒労に見える技術的理由がこれ。

- **修正**: `resegment_with_hints`（#178・訂正読みを境界ヒントに再分割）のヒント源に**ユーザー辞書の登録読みを追加**。訂正読みは従来どおり `hint_merges_whole_segments`（統合のみ・#106「いか→以下 が 体格 を割る」回帰防止）だが、登録読みは明示的意図なので `hint_touches_boundary`（**端の一方が自然境界に接すれば分割も許可**。両端とも境界内に浮くヒントは #106 と同型なので拒否）で癒着境界を割る。→ `みもとさま` 文節が強制され後段の注入+pin で **`御本様に連絡`**（実機 segmented 連結）。
- **汎用**: 特定語でなく「**登録したあらゆる語が文中で効く**」構造修正。`system.rs` 個別追記で散らさない。
- **無回帰**: 新ロジックは `corrections`/`user_dict` 非空（=`--personal`）でのみ発火 → eval（`--personal` なし）は構造的に不変（golden 89.09/segment 85.71/phrase 66.67 一致）。`hint_touches_boundary` の受理/拒否を単体テストで pin。
- ⚠️ `convert_segmented`（毎 Space）経路を変える＝**実機 smoke 推奨**（controller.rs 不触なので必須ではない）。
- **残（本丸）**: 「名前を1回教えれば その名前＋敬称の複合が全部組み上がる」には**頻度学習した読みもヒント源に**足す必要（ただし頻度ストアは大きく substring 探索の perf を測る）。名前読みのランキングは人名コーパスブレンド（バケツ①・別タスク）。詳細 [`claudedocs/2026-12-28-single-ok-sentence-ng-segmentation-hints.md`](claudedocs/2026-12-28-single-ok-sentence-ng-segmentation-hints.md)。

### 落とし穴: 低品質分割の降格(#232)が学習名を潰す/手動で連動する（#293・2026-12-29）

`demote_low_quality_splits`（#232 低品質分割を単一語 anchor の直下へ相対降格）が **frequency/user_dict/manual の後（最後）** に走るため、個人の意思で上げた候補を「低品質分割」と誤認して沈めていた。2症状・同じ根:
- **(A) 学習名が文中で1点負ける**: `みもと→御本` を学習・登録しても 御本 は libakaza の whole_word 集合に無い → `is_split` 誤判定 → 身元(anchor)-1 へ降格（実測 flat 身元97324/御本97323）。`ほう→方` が効くのは 方 が whole_word にあるから。→ **`protected`（#279 の手動表層）に「頻度学習した表層 ∪ user_dict 登録表層」も加える**（`endorsed_protected_surfaces`）。学習・登録は「ユーザーが選んだ単一語」なので降格しない。
- **(B) 家出を上げ下げすると家でも連動（#279 再発）**: `家で`(真の split) が `家出(anchor)-1` に張り付き、家出 を ⌥←→ すると anchor が動いて家でが追随。#279 は「触った表層を protected」で直したが **anchor 自身を触る経路**が残っていた。→ **anchor 判定・比較・降格先を手動バイアスを除いた base スコアで計算**（`base = score - manual_bias`）。base anchor-1 へ固定するので連動しない。手動バイアス無しは `base==score` で**完全不変**。
- flat/segmented 両経路（#178/#184）。pin=`demote_spares_protected_learned_surface`(A)/`demote_uses_base_anchor_so_manual_boost_does_not_drag_split`(B)。無回帰 eval 89.09/85.71/66.67。⚠️ 実機 smoke 推奨。

### 敬称サフィックス合成: 名前を1回教えたら敬称付き複合が文中で組む（#294・2026-12-29）

**「単体はいけるが文でダメ」の #292 の次段**。登録名の**直後の敬称**が文中で化ける（`みもとさまにれんらく→身元様似連絡`、`さん→三`・`くん→勲`）。癒着は **名前でなく「敬称＋助詞」**（`さま`+`に`→`様似`）。libakaza が知る名前（田中/山田）は `田中｜様｜に` と自然に分かれるが、学習・登録名は lattice に無く残りの読みが自由再分割で落ちる。∴**名前判定器は不要・作れない。敬称は閉じた集合**（さま/さん/くん/ちゃん/せんせい/せんぱい）。segmented のみ（複数文節なので flat 対象外）に 2 層:
- **剥がし**（`resegment_with_hints`）: 名前（登録/訂正読み）の末尾の直後が「敬称＋助詞」なら敬称を独立文節へ割る（`honorific_particle_boundary`+`split_ranges_at`）。**名前が既に自然境界でも発火**（#292 ヒントの `is_exact_natural_segment` 拒否に相乗りすると割れていると素通りした → peel 位置を独立に集める）。**助詞ゲート**（直後が に/は/が/を/と/へ/の/も/で/や/か）で `さんぽ(散歩)` の誤割を防ぐ（#106）。
- **表層 pin**（`apply_segment_honorific_surface`・`apply_segment_layers` から常時）: 登録名の直後の敬称を好ましい表層（さま→様/さん・くん・ちゃん→かな/せんせい→先生）へ固定。孤立敬称の誤変換（さん→三）を根治。**分割の有無に関わらず常時**（自然に `さま｜から` と割れていると resegment は None を返すため剥がし側 pin では不足だった実測バグ）。「名前」= 直前文節の読みが user_dict 登録 or 訂正選好に在ること。
- 実機（御本登録）: みもとさまに→御本様に連絡/みもとさんに→御本さんに/みもとくんに→御本くんに/みもとせんせいに→御本先生に。安全: みもとさんぽ→御本散歩。無回帰 `--personal` 空で no-op → eval 89.09/85.71/66.67。414 tests/clippy3/fmt。⚠️ smoke 推奨。詳細 [`claudedocs/2026-12-29-honorific-suffix-composition.md`](claudedocs/2026-12-29-honorific-suffix-composition.md)。

### 敬称サフィックス合成を頻度学習名にも拡張（P2・2026-12-29）

P1（#294）は**登録名**限定だったのを、**頻度学習した名前**（登録不要・使ううちに覚えた）にも拡張（`みもとさんにれんらく→御本さんに連絡`。`みもと→御本`×2 確定済・学習なしは `身モトさんに連絡`）。登録読みを分割ヒントにする #292 を全頻度学習読みに**常時広げるのは危険**（学習読みは「名前」マークを持たない）なので**二重ゲート**で限定：①**文脈ゲート**＝学習読みの**直後が「敬称＋助詞」のときだけ**名前境界を強制（名前マーカーの代用。`かんじ→かんじゃ` は敬称が続かず不発＝#106 回避）②**長さ・確信度ゲート**＝≥2 文字・count≥2（`LEARNED_NAME_MIN_CHARS`/`LEARNED_NAME_MIN_COUNT`）。**性能**＝全ストア走査禁止・「敬称開始位置の直前だけ部分文字列→`LearningManager::has_learned_reading` O(1) 引き」に反転（入力長依存・ストア数非依存・1 ロック）、敬称なしの読みは `resegment_with_hints` の guard（`reading_has_honorific_particle` 事前スキャン）で丸ごとスキップ＝ホットパスの新規コストを敬称のある稀な読みに封じ込め。実装は engine.rs の `longest_learned_name_ending_at`＋`resegment_with_hints`（force 経路は #292 と同じ）＋`apply_segment_honorific_surface`（名前判定に学習を追加・guard に `entry_count()==0`）。無回帰＝eval は `--personal` 無し＝学習空＝no-op（golden 89.09/segment 85.71/phrase 66.67 不変）。⚠️ smoke 推奨（convert_segmented 経路）。詳細 [`claudedocs/2026-12-29-learned-name-honorific.md`](claudedocs/2026-12-29-learned-name-honorific.md)。**残（P3・保留）**: 敬称が続かない場面の学習名分割救済は名前マーカーが無く #106 risk 高（語彙/クラウド側で名前性を持つのが筋）。

## モデル配布の戦略

- 現状: 各開発者が `make all` でローカル生成
- Phase 2-F (今): 手動配置の手順を README にまとめる
- Phase 2-G (将来): GitHub Releases から自動 DL ([`model-pipeline/README.md`](model-pipeline/README.md))

## 推奨開発フロー

1. ブランチを切る (`feat/...` / `fix/...` / `docs/...`)
2. 変更 → `cargo test` + `cargo clippy -D warnings` + `cargo fmt --check` 緑を確認
3. コミット (Conventional Commits、Co-Authored-By 任意)
4. push + PR 作成 (`gh pr create`)
5. **main 直 push は禁止** ([global CLAUDE.md ルール](https://github.com/foresthill/nuko-ime/blob/main/CLAUDE.md))
6. ユーザーがマージ
7. (Rust 変更なら) `install.sh` で実機反映
8. (モデル変更なら) `cp + killall` で実機反映

## 詳しいメモ

- 設計判断・思想: `docs/ARCHITECTURE.md` / `docs/VISION.md`
- Phase 別の段取り: `docs/ROADMAP.md`
- 将来機能: `docs/FUTURE_FEATURES.md`
- spike (探索的調査): `docs/spikes/`

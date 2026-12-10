# nuko-ime TASKS

このセッション（2026-11）以降の TODO を「対応必要 / 対応不要」で管理する。
詳細な設計思想は `docs/`、運用上の落とし穴は `CLAUDE.md`、各タスクの議論は GitHub Issue を正とする。
チェックは「マージ済み」でのみ付ける（動作確認前に完了扱いしない＝グローバル規約）。

---

## 🔍 調査決着（2026-12-08）

- [x] **「表示≠確定」(されるので表示→サレルノで確定) = nuko のロジックバグではない**
  - `do_commit` に診断ログを仕込み実機採取 → **全 246 件の確定で commit_text と segmented 連結の不一致 0 件**＝確定ロジックは常に内部状態どおり正しい。
  - CLI 実測: `されるので` は live も flat も 1 位が `されるので`（ランキング正常）。`サレルノで` はカタカナ疑似語（libakaza が Salerno と誤読）。
  - 森岡さん確認: 発生は **Electron（Claude Code/VS Code/Slack）のみ**、ネイティブでは出ない → 既知の落とし穴 **#10**（Chromium が marked text 更新を画面に反映しないことがある）。`set_marked_text_focused` は既に PR #97 の明示 replacementRange 対策済だが Chromium は不安定。
  - 対応: speculative な controller.rs 変更は入れない。診断ログは branch `fix/shown-not-committed-segmented`（local `e8d008a`, 未 push）に温存。詳細 [[nuko-ime-shown-not-committed]]。
  - 将来（任意）: Electron の marked text 反映の深掘り（#10）。controller.rs=smoke必須・手動マージ。

## ✅ 対応必要（優先・今回のリクエスト）

### 🧭 軸足の移行（2026-12-09 森岡さん）: 単語（漢字単体）→ **文脈 / 文節区切り** で賢くする
単語レベル（Mozc ブレンド / 数詞生成器 / 同音異義学習）はひと区切り。次は「文脈で賢くなる」「文節で賢く区切る」を磨く。順次 ①→②→③。

- [x] **① eval を実機経路（segmented 連結）で採点する `--phrase` モード**（2026-12-09）。既定の flat eval は文全体 k-best を返し、**句では IME が見せる segmented 連結と食い違う**（`していこう`: flat→して行こう / segmented→して以降）＝文脈ケースを実機で測れていなかった。`nuko eval --phrase`（`convert_segmented` の連結 Top-1）で是正。計器 `eval/context.tsv`（森岡さん確認ラベルのみ・トラッカー）。**baseline Top-1 66.67%（2/3）、唯一の MISS = `していこう→して以降`**（やっていこう/どうしようかな は PASS）。eval.rs 純関数は不変（CI緑）、CLI 配線のみ。
- [x] **② #228 文脈キーを「て形」クラスへ汎化（本丸）**（2026-12-09）。`prev` 完全一致が無いとき **`is_te_form_context`（〜て/〜で で終わる2文字以上）** で学んだ同読み・同表層を転移（`best_surface_te_form`）。exact-prev を先に引くので**既存の完全一致挙動は不変＝回帰なし**。**汎化は prev 文脈側だけ・読みは完全一致のまま＝#106 の轍を踏まない**。end-to-end 実証: `やって` でだけ `いこう→いこう` を教えると、`していこう`（prev=`して`・exact 無し）も **して以降→していこう** に直る（クラス転移）。no-learning の baseline（golden 80.65% / context --phrase 66.67%）は不変。配線は segmented の `apply_segment_frequency` のみ（#178/#184 の両経路は、文脈学習は元々 segmented 専用で OK）。
- [~] **③ 文節で賢く区切る**。区切り学習の**中核は既に完成・配線済**（`learning/segmentation.rs` = Shift+←→ の手修正を `segmentations.toml` に記録 → `convert_segmented` が同読みで強制再適用。controller.rs:2149 で学習、engine.rs:734 で適用）。「使うほど自分の区切りに寄る」は動く。
  - **(a) 評価セット拡充（2026-12-09・森岡さん確認、安全・協働）**: golden_seg.tsv を 36→**56 件**。エンジンの現状を実測提示 → 森岡さんが ✅/✏️ ラベル付け（推測で正解を決めない=#247）。新 baseline **文完全一致 85.71%（48/56）・F1 95.65%**。追加の B 改善ターゲット4件（複合動詞を2分節 もち\|あげる・とび\|だす／接続助詞 ふった\|ので・さむい\|から）は現状オーバー結合＝LM 限界、直れば F1↑。
  - **(b) 残: 代替分割を候補に出す**（LM 限界ケースを強制でなく候補提示で救う）= controller.rs=IMK境界=**smoke必須の別PR**。
  - **(c) 残: 区切り学習の汎化**（読み全体完全一致 → 部分一致転移）= 文全体の切り方を別文へ移すのは誤分割拡大のリスク。慎重に設計要。

- [ ] **#227 候補ウィンドウに操作ヒント（⇧⏎ 教える / ⌃⏎ 降格）を常時表示**
  - 順位を上げる/下げる確定方法を常にパネルに出す。キーは #220 で実装済、本件は表示追加（candidate_panel.rs）。
  - smoke（視覚確認）必須。← **次に着手**
- [ ] **#228 ←→ で選択候補のスコアを上下（文節移動との文脈分離）**
  - 要望。ただし現状 ←→ は文節移動で**衝突**（CLAUDE.md 残件③「文脈分離要」）。分離案を決めてから実装。
  - controller.rs = IMK境界 = **smoke必須・手動マージ**。
- [ ] **#229 平仮名ライブ変換（確定前に推測を inline 表示）**
  - ユーザー言「そのあとかな」＝ #228 の後に着手。setMarkedText 境界に大きく触れる＝smoke必須・手動マージ。

## 対応必要（フォローアップ）

- [x] **一般数詞→アラビア数字 生成器**（PR #260, 2026-12-08）— `百→100 / せん→1000 / ひゃくえん→100円`。`dictionary/numeral.rs` が 1-99 / 百の位 / 千の位 / 万 ＋無変化助数詞を規則生成。到達可能にするだけ・漢数字既定・学習で昇格（#256 と同型、回帰ゼロ）。follow-up: は/か/さ行の複合数音便（じゅういっぽん）、101-9999 の非ラウンド数（2023）、アラビア深さの preference 調整（[[nuko-ime-counter-arabic-forms]]）。
- [x] **Mozc 語彙ブレンドの before/after 実測＋実機配置**（2026-12-09）— coverage セットで **Top-5 61.67%→99.00%（+37.3）/ ranking Golden 回帰ゼロ** を実測（claudedocs/2026-12-08-coverage-eval-set.md）。既存ブレンド辞書(60.8MB)を実機モデルに配置済（**反映は NukoIME 再起動が要る**・rollback backup は scratchpad）。⚠️ coverage Top-1 95% は循環（セット=Mozc 由来 ∧ ブレンド=Mozc）で過大評価。信頼できるのは Top-5 到達率。
- [~] **#230 Mozc 語彙ブレンドのコスト補間（①b）** — **保留（2026-12-09 森岡さん判断「学習に委ねる・モデル変更なし」）**。調査で #230 がこの件に効かないと判明したため。
  - **訂正: #230 は engine.rs 変更でなく model-pipeline のコスト補間**。順位は libakaza の corpus-stats LM コスト（Wikipedia/青空由来）が決める。nuko-core は `cost_to_score` で写すだけ（conversion/backend/libakaza.rs）。#178/#184 の両経路の罠は無関係。
  - **調査結論（辞書由来を実確認）**: ① `するほう→する方`（森岡さんが一番治したい [struct] 案件）は **する方/する砲 とも Mozc 辞書に無い（0/0）**＝コスト補間の射程外。② `対象/意志/境界` は Mozc にあるが**文脈依存**で、グローバル LM を一律寄せると共有モデルに一人の語感を焼く（#247 のモデル版）＋ golden 回帰リスク＋ make full の多時間再生成＝割に合わない。
  - **採った道 = 学習に委ねる**: 4件とも **#228/個人学習**で per-user 解決（`する方` を1回選べば次回 #1 を捨てHOME＋実機モデルで**実測確認**。200,010 > libakaza帯100,000）。「初手完璧」でなく「一度直せば二度と間違えない」という本プロジェクトの勝ち筋どおり。
  - [x] **同音異義ランキングの計器 `eval/homophone.tsv`（19件・トラッカー）**（2026-12-09・PR #262）。baseline **Top-1 78.95%（15/19）/ Top-5 100%**＝4件の MISS は全て上位5に居る＝**coverage でなく純粋な順位問題**。ラベルは [owner]森岡さん確認 / [struct]文法一意 / [draft]見立て の3層に明示（推測を正解に化けさせない＝#247）。**ゲートにしない**。将来 #230 を動かす日の before/after 計器として残す。
  - 将来やるなら: Mozc コスト補間は「rare 語（Mozc が足した語）の Top-1 化」という**別の効果**として、coverage_mozc.tsv で before/after を測り golden 回帰ゼロを厳守して実験（多時間・要実測）。
- [ ] **#231 Golden Set 拡充 ＋ 精度 CI ゲート化** — **「数千の長い尻尾」を測るには 31 件→数百件の拡充が最優先の土台**（これが無いと逸話ベースになる）。
  - [x] **coverage 用 rare 語セット**（`eval/coverage_mozc.tsv` 300 件＋決定的サンプラー `sample_coverage_set.py`）。Mozc 由来ラベルで再現可能。before (pre-blend) baseline = Top-5 61.67%。→ レバー③の計器（claudedocs/2026-12-08-coverage-eval-set.md）。
  - [~] **ranking Golden (`golden.tsv`) の拡充**（常用語の順位品質）。ラベルは**森岡さん（母語話者）の確認**が要る＝LLM が大量生成して後追いレビュー、の構図を避ける（推測禁止）。**2026-12-11: 31→55 件**。エンジンの現状 Top-1 を実測提示 → 森岡さんが ✅/✏️ 確認（全 24 件 ✅＝回帰ガード。基本名詞・同音で割れうる名詞[花/雨/川/街]・形容詞・動詞）。新 baseline **Top-1 89.09%(49/55) / Top-5 98.18% / MRR 0.928 / Purity@5 90.55%**（6 MISS は既存の順位好み系）。さらに数百件へは継続。
  - [ ] Silver Set 自動生成（Gemini C-1）／Top-1 閾値ゲート化（モデルを CI に載せてから）。
- [ ] **#232 2位以降の低品質分割候補（任い/忍い/任異）の抑制** — モデル/ランキング層。`任意` の 1 位は正常、2 位以降が課題。
- [ ] 学習モード選択の**永続化 UI**（#219/#220 の残。モード選択メニューは在るが `LearningStrength` 永続化が未）。
- [ ] 手動スコア調整 UI（#228 と連動）。
- [ ] 全イベントのログ化（⑤、**肥大注意**＝#152 prune 踏襲）。
- [ ] dreaming 履歴 v2（スコア before/after、#210 の残）。
- [ ] retype ×N（打ち直し回数）のビューア表示 v2（#211 の残）。
- [ ] nn 曖昧語の**初回ランキング**（`真意` を初手で上位、#159 follow-up）。
- [ ] `user.dict` 孤児の整理（IME が読むのは `user_dict.json` のみ。`nuko-cli/src/bin/dict.rs` の `user.dict` は未使用）。

## 発信 / digital garden（後日・週次制限が緩い時に）

- [x] **エッセイ「数千のエッジケースを1件ずつ潰さない ― IME の長い尻尾をどの層で直すか」**（初稿 2026-12-09）
  - Obsidian `Publish/Digital Garden/1_Seeds/Tech/数千のエッジケースを1件ずつ潰さない.md`（dg-publish:true, permalink=the-long-tail-by-the-numbers）。+37 coverage 実測と「Top-1 95% は循環で過大評価」の正直な注記込み。note 転用・公開は本人操作。
  - 発端: `数日(すうじつ)` が `数字つ` に化ける実例（辞書に `すうじつ` エントリ無し＝語彙の穴。ランキングではなく **coverage** の件）。森岡さん「簡単なエッジケースがまだ、あと数千クリアしないと…厳しいかなと重い始めてる」。
  - 芯: 1件ずつ静的辞書に足す道は**数千件あって終わらない**＝このプロジェクトが最初に"やらない"と決めた戦い方（[[nuko-ime-edgecase-strategy]] / docs/ARCHITECTURE §3.4）。**どのクラスをどの層で直すか**（規則/モデル/学習/AI の4層）に畳み直す。
  - 3つの救い: ①語彙を一撃で底上げ＝Mozc 語彙ブレンド #226（rare Top-5 46%→90%・常用回帰0）を `nuko eval`（baseline Top-1 80.65%）で**数値で**測る＝「潰した感」でなく「何%」。②個人は user-dict/打ち直しで1操作・恒久1位。③ロングテールは dreaming。
  - 出荷基準の畳み直し: 「全エッジケースを潰す」は原理的に不可（Google/ATOK も複合語初手は外す）→「よく使う語が1〜2操作で**定着**する」に。nuko の勝ち筋は"初手完璧"でなく"一度直せば二度と間違えない学習"。
  - 置き場: Obsidian `Publish/Digital Garden/1_Seeds/Tech/` に `dg-publish: true`（後で note 転用）＝ memory [[nuko-ime-digital-garden-essays]] の方式。note 投稿は本人操作。

---

## 🚫 対応不要（却下・設計上やらない）

- **Mozc エンジン本体統合（②）** — 却下。4層学習/王冠/explain が死ぬ＋Bazel/C++ でクロス設計崩壊
  （claudedocs/2026-11-22-mozc-integration-eval.md）。
- **Mozc 品詞接続コスト行列（①c）** — 非適用。akaza は単語 n-gram で POS ラティスを持たない。
- **IMKCandidates（Apple 純正候補ウィンドウ）** — 不採用（実機不安定、自前 NSPanel 採用済、CLAUDE.md 落とし穴#1）。
- **wana_kana 等のローマ字ライブラリ** — 却下（実測で回帰、自前実装が正。memory romaji-library-eval）。
- **IME プロセスの手動 open** — 禁止（IMK 接続を奪う事故、CLAUDE.md / memory never-manual-open-ime）。

---

## ✅ 完了（マージ済み）

- [x] **#256 助数詞のアラビア数字形（1個/3本/10回…）を規則生成**（2026-12-08）— counter.rs が漢数字形しか出さなかった穴（すうじつ/いっこ系）を全数×全助数詞で塞ぐ。漢数字既定・学習で昇格（[[nuko-ime-counter-arabic-forms]]）。
- [x] **#223 候補キュレーション** — 機械生成の疑似語（かな/カナ/半角）を実語の下へ（にんに→任意 のノイズ一掃）。
- [x] **#225 変換精度ベンチ** — `nuko eval` で Top-1/MRR/Purity@5（Golden Set）。
- [x] **#224 Mozc 統合の是非** — 比較検討ドキュメント。
- [x] **#226 Mozc 語彙ブレンド（①a）** — rare 語の Top-5 被覆 46%→90%、常用語は回帰ゼロ。
- [x] **#220 Shift+⏎=教える / Ctrl+⏎=降格 ＋ 学習モード選択UI**。
- [x] **#219 王冠モデル**（確定ブーストの暴走を根治）/ **#217 降格機構** / **#218 デバウンス**。

---

_最終更新: 2026-12-08。Issue 番号は github.com/foresthill/nuko-ime。_

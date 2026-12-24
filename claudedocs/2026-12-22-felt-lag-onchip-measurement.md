# 変換レイテンシ 実機 felt lag 計測レポート（2026-12-22）

> 「#280〜#284 で速くしたのに、やはり ことえり より遅い・もたつく。短文でも遅い気がする」
> というメンテナ報告を、**推測せず実機で計測**して切り分けた記録。
> 関連: [`2026-12-17-input-lag-relearn-mainthread.md`](2026-12-17-input-lag-relearn-mainthread.md)（学習側の重さ）、
> memory [[nuko-ime-nn-alternate-latency]]（#280/#281/#283/#284 の経緯）。

## TL;DR

- **felt lag は 100% 変換（`convert_segmented`）。表示（setMarkedText / 候補パネル描画）は中央値 ~1ms で無実。**
- 実機の `convert_segmented` 中央値は **49ms（p95 257ms）**。ベンチの warm 1.8ms と桁違い＝**実際の入力は毎回違う読み＝キャッシュ miss＝cold デコード**。#284 のメモ化は「同じ読みの繰り返し」しか速くできず、普段のバラけた入力ではほぼ効かない。
- 遅さは**入力長に比例**（1-4字 4.7ms → 11字+ 131ms）。ユーザーは**文を丸ごと打ってから Space** する＝文全体の Viterbi を一発でやるので 130〜540ms の停止が見える。ことえり/Google は**打ちながら逐次変換**するので Space 時点で終わっている（体感差の正体）。
- **長文 cold のコストの過半は libakaza 本体ではなく nuko 自身の後処理**（`pick_best_nn_alternate` #192 と `apply_segment_layers` の whole_word #232/#283）。35字で pick_best 472ms（本体 264ms を超える）。→ **長文ゲートで縮められる**（この後の最適化）。
- 言語（Rust）・OS のせいではない。コストはアルゴリズム（大規模統計モデルの Viterbi 復号）＋ ことえりの逐次変換・成熟度。最大モデル skip-bigram（152M）を外しても cold は速くならず品質だけ落ちると実測済（棄却）。

## 計測方法

- **実機 end-to-end 計時**: `controller.rs::do_convert` の各段（`convert_segmented` / `segmented_preferred` / flat `convert` / `set_marked_text` / `show_candidate_panel` / TOTAL）に ms 計時 `lat_log` を仕込み、`/tmp/nuko-ime-debug.on` マーカーで有効化。メンテナが普段どおり十数分入力 → `/tmp/nuko-ime-debug.log` を採取（TOTAL だけで 522 件）。
- **オフライン分解**: `nuko-core/examples/bench_convert.rs`（ウォーム engine を1回構築し `convert_segmented` を多数回・cold/warm 別計測。CLI の `nuko convert` は毎回モデル再ロード=9s で使えない）。
- **モデル規模の実験**: skip-bigram 抜きモデルディレクトリを作り cold を比較。

## 実機計測結果（段階別・n は Space 変換回数）

| 段階 | median | p95 | mean |
|---|---|---|---|
| **convert_segmented** | **49ms** | **257ms** | **96ms** |
| segmented_preferred | 0ms | 0 | 0（backend 再実行なし＝OK） |
| flat convert | 5ms | 99 | 21 |
| set_marked_text（表示） | 1ms | 2-3 | 1-2 |
| show_candidate_panel（描画） | 1ms | 4.5 | 2 |
| **do_convert TOTAL(seg)** | **78ms** | **291ms** | 130 |

→ **表示・描画は ~1ms で無実**。遅さは変換に集中。

## 入力長 vs convert_segmented（実機）

| 入力長 | 中央値 | 件数 |
|---|---|---|
| 1-4字 | 4.7ms | 117 |
| 5-7字 | 31.5ms | 135 |
| 8-10字 | 55ms | 99 |
| **11字+** | **131ms** | **174（最多）** |

最も遅い実例（全部「文を丸ごと打って Space」）:
- 「けんはいわきさんの…してないよね」(35字) **538ms**
- 「しつもんにたいしては…」(23字) 534ms
- 「ゆかいこうがくのかいとうを…」501ms

## 長文 cold の段階分解（bench・実在の長文）

| 読み(字数) | backend(本体) | pick_best(#192) | apply(whole_word) | 合計 |
|---|---|---|---|---|
| どういういみ(6) | 29 | 0 | 19 | 48ms |
| ぜんたいをとおして(9) | 27 | 0 | 29 | 56ms |
| このどうが…(16) | 77 | 29 | 0 | 106ms |
| しつもんに…(23) | 180 | **107** | **108** | 395ms |
| けんはいわき…(35) | 264 | **472** | **129** | **865ms** |

**過半が nuko 自身の後処理**:
- `pick_best_nn_alternate`（#192 の「ん＋母音」救済）: 文中の各 nn 位置ごとに**文全体を再スコア**するため、文長に対し ~O(n²) で増える。35字で 472ms＝libakaza 本体(264ms)超え。
- `apply_segment_layers` の `whole_word_surfaces`（#232 低品質分割降格用）: 文節数ぶん回すので長文で 108-129ms（cold＝#283 キャッシュ未温）。
- どちらも**短い曖昧語/分割品質のための機能**で、長文では勝者をほぼ変えないのに最大コスト。

## 否定した仮説（実測で棄却）

- **「skip-bigram（最大 152M）を外せば速い」→ ✗**。skip-bigram 抜きモデルで cold を計測すると、きょうは 53→60ms / あした 166→130ms（ノイズ範囲）で**速くならず**、品質だけ落ちる。cold の主コストは skip-bigram でなく基礎 Viterbi/辞書/bigram。
- **「表示・パネル描画が重い」→ ✗**。実機で ~1ms。
- **「Rust/言語/OS のせい」→ ✗**。コストはアルゴリズム＋モデル規模。言語非依存。

## 結論と次アクション

1. **長文ゲート最適化（この後）**: `pick_best_nn_alternate` と whole_word/demote を**入力長でゲート/上限**（#281 が pattern2 を「な行数」でゲートしたのと同発想）。品質は `nuko eval` 5指標（golden 89.09% / segment 85.71% / phrase 66.67% / numcounter 100% / homophone 78.95%）で悪化ゼロを固定しながら削る。
2. **逐次（ライブ）変換（将来・大物）**: ことえりの体感はここから来る。文全体を Space で一発デコードせず、打ちながら小さく変換すれば停止が消える。#229 が種（opt-in・既定 OFF）。ただし素朴実装は 1 打鍵ごとに成長する読みを再デコードするので要設計（debounce / incremental）。

## 計器の去就

- **常設（gated）**: `controller.rs::do_convert` の end-to-end `lat_log`。`/tmp/nuko-ime-debug.on` が無ければ早期 return でほぼゼロコスト。次に「遅い」報告が来たらマーカーを置くだけで実機採取できる（本プロジェクトの「推測せず実機で測る」方針）。
- **テスト時のみ**: engine 内部の段階分解（backend/pick_best/apply）は core の変換ホットパスを汚すので常設しない。必要時に一時計器を戻すか `bench_convert` で測る。

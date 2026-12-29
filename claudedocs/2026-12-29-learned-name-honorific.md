# 頻度学習した名前でも敬称合成が組む（P2・#292/#294 の follow-up）

2026-12-29。[[2026-12-29-honorific-suffix-composition]]（#294, P1）の残課題 P2。

## 何を直したか

P1（#294）は **ユーザー辞書に登録した名前**の直後の敬称を合成した（`御本様に連絡`）。
P2 は同じことを **頻度学習した名前**（登録せず、使ううちに覚えた名前）でも成立させる。

- 入力 `みもとさんにれんらく`、`みもと→御本` を 2 回以上確定済み（登録はしていない）
- BEFORE: libakaza は名前を知らず `身｜もとさん｜に｜連絡` と割る → `身モトさんに連絡`
- AFTER: `御本さんに連絡`（`みもと` を文節に強制 → 頻度学習で御本 → 敬称 pin）

## なぜ「そのまま広げる」と危険か（実測）

「登録読みを分割ヒントに」(#292) を**全頻度学習読みに常時広げる**のは 2 点で危険：

1. **性能**: 頻度ストアは実機 14,490 件・2.2MB・無限成長。全読み総なめ×部分一致を毎 Space は
   #280〜#285 で潰したラグがぶり返す。
2. **正しさ**: 学習読みは「名前」マークを持たない。短い学習読み（`かんじ`）が `かんじゃ` を
   `かんじ｜ゃ` と割る #106 級の破壊が起きる。

## 設計（二重ゲート）

学習読みを名前源に使うのは **敬称経路に限定**し、二重のゲートで守る：

1. **文脈ゲート（名前マーカーの代用）**: 学習読みの**直後が「敬称＋助詞」**のときだけ名前境界を
   強制する。`かんじ→かんじゃ` は敬称が続かないので決して強制されない。敬称は閉じた集合
   （`HONORIFIC_SURFACES`）＋助詞ゲート（`is_boundary_particle`、#294 と同じ）で `さんぽ(散歩)` を守る。
2. **長さ・確信度ゲート**: 学習読みは **≥ 2 文字 かつ count ≥ 2**（一度きりでなく複数回確定）
   のみ名前候補（`LEARNED_NAME_MIN_CHARS` / `LEARNED_NAME_MIN_COUNT`）。

**性能**: 全ストア走査でなく「**敬称＋助詞の開始位置の直前だけ**、入力の部分文字列を列挙して
`LearningManager::has_learned_reading` を O(1) 引き」に反転。入力長依存・ストア数非依存・1 ロック。
敬称を含まない読みは `resegment_with_hints` の guard（`reading_has_honorific_particle` 事前スキャン）で
丸ごとスキップ＝ホットパスの新規コストを敬称のある稀な読みに閉じ込める。

## 実装

- `LearningManager::has_learned_reading(reading, min_count)`（manager.rs）: HashMap 1 回引き O(1)。
- engine.rs:
  - `reading_has_honorific_particle` / `longest_learned_name_ending_at`（部分文字列→O(1)、最長一致）。
  - `resegment_with_hints`: guard に「学習非空＋敬称＋助詞あり」を追加。敬称開始位置ごとに
    最長の学習名を引き、`hint_touches_boundary` を満たせば `best`（#292 と同じ force 経路）に積む。
    名前の直後位置を `name_ends` に push → 既存の敬称剥がしが効く。
  - `apply_segment_honorific_surface`: 「名前」判定に「頻度学習済み（ゲート通過）」を追加。
    guard に `learning.entry_count()==0` を追加（eval は学習空なので従来どおり即 return）。

## 検証

- `cargo test -p nuko-core --features akaza` 418 passed（新規: `has_learned_reading_respects_count_gate` /
  `honorific_surface_pinned_after_learned_name` / `longest_learned_name_ending_at_respects_gates` /
  `reading_has_honorific_particle_pre_scan`）。clippy 3種・fmt クリーン。
- **無回帰**: `nuko eval --libakaza` golden 89.09%(49/55) / segment 85.71%(48/56) / phrase 66.67%(2/3)
  すべて baseline 完全一致。eval は `--personal` 無し＝学習空＝guard で no-op（数値で確認）。
- **end-to-end**（隔離 HOME・学習 `みもと→御本`×2・実機モデル、`nuko convert --libakaza --personal`）:
  - `みもとさんにれんらく` → `御本さんに連絡`（学習なしは `身モトさんに連絡`）
  - `みもとさまにれんらく` → `御本様に連絡` / `みもとくんにれんらく` → `御本くんに連絡`
  - 安全: `みもとさんぽにいく` → `御本散歩に行く`（`散歩` 保持）/ `かんじゃ` → `患者`

## 残

- `forget`（学習を忘れる）導線は既存のまま（頻度学習は既存の忘却経路）。
- P1 と同様 `convert_segmented`（毎 Space）経路の変更 → **実機 smoke 推奨**（controller.rs 不触で必須ではない）。

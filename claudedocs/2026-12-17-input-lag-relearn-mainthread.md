# 入力が「すごく重い・カクカク」→ 確定後 relearn をメインスレッドから外す

> 技術記録 / 2026-12-17
> 発端: 「何故か動作がカクカクしてすごく重くなりました」
> 結論: 確定後 relearn が **27MB/14万件の observations.jsonl を毎回メインスレッドで全 parse**（実測 ~228ms）していたのが主因。バックグラウンド実行に移して UI フリーズを除去。学習の意味は一切不変。肥大そのもののロスレス自動圧縮は**不可能と実証**（別PRでデータモデル再設計）。

## 0. TL;DR

- 推測せず実測で切り分け。重さの正体は 3 つ、支配的なのは①:
  1. **確定後 relearn（デバウンス400ms後）が observations.jsonl(27MB/139,867件)を全 read+parse → `extract_corrections`** をメインスレッドで同期実行。**実測 ~228ms**（read 189ms + extract 40ms）/発火。入力を止めるたび UI が止まる。
  2. `engine.commit` が**毎確定** `context_freq.json`(4.8MB) を同期 save（+learning.json）。**実測 ~12ms/確定**（打鍵中の細かいカクつき）。
  3. observations.jsonl が上限(2万件)を無視して **14万件（7倍）に肥大** → ①が線形に悪化。
- **無罪だったもの**: `context_freq`(3.3万件)の線形走査は **0.041ms/回** = 無視できる（最初の仮説「O(n) 走査が重い」は実測で棄却）。
- **本PRの修正（①）**: relearn の重い I/O+計算を `std::thread::spawn` でバックグラウンド実行し、`dispatch2` でメインに戻って `set_corrections`/`demote_frequency` だけ反映（dreaming と同型パターン）。UI フリーズ除去。**corrections の内容・ランキングは完全不変**。
- **③は自動では安全に直せないと実証**（下記 §3）→ データモデル再設計（#277 `CountStore`、§4.5）。
- **②（#278・§5）完了**: 毎確定の save（実測 context_freq 12.0ms + learning 4.3ms = **16.3ms/確定**）を idle（400ms debounce 後）へ遅延。durability の窓は最大 400ms。既定 OFF で CLI/テストは不変。

## 1. 計測（全て実データ・`--release`）

| 症状 | 原因 | 実測 | 計器 |
|---|---|---|---|
| 止まる（主因） | 確定後 relearn が 27MB 全 parse + extract をメインで同期 | **228ms**/発火 | `examples/bench_relearn.rs` |
| 打鍵中カクカク | 毎確定 `context_freq.save`(4.8MB) 同期 | **11.7ms**/確定 | `examples/bench_save.rs` |
| （無罪） | `context_freq` 線形走査 | 0.041ms/回 | `examples/bench_context.rs` |

計器は `cargo run --release -p nuko-core --example bench_relearn`（引数省略で実機パスを見る）。

## 2. 修正（①・本PR）

`nuko-macos/src/state.rs`:

- `auto_relearn_after_commit` を「メインで入力採取 → bg スレッドで重い処理 → メインへ戻って反映」に分離。
  - メイン: `obs_enabled`（thread_local `OBSERVATION_LOG`）/ `retype_events` / `avoided`（thread_local `RETYPE_STORE`）を採取（bg からは thread_local を読めないため）。
  - bg (`recompute_corrections_on_disk`): `observations.jsonl` read+parse、`extract_corrections`、肥大時 prune、`corrections.toml`/`observations.jsonl` 書き戻し。thread_local に一切触れない純粋 I/O+計算。
  - メイン (`dispatch2::DispatchQueue::main().exec_async`): `set_corrections` と打ち直し降格 `demote_frequency`（ENGINE thread_local 制約）。
- `static RELEARN_RUNNING: AtomicBool` で多重発火を 1 本に抑制。relearn は現ファイルから決定論的に再生成するので、in-flight 中にスキップしても次の確定で追従（eventual consistency）。
- 既存の 400ms デバウンス（`schedule_auto_relearn`）はそのまま（バースト末に1回 → bg 起動）。

**学習は不変**: 反映する `CorrectionStore` の計算は従来と同一関数。ランキングも不変。変わったのは「どのスレッドで走るか」だけ。

## 3. ③ 肥大は自動では安全に直せない（実証）

恒等ガード `extract_corrections(pruned) == store` は `Preference { weight, seen }` に**正確な回数**を要求する。∴ preference 読みの commit を 1 件でも削ると weight/seen が変わりガード不成立 → **多用する学習語ほど削れず、14万件で停滞**。

「回数でなく勝者表層だけ保てばランキングは不変」（bias = `CORRECTION_BOOST(300_000)+min(weight×10,50_000)` は常に全tier最上位、`preferred()` は勝者1つを返すだけ＝weightは順位に無関係）という緩和を検討し、per-(読み,表層) 末尾 cap を実データで試した（`bench_prune_probe`、投機調査のため本PRには含めない）:

| cap/表層 | 残イベント | preferred 変化 | 消滅 |
|---|---|---|---|
| 50 | 71,533 (51%) | **6** | 0 |
| 20 | 57,187 (41%) | **11** | 0 |
| 10 | 46,646 (33%) | 28 | 0 |
| 5 | 37,254 (27%) | 87 | 0 |
| 3 | 31,191 (22%) | 164 | 11 |

cap=50 ですら勝者表層が 6 読みで変化し、2万件まで縮まない。**raw イベントログは多用下でロスレス圧縮に耐えない**。安全な恒久対策は「raw イベント → (読み,表層,文脈)ごとの集計カウント store」へのデータモデル再設計（exact な weighted を保ったまま有界）＝**別PR**で、移行＋テスト＋バックアップ付きで慎重に。

## 4. 速度をテスト観点に入れる

- **回帰ガード（CI 常時）**: `correction.rs::extract_corrections_stays_fast_on_large_log` — 5万イベントで `extract_corrections` が 2 秒未満であることを assert。閾値は実測(~15ms)に桁の余裕を取り CI で非 flaky。O(n²) 等の破滅的退行だけを捕える。
- **計器（手動）**: `examples/bench_relearn.rs` / `bench_context.rs` / `bench_save.rs` を同梱。実機の学習ファイルに対し read/extract/save/走査のコストをいつでも実測できる。

## 4.5 ③ 実装（PR #277・集計カウント store `CountStore`）

#276 の bg 化は応急（UI フリーズは消えたが 27MB の read/CPU は残った）。恒久策として
observations の relearn を**集計カウント store**へ移した。

- **何を**: `extract_corrections` が内部で作る tally `読み→表層→(生回数,重み合計)` を
  そのまま永続化する `CountStore`（`nuko-core/src/learning/count_store.rs`）。
  **unique (読み,表層) ペア数で頭打ち＝有界**、回数は exact のまま。
- **drift 防止**: `extract_corrections` は `CountStore::from_events().to_corrections()` に
  **委譲**＝ fold ロジックの真実源は 1 つ。既存の extract テストが等価性を兼ねる。
- **増分 read**: `ObservationLog::read_from(offset)`（捕捉長までに限定＝二重計上防止・
  縮小時は先頭再読込）＋ `byte_len`。relearn（state.rs `recompute_corrections_on_disk` の
  obs_enabled 分岐）は `counts.json`＋`counts.offset` を持ち、前回オフセット以降の新規分だけ
  fold。初回（counts 不在）は offset=0 で全件を 1 度だけ移行（bg）。打ち直し(retype)は
  **一時 clone にだけ**畳み込む（永続集計に混ぜると二重計上）。「忘れる」は counts を無効化。
- **学習は数学的に同一**: 増分 fold == 全件 fold == `extract_corrections`
  （`incremental_equals_bulk_fold` / `to_corrections_matches_extract_corrections` /
  `read_from_returns_only_new_and_matches_full_fold` / `read_from_rereads_when_file_shrinks`）。
- **実測（`bench_relearn`・実機 140,137 件）**:

  | | 旧（全件 read+extract） | 新（CountStore 定常） |
  |---|---|---|
  | relearn/発火 | ≈ 244 ms | **≈ 2.5 ms（~100×）** |
  | 導出 preferences | 5209 | 5209（一致） |
  | サイズ指標 | 140,137 events | 40,300 ペアで有界 |

  初回移行（1 回だけ）: 全件 read ≈ 200ms + fold 35ms（bg）。
- **速度ガード**: `count_store.rs::to_corrections_stays_fast_on_many_pairs`（40k ペア<2s）。

## 5. ②（#278）毎確定 save を idle へ遅延

#277 で relearn は 2.5ms まで下がったが、`engine.commit` 自体がまだ毎確定で
`context_freq.save` ＋ `learning.save` を**同期実行**していた。これをホットパスから外す。

- **実測コスト（`bench_save`・実データ 33,015 エントリ）**:

  | save | 時間 | サイズ |
  |---|---|---|
  | context_freq.save | 12.0 ms | 4.7 MB |
  | learning.save | 4.3 ms | 1.9 MB |
  | **合計（1 確定から除去）** | **16.3 ms** | 6.6 MB |

  （CLAUDE.md の旧メモは「learning ~12ms」と記していたが、実測では context_freq が 12ms、
  learning は 4.3ms。合計 16.3ms が正しい数値。）

- **仕組み**: `ConversionEngine` に `DeferredSaves{enabled, context_freq_dirty}`。
  `set_defer_persistent_saves(true)`（macOS 版 `build_engine`）だと commit は**即 save せず
  dirty を立てるだけ**で in-memory 更新のみ。確定バーストが `RELEARN_DEBOUNCE_MS`(400ms)
  途切れた idle 時に `flush_pending_saves()` を 1 回呼んでまとめて書く
  （`schedule_auto_relearn` の debounce closure に相乗り＝#276 の既存フックを再利用）。
  learning は `LearningManager::is_dirty()`、context_freq は engine 側 dirty を真実源に。
- **durability トレードオフ**: クラッシュで失う学習は**最大でも直近バースト分（idle 400ms 未満）**。
  in-memory は即更新なので「選んだら次から上位」は従来どおり効く。
  `commit_teach`/`demote`/「忘れる」は低頻度なので従来どおり同期 save（durability 不変）。
- **既定 OFF で不変**: CLI/テストは defer OFF＝従来どおり commit で即 save。
  pin = `deferred_saves_skip_hot_path_until_flush` / `immediate_mode_saves_on_commit`。
- **flush を呼ばない commit 経路**（記号 seed・候補表示中の確定）は、直後の通常確定
  （`do_commit`→`schedule_auto_relearn`）が flush するので orphan にならない。フォーカス喪失
  （`deactivateServer:`→`do_commit`）も flush 経路に乗る。

## 6. 残（follow-up）

- observations.jsonl は dreaming 用に append 継続（relearn では全読みしない）。将来 CountStore を真実源に observations 自体の有界化も可能。
- ⚠️ #276/#277/#278 とも `state.rs` の relearn / save 経路変更（controller.rs=IMK境界ではないので必須 smoke 対象外だが）。**実機 smoke（`./nuko-macos/scripts/smoke-test.sh` と、打鍵→重くないか＋学習が従来どおり効くか）での確認を推奨**。

## 7. 教訓

- 「重い」は推測でなく**計器で切り分ける**。最初の O(n)-走査仮説は実測 0.04ms で棄却できた（228ms の真因に辿り着けた）。
- **ログ全件ログ化は肥大が宿命**（CLAUDE.md「全イベントログ化=肥大注意」が的中）。恒久対策はデータモデル側。自動間引きは「学習を変えない」と両立しないと実証。
- 重い I/O は **UI スレッドから外す**（CLAUDE.md ストリーミング/非同期指針）。既存 dreaming の bg→main パターンを踏襲すると低リスク。

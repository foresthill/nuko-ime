use nuko_core::conversion::{CandidateList, ConversionContext, SegmentedConversion};
use nuko_core::learning::{
    extract_corrections, should_record_phrase, CorrectionStore, CountStore, LearningStrength,
    ObservationEvent, ObservationLog, PhraseStore, RetypeStore,
};
use nuko_core::prelude::*;
use objc2::MainThreadMarker;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::candidate_panel::CustomCandidatePanel;
use crate::dict_window::DictWindow;
use crate::learning_panel::LearningStatusPanel;
use crate::settings_window::SettingsWindow;

// 「かな」キー押下時刻を **全 controller インスタンス共有** で保持する。
//
// 落とし穴 #4: IMKInputController はタブ/アプリ切替で複数インスタンス生成される。
// setValue:forTag:(かな検知) を受ける controller と、直後の漏れ Space の inputText:
// を受ける controller が **別インスタンス** になり得るため、controller ごとの ivar
// (旧 kana_pressed_at) では「かなガード」が発火しなかった (2026-09 実機ログで確認)。
// engine/パネルと同様に thread_local (= プロセス内共有) にして横断的に効かせる。
thread_local! {
    static LAST_KANA_PRESS: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// 「かな」モードへの切替を検知したら呼ぶ (setValue:forTag: 経由)。
pub fn note_kana_press() {
    LAST_KANA_PRESS.with(|c| c.set(Some(Instant::now())));
}

/// 直近の「かな」押下からの経過ミリ秒 (かなガード判定用)。未記録なら `None`。
pub fn kana_press_elapsed_ms() -> Option<u128> {
    LAST_KANA_PRESS.with(|c| c.get().map(|t| t.elapsed().as_millis()))
}

/// かなガード発火時に 1 shot で消費する。
pub fn clear_kana_press() {
    LAST_KANA_PRESS.with(|c| c.set(None));
}

// 自前候補ウィンドウ (NSPanel ベース) を **アプリ全体で 1 つ** だけ保持する。
//
// 経緯: PR #29 / #31 / #32 で IMKCandidates を試したが、Apple 公式 IMK は
// 「ancient rubbish」(Shiki Suen) と評される程度の framework バグを抱えており、
// panel が出ても event routing / 青ハイライト同期に難ありで実用に至らず。
// C 案 = vChewing スタイルの自前 NSPanel + NSTextField 描画に移行した
// (PR #33 = `feat/custom-candidate-panel`)。
//
// `CustomCandidatePanel` は `NSPanel` / `NSTextField` (= `NSResponder` 系)
// を内部に持つため `MainThreadMarker` が必要。`ensure_custom_panel` の
// シグネチャで強制する。
thread_local! {
    static CUSTOM_PANEL: RefCell<Option<CustomCandidatePanel>> =
        const { RefCell::new(None) };
}

/// 自前候補ウィンドウを **必要に応じて** 生成する (まだ未生成なら 1 度だけ)
pub fn ensure_custom_panel(mtm: MainThreadMarker) {
    CUSTOM_PANEL.with(|cell| {
        if cell.borrow().is_some() {
            return;
        }
        let panel = CustomCandidatePanel::new(mtm);
        tracing::info!("CustomCandidatePanel created (singleton)");
        *cell.borrow_mut() = Some(panel);
    });
}

/// 自前候補ウィンドウへのアクセサ。`f` には panel への参照が渡される (未生成時は `None`)
pub fn with_custom_panel<F, R>(f: F) -> R
where
    F: FnOnce(Option<&CustomCandidatePanel>) -> R,
{
    CUSTOM_PANEL.with(|cell| {
        let borrow = cell.borrow();
        f(borrow.as_ref())
    })
}

// 学習状況パネル (NSPanel ベース) も **アプリ全体で 1 つ** だけ保持する。
// メニュー「学習状況を見る…」「学習を今すぐ研ぎ直す」から表示する。
thread_local! {
    static LEARNING_PANEL: RefCell<Option<LearningStatusPanel>> = const { RefCell::new(None) };
}

/// 学習状況パネルを **必要に応じて** 生成する (まだ未生成なら 1 度だけ)。
pub fn ensure_learning_panel(mtm: MainThreadMarker) {
    LEARNING_PANEL.with(|cell| {
        if cell.borrow().is_some() {
            return;
        }
        *cell.borrow_mut() = Some(LearningStatusPanel::new(mtm));
        tracing::info!("LearningStatusPanel created (singleton)");
    });
}

/// 学習状況パネルへのアクセサ (未生成時は `None`)。
pub fn with_learning_panel<F, R>(f: F) -> R
where
    F: FnOnce(Option<&LearningStatusPanel>) -> R,
{
    LEARNING_PANEL.with(|cell| f(cell.borrow().as_ref()))
}

/// 学習状況を人間可読なテキストにまとめる (パネル表示用)。
///
/// メニュー「AI ログを見る」用: BYOK 呼び出しの累計コスト＋直近の記録をテキストで返す。
pub fn ai_log_text() -> String {
    let all = nuko_core::ai_log::read_all();
    if all.is_empty() {
        return "📊 AI ログ\n\nまだありません。\n「🤖 AIで学習を研ぎ直す（BYOK）」を実行すると、\n送信内容・応答・トークン・コストが記録されます。\n（全文は ~/Library/Application Support/nuko-ime/ai_log.jsonl / `nuko ai-log --full`）".to_string();
    }
    let total_cost: f64 = all.iter().map(|e| e.cost_usd).sum();
    let total_in: u64 = all.iter().map(|e| e.input_tokens).sum();
    let total_out: u64 = all.iter().map(|e| e.output_tokens).sum();
    let mut s = String::from("📊 AI ログ（BYOK 呼び出し）\n");
    s.push_str(&format!(
        "累計 {} 回 ／ 入力 {total_in} tok ／ 出力 {total_out} tok ／ 概算 ${total_cost:.4}\n",
        all.len()
    ));
    s.push_str("──────────\n");
    for e in all.iter().rev().take(20) {
        let model = e.resolved_model.as_deref().unwrap_or(e.model.as_str());
        s.push_str(&format!(
            "{} [{}] {}\n　in {} / out {} tok ／ ${:.4} ／ {}ms\n",
            e.time, e.provider, model, e.input_tokens, e.output_tokens, e.cost_usd, e.ms
        ));
    }
    s.push_str("──────────\n全文は `nuko ai-log --full` / ai_log.jsonl を参照。");
    s
}

/// dreaming (Layer 3) の実行履歴を人間可読テキストにまとめる (パネル表示用)。
///
/// メニュー「dreaming の履歴を見る」用: いつ・何がどう学習へ反映されたかを新しい順に返す。
pub fn dreaming_history_text() -> String {
    let Some(dir) = nuko_app_support_dir() else {
        return nuko_core::learning::dream_history::format_text(&[], 50);
    };
    let runs = nuko_core::learning::dream_history::read_all(&dir);
    nuko_core::learning::dream_history::format_text(&runs, 50)
}

/// メニューのヘッダに出す 1 行サマリ (例: "ぬこIME ・ 学習 42 選好 ・ 観察 1200 件（ON）")。
///
/// **ファイル I/O を一切しない**こと (入力メニューは IMK によりフォーカス移動等で高頻度に
/// 組み直され、ここで observations.jsonl(30MB) / corrections.toml を毎回 parse すると
/// メインスレッドが数百ms止まり「固まる」原因になる、2026-12-24)。観察件数は thread_local の
/// 観察ログのキャッシュ ([`ObservationLog::count`]) から O(1) で取り、選好数 `prefs` は
/// 呼び出し側 (controller) が稼働エンジンのメモリ内ストアから渡す。
#[must_use]
pub fn menu_status_line(prefs: usize) -> String {
    let Some(dir) = nuko_app_support_dir() else {
        return "ぬこIME".to_string();
    };
    let enabled = dir.join("OBSERVE_ENABLED").exists();
    let count = with_observation(|log| log.count().unwrap_or(0));
    let obs = if enabled { "ON" } else { "OFF" };
    format!("ぬこIME ・ 学習 {prefs} 選好 ・ 観察 {count} 件（{obs}）")
}

/// CLI `nuko learn show` と同じ情報 (オプトイン状態・観察件数・訂正選好) を、
/// GUI パネル向けにプレーンテキストで返す。
pub fn learning_status_text() -> String {
    let Some(dir) = nuko_app_support_dir() else {
        return "🐈 学習データの場所を取得できませんでした".to_string();
    };
    let enabled = dir.join("OBSERVE_ENABLED").exists();
    // 観察件数は thread_local 観察ログのキャッシュから O(1) で取る (全件 parse を避ける)。
    let count = with_observation(|log| log.count().unwrap_or(0));
    let store = CorrectionStore::load(dir.join("corrections.toml")).unwrap_or_default();

    let mut s = String::from("🐈 ぬこIME 学習状況\n");
    let obs_state = if enabled {
        "ON"
    } else {
        "OFF（収集なし）"
    };
    s.push_str(&format!("観察ログ: {obs_state}／観察 {count} 件\n"));
    if store.is_empty() {
        s.push_str("学習した変換選好: まだありません\n");
    } else {
        // パネルはスクロール可能なので全件表示する (よく使う順 = seen 降順)。
        s.push_str(&format!(
            "学習した変換選好（{} 件・よく使う順）:\n",
            store.len()
        ));
        let mut prefs: Vec<_> = store.preferences.iter().collect();
        prefs.sort_by(|a, b| b.seen.cmp(&a.seen).then_with(|| a.reading.cmp(&b.reading)));
        for p in &prefs {
            s.push_str(&format!("　{} → {}（{}回）\n", p.reading, p.prefer, p.seen));
        }
    }

    // ── 文節の切り方の学習 (2026-10 追加) ──
    let seg_store = nuko_core::learning::SegmentationStore::load(dir.join("segmentations.toml"))
        .unwrap_or_default();
    s.push_str("──────────\n");
    if seg_store.is_empty() {
        s.push_str("文節の切り方の学習: まだありません\n");
        s.push_str("　（変換中に Shift+←→ で文節を切り直して確定すると覚えます）\n");
    } else {
        s.push_str(&format!("文節の切り方の学習（{} 件）:\n", seg_store.len()));
        let mut entries: Vec<_> = seg_store.entries.iter().collect();
        entries.sort_by(|a, b| a.reading.cmp(&b.reading));
        for e in &entries {
            let boxed: String = e.segments.iter().map(|s| format!("[{s}]")).collect();
            s.push_str(&format!("　{} → {}\n", e.reading, boxed));
        }
    }

    // ── ここに乗るロジックのヘルプ (ユーザー要望) ──
    s.push_str("──────────\n");
    s.push_str(&format!(
        "💡 同じ変換を{MIN_SEEN}回以上、または既定でない候補を選ぶと学習され、\n"
    ));
    s.push_str("　次からその変換が上位に来ます。文節は Shift+←→ で直すと切り方を覚えます。");
    s
}

// セッション共有の `ConversionEngine` を thread-local で保持する。
//
// なぜ thread_local か:
// `akaza` feature 有効時、`LibakazaBackend` 内部の `Rc<...>` 由来で
// `ConversionEngine` が `!Send` になる。`LazyLock<Mutex<>>` は
// `T: Send` を要求するため使えない。詳細は
// `docs/spikes/libakaza-send-constraint.md` (spike-3) を参照。
//
// macOS IMK callback はメインスレッド (NSApplication run loop) で
// dispatch されるため、thread_local でも単一インスタンスで稼働する。
// `akaza` feature 無効時も同じパターンで動作させ、コードパスを統一する。
//
// 直接 `ENGINE` を触らず、`with_engine` / `with_engine_mut` を経由すること。
thread_local! {
    static ENGINE: RefCell<ConversionEngine> =
        RefCell::new(build_engine().expect("ConversionEngine の初期化に失敗"));
}

/// `ConversionEngine` への immutable アクセスを提供する。
///
/// クロージャ内でのみ engine を借用できる。返り値はクロージャの出力。
pub fn with_engine<F, R>(f: F) -> R
where
    F: FnOnce(&ConversionEngine) -> R,
{
    ENGINE.with(|cell| f(&cell.borrow()))
}

/// `ConversionEngine` への mutable アクセスを提供する。
///
/// クロージャ内でのみ engine を可変借用できる。学習 (`commit`) などで使用。
pub fn with_engine_mut<F, R>(f: F) -> R
where
    F: FnOnce(&mut ConversionEngine) -> R,
{
    ENGINE.with(|cell| f(&mut cell.borrow_mut()))
}

// --- Layer 1: 観察ログ (オプトイン・ローカル) ---------------------------
//
// docs/LEARNING_ARCHITECTURE.md の Layer 1。確定/訂正イベントをローカルの
// observations.jsonl に追記する。**プライバシー既定は「何も記録しない」**。
//
// オプトイン方式 (MVP・依存ゼロ): app support dir に marker ファイル
// `OBSERVE_ENABLED` が存在すれば有効。無ければ無効 (既定)。
//   有効化: touch "$HOME/Library/Application Support/nuko-ime/OBSERVE_ENABLED"
//   無効化: 上記ファイルを削除
// (トグル UI は将来。docs/LEARNING_ARCHITECTURE.md §7 参照)
thread_local! {
    static OBSERVATION_LOG: ObservationLog = build_observation_log();
}

/// `~/Library/Application Support/nuko-ime/` を返す (HOME 取得失敗時 None)。
pub(crate) fn nuko_app_support_dir() -> Option<std::path::PathBuf> {
    let home = std::env::var("HOME").ok()?;
    Some(
        std::path::PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("nuko-ime"),
    )
}

fn build_observation_log() -> ObservationLog {
    let Some(dir) = nuko_app_support_dir() else {
        return ObservationLog::disabled();
    };
    let enabled = dir.join("OBSERVE_ENABLED").exists();
    tracing::info!(enabled, "観察ログ (Layer 1) オプトイン状態");
    ObservationLog::new(enabled, dir.join("observations.jsonl"))
}

/// 観察ログ (Layer 1) へのアクセスを提供する。
///
/// `record` はオプトイン無効時 (既定) は完全な no-op(ファイルも作らない)。
pub fn with_observation<F, R>(f: F) -> R
where
    F: FnOnce(&ObservationLog) -> R,
{
    OBSERVATION_LOG.with(f)
}

// --- フレーズ予測ストア (#187 Step③) ---
//
// Layer 0/1/2 と違い **常時ON** (オプトイン不要)。確定した定型句 (複数文節・一定長以上)
// を「読み全体 → 表層全体」で覚え、次回 Space 変換時に前方一致で候補へ出す (Step④)。
// 個人データ・端末内のみ・非共有 (docs/LEARNING_ARCHITECTURE.md §1.5 プライバシー境界)。
// 冪等な count 更新のみ = レビュー不要の完全自動学習 (churn を生まない)。
thread_local! {
    static PHRASE_STORE: RefCell<PhraseStore> = RefCell::new(build_phrase_store());
}

fn build_phrase_store() -> PhraseStore {
    let Some(dir) = nuko_app_support_dir() else {
        return PhraseStore::new();
    };
    match PhraseStore::load(dir.join("phrases.json")) {
        Ok(store) => {
            tracing::info!(count = store.len(), "フレーズ予測ストア (#187) を load");
            store
        }
        Err(e) => {
            tracing::warn!(error = %e, "phrases.json load 失敗、空で継続");
            PhraseStore::new()
        }
    }
}

/// 確定した文をフレーズとして記録する (#187 Step③)。
///
/// [`should_record_phrase`] のゲート (複数文節・一定長以上・読み≠表層) を満たすときだけ
/// 記録し、`phrases.json` に即保存する。**常時ON** (オプトイン不要)。
/// datetime 等の一過性表層は呼び出し側 (controller) で既に除外済み。
pub fn note_phrase_commit(reading: &str, surface: &str, segment_count: usize) {
    if !should_record_phrase(reading, surface, segment_count) {
        return;
    }
    PHRASE_STORE.with(|cell| {
        let mut store = cell.borrow_mut();
        if !store.record(reading, surface) {
            return;
        }
        if let Some(dir) = nuko_app_support_dir() {
            if let Err(e) = store.save(dir.join("phrases.json")) {
                tracing::warn!(error = %e, "phrases.json save 失敗 (in-memory のみ保持)");
            }
        }
    });
}

// --- 打ち直し訂正ストア (retype.json) ---
//
// フレーズ予測と同じく **常時ON** (オプトイン不要)。誤変換を同じ読みで別の表層へ
// 打ち直したとき (= 最大の学習機会) を `retype.json` に溜め、変換の訂正選好
// (CorrectionStore) へ畳み込む。観察ログ (Layer 1, opt-in 既定 OFF) とは独立なので、
// **既定ユーザーでも「打ち直した語は次から正が勝つ」**。個人データ・端末内のみ・非共有。
// 詳細: nuko_core::learning::retype。
thread_local! {
    static RETYPE_STORE: RefCell<RetypeStore> = RefCell::new(build_retype_store());
}

fn build_retype_store() -> RetypeStore {
    let Some(dir) = nuko_app_support_dir() else {
        return RetypeStore::new();
    };
    match RetypeStore::load(dir.join("retype.json")) {
        Ok(store) => {
            tracing::info!(
                count = store.len(),
                "打ち直し訂正ストア (retype.json) を load"
            );
            store
        }
        Err(e) => {
            tracing::warn!(error = %e, "retype.json load 失敗、空で継続");
            RetypeStore::new()
        }
    }
}

/// 打ち直し訂正を 1 件記録する (常時ON・オプトイン不要)。
///
/// `note_commit_detect_correction` が打ち直しを検知したときに呼ぶ。記録できたら
/// `retype.json` へ即保存する。`avoid`(誤)/`prefer`(正) が空・恒等などは
/// [`RetypeStore::record`] のゲートで弾く。
pub fn note_retype_correction(reading: &str, avoid: &str, prefer: &str) {
    RETYPE_STORE.with(|cell| {
        let mut store = cell.borrow_mut();
        if !store.record(reading, avoid, prefer) {
            return;
        }
        if let Some(dir) = nuko_app_support_dir() {
            if let Err(e) = store.save(dir.join("retype.json")) {
                tracing::warn!(error = %e, "retype.json save 失敗 (in-memory のみ保持)");
            }
        }
    });
}

/// 打ち直しストアを `Correction` イベント列へ変換する (extract_corrections に食わせる用)。
fn retype_correction_events() -> Vec<ObservationEvent> {
    RETYPE_STORE.with(|cell| cell.borrow().as_correction_events())
}

/// 打ち直しで「誤」とされた `(読み, 表層)` ペア一覧 (Layer0 降格の対象)。
fn retype_avoided_pairs() -> Vec<(String, String)> {
    RETYPE_STORE.with(|cell| cell.borrow().avoided_pairs())
}

/// 打ち直しストアから特定の読み (+任意で正の表層) を忘れる。除去件数を返す。
///
/// 観察ログ側の `filter_out_reading` と対。忘れる操作 (設定窓 / `nuko learn forget`) で
/// 打ち直し学習も確実に消す (でないと次の確定で corrections へ復活してしまう)。
fn forget_retype(reading: &str, surface: Option<&str>) -> usize {
    RETYPE_STORE.with(|cell| {
        let mut store = cell.borrow_mut();
        let removed = store.forget(reading, surface);
        if removed > 0 {
            if let Some(dir) = nuko_app_support_dir() {
                let _ = store.save(dir.join("retype.json"));
            }
        }
        removed
    })
}

// 直近の確定を **最大 2 件** in-memory で保持する (新しいものが末尾)。
// 完全に揮発性 (プロセス内のみ・永続化しない)。
// - ② 打ち直し検知: 直前 (末尾) と同じ読み・別表層なら訂正。
// - 単語登録: 「1つ前の読み → 直前の語」を登録候補にする (下記参照)。
thread_local! {
    static RECENT_COMMITS: RefCell<Vec<(String, String, Instant)>> = const { RefCell::new(Vec::new()) };
}

/// 直前の確定を記録しつつ、**今回が「打ち直し (訂正)」なら直前の表層を返す**。
///
/// 訂正の条件: **同じ読み** を **別の表層** で **`window` 以内** に確定し直した。
/// 返り値 `Some(prev_surface)` のとき、呼び出し側は
/// `Correction(reading, prev_surface, surface)` を観察ログに記録する。
///
/// バックスペース検知に依存せず、確定の連続だけで訂正を捉える (堅牢)。
pub fn note_commit_detect_correction(
    reading: &str,
    surface: &str,
    window: std::time::Duration,
) -> Option<String> {
    let correction = RECENT_COMMITS.with(|cell| {
        let mut v = cell.borrow_mut();
        let correction = match v.last() {
            Some((r, s, t)) if r == reading && s != surface && t.elapsed() <= window => {
                Some(s.clone())
            }
            _ => None,
        };
        v.push((reading.to_string(), surface.to_string(), Instant::now()));
        // 直近 2 件だけ保持
        if v.len() > 2 {
            let start = v.len() - 2;
            v.drain(0..start);
        }
        correction
    });

    // 打ち直しを検知したら、観察ログ opt-in と**独立に**常時ON で記録する
    // (RECENT_COMMITS の借用外で呼ぶ: 別の thread_local なので安全だが明示的に分ける)。
    // = 「最も痛い瞬間＝最大の学習機会」を既定ユーザーでも取りこぼさない。
    if let Some(prev_surface) = &correction {
        note_retype_correction(reading, prev_surface, surface);
    }
    correction
}

/// 単語登録の候補 `(読み, 表層)` を返す。
///
/// 直近 2 件の確定 `[1つ前, 直前]` から **「1つ前の読み → 直前の表層」** を提案する。
/// 自然な流れ「こまや→駒屋(違う) → こまたに→駒谷(正解)」の直後に
/// 「こまや→駒谷」を登録できる。**未確定の composition に依存しない**ので、
/// 入力メニューを開いた瞬間に composition が確定されても壊れない (旧方式の不具合の修正)。
///
/// 2 件揃っていて、読みが異なり、表層も異なるときだけ `Some`。
pub fn registration_candidate() -> Option<(String, String)> {
    RECENT_COMMITS.with(|cell| {
        let v = cell.borrow();
        if v.len() < 2 {
            return None;
        }
        let prev = &v[v.len() - 2];
        let last = &v[v.len() - 1];
        let (prev_reading, _prev_surface, _) = prev;
        let (_last_reading, last_surface, _) = last;
        if prev_reading.is_empty()
            || last_surface.is_empty()
            || prev_reading == _last_reading
            || _prev_surface == last_surface
        {
            return None;
        }
        Some((prev_reading.clone(), last_surface.clone()))
    })
}

/// 確定後 relearn がバックグラウンドで 1 本だけ走るようにするガード (多重発火抑止)。
/// スレッド間共有なので thread_local でなく `static AtomicBool`。
static RELEARN_RUNNING: AtomicBool = AtomicBool::new(false);

/// 確定のたびに観察ログから訂正選好を **再生成して稼働エンジンへ即反映** する。
///
/// これが無いと ①(picked-index)/②(打ち直し) の学習は観察ログに溜まるだけで、
/// 手動 relearn するまで変換に効かなかった (ユーザー報告「5回選んでも治らない」)。
/// 確定ごとに `extract_corrections` を回して corrections.toml を更新＋live 反映する。
///
/// **オプトイン無効 (観察ログ無効) のときは何もしない** — 観察が空なので relearn
/// すると既存 corrections を消してしまうため。決定論なので churn は生まない。
pub fn auto_relearn_after_commit() {
    // 入力 (thread_local / 観察ログ有効フラグ / 打ち直し) は **メインスレッドで** 採取する。
    // RETYPE_STORE / OBSERVATION_LOG は thread_local なのでバックグラウンドからは読めない。
    let obs_enabled = with_observation(ObservationLog::is_enabled);
    let retype_events = retype_correction_events();
    let avoided = retype_avoided_pairs();
    // 観察ログ無効 **かつ** 打ち直しも無いなら何もしない (既存 corrections を壊さない)。
    // = 従来の early-return を保ちつつ、打ち直しがあるときだけ opt-in 無しでも反映する。
    if !obs_enabled && retype_events.is_empty() {
        return;
    }
    let Some(dir) = nuko_app_support_dir() else {
        return;
    };

    // ★重い部分 (observations.jsonl の read/parse + extract + prune + file 書き戻し) は
    // バックグラウンドスレッドで走らせる。実機で 27MB 規模に育ち ~230ms の同期処理になって
    // いて、これを確定ホットパス (メインスレッド) で回すと UI が刻々止まる (2026-12 メンテナ
    // 報告「すごく重い・カクカク」。実測 read 189ms + extract 40ms)。file I/O と純粋計算だけ
    // なので thread_local に触れない → 安全に off-main できる。エンジン反映だけメインへ戻す
    // (dreaming の start_ai_dreaming_async と同型のパターン)。
    //
    // 多重発火は RELEARN_RUNNING で 1 本に抑える。relearn は現在のファイル内容から決定論的に
    // 再生成するので、in-flight 中にスキップしても次の確定デバウンスで追従する (eventual)。
    if RELEARN_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        let store = recompute_corrections_on_disk(&dir, obs_enabled, &retype_events);
        // エンジン反映 (set_corrections / demote_frequency) は ENGINE thread_local の制約で
        // **メインスレッド** でのみ行う。
        dispatch2::DispatchQueue::main().exec_async(move || {
            if let Some(store) = store {
                with_engine_mut(|engine| engine.set_corrections(store));
            }
            // 打ち直しで「誤」とされた表層は Layer0 (頻度/追い越し) 側でも降格する。
            // 訂正 (Layer2) で「正」を +300_000 するだけでは、間違って確定し続けて追い越し
            // ブーストが訂正tier を超えて膨張した「誤」(実機 500k〜800k) に勝てないため
            // (2026-11 メンテナ報告の悪循環ループ)。名指しした (読み, 誤) だけ boost を 0 に
            // 戻すので、他の変換は不変。demote_frequency が内部で learning.json を保存する。
            // idempotent (既に 0 なら no-op) なので毎 commit 呼んでも churn しない。
            if !avoided.is_empty() {
                with_engine_mut(|engine| {
                    for (reading, surface) in &avoided {
                        engine.demote_frequency(reading, surface);
                    }
                });
            }
            RELEARN_RUNNING.store(false, Ordering::SeqCst);
        });
    });
}

/// 確定後 relearn の **重い I/O + 純粋計算部分** (バックグラウンドスレッド実行用)。
///
/// `thread_local` には一切触れない (呼び出し側がメインで `obs_enabled` / `retype_events` を
/// 採取して渡す)。observations.jsonl の read/parse・`extract_corrections`・肥大時の prune と
/// ファイル書き戻しをここで行い、稼働エンジンへ set する `CorrectionStore` を返す。
/// エンジンへの反映は呼び出し側がメインスレッドで行う。
fn recompute_corrections_on_disk(
    dir: &std::path::Path,
    obs_enabled: bool,
    retype_events: &[ObservationEvent],
) -> Option<CorrectionStore> {
    let corrections_path = dir.join("corrections.toml");

    if obs_enabled {
        // 観察ログを **集計カウント store (counts.json) に増分 fold** してから選好を導出する。
        //
        // 旧実装は毎確定 observations.jsonl を全件 read/parse (実機 27MB ≈ 190ms) していた
        // (「重い・カクカク」の主因)。いまは前回オフセット以降の **新規分だけ** 読み、
        // CountStore (有界・回数 exact) に足す。CountStore は確定回数でなく unique (読み,表層)
        // ペア数で頭打ちなので、選好の導出はファイルサイズに依らず速い。
        //
        // 学習結果は従来と **数学的に同一**: 増分 fold == 全件 fold == extract_corrections
        // (nuko-core の incremental_equals_bulk_fold / to_corrections_matches_extract_corrections
        // / read_from_* テストで pin)。初回 (counts.json 不在) は offset=0 → 全件を 1 度だけ
        // 読んで移行する (この 1 回だけ重いが背景スレッドなので UI は止まらない)。
        let log = ObservationLog::new(true, dir.join("observations.jsonl"));
        let counts_path = dir.join("counts.json");
        let offset_path = dir.join("counts.offset");

        let len = log.byte_len().unwrap_or(0);
        let saved_offset = read_count_offset(&offset_path);
        // ファイルが縮んでいたら (rewrite/clear が走った) 集計を捨てて全件から再構築する。
        let (mut store, from) = if saved_offset > len {
            (CountStore::new(), 0)
        } else {
            (
                CountStore::load(&counts_path).unwrap_or_default(),
                saved_offset,
            )
        };
        let (new_events, new_offset) = log.read_from(from).ok()?;
        for ev in &new_events {
            store.record_event(ev);
        }
        let _ = store.save(&counts_path);
        let _ = write_count_offset(&offset_path, new_offset);

        // 打ち直し (retype.json) は **別ストア (常時ON)**。永続集計 counts.json に混ぜると
        // 毎 relearn で再投入されて二重計上になるので、一時 clone にだけ畳み込んで選好を
        // 導出する (= 従来の「events ∪ retype を extract」と同値)。
        let mut folded = store;
        for ev in retype_events {
            folded.record_event(ev);
        }
        let corrections = folded.to_corrections(MIN_SEEN);
        let _ = corrections.save(&corrections_path);
        Some(corrections)
    } else {
        // 観察 OFF・打ち直しあり: 既存 corrections.toml (手編集/RELEARN結果) を尊重しつつ、
        // 打ち直し分だけ upsert する (手編集を壊さない)。
        let mut store = CorrectionStore::load(&corrections_path).unwrap_or_default();
        for p in extract_corrections(retype_events, MIN_SEEN).preferences {
            store.upsert(p);
        }
        let _ = store.save(&corrections_path);
        Some(store)
    }
}

/// counts.json に対応する「どこまで observations.jsonl を集計済みか」のバイトオフセットを読む。
/// 不在/壊れていれば 0 (= 先頭から全件を集計し直す移行シグナル)。
fn read_count_offset(path: &std::path::Path) -> u64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// 集計済みオフセットを保存する (次回 relearn はここ以降の新規分だけ読む)。
fn write_count_offset(path: &std::path::Path, offset: u64) -> std::io::Result<()> {
    std::fs::write(path, offset.to_string())
}

/// 確定ホットパスから重い再学習を外すためのデバウンス間隔 (ms)。
/// 新しい確定がこの時間だけ来なければ 1 回だけ再学習する (trailing-edge)。
const RELEARN_DEBOUNCE_MS: u64 = 400;

thread_local! {
    /// 確定ごとに増える世代。デバウンス発火時に最新世代と一致したときだけ実行する
    /// (= 入力バーストの最後の確定だけが再学習を走らせる)。
    static RELEARN_GEN: Cell<u64> = const { Cell::new(0) };
}

/// 確定後の再学習を**デバウンスして**実行する ([`auto_relearn_after_commit`] の遅延版)。
///
/// `auto_relearn_after_commit` は observations.jsonl を read/parse する重い同期処理で、
/// 実機では 15MB 規模になる。これを**毎確定**メインスレッドで走らせると、超高速な連続
/// 確定のたびに UI が刻々止まり、その隙にクライアント (特に Chromium/Electron) が確定
/// 直後のテキストを取りこぼす「全消え」の遠因になる (2026-11 メンテナ報告
/// 「超高速確定でたまに全消え・少し待って欲しい」)。
///
/// 入力バーストが [`RELEARN_DEBOUNCE_MS`] だけ途切れてから**1 回だけ**再学習することで、
/// N 連続確定を N 回の重い処理から 1 回へ畳む。打ち直し降格もこの中で遅延適用される
/// (ユーザーが次に変換するまでには間に合う)。再学習ロジック自体は変えないので、
/// 「選んだら次から上位」の挙動はバーストが落ち着いた直後に従来どおり効く。
pub fn schedule_auto_relearn() {
    let generation = RELEARN_GEN.with(|g| {
        let next = g.get().wrapping_add(1);
        g.set(next);
        next
    });
    let Ok(when) =
        dispatch2::DispatchTime::try_from(std::time::Duration::from_millis(RELEARN_DEBOUNCE_MS))
    else {
        // Duration 変換は実機で失敗しない想定だが、保険で即時実行にフォールバックする。
        auto_relearn_after_commit();
        return;
    };
    // closure はメインキュー (= メインスレッド) で走るので thread_local へのアクセスは安全。
    let _ = dispatch2::DispatchQueue::main().after(when, move || {
        // バースト中に後続の確定が来て世代が進んでいたら skip (最後の確定だけ実行)。
        if RELEARN_GEN.with(Cell::get) == generation {
            // ② 遅延していた learning.json / context_freq.json を idle 時にまとめて save。
            // メインスレッドだが「最後の確定から 400ms」= ユーザーは打鍵していないので無感。
            flush_pending_learning_saves();
            auto_relearn_after_commit();
        }
    });
}

/// 遅延していた永続化 save (learning / context_freq) を書き出す (②)。
///
/// [`build_engine`] が `set_defer_persistent_saves(true)` にしているため、確定時の
/// `learning.json`(~12ms) / `context_freq.json`(実機 4.8MB) write はホットパスで行われず
/// 未保存 (dirty) のまま溜まる。入力バーストが [`RELEARN_DEBOUNCE_MS`] 途切れた idle 時に
/// これを 1 回呼んでまとめて flush する ([`schedule_auto_relearn`] の debounce closure から)。
/// クラッシュ時に失う学習は最大でも直近バースト分 (idle 400ms 未満) に限られる。
pub fn flush_pending_learning_saves() {
    with_engine_mut(|engine| {
        engine.flush_pending_saves();
    });
}

/// 指定の読みに対する単語登録候補の表層を返す (候補ウィンドウの Tab ヒント/登録用)。
///
/// [`registration_candidate`] の「1つ前の読み」が `reading` と一致するときだけ `Some`。
/// = 「今打っている読みが、直前に別読みで出した語の登録対象」のときにヒントを出せる。
pub fn pending_registration_for(reading: &str) -> Option<String> {
    registration_candidate().and_then(|(r, s)| if r == reading { Some(s) } else { None })
}

// メニュー構築時 (composition がまだ在る瞬間) に「現在の読み」を退避する。
// メニュー項目クリック時には composition が確定済みで消えているため、
// クリック時はここから読みを取り出して登録フォームに事前入力する。
thread_local! {
    static PENDING_REG_READING: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// メニュー構築時に現在の読みを退避する (空なら None クリア)。
pub fn set_pending_reg_reading(reading: Option<String>) {
    PENDING_REG_READING.with(|c| {
        *c.borrow_mut() = reading.filter(|r| !r.is_empty());
    });
}

/// 退避した「現在の読み」を取り出す (一度きり)。
pub fn take_pending_reg_reading() -> Option<String> {
    PENDING_REG_READING.with(|c| c.borrow_mut().take())
}

/// 単語登録: 稼働エンジンのユーザー辞書に `(reading → surface)` を追加し保存する。
///
/// ユーザー辞書候補は変換で最優先 (USER_DICT_BOOST) になるので、登録後は
/// その読みで登録語が 1 位に出る。保存先は `~/…/nuko-ime/user_dict.json`。
pub fn register_word(reading: &str, surface: &str) -> nuko_core::error::Result<()> {
    with_engine_mut(|engine| {
        engine
            .dictionary_mut()
            .user_dictionary_mut()
            .add(nuko_core::dictionary::UserEntry::new(surface, reading))?;
        engine.dictionary_mut().save_user_dictionary()
    })
}

#[cfg(feature = "akaza")]
fn build_engine() -> nuko_core::error::Result<ConversionEngine> {
    let model_dir = libakaza_model_dir();
    tracing::info!(
        model_dir = %model_dir.display(),
        "libakaza モデルディレクトリを試行 (akaza feature 有効)"
    );
    let mut engine = ConversionEngine::with_libakaza(model_dir)?;
    setup_learning_persistence(&mut engine);
    setup_corrections(&mut engine);
    setup_user_dictionary(&mut engine);
    setup_manual_scores(&mut engine);
    setup_context_freq(&mut engine);
    engine.set_kyujitai_mode(kyujitai_enabled());
    engine.set_learning_strength(learning_mode());
    // 永続化 save を入力バースト末尾へ遅延 (②)。毎確定の learning.json(~12ms) /
    // context_freq.json(実機 4.8MB) write をホットパスから外し、flush_pending_learning_saves()
    // が debounce 後の idle 時にまとめて save する。
    engine.set_defer_persistent_saves(true);
    Ok(engine)
}

#[cfg(not(feature = "akaza"))]
fn build_engine() -> nuko_core::error::Result<ConversionEngine> {
    let mut engine = ConversionEngine::new()?;
    setup_learning_persistence(&mut engine);
    setup_corrections(&mut engine);
    setup_user_dictionary(&mut engine);
    setup_manual_scores(&mut engine);
    setup_context_freq(&mut engine);
    engine.set_kyujitai_mode(kyujitai_enabled());
    engine.set_learning_strength(learning_mode());
    engine.set_defer_persistent_saves(true);
    Ok(engine)
}

/// 旧字体モードが有効か (app support dir の `KYUJITAI_ENABLED` マーカーの有無)。既定 OFF。
#[must_use]
pub fn kyujitai_enabled() -> bool {
    nuko_app_support_dir()
        .map(|d| d.join("KYUJITAI_ENABLED").exists())
        .unwrap_or(false)
}

/// 旧字体モードをトグルして **新しい状態** を返す。
///
/// マーカーファイル `KYUJITAI_ENABLED` を作成/削除し、稼働中エンジンへも即反映する。
/// dir 取得不可時は false を返す (変更なし)。
pub fn toggle_kyujitai() -> bool {
    let Some(dir) = nuko_app_support_dir() else {
        return false;
    };
    let marker = dir.join("KYUJITAI_ENABLED");
    let now_on = if marker.exists() {
        let _ = std::fs::remove_file(&marker);
        false
    } else {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(&marker, b"");
        true
    };
    with_engine_mut(|engine| engine.set_kyujitai_mode(now_on));
    tracing::info!(enabled = now_on, "旧字体モードを切り替え");
    now_on
}

/// 学習モード (= `LearningStrength`) を `LEARNING_MODE` ファイルから読む。既定は `Crown`。
///
/// ファイル内容は小文字の識別子 (`weak` / `crown` / `strong` / `medium`)。存在しない or
/// 不明な値は既定 `Crown` (上限付き・暴走なし)。起動時に `build_engine` がエンジンへ反映する。
#[must_use]
pub fn learning_mode() -> LearningStrength {
    let Some(dir) = nuko_app_support_dir() else {
        return LearningStrength::default();
    };
    match std::fs::read_to_string(dir.join("LEARNING_MODE")) {
        Ok(s) => match s.trim() {
            "weak" => LearningStrength::Weak,
            "medium" => LearningStrength::Medium,
            "strong" => LearningStrength::Strong,
            "crown" => LearningStrength::Crown,
            _ => LearningStrength::default(),
        },
        Err(_) => LearningStrength::default(),
    }
}

/// 学習モードを設定・永続化し、稼働中エンジンへも即反映する。
///
/// `LEARNING_MODE` ファイルへ識別子を書き、`with_engine_mut` で live 反映。モード選択 UI
/// (入力メニュー) から呼ぶ。dir 取得不可時は何もしない。
pub fn set_learning_mode(mode: LearningStrength) {
    let Some(dir) = nuko_app_support_dir() else {
        return;
    };
    let id = match mode {
        LearningStrength::Weak => "weak",
        LearningStrength::Medium => "medium",
        LearningStrength::Strong => "strong",
        LearningStrength::Crown => "crown",
    };
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("LEARNING_MODE"), id.as_bytes());
    with_engine_mut(|engine| engine.set_learning_strength(mode));
    tracing::info!(mode = id, "学習モードを設定");
}

/// 候補スコア表示が有効か (app support dir の `CANDIDATE_SCORE_VISIBLE` マーカーの有無)。既定 OFF。
///
/// ON のとき候補パネルの各行に libakaza/学習の score を併記する (= `--explain` のパネル版。
/// スコア透明化 #183)。表示専用フラグなのでエンジンには反映しない (パネル描画時に読む)。
#[must_use]
pub fn candidate_score_visible() -> bool {
    nuko_app_support_dir()
        .map(|d| d.join("CANDIDATE_SCORE_VISIBLE").exists())
        .unwrap_or(false)
}

/// 候補スコア表示をトグルして **新しい状態** を返す。
///
/// マーカーファイル `CANDIDATE_SCORE_VISIBLE` を作成/削除する。dir 取得不可時は false。
pub fn toggle_candidate_score_visible() -> bool {
    let Some(dir) = nuko_app_support_dir() else {
        return false;
    };
    let marker = dir.join("CANDIDATE_SCORE_VISIBLE");
    let now_on = if marker.exists() {
        let _ = std::fs::remove_file(&marker);
        false
    } else {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(&marker, b"");
        true
    };
    tracing::info!(enabled = now_on, "候補スコア表示を切り替え");
    now_on
}

/// 候補パネルに「出所バッジ」(学習/個人) を表示するか。
/// app support dir の `CANDIDATE_SOURCE_BADGE` マーカーの有無。既定 OFF。
///
/// 表示は純粋に描画だけの話でエンジンには影響しない (変換結果は不変)。
#[must_use]
pub fn candidate_source_badge_enabled() -> bool {
    nuko_app_support_dir()
        .map(|d| d.join("CANDIDATE_SOURCE_BADGE").exists())
        .unwrap_or(false)
}

/// 出所バッジ表示をトグルして **新しい状態** を返す。
///
/// マーカーファイル `CANDIDATE_SOURCE_BADGE` を作成/削除するだけ。エンジンへの
/// 反映は不要 (描画時に [`candidate_source_badge_enabled`] を読む)。
/// dir 取得不可時は false を返す (変更なし)。
pub fn toggle_candidate_source_badge() -> bool {
    let Some(dir) = nuko_app_support_dir() else {
        return false;
    };
    let marker = dir.join("CANDIDATE_SOURCE_BADGE");
    let now_on = if marker.exists() {
        let _ = std::fs::remove_file(&marker);
        false
    } else {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(&marker, b"");
        true
    };
    tracing::info!(enabled = now_on, "出所バッジ表示を切り替え");
    now_on
}

/// 平仮名ライブ変換 (#229) が有効か。
/// app support dir の `LIVE_CONVERSION_ENABLED` マーカーの有無。既定 OFF (opt-in)。
///
/// ON のとき、打鍵中 (Space 前) の未確定表示を平仮名でなく「推測変換」(漢字) にする。
/// 描画・marked text だけの話で、変換結果・学習・エンジン既定には影響しない。
/// 旧字体/スコア可視化/出所バッジと同じ marker 方式 (読むのは controller の表示時)。
#[must_use]
pub fn live_conversion_enabled() -> bool {
    nuko_app_support_dir()
        .map(|d| d.join("LIVE_CONVERSION_ENABLED").exists())
        .unwrap_or(false)
}

/// ライブ変換をトグルして **新しい状態** を返す。
///
/// マーカーファイル `LIVE_CONVERSION_ENABLED` を作成/削除するだけ。エンジンへの
/// 反映は不要 (表示時に [`live_conversion_enabled`] を読む)。dir 取得不可時は false。
pub fn toggle_live_conversion() -> bool {
    let Some(dir) = nuko_app_support_dir() else {
        return false;
    };
    let marker = dir.join("LIVE_CONVERSION_ENABLED");
    let now_on = if marker.exists() {
        let _ = std::fs::remove_file(&marker);
        false
    } else {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(&marker, b"");
        true
    };
    tracing::info!(enabled = now_on, "平仮名ライブ変換を切り替え");
    now_on
}

/// 左確定型ライブ変換 (#229 Stage 2) の確定閾値 (= 未確定のまま残す読みの最大文字数)。
///
/// app support dir の `LIVE_COMMIT_THRESHOLD` ファイルに整数が書いてあればそれを使い、
/// 無ければ [`nuko_core::conversion::LIVE_COMMIT_THRESHOLD_CHARS_DEFAULT`]。再ビルド無しで
/// 調整・計測できるようにファイル方式にした (メンテナ要望 2026-12-23)。1 未満は既定に丸める。
///
/// `commit_live_prefix` (akaza で分割する左確定型ライブ変換) でしか使わないので feature gate
/// する (非 akaza ビルドで dead_code にならないように。[[nuko-ime-crossplatform-clippy]])。
#[cfg(feature = "akaza")]
#[must_use]
pub fn live_commit_threshold() -> usize {
    let default = nuko_core::conversion::LIVE_COMMIT_THRESHOLD_CHARS_DEFAULT;
    nuko_app_support_dir()
        .and_then(|d| std::fs::read_to_string(d.join("LIVE_COMMIT_THRESHOLD")).ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(default)
}

/// 左確定型ライブ変換 (#229 Stage 2・難所 A) の **N打鍵安定しきい値**。
///
/// 先頭文節を確定するのに必要な「境界が変わらず連続した打鍵数」。大きいほど慎重 (確度の高い
/// 単語だけ確定)・小さいほど早く確定。1 = 直前打鍵と一致しただけで確定 (いきなり感が出る)。
/// app support dir の `LIVE_COMMIT_STABILITY` ファイルに整数が書いてあればそれを使い、無ければ
/// 既定 2 (少し慎重め。メンテナ要望 2026-12-24)。再ビルド無しで調整・計測できる。1 未満は 1 に丸める。
#[cfg(feature = "akaza")]
#[must_use]
pub fn live_commit_stability() -> u32 {
    const DEFAULT: u32 = 2;
    nuko_app_support_dir()
        .and_then(|d| std::fs::read_to_string(d.join("LIVE_COMMIT_STABILITY")).ok())
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(DEFAULT)
}

/// 単語登録の永続辞書 (`~/…/nuko-ime/user_dict.json`) を起動時にロードする。
///
/// ファイルが無くても path を設定するため、以後の [`register_word`] の保存が効く。
fn setup_user_dictionary(engine: &mut ConversionEngine) {
    let Some(dir) = nuko_app_support_dir() else {
        return;
    };
    let path = dir.join("user_dict.json");
    if let Err(e) = engine.dictionary_mut().load_user_dictionary(&path) {
        tracing::warn!(error = %e, "ユーザー辞書 (単語登録) の load 失敗。空で継続");
    }
}

/// 手動スコア調整 (`manual_score.json`) の保存先パス。controller が `⌥←→` で保存に使う。
#[must_use]
pub fn manual_score_path() -> Option<std::path::PathBuf> {
    nuko_app_support_dir().map(|d| d.join("manual_score.json"))
}

/// 手動スコア調整 (`manual_score.json`、#228) を起動時にロードする。
///
/// ファイルが無くても空で継続。以後 controller の `⌥←→` が nudge → 同 path に保存する。
fn setup_manual_scores(engine: &mut ConversionEngine) {
    let Some(path) = manual_score_path() else {
        return;
    };
    if let Err(e) = engine.load_manual_scores(&path) {
        tracing::warn!(error = %e, "手動スコア調整 (manual_score.json) の load 失敗。空で継続");
    }
}

/// 文脈つき候補学習 (`context_freq.json`、#228/A) の保存先パス。
#[must_use]
pub fn context_freq_path() -> Option<std::path::PathBuf> {
    nuko_app_support_dir().map(|d| d.join("context_freq.json"))
}

/// 文脈つき候補学習 (`context_freq.json`、#228/A) を起動時にロードする。
///
/// ファイルが無くても空で継続。以後 commit が「直前文節→今の表層」を記録し同 path に保存する。
fn setup_context_freq(engine: &mut ConversionEngine) {
    let Some(path) = context_freq_path() else {
        return;
    };
    if let Err(e) = engine.load_context_freq(&path) {
        tracing::warn!(error = %e, "文脈学習 (context_freq.json) の load 失敗。空で継続");
    }
}

/// `⌥←→` 1 回で動かすスコア量 (刻み)。`MANUAL_SCORE_STEP` マーカー (整数テキスト) から読む。
///
/// 無効値 / 未設定なら既定 [`nuko_core::learning::MANUAL_SCORE_STEP`]。小〜特大の範囲にクランプ。
#[must_use]
pub fn manual_score_step() -> i32 {
    use nuko_core::learning::{MANUAL_SCORE_STEP, MANUAL_SCORE_STEP_HUGE, MANUAL_SCORE_STEP_SMALL};
    let parsed = nuko_app_support_dir()
        .and_then(|d| std::fs::read_to_string(d.join("MANUAL_SCORE_STEP")).ok())
        .and_then(|s| s.trim().parse::<i32>().ok());
    match parsed {
        Some(n) => n.clamp(MANUAL_SCORE_STEP_SMALL, MANUAL_SCORE_STEP_HUGE),
        None => MANUAL_SCORE_STEP,
    }
}

/// `⌥←→` の刻みを設定・永続化する (メニューの「スコア調整の刻み」から呼ぶ)。
/// 小〜特大にクランプして `MANUAL_SCORE_STEP` マーカーへ書く。dir 取得不可時は何もしない。
pub fn set_manual_score_step(step: i32) {
    use nuko_core::learning::{MANUAL_SCORE_STEP_HUGE, MANUAL_SCORE_STEP_SMALL};
    let Some(dir) = nuko_app_support_dir() else {
        return;
    };
    let step = step.clamp(MANUAL_SCORE_STEP_SMALL, MANUAL_SCORE_STEP_HUGE);
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("MANUAL_SCORE_STEP"), step.to_string().as_bytes());
    tracing::info!(step, "手動スコア調整の刻みを設定");
}

/// この回数以上コミットされた (reading→surface) だけ選好化する (tunable)。
/// 起動時の [`setup_corrections`] とメニューからの [`relearn_now`] で共有する。
const MIN_SEEN: u32 = 2;

/// Layer 2: 訂正選好 (corrections.toml) を engine に設定する。
///
/// `RELEARN` marker があれば observations.jsonl から corrections.toml を **決定論的に
/// 再生成** (冪等) してから marker を消す。その後 corrections.toml を load。
/// marker が無ければ既存の corrections.toml をそのまま使う (手編集を尊重)。
///
///   再学習: touch "$HOME/Library/Application Support/nuko-ime/RELEARN" → NukoIME 再起動
fn setup_corrections(engine: &mut ConversionEngine) {
    let Some(dir) = nuko_app_support_dir() else {
        return;
    };
    let corrections_path = dir.join("corrections.toml");
    let relearn_marker = dir.join("RELEARN");

    if relearn_marker.exists() {
        let log = ObservationLog::new(true, dir.join("observations.jsonl"));
        match log.read_all() {
            Ok(events) => {
                let store = extract_corrections(&events, MIN_SEEN);
                match store.save(&corrections_path) {
                    Ok(()) => tracing::info!(
                        count = store.len(),
                        "RELEARN: 観察ログから訂正選好 (Layer 2) を再生成"
                    ),
                    Err(e) => tracing::warn!(error = %e, "corrections.toml 保存失敗"),
                }
            }
            Err(e) => tracing::warn!(error = %e, "観察ログ読み込み失敗 (RELEARN)"),
        }
        let _ = std::fs::remove_file(&relearn_marker);
    }

    if let Err(e) = engine.load_corrections(&corrections_path) {
        tracing::warn!(error = %e, "corrections.toml load 失敗 (選好なしで継続)");
    }
    // 打ち直し訂正 (retype.json, 常時ON) を既存 corrections に畳み込む。観察 opt-in の
    // 有無に依らず「打ち直した語は正が勝つ」を起動時から効かせる。既存 corrections.toml
    // (手編集/RELEARN結果) は尊重し、打ち直し分だけ upsert する。
    let retype_events = retype_correction_events();
    if !retype_events.is_empty() {
        let mut store = CorrectionStore::load(&corrections_path).unwrap_or_default();
        for p in extract_corrections(&retype_events, MIN_SEEN).preferences {
            store.upsert(p);
        }
        tracing::info!(
            count = store.len(),
            "打ち直し訂正を corrections へ畳み込み (起動時)"
        );
        engine.set_corrections(store);
    }
    // 打ち直しで「誤」とされた表層を Layer0 側でも起動時に降格する (暴走した追い越し
    // ブーストを除去。auto_relearn_after_commit と同じ理由・idempotent)。
    for (reading, surface) in retype_avoided_pairs() {
        engine.demote_frequency(&reading, &surface);
    }
    // 文節位置の学習 (ユーザーが Shift で切り直した切り方) を load する。
    if let Err(e) = engine.load_segmentations(dir.join("segmentations.toml")) {
        tracing::warn!(error = %e, "segmentations.toml load 失敗 (文節学習なしで継続)");
    }
    // 日付/時刻フォーマット選好 (ymd_slash 等) を load し、以後 commit 時に自動 save。
    if let Err(e) = engine.load_date_formats(dir.join("date_format.json")) {
        tracing::warn!(error = %e, "date_format.json load 失敗 (フォーマット選好なしで継続)");
    }
}

/// 文節の「切り方」を学習して保存し、稼働エンジンへ即反映する。
///
/// ユーザーが Shift+←→ で文節を切り直して確定したとき、controller が呼ぶ。
/// `segments` は各文節の読み。連結が `reading` に一致しない等は学習されない
/// ([`ConversionEngine::learn_segmentation`] の規約)。
pub fn learn_segmentation_and_save(reading: &str, segments: &[String]) {
    let Some(dir) = nuko_app_support_dir() else {
        return;
    };
    with_engine_mut(|engine| {
        if engine.learn_segmentation(reading, segments) {
            if let Err(e) = engine.segmentations().save(dir.join("segmentations.toml")) {
                tracing::warn!(error = %e, "segmentations.toml 保存失敗");
            }
        }
    });
}

/// メニュー「学習を今すぐ研ぎ直す」から呼ぶライブ再学習。
///
/// 観察ログ (Layer 1) → 訂正選好 (Layer 2) を **決定論的に再生成**・保存し、
/// 稼働中の [`ConversionEngine`] へ即時反映する (再起動不要のホットリロード)。
/// 反映した選好件数を返す。観察ログが無い / 空なら 0 件。
///
/// CLI の `nuko learn relearn` と同じ抽出ロジック ([`extract_corrections`]) を
/// 使うので、両者は同じ結果を返す (churn-free)。
pub fn relearn_now() -> nuko_core::error::Result<usize> {
    let Some(dir) = nuko_app_support_dir() else {
        return Ok(0);
    };
    let corrections_path = dir.join("corrections.toml");
    let log = ObservationLog::new(true, dir.join("observations.jsonl"));
    let events = log.read_all()?;
    // 観察ログ ∪ 打ち直し (retype.json, 常時ON) から訂正選好を再生成する。
    let mut all = events;
    all.extend(retype_correction_events());
    let store = extract_corrections(&all, MIN_SEEN);
    let count = store.len();
    store.save(&corrections_path)?;
    with_engine_mut(|engine| engine.load_corrections(&corrections_path))?;
    Ok(count)
}

/// 同梱/インストール済みの `nuko` CLI を探す。
///
/// 1) `.app` に同梱 (current_exe の隣: `Contents/MacOS/nuko`)
/// 2) よくあるインストール先 (`~/.cargo/bin` / `/usr/local/bin` / `/opt/homebrew/bin`)
fn resolve_nuko_binary() -> Option<std::path::PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("nuko");
            if p.exists() {
                return Some(p);
            }
        }
    }
    let mut cands: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        cands.push(std::path::PathBuf::from(home).join(".cargo/bin/nuko"));
    }
    cands.push(std::path::PathBuf::from("/usr/local/bin/nuko"));
    cands.push(std::path::PathBuf::from("/opt/homebrew/bin/nuko"));
    cands.into_iter().find(|p| p.exists())
}

/// corrections.toml を稼働中エンジンへ再読込する (AI dreaming 適用後など)。
fn reload_corrections() {
    if let Some(dir) = nuko_app_support_dir() {
        let path = dir.join("corrections.toml");
        if let Err(e) = with_engine_mut(|engine| engine.load_corrections(&path)) {
            tracing::warn!(error = %e, "corrections 再読込に失敗");
        }
    }
}

// AI dreaming の多重起動ガード (メインスレッドの start/finish でのみ触る)。
thread_local! {
    static DREAM_IN_PROGRESS: Cell<bool> = const { Cell::new(false) };
}

/// 同梱 `nuko dream --apply` を実行して結果テキストを返す **純粋な subprocess 呼び出し**。
///
/// UI にもエンジン (thread_local) にも一切触れないので **任意スレッドから安全**。
/// 成功/失敗の整形済みテキストを返すだけ。corrections 再読込・パネル更新は
/// 呼び出し側 (メインスレッド) の責務 ([`finish_ai_dreaming`])。
fn dream_subprocess() -> std::result::Result<String, String> {
    let Some(nuko) = resolve_nuko_binary() else {
        return Err(
            "nuko CLI が見つかりません。NukoIME.app に同梱されていない可能性があります\n\
             (install.sh を更新して再インストールしてください)。"
                .to_string(),
        );
    };
    let out = std::process::Command::new(&nuko)
        .args(["dream", "--apply"])
        .output()
        .map_err(|e| format!("nuko 実行に失敗: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.success() {
        Ok(format!(
            "🤖 AIで学習を研ぎ直しました\n\n{}\n\n✅ 学習に反映しました (再起動不要)。",
            stdout.trim()
        ))
    } else {
        Err(format!(
            "AI dreaming に失敗しました:\n\n{}\n{}\n\n\
             ・キー未設定なら: ターミナルで `nuko config set-key anthropic`\n\
             ・ai.toml に enabled=true / provider=\"anthropic\" / model=\"...\" を設定",
            stdout.trim(),
            stderr.trim()
        ))
    }
}

/// メニュー「🤖 AIで学習を研ぎ直す」を **非同期** で実行する。
///
/// 即座に「実行中」をパネルに出し、subprocess はバックグラウンドスレッドで走らせる
/// (API 呼び出し中に IME のメインスレッドをブロックしない)。完了したら
/// `dispatch2` でメインキューへ戻り [`finish_ai_dreaming`] が corrections を再読込して
/// パネルを更新する。多重クリックは [`DREAM_IN_PROGRESS`] ガードで 1 本に抑える。
pub fn start_ai_dreaming_async(mtm: MainThreadMarker) {
    if DREAM_IN_PROGRESS.with(Cell::get) {
        ensure_learning_panel(mtm);
        with_learning_panel(|p| {
            if let Some(p) = p {
                p.show_text(
                    "🤖 AI学習をすでに実行中です…\n\n完了するとこのパネルが自動で更新されます。少しお待ちください。",
                );
            }
        });
        return;
    }
    DREAM_IN_PROGRESS.with(|f| f.set(true));
    ensure_learning_panel(mtm);
    with_learning_panel(|p| {
        if let Some(p) = p {
            p.show_text(
                "🤖 AIで学習を研ぎ直しています…（数秒かかります）\n\n完了するとこのパネルが自動で更新されます。このあとも入力はそのまま続けられます。",
            );
        }
    });
    std::thread::spawn(|| {
        let result = dream_subprocess();
        // UI/エンジン更新はメインスレッドで (AppKit・ENGINE thread_local の制約)。
        dispatch2::DispatchQueue::main().exec_async(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                finish_ai_dreaming(mtm, result);
            }
        });
    });
}

/// バックグラウンドの dreaming 完了後、**メインスレッドで** 反映とパネル更新を行う。
fn finish_ai_dreaming(mtm: MainThreadMarker, result: std::result::Result<String, String>) {
    DREAM_IN_PROGRESS.with(|f| f.set(false));
    let text = match result {
        Ok(t) => {
            reload_corrections(); // 成功時のみ corrections.toml を稼働エンジンへ再読込
            t
        }
        Err(e) => format!("⚠️ {e}"),
    };
    ensure_learning_panel(mtm);
    with_learning_panel(|p| {
        if let Some(p) = p {
            p.show_text(&text);
        }
    });
}

// BYOK 設定ウィンドウ (アプリ全体で 1 つ)。
thread_local! {
    static SETTINGS_WINDOW: RefCell<Option<SettingsWindow>> = const { RefCell::new(None) };
}

// マイ辞書ウィンドウ (#103 再設計、BYOK 設定とは独立)。アプリ全体で 1 つ。
thread_local! {
    static DICT_WINDOW: RefCell<Option<DictWindow>> = const { RefCell::new(None) };
}

/// マイ辞書ウィンドウを前面に表示する (初回は生成)。
pub fn show_dict_window(mtm: MainThreadMarker) {
    show_dict_window_impl(mtm, None);
}

/// マイ辞書ウィンドウを読み事前入力つきで開く (メニュー「📝「<読み>」を単語登録…」から)。
pub fn show_dict_window_with_reading(mtm: MainThreadMarker, reading: &str) {
    show_dict_window_impl(mtm, Some(reading));
}

fn show_dict_window_impl(mtm: MainThreadMarker, reading: Option<&str>) {
    EDITING_ORIGINAL.with(|c| *c.borrow_mut() = None); // 新規表示は編集モード解除
    DICT_WINDOW.with(|cell| {
        let mut w = cell.borrow_mut();
        if w.is_none() {
            *w = Some(DictWindow::new(mtm));
        }
        if let Some(win) = w.as_ref() {
            win.show(mtm, reading);
        }
    });
}

/// マイ辞書「辞書に追加 / 更新」: 読み+表層を登録。編集モードなら元エントリを置換 (#103)。
pub fn dict_add_from_window() {
    DICT_WINDOW.with(|cell| {
        let w = cell.borrow();
        let Some(win) = w.as_ref() else {
            return;
        };
        let reading = win.reading_value();
        let surface = win.surface_value();
        let reading = reading.trim();
        let surface = surface.trim();
        if reading.is_empty() || surface.is_empty() {
            win.set_status("⚠️ 読みと表層の両方を入力してください");
            return;
        }
        // 編集モード: 「選択を編集」で選んだ元を削除してから追加＝置換。同一なら削除スキップ。
        let editing = EDITING_ORIGINAL.with(|c| c.borrow_mut().take());
        let is_edit = editing.is_some();
        let result = with_engine_mut(|engine| {
            let ud = engine.dictionary_mut().user_dictionary_mut();
            if let Some((old_r, old_s)) = &editing {
                if (old_r.as_str(), old_s.as_str()) != (reading, surface) {
                    let _ = ud.remove(old_r, old_s);
                }
            }
            ud.add(nuko_core::dictionary::UserEntry::new(surface, reading))?;
            ud.save()
        });
        match result {
            Ok(()) => {
                win.clear_fields();
                win.refresh();
                let verb = if is_edit { "更新" } else { "追加" };
                win.set_status(&format!(
                    "✅ 「{reading}」→「{surface}」を{verb}しました（即反映）"
                ));
            }
            Err(e) => win.set_status(&format!("⚠️ 登録失敗: {e}")),
        }
    });
}

/// マイ辞書「選択を編集」: 選択行を読み/表層欄に読み込み、編集モードにする (#103)。
pub fn dict_edit_selected() {
    DICT_WINDOW.with(|cell| {
        let w = cell.borrow();
        let Some(win) = w.as_ref() else {
            return;
        };
        let Some((reading, surface)) = win.selected_entry() else {
            win.set_status("⚠️ 編集する行を一覧で選んでください");
            return;
        };
        win.set_fields(&reading, &surface);
        EDITING_ORIGINAL.with(|c| *c.borrow_mut() = Some((reading.clone(), surface.clone())));
        win.set_status(&format!(
            "✏️ 「{reading}」→「{surface}」を編集中。直して『辞書に追加 / 更新』で置き換えます"
        ));
    });
}

/// マイ辞書「選択を削除」: 選択行を user_dict.json から削除して即反映する (#103)。
pub fn dict_delete_selected() {
    DICT_WINDOW.with(|cell| {
        let w = cell.borrow();
        let Some(win) = w.as_ref() else {
            return;
        };
        let Some((reading, surface)) = win.selected_entry() else {
            win.set_status("⚠️ 削除する行を一覧で選んでください");
            return;
        };
        let removed = with_engine_mut(|engine| {
            let ud = engine.dictionary_mut().user_dictionary_mut();
            let r = ud.remove(&reading, &surface).unwrap_or(false);
            if r {
                let _ = ud.save();
            }
            r
        });
        EDITING_ORIGINAL.with(|c| *c.borrow_mut() = None);
        win.refresh();
        if removed {
            win.set_status(&format!("🗑 「{reading}」→「{surface}」を削除しました"));
        } else {
            win.set_status("… 該当エントリが見つかりませんでした");
        }
    });
}

/// 設定ウィンドウを前面に表示する (初回は生成)。ボタンの target は窓が内部で保持する
/// 安定オブジェクトなので controller は不要。
pub fn show_settings(mtm: MainThreadMarker) {
    SETTINGS_WINDOW.with(|cell| {
        let mut w = cell.borrow_mut();
        if w.is_none() {
            *w = Some(SettingsWindow::new(mtm));
        }
        // ai.toml の実際の設定を読み、ドロップダウン・モデル欄・「使用中」行をそれに合わせる
        // (従来は常に Anthropic を指していて「いま何を使っているか分からない」とユーザー報告 2026-10)。
        let (enabled, cfg_provider, cfg_model, cfg_ollama_base) = read_ai_config();
        let model = if cfg_model.is_empty() {
            "claude-sonnet-5-5".to_string()
        } else {
            cfg_model.clone()
        };
        // 有効な provider を優先。未設定なら anthropic を既定に。
        let active_provider = match cfg_provider.as_str() {
            "openrouter" => "openrouter",
            "ollama" => "ollama",
            _ => "anthropic",
        };
        // base_url 欄は保存値があればそれ、無ければ既定 (localhost:11434) を薄く表示。
        let base_url_display = if cfg_ollama_base.is_empty() {
            "http://localhost:11434/v1".to_string()
        } else {
            cfg_ollama_base.clone()
        };
        if let Some(win) = w.as_ref() {
            win.show(mtm, &model);
            // ドロップダウンを実際の provider に合わせてから「現在のキー」をその provider で表示。
            win.set_provider(active_provider);
            win.set_base_url(&base_url_display);
            // 最上部: いま AI学習(dreaming)で使っている provider/model。
            if enabled && !cfg_provider.is_empty() {
                win.set_active_line(&format!("AI学習: {active_provider} / {model} を使用中"));
            } else {
                win.set_active_line("AI学習: 未設定（鍵とモデルを保存すると有効化されます）");
            }
            win.set_current_key(&current_key_line(active_provider));
            win.set_conn_status("接続: ⏳ 確認中…");
            win.set_status(&format!("保存状態 {}", stored_key_status()));
        }
    });
    // 窓を開いた直後に AI 接続ステータスを自動チェック (borrow_mut を抜けてから呼ぶ)。
    check_ai_status();
}

/// 設定ウィンドウの「保存」: キーを Keychain、provider/model を ai.toml に保存する。
pub fn save_settings() {
    SETTINGS_WINDOW.with(|cell| {
        let w = cell.borrow();
        let Some(win) = w.as_ref() else {
            return;
        };
        let provider = win.selected_provider();
        // API キーは貼り付け時の空白・改行を完全除去する (フィールドで折り返して見えても確実に保存)。
        let key: String = win
            .key_value()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let model = win.model_value();
        let model = model.trim();

        // キーが入力されていれば Keychain へ (同梱 nuko config set-key を stdin 経由)。
        if !key.is_empty() {
            // 鍵の接頭辞から判る形式が、選択プロバイダと食い違う場合は保存せず警告する
            // (openrouter 鍵を anthropic に入れると dreaming 実行時に失敗するため)。
            if let Some(d) = detect_provider(&key) {
                if d != provider {
                    win.set_status(&format!(
                        "⚠️ 未保存: 選択「{provider}」と鍵「{d}」形式が不一致。プロバイダを {d} に切替えるか鍵を確認してください"
                    ));
                    return;
                }
            }
            if let Err(e) = save_key_via_cli(provider, &key) {
                win.set_status(&format!("⚠️ キー保存失敗: {e}"));
                return;
            }
            win.clear_key();
        }

        // provider/model (+ ollama の base_url) を ai.toml に保存 (enabled=true)。
        // base_url は ollama 選択時のみ意味を持つ (他 provider では無視して空で書かない)。
        let base_url = if provider == "ollama" {
            win.base_url_value()
        } else {
            String::new()
        };
        if let Err(e) = write_ai_toml(provider, model, &base_url) {
            win.set_status(&format!("⚠️ ai.toml 書込失敗: {e}"));
            return;
        }

        // 「保存できたこと」を分かりやすく: ステータスに結果、「現在のキー」行に
        // 保存済みキーの伏せ字を残す (保存後に入力欄をクリアしても空に見えない)。
        if key.is_empty() {
            win.set_status(&format!("✅ 設定を保存しました（{provider}）"));
        } else {
            win.set_status(&format!("✅ {provider} に保存しました ← {}", mask_key_rich(&key)));
        }
        win.set_current_key(&current_key_line(provider));
        // 最上部の「使用中」行も保存直後に更新する (保存できたことが一目で分かるように)。
        if model.is_empty() {
            win.set_active_line("AI学習: 未設定（モデルを入れて保存すると有効化されます）");
        } else {
            win.set_active_line(&format!("AI学習: {provider} / {model} を使用中"));
        }
    });
}

/// 「現在のキー」行の文字列を作る (選択プロバイダの保存済みキーを伏せ字で、無ければ未登録)。
///
/// Ollama はローカル/自社サーバーで**キー不要**なので「未登録」は誤解を招く。
/// 代わりに「キー不要」と出して、状態確認は『AI接続テスト』に誘導する。
fn current_key_line(provider: &str) -> String {
    if provider == "ollama" {
        return "現在のキー（ollama）: キー不要（『AI接続テスト』で疎通を確認）".to_string();
    }
    match query_key_masked(provider) {
        Some(m) => format!("現在のキー（{provider}）: {m}"),
        None => format!("現在のキー（{provider}）: 未登録"),
    }
}

/// メニュー「🔄 アップデートを確認…」: `nuko update` でチェックし、結果をダイアログで表示。
///
/// 更新があれば「今すぐ更新」でダウンロード→置換→再起動（反映には入力ソース切替が要る）。
///
/// **非同期**: `nuko update` は GitHub へネットワーク呼び出しをするため、メインスレッド
/// (= IME の run loop) で同期実行すると、応答が遅い/ハングした場合に**全アプリの入力が固まり
/// ダイアログも出ない**（2026-11 ユーザー報告「アップデートを確認を押しても何も出ない」の
/// 最有力原因）。dreaming と同じく subprocess はバックグラウンドで走らせ、完了したら
/// `dispatch2` でメインキューへ戻り [`show_update_result`] が NSAlert を表示する。
pub fn check_update_from_menu(_mtm: MainThreadMarker) {
    std::thread::spawn(|| {
        let (stdout, code) = run_update_check();
        // NSAlert / NSApplication はメインスレッド限定。
        dispatch2::DispatchQueue::main().exec_async(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                show_update_result(mtm, stdout, code);
            }
        });
    });
}

// パネルの「リリースページを開く」ボタン用に、直近の更新のリリース URL を保持する。
thread_local! {
    static UPDATE_RELEASE_URL: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// アップデート確認結果を **自前パネル** で表示する（**メインスレッドで呼ぶこと**）。
fn show_update_result(mtm: MainThreadMarker, stdout: String, code: Option<i32>) {
    // ★ NSAlert は使わない。IME (background agent) では標準 AppKit モーダルが前面に
    //   出ず「押しても何も出ない」になる (落とし穴 #1/#2。About 等の他メニューが
    //   NSAlert でなく自前 NSPanel を使っているのと同じ理由)。learning パネル
    //   (orderFrontRegardless + NSPopUpMenuWindowLevel) に載せ替えて確実に表示する。
    ensure_learning_panel(mtm);
    match code {
        // 更新あり: リリース URL を保持し、操作ボタン付きで表示する。
        Some(10) => {
            let url = extract_release_url(&stdout).unwrap_or_default();
            UPDATE_RELEASE_URL.with(|c| *c.borrow_mut() = Some(url));
            let text = format!(
                "⬆️ アップデートがあります\n\n{stdout}\n\n\
                 下のボタンから更新できます。\n\
                 ※ 更新後は【入力ソースを一度切替えて戻す】か再ログインで反映されます。"
            );
            with_learning_panel(|p| {
                if let Some(p) = p {
                    p.show_update(&text);
                }
            });
        }
        Some(0) => {
            UPDATE_RELEASE_URL.with(|c| *c.borrow_mut() = None);
            let text = format!("✅ 最新です\n\n{stdout}");
            with_learning_panel(|p| {
                if let Some(p) = p {
                    p.show_text(&text);
                }
            });
        }
        _ => {
            UPDATE_RELEASE_URL.with(|c| *c.borrow_mut() = None);
            let text = format!("⚠️ アップデート確認に失敗しました\n\n{stdout}");
            with_learning_panel(|p| {
                if let Some(p) = p {
                    p.show_text(&text);
                }
            });
        }
    }
}

/// パネルの「リリースページを開く」ボタン: 直近の更新のリリース URL をブラウザで開く。
pub fn open_release_page() {
    let url = UPDATE_RELEASE_URL.with(|c| c.borrow().clone());
    if let Some(url) = url {
        if !url.is_empty() {
            let _ = std::process::Command::new("/usr/bin/open")
                .arg(url)
                .status();
        }
    }
}

/// パネルの「今すぐ更新」ボタン: `nuko update --apply` を起動 (DL→置換→再起動)。
///
/// 完了すると NukoIME が再起動する。反映には更新後に入力ソース切替か再ログインが要る
/// (install.sh と同じ再登録の制約。[[nuko-ime-install-reregister]])。apply 自体は実機
/// 未検証の経路なので、まず進捗を出してから subprocess をバックグラウンドで起動する。
pub fn apply_update_from_panel(mtm: MainThreadMarker) {
    ensure_learning_panel(mtm);
    with_learning_panel(|p| {
        if let Some(p) = p {
            p.show_text(
                "⬇️ 更新をダウンロードして適用しています…\n\n\
                 完了すると NukoIME が自動で再起動し、【通知でお知らせ】します。\n\
                 （ダウンロード〜再起動で十数秒ほどかかります）\n\
                 反映には更新後に【入力ソースを一度切替えて戻す】か再ログインが要ります。",
            );
        }
    });
    std::thread::spawn(|| {
        if let Some(nuko) = resolve_nuko_binary() {
            let _ = std::process::Command::new(&nuko)
                .args(["update", "--apply"])
                .status();
        }
    });
}

/// `nuko update` (チェックのみ) を実行して (stdout, 終了コード) を返す。
fn run_update_check() -> (String, Option<i32>) {
    let Some(nuko) = resolve_nuko_binary() else {
        return ("nuko CLI が見つかりません".to_string(), None);
    };
    match std::process::Command::new(&nuko).arg("update").output() {
        Ok(out) => {
            let mut s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.trim().is_empty() {
                if !s.is_empty() {
                    s.push('\n');
                }
                s.push_str(err.trim());
            }
            (s, out.status.code())
        }
        Err(e) => (format!("nuko 実行失敗: {e}"), None),
    }
}

/// `nuko update` の stdout から「リリース: <url>」の URL を取り出す。
fn extract_release_url(s: &str) -> Option<String> {
    s.lines()
        .find_map(|l| l.strip_prefix("リリース: ").map(|u| u.trim().to_string()))
}

/// 「モデル取得」: 実 API からモデル一覧を取ってコンボボックスに流し込む。
///
/// 取得は同梱 `nuko models <provider>`（ネットワークは CLI 側）。設定窓が前面なので
/// ブロッキングでも他アプリの入力は阻害しない。
pub fn fetch_models() {
    // provider と（ollama のみ）ベース URL を先に取り出して borrow を解放してから取得
    // （ネットワーク中は borrow を持たない）。ollama は「向こうに pull 済みのモデル」しか
    // 無いので、保存前でも欄に入力した URL で接続確認できるよう欄の値を渡す。
    let params = SETTINGS_WINDOW.with(|cell| {
        cell.borrow().as_ref().map(|win| {
            let p = win.selected_provider();
            let base = if p == "ollama" {
                let b = win.base_url_value();
                let b = b.trim();
                (!b.is_empty()).then(|| b.to_string())
            } else {
                None
            };
            (p, base)
        })
    });
    let Some((provider, base_override)) = params else {
        return;
    };
    let result = query_models(provider, base_override.as_deref());
    SETTINGS_WINDOW.with(|cell| {
        let w = cell.borrow();
        let Some(win) = w.as_ref() else {
            return;
        };
        match result {
            Ok(ids) if !ids.is_empty() => {
                let n = ids.len();
                win.set_model_items(&ids);
                if provider == "ollama" {
                    win.set_status(&format!(
                        "✅ 接続OK: Ollama のモデル {n} 件（一覧から選択。この中のモデルだけ使えます）"
                    ));
                } else {
                    win.set_status(&format!(
                        "✅ {provider} のモデル {n} 件（上位＝おすすめ Claude系。欄に入力して絞り込み可）"
                    ));
                }
            }
            Ok(_) if provider == "ollama" => win.set_status(
                "⚠️ 接続OKだがモデルが0件。サーバーに ollama pull でモデルを入れてください",
            ),
            Ok(_) => win.set_status(&format!("⚠️ {provider} のモデルが0件でした")),
            Err(e) if provider == "ollama" => {
                win.set_status(&format!("⚠️ 接続失敗: {e}（ベースURL・SSHトンネルを確認）"))
            }
            Err(e) => win.set_status(&format!("⚠️ モデル取得失敗: {e}")),
        }
    });
}

/// 設定窓の「AI接続テスト」: 選んだ provider/model で AI に実際に ping を送り応答を確認する。
///
/// **非同期**: `nuko ai-test` は AI に 1 往復の推論を投げるため数秒かかり得る。メインスレッド
/// (= IME の run loop) で同期実行すると応答待ちの間**全アプリの入力が固まる**ので、
/// subprocess はバックグラウンドで走らせ、完了したら [`dispatch2`] でメインキューに戻って
/// 結果をステータス欄に出す（[`check_update_from_menu`] と同じ方式）。
pub fn ai_test() {
    // UI アクセスはメインスレッド限定。欄の値を先に取り出してからスレッドへ渡す。
    let params = SETTINGS_WINDOW.with(|cell| {
        cell.borrow().as_ref().map(|win| {
            let provider = win.selected_provider().to_string();
            let model = win.model_value().trim().to_string();
            let base = if provider == "ollama" {
                let b = win.base_url_value().trim().to_string();
                (!b.is_empty()).then_some(b)
            } else {
                None
            };
            // 入力済みキー (空白除去)。保存前でもテストできるよう env で渡す。空なら保存済みを使う。
            let key: String = win
                .key_value()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            (provider, model, base, key)
        })
    });
    let Some((provider, model, base, key)) = params else {
        return;
    };
    if model.is_empty() {
        SETTINGS_WINDOW.with(|cell| {
            if let Some(win) = cell.borrow().as_ref() {
                win.set_status(
                    "⚠️ モデル未指定。『モデル取得』で選ぶか入力してからテストしてください",
                );
            }
        });
        return;
    }
    SETTINGS_WINDOW.with(|cell| {
        if let Some(win) = cell.borrow().as_ref() {
            win.set_status("⏳ AI接続テスト中…（応答を待っています）");
        }
    });
    std::thread::spawn(move || {
        let result = run_ai_test(&provider, &model, base.as_deref(), &key);
        dispatch2::DispatchQueue::main().exec_async(move || {
            SETTINGS_WINDOW.with(|cell| {
                if let Some(win) = cell.borrow().as_ref() {
                    match result {
                        Ok(msg) => win.set_status(&msg),
                        Err(e) => win.set_status(&format!("❌ 接続失敗: {e}")),
                    }
                }
            });
        });
    });
}

/// `nuko ai-test --provider … [--model …] [--base-url …]` を叩く（別スレッドから呼ぶ）。
/// 入力済みキーがあれば対応する env で渡す（`resolve_key` は env を Keychain より優先）。
fn run_ai_test(
    provider: &str,
    model: &str,
    base: Option<&str>,
    key: &str,
) -> std::result::Result<String, String> {
    let nuko = resolve_nuko_binary().ok_or_else(|| "nuko CLI が見つかりません".to_string())?;
    let mut cmd = std::process::Command::new(&nuko);
    cmd.args(["ai-test", "--provider", provider, "--model", model]);
    if let Some(b) = base {
        cmd.args(["--base-url", b]);
    }
    if !key.is_empty() {
        let var = match provider {
            "openrouter" => "OPENROUTER_API_KEY",
            "anthropic" => "ANTHROPIC_API_KEY",
            _ => "OLLAMA_API_KEY",
        };
        cmd.env(var, key);
    }
    let out = cmd.output().map_err(|e| format!("nuko 実行失敗: {e}"))?;
    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok(if s.is_empty() {
            "✅ 接続OK".to_string()
        } else {
            s
        })
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// 設定窓の AI 接続ステータス（🟢/🔴）を更新する。開いた時と🔄更新ボタンから呼ぶ。
///
/// 疎通は `/v1/models`（[`query_models`]）で確認する＝**トークン課金ゼロ**の軽量チェック。
/// SSH トンネルが落ちていれば接続拒否で即 🔴 になる。完全な推論可否は「AI接続テスト」
/// ([`ai_test`]) の方で確認する（こちらは一目で分かる疎通インジケータ）。
///
/// **非同期**: ネットワークを待つ間 IME を固めないよう別スレッド + メインキュー復帰。
pub fn check_ai_status() {
    let params = SETTINGS_WINDOW.with(|cell| {
        cell.borrow().as_ref().map(|win| {
            let provider = win.selected_provider();
            let base = if provider == "ollama" {
                let b = win.base_url_value().trim().to_string();
                (!b.is_empty()).then_some(b)
            } else {
                None
            };
            (provider, base)
        })
    });
    let Some((provider, base)) = params else {
        return;
    };
    SETTINGS_WINDOW.with(|cell| {
        if let Some(win) = cell.borrow().as_ref() {
            win.set_conn_status("接続: ⏳ 確認中…");
        }
    });
    std::thread::spawn(move || {
        let result = query_models(provider, base.as_deref());
        dispatch2::DispatchQueue::main().exec_async(move || {
            SETTINGS_WINDOW.with(|cell| {
                if let Some(win) = cell.borrow().as_ref() {
                    match result {
                        Ok(ids) if !ids.is_empty() => {
                            win.set_conn_status(&format!("接続: 🟢 OK（{}モデル）", ids.len()));
                        }
                        // 到達はできたがモデル0（ollama にまだ pull していない等）。
                        Ok(_) => win.set_conn_status("接続: 🟡 到達OK・モデル0"),
                        Err(e) => {
                            // 長いエラーは短く（先頭 1 行・30 文字）。
                            let short: String =
                                e.lines().next().unwrap_or("").chars().take(30).collect();
                            win.set_conn_status(&format!("接続: 🔴 未接続（{short}）"));
                        }
                    }
                }
            });
        });
    });
}

/// `nuko models <provider> [--base-url <url>]` を叩いてモデル id のリストを得る。
/// `base_override` は ollama のベース URL 欄の値（保存前でも接続確認できるよう上書き）。
fn query_models(
    provider: &str,
    base_override: Option<&str>,
) -> std::result::Result<Vec<String>, String> {
    let nuko = resolve_nuko_binary().ok_or_else(|| "nuko CLI が見つかりません".to_string())?;
    let mut cmd = std::process::Command::new(&nuko);
    cmd.args(["models", provider]);
    if let Some(base) = base_override {
        cmd.args(["--base-url", base]);
    }
    let out = cmd.output().map_err(|e| format!("nuko 実行失敗: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

/// プロバイダ選択が変わった時に「現在のキー」行を更新する (ドロップダウンの action)。
pub fn refresh_key_display() {
    SETTINGS_WINDOW.with(|cell| {
        if let Some(win) = cell.borrow().as_ref() {
            let p = win.selected_provider();
            win.set_current_key(&current_key_line(p));
        }
    });
}

/// API キーを伏せ字にする（先頭 12 + … + 末尾 4 + 文字数）。
///
/// 先頭 12 文字で `sk-ant-api03` / `sk-or-v1-...` の違いが読めるので、
/// どのプロバイダの鍵かを人が目視で判別できる。
fn mask_key_rich(k: &str) -> String {
    let n = k.chars().count();
    if n <= 16 {
        return format!("{} ({n}文字)", "•".repeat(n.min(12)));
    }
    let head: String = k.chars().take(12).collect();
    let tail: String = k.chars().skip(n - 4).collect();
    format!("{head}…{tail} ({n}文字)")
}

/// 鍵の接頭辞からプロバイダを推定する（Anthropic=`sk-ant-` / OpenRouter=`sk-or-`）。
fn detect_provider(k: &str) -> Option<&'static str> {
    if k.starts_with("sk-ant-") {
        Some("anthropic")
    } else if k.starts_with("sk-or-") {
        Some("openrouter")
    } else {
        None
    }
}

/// 両プロバイダの Keychain 保存状態を 1 行にまとめる（設定窓を開いた時に表示）。
///
/// 値は `nuko config show-key`（同梱 CLI）に問い合わせる。nuko-macos は
/// nuko-platform（Keychain アクセス）に依存しないので、CLI 経由で確認する。
fn stored_key_status() -> String {
    let a = query_key_state("anthropic");
    let o = query_key_state("openrouter");
    format!("［anthropic: {a}／openrouter: {o}］")
}

/// `nuko config show-key <provider>` の伏せ字キーを取り出す（未登録なら `None`）。
///
/// CLI 出力 `🔑 anthropic: 保存済み (sk-o…xxxx (29文字))` から
/// `sk-o…xxxx (29文字)` を抜き出す。パイプ出力なので色コードは付かない。
fn query_key_masked(provider: &str) -> Option<String> {
    let nuko = resolve_nuko_binary()?;
    let out = std::process::Command::new(&nuko)
        .args(["config", "show-key", provider])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    let idx = s.find("保存済み")?;
    let rest = s[idx + "保存済み".len()..].trim();
    let rest = rest.strip_prefix('(').unwrap_or(rest);
    let rest = rest.strip_suffix(')').unwrap_or(rest);
    Some(rest.trim().to_string())
}

/// `nuko config show-key <provider>` を叩いて「保存済み」か「未登録」かを返す。
fn query_key_state(provider: &str) -> String {
    let Some(nuko) = resolve_nuko_binary() else {
        return "?".to_string();
    };
    match std::process::Command::new(&nuko)
        .args(["config", "show-key", provider])
        .output()
    {
        Ok(out) if out.status.success() => {
            let s = String::from_utf8_lossy(&out.stdout);
            if s.contains("保存済み") {
                "保存済み".to_string()
            } else {
                "未登録".to_string()
            }
        }
        _ => "?".to_string(),
    }
}

/// 設定ウィンドウを閉じる (activation policy を元に戻して IME を background へ)。
pub fn close_settings(mtm: MainThreadMarker) {
    // 編集モードを持ち越さない (#103)。
    EDITING_ORIGINAL.with(|c| *c.borrow_mut() = None);
    SETTINGS_WINDOW.with(|cell| {
        if let Some(win) = cell.borrow().as_ref() {
            win.close(mtm);
        }
    });
}

thread_local! {
    /// マイ辞書ビューアの「編集」で選択した元エントリ (読み, 表層)。#103。
    /// セットされている間に「辞書に登録」を押すと、元を削除してから新しい値で登録＝置換。
    /// 登録/削除後・ウィンドウクローズ時にクリアする。
    static EDITING_ORIGINAL: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// マイ辞書ウィンドウ (#103): 登録済み全エントリを (読み, 表層) で読み昇順に返す。
pub fn user_dict_entries() -> Vec<(String, String)> {
    with_engine(|engine| {
        let mut rows: Vec<(String, String)> = engine
            .dictionary()
            .user_dictionary()
            .all_entries()
            .into_iter()
            .map(|e| (e.reading, e.surface))
            .collect();
        rows.sort();
        rows
    })
}

/// マイ辞書ウィンドウの「この学習を忘れる」: 誤学習を観察ログから除去して即反映する。
///
/// 読み欄は必須、表層欄は任意 (空なら「その読みの学習を全部忘れる」/ 入れると
/// 「その読み→その表層」だけ忘れる)。観察ログを書き直し → 訂正選好を再抽出して保存 →
/// 稼働エンジンへ再読込するので、CLI `learn forget` と違い **再起動不要で即反映**。
/// 決定論的な除去なので再学習でも戻らない (durable)。
///
/// マイ辞書の「削除」(自分が登録した語を消す) とは別物: こちらは IME が勝手に学習した
/// 誤変換を戻す。BYOK 設定窓から移設 (#103 / 2026-11 ユーザー要望)。
pub fn forget_learning_from_window() {
    DICT_WINDOW.with(|cell| {
        let w = cell.borrow();
        let Some(win) = w.as_ref() else {
            return;
        };
        let reading = win.forget_reading_value();
        let surface = win.forget_surface_value();
        let reading = reading.trim();
        let surface = surface.trim();
        if reading.is_empty() {
            win.set_status(
                "⚠️ 忘れたい『読み』を入力してください（表層は空ならその読みを全部忘れます）",
            );
            return;
        }
        let Some(dir) = nuko_app_support_dir() else {
            win.set_status("⚠️ 学習データの場所を取得できませんでした");
            return;
        };
        let surface_opt = if surface.is_empty() {
            None
        } else {
            Some(surface)
        };

        let log = ObservationLog::new(true, dir.join("observations.jsonl"));
        let Ok(events) = log.read_all() else {
            win.set_status("⚠️ 観察ログの読み込みに失敗しました");
            return;
        };
        let before = events.len();
        let kept = nuko_core::learning::filter_out_reading(&events, reading, surface_opt);
        let obs_removed = before - kept.len();
        // 打ち直しストア (retype.json, opt-in OFF ユーザーの打ち直しはここにしか無い) も忘れる。
        let retype_removed = forget_retype(reading, surface_opt);
        // 手動スコア調整 (manual_score.json, ⌥←→ #228) も忘れて同 path に保存する
        // (でないと次の変換で手動バイアスが残り「忘れたのに効いてる」になる)。
        let manual_removed = with_engine_mut(|engine| {
            let n = engine.forget_manual_score(reading, surface_opt);
            if n > 0 {
                if let Some(path) = manual_score_path() {
                    let _ = engine.save_manual_scores(&path);
                }
            }
            n
        });
        // 文脈つき候補学習 (context_freq.json, #228/A) も忘れる (engine が自動 save)。
        let context_removed =
            with_engine_mut(|engine| engine.forget_context_freq_for(reading, surface_opt));
        let removed = obs_removed + retype_removed + manual_removed + context_removed;
        if removed == 0 {
            win.set_status(&format!(
                "… 読み「{reading}」{}の学習は見つかりませんでした",
                surface_opt.map(|s| format!("→「{s}」")).unwrap_or_default()
            ));
            return;
        }
        // 観察ログ書き直し (削れた時だけ) → 残った観察 ∪ 残った打ち直し から再抽出 → 即反映。
        if obs_removed > 0 {
            if let Err(e) = log.rewrite(&kept) {
                win.set_status(&format!("⚠️ 観察ログの書き直しに失敗: {e}"));
                return;
            }
            // 集計カウント store を無効化する。でないと次の relearn が counts.json から
            // 忘れたはずの読みを復活させる (retype.json を purge するのと同じ理由)。縮んだ
            // 観察ログから次の relearn が全件再構築する (read_from の shrink 検知)。
            let _ = std::fs::remove_file(dir.join("counts.json"));
            let _ = std::fs::remove_file(dir.join("counts.offset"));
        }
        let mut all = kept;
        all.extend(retype_correction_events());
        let store = extract_corrections(&all, MIN_SEEN);
        let _ = store.save(dir.join("corrections.toml"));
        with_engine_mut(|engine| engine.set_corrections(store));

        win.clear_forget_fields();
        win.set_status(&format!(
            "✅ 読み「{reading}」{}の学習を忘れました（観察 {obs_removed} 件・打ち直し {retype_removed} 件・手動調整 {manual_removed} 件・文脈 {context_removed} 件除去・即反映）",
            surface_opt.map(|s| format!("→「{s}」")).unwrap_or_default()
        ));
    });
}

/// ai.toml から (enabled, provider, model, ollama_base_url) を読む (簡易パース)。
///
/// 無い／読めない時は `(false, "", "", "")`。設定ウィンドウを開いた時に
/// 「いま AI学習で使っている provider/model」とドロップダウン初期選択・base_url 欄に使う。
fn read_ai_config() -> (bool, String, String, String) {
    let mut enabled = false;
    let mut provider = String::new();
    let mut model = String::new();
    let mut ollama_base_url = String::new();
    let Some(dir) = nuko_app_support_dir() else {
        return (enabled, provider, model, ollama_base_url);
    };
    let Ok(text) = std::fs::read_to_string(dir.join("ai.toml")) else {
        return (enabled, provider, model, ollama_base_url);
    };
    for line in text.lines() {
        let t = line.trim();
        let Some((key, val)) = t.split_once('=') else {
            continue;
        };
        let val = val.trim().trim_matches('"').trim();
        match key.trim() {
            "enabled" => enabled = val == "true",
            "provider" => provider = val.to_string(),
            "model" => model = val.to_string(),
            "ollama_base_url" => ollama_base_url = val.to_string(),
            _ => {}
        }
    }
    (enabled, provider, model, ollama_base_url)
}

/// 同梱 `nuko config set-key <provider>` を stdin 経由で呼びキーを Keychain に保存する。
fn save_key_via_cli(provider: &str, key: &str) -> std::result::Result<(), String> {
    use std::io::Write;
    let nuko = resolve_nuko_binary().ok_or_else(|| "nuko CLI が見つかりません".to_string())?;
    let mut child = std::process::Command::new(&nuko)
        .args(["config", "set-key", provider])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("nuko 起動失敗: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(key.as_bytes())
            .map_err(|e| format!("stdin 書込失敗: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("nuko 実行失敗: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// ai.toml を書き出す (enabled=true + provider + model + 任意で ollama_base_url)。
///
/// `ollama_base_url` が空でなければ `ollama_base_url = "..."` 行を足す
/// (Ollama を自社サーバー等の別 URL に向けるため。空なら書かず既定 11434 が使われる)。
fn write_ai_toml(provider: &str, model: &str, ollama_base_url: &str) -> std::io::Result<()> {
    let Some(dir) = nuko_app_support_dir() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "app support dir なし",
        ));
    };
    std::fs::create_dir_all(&dir)?;
    let model = if model.is_empty() {
        "claude-sonnet-5-5"
    } else {
        model
    };
    let mut content = format!("enabled = true\nprovider = \"{provider}\"\nmodel = \"{model}\"\n");
    let base = ollama_base_url.trim();
    if !base.is_empty() {
        content.push_str(&format!("ollama_base_url = \"{base}\"\n"));
    }
    std::fs::write(dir.join("ai.toml"), content)
}

/// 学習データの永続化パスを設定する
///
/// 保存先: `~/Library/Application Support/nuko-ime/learning.json`
/// 失敗 (= ホームディレクトリ取得 / load 失敗) は warn のみで起動を続ける。
fn setup_learning_persistence(engine: &mut ConversionEngine) {
    let Ok(home) = std::env::var("HOME") else {
        tracing::warn!("HOME 環境変数が取得できないため学習永続化を無効化");
        return;
    };
    let path = std::path::PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("nuko-ime")
        .join("learning.json");
    if let Err(e) = engine.set_learning_path(&path) {
        tracing::warn!(
            path = %path.display(),
            error = %e,
            "学習データ load 失敗。in-memory のみで継続"
        );
    }
}

/// macOS 上の libakaza モデルディレクトリのデフォルトパス。
///
/// 優先順位:
/// 1. 環境変数 `NUKO_AKAZA_MODEL_DIR` (開発/テスト用)
/// 2. `$HOME/Library/Application Support/nuko-ime/akaza-model/`
///
/// モデル未配置時は `with_libakaza` が内部で警告ログを出して
/// 静的辞書フォールバックする (`ConversionEngine` の契約)。
#[cfg(feature = "akaza")]
fn libakaza_model_dir() -> std::path::PathBuf {
    if let Ok(override_path) = std::env::var("NUKO_AKAZA_MODEL_DIR") {
        return std::path::PathBuf::from(override_path);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    std::path::PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("nuko-ime")
        .join("akaza-model")
}

/// セッションごとの入力状態（IMKInputController インスタンスごとに1つ）
pub struct InputState {
    /// ローマ字→かな変換器
    pub romaji: RomajiConverter,
    /// 現在のかな組み立て文字列
    pub composition: String,
    /// 変換候補（None = 変換モードではない）
    ///
    /// libakaza が動かない場合 (= フォールバック) や、文節別変換が無効な場合に使用。
    pub candidates: Option<CandidateList>,
    /// 文節別変換結果 (Phase 1.3 Step 3, libakaza が利用可能なときのみ)
    ///
    /// 複数文節入力で焦点文節を切り替えながら個別に候補を選べるようにする。
    /// `candidates` と排他的に使う想定 (= どちらか一方が `Some`)。
    pub segmented: Option<SegmentedConversion>,
    /// 変換コンテキスト（学習・文脈用）
    pub context: ConversionContext,
    /// 未確定文字列を表示中かどうか
    pub is_composing: bool,
    /// 日本語入力モード（false = 英数直接入力モード）
    pub japanese_mode: bool,
    /// 直近の activateServer 呼び出し時刻
    ///
    /// macOS のソース切替ショートカット (Ctrl+Space 等) で NukoIME が
    /// 活性化された直後、押下中の Space キーが本 IME に漏れて
    /// inputText: Some(" ") として届くことがある (実観測 2026-06-04)。
    /// 活性化から短時間以内の Space は「ショートカットの漏れ」と判定して
    /// 破棄する目的で記録する。
    pub activated_at: Option<Instant>,
    /// この入力で文節を Shift+←→ で切り直したか。
    ///
    /// `true` のまま確定したら「ユーザーが明示的に直した切り方」とみなし、
    /// 文節位置を学習する ([`learn_segmentation_and_save`])。既定の切り方は学習しない。
    pub segment_resized: bool,
    /// 現在の composition に対して**打った生ローマ字 (ascii)** の連結。
    ///
    /// F9/F10 (全角/半角英数) は「かな」でなく打った ascii を変換するため保持する
    /// (例「howaito」→ ホワイト だが F10 では howaito を出す)。新規入力で積み、
    /// reset で消える。
    pub raw_input: String,
    /// F9/F10 連打の大小文字サイクル段階 (0=小文字 / 1=大文字 / 2=先頭大文字)。
    ///
    /// 同じ英数 F キーを連打すると 3 段で循環する。新しい文字入力が来たら 0 に戻す。
    pub fkey_alnum_stage: u8,
    /// 左確定型ライブ変換 (#229 Stage 2) の **直前打鍵の未確定窓セグメンテーション読み列**。
    ///
    /// `commit_live_prefix` が [`nuko_core::conversion::update_stability`] に渡す、直前打鍵の
    /// 未確定窓セグメンテーション読み列。N打鍵安定ゲート (難所 A) の比較基準。毎打鍵、確定後に
    /// 残った窓の読みで更新する。reset で空に。[`prev_live_stable`](Self::prev_live_stable) と対。
    pub prev_live_readings: Vec<String>,
    /// `prev_live_readings` と同じ並びの **連続安定打鍵数** (各先頭文節が境界を変えず続いた回数)。
    /// [`nuko_core::conversion::update_stability`] が毎打鍵更新し、N 打鍵以上安定した先頭文節だけ
    /// を確定対象にする。確定したぶんは前へシフトして保持。reset で空に。
    pub prev_live_stable: Vec<u32>,
    // 注: 「かな」キー押下時刻は controller 横断で効かせる必要があるため
    // InputState (per-controller ivar) ではなく thread_local `LAST_KANA_PRESS`
    // (このファイル上部) で保持する。落とし穴 #4 (controller 複数生成) 対策。
}

impl InputState {
    pub fn new() -> Self {
        Self {
            romaji: RomajiConverter::new(),
            composition: String::new(),
            candidates: None,
            segmented: None,
            context: ConversionContext::new(),
            is_composing: false,
            japanese_mode: true, // デフォルトは日本語入力モード
            activated_at: None,
            segment_resized: false,
            raw_input: String::new(),
            fkey_alnum_stage: 0,
            prev_live_readings: Vec::new(),
            prev_live_stable: Vec::new(),
        }
    }

    /// 状態をリセット（確定・取消後）
    pub fn reset(&mut self) {
        self.romaji.clear();
        self.composition.clear();
        self.candidates = None;
        self.segmented = None;
        self.is_composing = false;
        self.raw_input.clear();
        self.fkey_alnum_stage = 0;
        self.segment_resized = false;
        self.prev_live_readings.clear();
        self.prev_live_stable.clear();
    }

    /// 変換結果が存在するか (`candidates` か `segmented` のどちらかが Some)
    #[allow(dead_code)] // 将来用 (今は直接 state.candidates / state.segmented を見る)
    #[must_use]
    pub fn has_conversion(&self) -> bool {
        self.candidates.is_some() || self.segmented.is_some()
    }

    /// 表示用テキストを取得（かな組み立て + ローマ字バッファ）
    ///
    /// バッファ "n" の描画ルール:
    /// - composition が既に「ん」で終わっている場合 → バッファを描画しない
    ///   (nn ルールで既にん出力済み。kanna 入力中の "kann" 時点で "かんん" と見せない)
    /// - それ以外 → "n" を "ん" として描画 (単独の "hen" 等で「へん」と見せる)
    ///
    /// 内部バッファは "n" のまま保持されるため、続けて "a" 等が来れば "な" に正しく繋がる。
    pub fn display_text(&self) -> String {
        let mut text = self.composition.clone();
        let buf = self.romaji.buffer();
        if buf == "n" {
            if !text.ends_with('ん') {
                text.push('ん');
            }
        } else {
            text.push_str(buf);
        }
        text
    }
}

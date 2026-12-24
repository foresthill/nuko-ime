//! NukoInputController - IMKInputController サブクラス
//!
//! macOS InputMethodKit と nuko-core を橋渡しするコントローラ。
//! ユーザーのキー入力を受け取り、ローマ字→かな→漢字変換を行う。
//!
//! イベントディスパッチ:
//! - inputText:client: → 文字キー入力（"a", "b", " " 等）
//! - didCommandBySelector:client: → アクションキー（Enter, Escape, 矢印等）

use std::cell::RefCell;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker};
use objc2_app_kit::{
    NSControlStateValueOff, NSControlStateValueOn, NSEvent, NSEventModifierFlags, NSEventType,
    NSMenu, NSMenuItem, NSScreen,
};
use objc2_foundation::{NSArray, NSPoint, NSRange, NSString};
use objc2_input_method_kit::{IMKInputController, IMKServer};
use tracing::{debug, error, info, warn};

use nuko_core::conversion::{Candidate, CandidateList, CandidateSource};
use nuko_core::learning::ObservationEvent;

use crate::commit::{BackspaceAction, CommandAction, SpaceAction};
use crate::state::{
    ensure_custom_panel, with_custom_panel, with_engine, with_engine_mut, with_observation,
    InputState,
};

/// NSNotFound 相当値 (IMK の replacementRange で使用)
/// macOS ヘッダでは NSIntegerMax と定義されている
const NS_NOT_FOUND: usize = isize::MAX as usize;

/// ASCII 句読点・記号を 全角 に変換 (日本語入力モードでの自動変換用)。
///
/// 主に JIS 標準で 全角が一般的なものに絞っている:
/// - 句読点 (, .)
/// - 疑問符・感嘆符 (? !)
/// - 括弧類 (( ) [ ] { })
/// - 中黒・波 (~)
/// - その他よく使う記号 (; : @ # $ % & * + =)
///
/// 含まれないもの (= 半角のままがよく使われる):
/// - 演算子 (- / \ < >)
/// - 引用符 (' " `)
/// - アンダースコア _
/// - パイプ |
/// - キャレット ^
///
/// 戻り値が `None` の場合は変換不要 = romaji buffer か通常入力に流れる。
fn ascii_to_fullwidth_punctuation(c: char) -> Option<&'static str> {
    match c {
        ',' => Some("、"),
        '.' => Some("。"),
        '?' => Some("？"),
        '!' => Some("！"),
        '~' => Some("〜"),
        // 「/」は日本語入力では中黒「・」にする (JIS の ・/め キー相当。他 IME 同様)。
        '/' => Some("・"),
        '(' => Some("（"),
        ')' => Some("）"),
        '[' => Some("「"),
        ']' => Some("」"),
        '{' => Some("『"),
        '}' => Some("』"),
        ';' => Some("；"),
        ':' => Some("："),
        '@' => Some("＠"),
        '#' => Some("＃"),
        '$' => Some("＄"),
        '%' => Some("％"),
        '&' => Some("＆"),
        '*' => Some("＊"),
        '+' => Some("＋"),
        '=' => Some("＝"),
        _ => None,
    }
}

/// 変換候補を持つ句読点キー (`?` `!`)。第 1 要素が既定 (全角)。
///
/// これらは即挿入せず、composition + 候補リストとして seed する。Space で
/// ？/? 等を切替えられ、次入力/Enter で選択中を確定する (既存の候補確定機構に乗る)。
/// 2026-09 ユーザー要望「? がすぐ確定されて変換候補にならない」。
/// 「,」「.」等 (変種が要らない句読点) は従来どおり [`ascii_to_fullwidth_punctuation`] で即挿入。
fn punctuation_variants(c: char) -> Option<&'static [&'static str]> {
    match c {
        '?' => Some(&["？", "?", "⁇", "❓"]),
        '!' => Some(&["！", "!", "‼", "❗"]),
        // 括弧は種類が多いので候補化する (（ ( 「 『 【 …)。2026-09 ユーザー要望
        // 「（）の即確定を直したい」。開き括弧と閉じ括弧で候補を分ける。
        '(' => Some(&["（", "(", "「", "『", "【", "〔"]),
        ')' => Some(&["）", ")", "」", "』", "】", "〕"]),
        '[' => Some(&["「", "[", "【", "『", "〔"]),
        ']' => Some(&["」", "]", "】", "』", "〕"]),
        '{' => Some(&["『", "{", "【", "「"]),
        '}' => Some(&["』", "}", "】", "」"]),
        _ => None,
    }
}

/// デバッグログを有効にするか（プロセス起動後 1 回だけ評価してキャッシュ）。
///
/// - debug ビルド: 有効（smoke-test 用）
/// - release ビルド: **既定で無効**。診断したいときだけ `NUKO_DEBUG_LOG=1` で有効化
///
/// ⚠️ 2026-10: 以前は全ビルドで毎イベント append しており、通常使用中に
/// `/tmp/nuko-ime-debug.log` が無制限に肥大化してディスクを満杯にしていた
/// (実機で確認)。release を既定無効にして日常使用での肥大化を止める。
fn debug_log_enabled() -> bool {
    use std::sync::OnceLock;
    static ENABLED: OnceLock<bool> = OnceLock::new();
    // マーカーファイル `/tmp/nuko-ime-debug.on` があれば release ビルドでもログを
    // 有効化する。IME は macOS が起動する (= シェルの env も NUKO_DEBUG_LOG も届かない)
    // ため、「たまに」系のタイミングバグを **実挙動のままの release+akaza ビルド** で
    // 採取する唯一の手段 (2026-11 の「たまに半角スペース」はこれで根本原因を特定した)。
    // 既定では marker が無いので日常使用では無効 (ディスク肥大化しない)。
    //
    // OnceLock で 1 度だけ評価する (毎 keystroke の stat を避ける) ため、採取時は
    // **marker を IME プロセス起動より前に** 作ること (入力ソース切替で新プロセスが評価)。
    *ENABLED.get_or_init(|| {
        cfg!(debug_assertions)
            || std::env::var_os("NUKO_DEBUG_LOG").is_some()
            || std::path::Path::new("/tmp/nuko-ime-debug.on").exists()
    })
}

/// デバッグログをファイルに書き出し（IMEプロセスのstdoutは見えないため）。
/// 無効時は即 return するので release の日常使用ではゼロコスト。
fn debug_log(msg: &str) {
    use std::io::Write;

    if !debug_log_enabled() {
        return;
    }

    let path = std::path::Path::new("/tmp/nuko-ime-debug.log");

    // 無制限成長の防止: 5 MiB を超えたら切り詰める (append 前に確認)。
    const MAX_BYTES: u64 = 5 * 1024 * 1024;
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() > MAX_BYTES {
            let _ = std::fs::File::create(path); // truncate
        }
    }

    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let _ = writeln!(f, "[{now}] {msg}");
    }
}

// --- Ivars ---

/// スコア編集モード (#228, ⇧↑) の作業状態。候補パネルで、選んでいる候補の点数を
/// **数値で直接**指定するためのモーダル副状態。有効な間は handleEvent が
/// 数字 / Enter / Esc / Backspace を横取りして composition へ流さない。
///
/// `reading` / `surface` / `seg_plan` は入室時に確定 (= `manual_score_target` が返すもの)。
/// `buffer` は打鍵中の数値 (先頭 `-` 可)。
///
/// **絶対指定の意味づけ**: ユーザーが打つ数値は「その候補の“実効スコア”をいくつにするか」。
/// `effective` = 入室時点のその候補の表示スコア (例 500335、プロンプトで「現在 Npt」と見せる)。
/// `base` = `effective - 現在の手動バイアス` (= 手動を除いた素点)。確定時は
/// `手動バイアス = 打った値 - base` を `set_manual_score` で置くので、実効スコアが打った値になる。
/// 「現在 0pt」と出て 500335 と矛盾する問題 (2026-11 メンテナ) を、現在値=実効スコア表示で解消。
struct ScoreEditState {
    reading: String,
    surface: String,
    /// `Some((全文読み, focus))` = segmented / `None` = flat。再変換先の選択に使う。
    seg_plan: Option<(String, usize)>,
    buffer: String,
    /// 入室時点のその候補の実効スコア (プロンプト「現在 Npt」表示用)。
    effective: i32,
    /// 手動バイアスを除いた素点 (= effective - 現在バイアス)。確定時の目標計算に使う。
    base: i32,
}

/// 手動スコア調整の対象。`(nudge のキー読み, 選択表層, segmented plan)` で、plan は
/// `Some((全文読み, focus))` が segmented、`None` が flat。⌥←→ (nudge) と ⇧↑ (編集モード) 共通。
type ManualScoreTarget = (String, String, Option<(String, usize)>);

pub struct NukoControllerIvars {
    state: RefCell<InputState>,
    /// スコア編集モードの状態 (非 `None` の間だけ有効)。
    score_edit: RefCell<Option<ScoreEditState>>,
}

impl Default for NukoControllerIvars {
    fn default() -> Self {
        Self {
            state: RefCell::new(InputState::new()),
            score_edit: RefCell::new(None),
        }
    }
}

// --- Class Definition ---

define_class!(
    // IMKInputController を継承
    #[unsafe(super(IMKInputController))]
    #[name = "NukoInputController"]
    #[ivars = NukoControllerIvars]
    pub struct NukoInputController;

    unsafe impl NSObjectProtocol for NukoInputController {}

    impl NukoInputController {
        /// IMKServer から呼ばれる初期化メソッド
        /// これをオーバーライドしないと ivars が未初期化でクラッシュする
        #[unsafe(method_id(initWithServer:delegate:client:))]
        fn init_with_server(
            this: Allocated<Self>,
            server: Option<&IMKServer>,
            delegate: Option<&AnyObject>,
            client: Option<&AnyObject>,
        ) -> Option<Retained<Self>> {
            debug_log("initWithServer:delegate:client: called");
            // ivars を先にセットして Allocated → PartialInit に変換
            let this = this.set_ivars(NukoControllerIvars::default());
            // super の init を呼ぶ
            let this: Option<Retained<Self>> = unsafe {
                msg_send![super(this), initWithServer: server, delegate: delegate, client: client]
            };
            if this.is_some() {
                debug_log("initWithServer succeeded, ivars initialized");
                // 自前候補ウィンドウ singleton を初期化 (まだ未生成なら 1 度だけ)。
                let mtm = MainThreadMarker::new()
                    .expect("initWithServer must run on the main thread");
                ensure_custom_panel(mtm);
            } else {
                debug_log("initWithServer returned nil!");
            }
            this
        }

        /// 方式3: 生 NSEvent を直接受け取る (keyCode/修飾キーが取れる)。
        ///
        /// 方式1 (`inputText:` + `didCommandBySelector:`) から全面移行した。混在は
        /// 落とし穴 #9 なので両者は実装しない。F キー等の keyCode 判別のために方式3 が必要。
        #[unsafe(method(handleEvent:client:))]
        fn handle_event(&self, event: Option<&NSEvent>, sender: Option<&AnyObject>) -> Bool {
            self._handle_event_impl(event, sender)
        }

        // ★ `recognizedEvents:` は **登録しない**。
        //    objc2 の `#[unsafe(method(recognizedEvents:))] -> usize` を登録すると、
        //    IMK がクライアント接続時 (activateServer より前) にクラッシュし、
        //    デバッグログにも .ips にも何も残らず「何も打てない」症状になる
        //    (2026-10 実機で切り分け: 外したら activateServer→handleEvent が発火)。
        //    recognizedEvents を省くと IMK の既定が使われ、KeyDown は handleEvent に届く
        //    (実機確認済)。将来 FlagsChanged 等が必要になったら、正しい objc2 シグネチャを
        //    精査してから再登録すること。

        /// 候補リストを返す
        #[unsafe(method_id(candidates:))]
        fn candidates_for_sender(
            &self,
            _sender: Option<&AnyObject>,
        ) -> Option<Retained<NSArray>> {
            self._candidates_impl()
        }

        /// 入力メソッドがアクティブになった
        #[unsafe(method(activateServer:))]
        fn activate_server(&self, _sender: Option<&AnyObject>) {
            debug_log("=== NukoIME activateServer called ===");
            info!("NukoIME activated");
            // ソース切替ショートカットの Space キーが活性化直後に
            // inputText として漏れることがあるため、活性化時刻を記録して
            // input_text 側で短時間以内の Space を判定可能にする
            self.ivars().state.borrow_mut().activated_at =
                Some(std::time::Instant::now());
        }

        /// 入力メソッドが非アクティブになった
        #[unsafe(method(deactivateServer:))]
        fn deactivate_server(&self, sender: Option<&AnyObject>) {
            debug_log("=== NukoIME deactivateServer called ===");
            info!("NukoIME deactivated");
            let is_composing = self.ivars().state.borrow().is_composing;
            if is_composing {
                if let Some(client) = sender {
                    self.do_commit(client);
                }
            }
        }

        /// 組み立て中テキストを確定するよう要求された
        #[unsafe(method(commitComposition:))]
        fn commit_composition(&self, sender: Option<&AnyObject>) {
            let is_composing = self.ivars().state.borrow().is_composing;
            if is_composing {
                if let Some(client) = sender {
                    self.do_commit(client);
                }
            }
        }

        /// 入力モード変更 (英数 ↔ かな) を受け取る。
        ///
        /// 「かな」キーで Japanese(かな) モードへ切替わる直後、Space が inputText: に
        /// 漏れて **半角スペースが入る** 問題があった。元は handleEvent: で keyCode 104
        /// を検知して `kana_pressed_at` に記録していたが、handleEvent: は PR #60 で
        /// 撤去 (方式3禁止) され、以降 `kana_pressed_at` は死んでいた (かなガード不発)。
        /// ここでモード変更を捉え直して記録し、直後の漏れ Space を握り潰す。
        /// `setValue:forTag:` は IMKInputController に実装があるので super 呼び出しは安全。
        #[unsafe(method(setValue:forTag:client:))]
        fn set_value_for_tag(
            &self,
            value: Option<&AnyObject>,
            tag: std::os::raw::c_long,
            sender: Option<&AnyObject>,
        ) {
            if let Some(s) = value.and_then(|v| v.downcast_ref::<NSString>()) {
                let mode = s.to_string();
                debug_log(&format!("setValue:forTag: mode='{mode}' tag={tag}"));
                if mode.contains("Japanese") {
                    // かな (Japanese) へ切替 → 直後の漏れ Space に備える。
                    // 落とし穴 #4 (controller 複数生成) 対策で thread_local に記録する。
                    crate::state::note_kana_press();
                    self.ivars().state.borrow_mut().japanese_mode = true;
                } else if mode.contains("Roman") {
                    self.ivars().state.borrow_mut().japanese_mode = false;
                }
            }
            // 既定動作 (モード値の保存) を保つため super を呼ぶ
            unsafe {
                let _: () = msg_send![super(self), setValue: value, forTag: tag, client: sender];
            }
        }

        /// 入力ソースメニュー (メニューバー右上の入力メニュー) に出す独自メニュー。
        ///
        /// IMK はメニュー描画のたびにこれを呼ぶ (状態を反映して都度組み立て可能)。
        /// 各項目の action セレクタは、選択時に IMK が現在の controller へ配送する
        /// (Apple 一次ソース `IMKInputController.h`: メニュー項目に action を持たせる方式)。
        #[unsafe(method_id(menu))]
        fn menu(&self) -> Option<Retained<NSMenu>> {
            self._build_menu()
        }

        /// メニュー項目「学習を今すぐ研ぎ直す」のアクション。
        #[unsafe(method(nukoRelearn:))]
        fn nuko_relearn(&self, _sender: Option<&AnyObject>) {
            self._nuko_relearn_impl();
        }

        /// メニュー項目「🤖 AIで学習を研ぎ直す（BYOK）」のアクション。
        #[unsafe(method(nukoDreamAI:))]
        fn nuko_dream_ai(&self, _sender: Option<&AnyObject>) {
            self._dream_ai_impl();
        }

        /// メニュー項目「⚙️ BYOK 設定…」のアクション (設定ウィンドウを開く)。
        #[unsafe(method(nukoOpenSettings:))]
        fn nuko_open_settings(&self, _sender: Option<&AnyObject>) {
            self._open_settings_impl();
        }

        /// メニュー項目「📝「<読み>」を単語登録…」のアクション。
        ///
        /// メニュー構築時に退避しておいた現在の読みを取り出し、**マイ辞書ウィンドウ**を
        /// 読み事前入力・表層欄フォーカスで開く (#103 再設計で設定窓から独立)。
        #[unsafe(method(nukoRegisterCurrentReading:))]
        fn nuko_register_current_reading(&self, _sender: Option<&AnyObject>) {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            match crate::state::take_pending_reg_reading() {
                Some(reading) => crate::state::show_dict_window_with_reading(mtm, &reading),
                None => crate::state::show_dict_window(mtm),
            }
        }

        /// メニュー項目「📚 マイ辞書（単語の登録・一覧）…」のアクション。
        #[unsafe(method(nukoOpenDict:))]
        fn nuko_open_dict(&self, _sender: Option<&AnyObject>) {
            if let Some(mtm) = MainThreadMarker::new() {
                crate::state::show_dict_window(mtm);
            }
        }

        /// 設定ウィンドウ「BYOK を保存」ボタンのアクション。
        #[unsafe(method(nukoSaveSettings:))]
        fn nuko_save_settings(&self, _sender: Option<&AnyObject>) {
            crate::state::save_settings();
        }

        /// マイ辞書ウィンドウ「辞書に追加 / 更新」ボタンのアクション (#103)。
        #[unsafe(method(nukoAddDictEntry:))]
        fn nuko_add_dict_entry(&self, _sender: Option<&AnyObject>) {
            crate::state::dict_add_from_window();
        }

        /// 設定ウィンドウ「閉じる」ボタンのアクション (policy を戻して background へ)。
        #[unsafe(method(nukoCloseSettings:))]
        fn nuko_close_settings(&self, _sender: Option<&AnyObject>) {
            if let Some(mtm) = MainThreadMarker::new() {
                crate::state::close_settings(mtm);
            }
        }

        /// メニュー項目「学習状況を見る…」のアクション。
        #[unsafe(method(nukoShowLearning:))]
        fn nuko_show_learning(&self, _sender: Option<&AnyObject>) {
            self._show_learning_impl();
        }

        /// メニュー項目「📊 AI ログを見る…」のアクション。
        #[unsafe(method(nukoShowAiLog:))]
        fn nuko_show_ai_log(&self, _sender: Option<&AnyObject>) {
            self._present_learning(&crate::state::ai_log_text());
        }

        /// メニュー項目「🧠 dreaming の履歴を見る…」のアクション。
        #[unsafe(method(nukoShowDreamHistory:))]
        fn nuko_show_dream_history(&self, _sender: Option<&AnyObject>) {
            self._present_learning(&crate::state::dreaming_history_text());
        }

        /// メニュー項目「単語登録:…」のアクション。
        #[unsafe(method(nukoRegisterWord:))]
        fn nuko_register_word(&self, _sender: Option<&AnyObject>) {
            self._register_word_impl();
        }

        /// メニュー項目「ぬこIME について…」のアクション。
        #[unsafe(method(nukoAbout:))]
        fn nuko_about(&self, _sender: Option<&AnyObject>) {
            self._about_impl();
        }

        /// メニュー項目「🔄 アップデートを確認…」のアクション。
        #[unsafe(method(nukoCheckUpdate:))]
        fn nuko_check_update(&self, _sender: Option<&AnyObject>) {
            if let Some(mtm) = MainThreadMarker::new() {
                crate::state::check_update_from_menu(mtm);
            }
        }

        /// メニュー項目「旧字体モード」のアクション (ON/OFF トグル)。
        #[unsafe(method(nukoToggleKyujitai:))]
        fn nuko_toggle_kyujitai(&self, _sender: Option<&AnyObject>) {
            self._toggle_kyujitai_impl();
        }

        /// メニュー項目「候補にスコアを表示」のアクション (ON/OFF トグル)。
        #[unsafe(method(nukoToggleScoreVisible:))]
        fn nuko_toggle_score_visible(&self, _sender: Option<&AnyObject>) {
            self._toggle_score_visible_impl();
        }

        /// メニュー項目「候補に出所を表示」のアクション (ON/OFF トグル)。
        #[unsafe(method(nukoToggleSourceBadge:))]
        fn nuko_toggle_source_badge(&self, _sender: Option<&AnyObject>) {
            self._toggle_source_badge_impl();
        }

        /// メニュー項目「平仮名ライブ変換」のアクション (ON/OFF トグル, #229)。
        #[unsafe(method(nukoToggleLiveConversion:))]
        fn nuko_toggle_live_conversion(&self, _sender: Option<&AnyObject>) {
            self._toggle_live_conversion_impl();
        }

        /// 学習モード「王冠（既定・上限あり）」を選ぶ。
        #[unsafe(method(nukoSetModeCrown:))]
        fn nuko_set_mode_crown(&self, _sender: Option<&AnyObject>) {
            crate::state::set_learning_mode(nuko_core::learning::LearningStrength::Crown);
        }

        /// 学習モード「累積（従来・集合知として上がる）」を選ぶ。
        #[unsafe(method(nukoSetModeAccumulate:))]
        fn nuko_set_mode_accumulate(&self, _sender: Option<&AnyObject>) {
            crate::state::set_learning_mode(nuko_core::learning::LearningStrength::Strong);
        }

        /// 学習モード「頻度のみ（確定で上げない）」を選ぶ。
        #[unsafe(method(nukoSetModeFrequencyOnly:))]
        fn nuko_set_mode_frequency_only(&self, _sender: Option<&AnyObject>) {
            crate::state::set_learning_mode(nuko_core::learning::LearningStrength::Weak);
        }

        /// ⌥←→ の刻み「小」(微調整) を選ぶ。
        #[unsafe(method(nukoSetScoreStepSmall:))]
        fn nuko_set_score_step_small(&self, _sender: Option<&AnyObject>) {
            crate::state::set_manual_score_step(nuko_core::learning::MANUAL_SCORE_STEP_SMALL);
        }

        /// ⌥←→ の刻み「中」を選ぶ。
        #[unsafe(method(nukoSetScoreStepMedium:))]
        fn nuko_set_score_step_medium(&self, _sender: Option<&AnyObject>) {
            crate::state::set_manual_score_step(nuko_core::learning::MANUAL_SCORE_STEP_MEDIUM);
        }

        /// ⌥←→ の刻み「大」(既定) を選ぶ。
        #[unsafe(method(nukoSetScoreStepLarge:))]
        fn nuko_set_score_step_large(&self, _sender: Option<&AnyObject>) {
            crate::state::set_manual_score_step(nuko_core::learning::MANUAL_SCORE_STEP_LARGE);
        }

        /// ⌥←→ の刻み「特大」(1〜数回で全帯を越える) を選ぶ。
        #[unsafe(method(nukoSetScoreStepHuge:))]
        fn nuko_set_score_step_huge(&self, _sender: Option<&AnyObject>) {
            crate::state::set_manual_score_step(nuko_core::learning::MANUAL_SCORE_STEP_HUGE);
        }

        // 注意: 本 IME は **方式3 (handleEvent:) 単独**。方式1 (inputText:/
        // didCommandBySelector:) は実装しない。3 方式は排他で、混在は落とし穴 #9
        // (打てない/クラッシュ, PR #51/#52)。方式3 一本化は keyCode/修飾キーを得るため
        // (F キー等)。移行の経緯は docs/spikes/method3-migration-plan.md。
    }
);

// --- メソッド実装 ---

/// 確定時の学習の意図 (Enter の修飾キーで決まる)。`do_commit_with_intent` が分岐する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitIntent {
    /// 通常 Enter: モード設定どおりに確定・学習。
    Normal,
    /// Shift+Enter: 確定しつつ「教える」(選んだ候補をモード無視で絶対1位へ)。
    Teach,
}

impl NukoInputController {
    /// 入力ソースメニューを構築する (現状は「学習を今すぐ研ぎ直す」の 1 項目)。
    ///
    /// 今後ここに「単語登録…」「学習状況を見る」「観察ログ ON/OFF」等を足していく。
    fn _build_menu(&self) -> Option<Retained<NSMenu>> {
        let mtm = MainThreadMarker::new()?;
        let menu = NSMenu::new(mtm);
        let empty = NSString::from_str("");
        // action のみ設定し target は nil。IMK が選択時に本 controller の
        // セレクタを呼ぶ (IMKInputController.h の menu 方式)。
        //
        // Phase 1 (ESET 風メニューの骨格): ①状態ヘッダ → ②学習セクション → ③情報
        // の 3 セクションに区切る。旧字体トグル / BYOK 設定 / AI dreaming 実行は
        // backend (辞書 / Keychain+設定窓 / CLI 連携) が整う Phase 2-3 で "動く項目"
        // として足す (動かない項目は置かない)。

        // ── ① 状態ヘッダ (無効化 = グレー表示。クリック不可の情報行) ──
        // 選好数は稼働エンジンのメモリ内ストアから取る (corrections.toml の毎回ロードを避ける)。
        // 観察件数は menu_status_line 内で thread_local 観察ログのキャッシュから取る。
        // = メニュー組み立てでファイル I/O をしない (「固まる」の主因を除去、2026-12-24)。
        let prefs = with_engine(|e| e.corrections_len());
        let status = NSString::from_str(&crate::state::menu_status_line(prefs));
        unsafe {
            let header = menu.addItemWithTitle_action_keyEquivalent(&status, None, &empty);
            header.setEnabled(false);
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        }

        // ── ② 学習セクション ──
        // 単語登録は **常に表示** する (発見性)。直近 2 件の確定履歴から
        // 「1つ前の読み → 直前の語」を提案する。未確定の composition に依存しない
        // ので、メニューを開いた瞬間に確定が走っても壊れない。
        // 例: こまや→駒屋(違う) → こまたに→駒谷(正解) の後に「単語登録:こまや→駒谷」。
        // 入力中の読みがあれば「この読みで単語登録」を出す (発見性 + 読み事前入力)。
        // メニュー項目クリック時には composition が確定済みで消えるため、今の読みを
        // ここ (メニュー構築時) で退避しておき、クリック時に取り出して事前入力する。
        let comp_reading = self.ivars().state.borrow().composition.clone();
        crate::state::set_pending_reg_reading(if comp_reading.is_empty() {
            None
        } else {
            Some(comp_reading.clone())
        });
        let comp_reg_ns = (!comp_reading.is_empty())
            .then(|| NSString::from_str(&format!("📝「{comp_reading}」を単語登録…")));

        let reg = crate::state::registration_candidate();
        let reg_title = match &reg {
            Some((reading, surface)) => format!("単語登録:「{reading}」→「{surface}」"),
            None => "単語登録…（使い方を表示）".to_string(),
        };
        let reg_ns = NSString::from_str(&reg_title);
        let dict_ns = NSString::from_str("📚 マイ辞書（単語の登録・一覧）…");
        let show = NSString::from_str("学習状況を見る…");
        let relearn = NSString::from_str("学習を今すぐ研ぎ直す");
        let dream_ai = NSString::from_str("🤖 AIで学習を研ぎ直す（BYOK）");
        let settings = NSString::from_str("⚙️ BYOK 設定…（APIキー/モデル）");
        let ai_log = NSString::from_str("📊 AI ログを見る…（コスト/送受信）");
        let dream_log = NSString::from_str("🧠 dreaming の履歴を見る…（学習の変化）");
        unsafe {
            // 入力中の読みがあるときだけ「📝「<読み>」を単語登録…」を先頭に出す。
            if let Some(ref t) = comp_reg_ns {
                let _ = menu.addItemWithTitle_action_keyEquivalent(
                    t,
                    Some(sel!(nukoRegisterCurrentReading:)),
                    &empty,
                );
            }
            let _ = menu.addItemWithTitle_action_keyEquivalent(
                &reg_ns,
                Some(sel!(nukoRegisterWord:)),
                &empty,
            );
            // マイ辞書ウィンドウ (登録一覧＋追加/編集/削除。BYOK とは独立 #103)。
            let _ = menu.addItemWithTitle_action_keyEquivalent(
                &dict_ns,
                Some(sel!(nukoOpenDict:)),
                &empty,
            );
            let _ = menu.addItemWithTitle_action_keyEquivalent(
                &show,
                Some(sel!(nukoShowLearning:)),
                &empty,
            );
            let _ = menu.addItemWithTitle_action_keyEquivalent(
                &relearn,
                Some(sel!(nukoRelearn:)),
                &empty,
            );
            // AI dreaming (BYOK): 同梱 nuko dream --apply を実行して学習を研ぎ直す。
            let _ = menu.addItemWithTitle_action_keyEquivalent(
                &dream_ai,
                Some(sel!(nukoDreamAI:)),
                &empty,
            );
            // BYOK 設定ウィンドウ (API キー → Keychain、model → ai.toml)。
            let _ = menu.addItemWithTitle_action_keyEquivalent(
                &settings,
                Some(sel!(nukoOpenSettings:)),
                &empty,
            );
            // AI ログ (BYOK 呼び出しの送受信/トークン/コスト)。
            let _ = menu.addItemWithTitle_action_keyEquivalent(
                &ai_log,
                Some(sel!(nukoShowAiLog:)),
                &empty,
            );
            // dreaming 実行履歴 (いつ・何がどう学習へ反映されたか。#183 透明性)。
            let _ = menu.addItemWithTitle_action_keyEquivalent(
                &dream_log,
                Some(sel!(nukoShowDreamHistory:)),
                &empty,
            );
        }

        // ── ③ 変換設定セクション ──
        unsafe {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            let kyu = NSString::from_str("旧字体モード（國/體/學…）");
            let kyu_item = menu.addItemWithTitle_action_keyEquivalent(
                &kyu,
                Some(sel!(nukoToggleKyujitai:)),
                &empty,
            );
            kyu_item.setState(if crate::state::kyujitai_enabled() {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });

            // 候補にスコアを表示 (= --explain のパネル版, #183 スコア透明化)
            let score = NSString::from_str("候補にスコアを表示");
            let score_item = menu.addItemWithTitle_action_keyEquivalent(
                &score,
                Some(sel!(nukoToggleScoreVisible:)),
                &empty,
            );
            score_item.setState(if crate::state::candidate_score_visible() {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });

            // 出所バッジ表示トグル (既定 OFF): 候補に「学習/個人」の印を淡色で添える。
            let badge = NSString::from_str("候補に出所を表示（学習/個人）");
            let badge_item = menu.addItemWithTitle_action_keyEquivalent(
                &badge,
                Some(sel!(nukoToggleSourceBadge:)),
                &empty,
            );
            badge_item.setState(if crate::state::candidate_source_badge_enabled() {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });

            // 平仮名ライブ変換 (#229, 既定 OFF): 打鍵中に推測漢字を inline 表示する。
            let live = NSString::from_str("平仮名ライブ変換（打鍵中に推測を表示）");
            let live_item = menu.addItemWithTitle_action_keyEquivalent(
                &live,
                Some(sel!(nukoToggleLiveConversion:)),
                &empty,
            );
            live_item.setState(if crate::state::live_conversion_enabled() {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });

            // 学習モード選択 (王冠=既定 / 累積=集合知/従来 / 頻度のみ)。
            // 設計・系譜は docs/LEARNING_ARCHITECTURE.md §追い越しの暴走→王冠モデル。
            use nuko_core::learning::LearningStrength;
            let mode = crate::state::learning_mode();
            let on = |b: bool| {
                if b {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                }
            };
            let submenu = NSMenu::new(mtm);

            let crown = NSString::from_str("王冠（既定・確定で一発1位・暴走なし）");
            let crown_item = submenu.addItemWithTitle_action_keyEquivalent(
                &crown,
                Some(sel!(nukoSetModeCrown:)),
                &empty,
            );
            crown_item.setState(on(mode == LearningStrength::Crown));

            let accum = NSString::from_str("累積（集合知として上がる・従来）");
            let accum_item = submenu.addItemWithTitle_action_keyEquivalent(
                &accum,
                Some(sel!(nukoSetModeAccumulate:)),
                &empty,
            );
            accum_item.setState(on(mode == LearningStrength::Strong));

            let freq = NSString::from_str("頻度のみ（確定で上げない）");
            let freq_item = submenu.addItemWithTitle_action_keyEquivalent(
                &freq,
                Some(sel!(nukoSetModeFrequencyOnly:)),
                &empty,
            );
            freq_item.setState(on(mode == LearningStrength::Weak));

            let mode_title = NSString::from_str("学習モード（確定で上げる強さ）");
            let mode_parent = menu.addItemWithTitle_action_keyEquivalent(&mode_title, None, &empty);
            mode_parent.setSubmenu(Some(&submenu));

            // ⌥←→ の刻み選択 (1 回でどれだけ動くか)。押しっぱなし=キーリピートで蓄積。
            use nuko_core::learning::{
                MANUAL_SCORE_STEP_HUGE, MANUAL_SCORE_STEP_LARGE, MANUAL_SCORE_STEP_MEDIUM,
                MANUAL_SCORE_STEP_SMALL,
            };
            let step = crate::state::manual_score_step();
            let step_menu = NSMenu::new(mtm);

            let s_small = NSString::from_str("小（微調整）");
            let i_small = step_menu.addItemWithTitle_action_keyEquivalent(
                &s_small,
                Some(sel!(nukoSetScoreStepSmall:)),
                &empty,
            );
            i_small.setState(on(step == MANUAL_SCORE_STEP_SMALL));

            let s_medium = NSString::from_str("中");
            let i_medium = step_menu.addItemWithTitle_action_keyEquivalent(
                &s_medium,
                Some(sel!(nukoSetScoreStepMedium:)),
                &empty,
            );
            i_medium.setState(on(step == MANUAL_SCORE_STEP_MEDIUM));

            let s_large = NSString::from_str("大（既定）");
            let i_large = step_menu.addItemWithTitle_action_keyEquivalent(
                &s_large,
                Some(sel!(nukoSetScoreStepLarge:)),
                &empty,
            );
            i_large.setState(on(step == MANUAL_SCORE_STEP_LARGE));

            let s_huge = NSString::from_str("特大（一気に最上位/最下位）");
            let i_huge = step_menu.addItemWithTitle_action_keyEquivalent(
                &s_huge,
                Some(sel!(nukoSetScoreStepHuge:)),
                &empty,
            );
            i_huge.setState(on(step == MANUAL_SCORE_STEP_HUGE));

            let step_title = NSString::from_str("スコア調整の刻み（⌥←→ 1回の大きさ）");
            let step_parent = menu.addItemWithTitle_action_keyEquivalent(&step_title, None, &empty);
            step_parent.setSubmenu(Some(&step_menu));
        }

        // ── ④ 情報セクション ──
        unsafe {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            let update_item = NSString::from_str("🔄 アップデートを確認…");
            let _ = menu.addItemWithTitle_action_keyEquivalent(
                &update_item,
                Some(sel!(nukoCheckUpdate:)),
                &empty,
            );
            let about = NSString::from_str("ぬこIME について…");
            let _ =
                menu.addItemWithTitle_action_keyEquivalent(&about, Some(sel!(nukoAbout:)), &empty);
        }
        Some(menu)
    }

    /// メニューからのライブ再学習を実行し、結果をパネルに表示する。
    fn _nuko_relearn_impl(&self) {
        let text = match crate::state::relearn_now() {
            Ok(n) => {
                debug_log(&format!("menu: relearn 完了 ({n} 選好を適用)"));
                info!(count = n, "メニューから学習を研ぎ直しました");
                format!(
                    "✅ 学習を研ぎ直しました（{n} 選好を反映）\n\n{}",
                    crate::state::learning_status_text()
                )
            }
            Err(e) => {
                debug_log(&format!("menu: relearn 失敗: {e}"));
                warn!(error = %e, "メニューからの relearn に失敗");
                format!("⚠️ 再学習に失敗しました: {e}")
            }
        };
        self._present_learning(&text);
    }

    /// メニュー「🤖 AIで学習を研ぎ直す（BYOK）」: 同梱 `nuko dream --apply` を **非同期** 実行する。
    ///
    /// 即「実行中」をパネルに出し、subprocess はバックグラウンドで走る (入力を止めない)。
    /// 完了後にメインスレッドへ戻ってパネルを結果で更新する ([`crate::state::start_ai_dreaming_async`])。
    fn _dream_ai_impl(&self) {
        info!("メニューから AI dreaming を実行 (非同期)");
        if let Some(mtm) = MainThreadMarker::new() {
            crate::state::start_ai_dreaming_async(mtm);
        }
    }

    /// メニュー「⚙️ BYOK 設定…」: 設定ウィンドウを前面に出す。
    ///
    /// 「保存」ボタンの target は本 controller (`nukoSaveSettings:`)。
    fn _open_settings_impl(&self) {
        if let Some(mtm) = MainThreadMarker::new() {
            crate::state::show_settings(mtm);
        }
    }

    /// メニュー「学習状況を見る…」: 現在の学習状況をパネル表示する。
    fn _show_learning_impl(&self) {
        self._present_learning(&crate::state::learning_status_text());
    }

    /// メニュー「ぬこIME について…」: バージョン等をパネル表示する。
    fn _about_impl(&self) {
        let text = format!(
            concat!(
                "🐈 ぬこIME v{}\n\n",
                "日本人の、日本人による、日本人のためのIME\n",
                "変換エンジン: libakaza + 静的辞書 + 個人頻度学習\n\n",
                "GitHub: https://github.com/foresthill/nuko-ime\n",
                "ライセンス: Apache-2.0 OR MIT",
            ),
            env!("CARGO_PKG_VERSION")
        );
        self._present_learning(&text);
    }

    /// メニュー「旧字体モード」: ON/OFF をトグルして結果をパネル表示する。
    fn _toggle_kyujitai_impl(&self) {
        let on = crate::state::toggle_kyujitai();
        let text = if on {
            concat!(
                "✅ 旧字体モード: ON\n\n",
                "候補に旧字体版 (國/體/學/禮…) を追加します。\n",
                "例: こくご → 国語 … 國語 も候補に。\n\n",
                "※ 既定の新字体はそのまま 1 位 (旧字体は下位に出ます)。\n",
                "※ 和多志 等の当て字は個人の単語登録でどうぞ。",
            )
            .to_string()
        } else {
            "⬜️ 旧字体モード: OFF\n\n新字体のみを候補にします。".to_string()
        };
        self._present_learning(&text);
    }

    /// メニュー「候補にスコアを表示」: ON/OFF をトグルして結果をパネル表示する。
    ///
    /// ON のとき候補パネルの各行に libakaza/学習の score を併記する
    /// (= `--explain` のパネル版、#183 スコア透明化)。表示専用で変換結果は変えない。
    fn _toggle_score_visible_impl(&self) {
        let on = crate::state::toggle_candidate_score_visible();
        let text = if on {
            concat!(
                "✅ 候補にスコアを表示: ON\n\n",
                "候補パネルの各行に score を併記します (例: 私  93581)。\n",
                "値が大きいほど優先 = なぜその順かが見えます (--explain のパネル版)。\n\n",
                "※ 表示専用。変換結果・順位は変わりません。\n",
                "※ 次に変換したときから反映されます。",
            )
            .to_string()
        } else {
            "⬜️ 候補にスコアを表示: OFF\n\n候補は表層のみ表示します。".to_string()
        };
        self._present_learning(&text);
    }

    /// メニュー「候補に出所を表示」: ON/OFF をトグルして結果をパネル表示する。
    ///
    /// 変換結果そのものは一切変えない (描画だけ)。次に候補ウィンドウが開いたときから反映。
    fn _toggle_source_badge_impl(&self) {
        let on = crate::state::toggle_candidate_source_badge();
        let text = if on {
            concat!(
                "✅ 候補に出所を表示: ON\n\n",
                "自分の履歴/登録から出た候補に淡色の印を添えます。\n",
                "  学習 … 過去に自分が選んだ (頻度学習)\n",
                "  個人 … 単語登録・訂正で自分が決めた\n",
                "  (無印) … エンジン既定の候補\n\n",
                "※ 変換結果そのものは変わりません。何度も選ぶと「学習」印の\n",
                "　候補が上位に上がっていくのが見えます。",
            )
            .to_string()
        } else {
            "⬜️ 候補に出所を表示: OFF\n\n印を付けずに候補だけを表示します。".to_string()
        };
        self._present_learning(&text);
    }

    /// メニュー「平仮名ライブ変換」: ON/OFF をトグルして結果をパネル表示する (#229)。
    ///
    /// ON のとき、打鍵中 (Space 前) の未確定表示を平仮名でなく推測漢字にする。
    /// 変換結果・学習・順位には影響せず、表示 (marked text) だけを変える opt-in 機能。
    fn _toggle_live_conversion_impl(&self) {
        let on = crate::state::toggle_live_conversion();
        let text = if on {
            concat!(
                "✅ 平仮名ライブ変換: ON\n\n",
                "打鍵中に、確定前でも推測変換 (漢字) を inline 表示します。\n",
                "  Space … いつもどおり候補パネルを開いて訂正\n",
                "  Enter … 表示されている推測をそのまま確定\n\n",
                "※ 変換結果・順位・学習は変わりません (表示だけ)。\n",
                "※ 一部アプリ (Claude Code / VS Code 等 Electron) で未確定の\n",
                "　書き換えが不安定なら OFF に戻せます。",
            )
            .to_string()
        } else {
            "⬜️ 平仮名ライブ変換: OFF\n\n打鍵中は従来どおり平仮名で表示します。".to_string()
        };
        self._present_learning(&text);
    }

    /// メニュー「単語登録:…」: 「1つ前の読み → 直前に確定した語」を登録する。
    fn _register_word_impl(&self) {
        // 準備が整っていなければ使い方ガイドを出す (発見性のため空振りさせない)。
        let Some((reading, surface)) = crate::state::registration_candidate() else {
            self._present_learning(concat!(
                "📖 単語登録のやり方\n\n",
                "「出したい読み」で一度 変換・確定 → すぐ「正しい語」を別の読みで\n",
                "変換・確定 すると、この2つから登録できます。\n\n",
                "例:\n",
                "① 「こまや」と打って変換・確定（→ 駒屋 など、違ってOK）\n",
                "② 続けて「こまたに」と打って変換・確定 → 駒谷\n",
                "③ この入力メニューを開き「単語登録:「こまや」→「駒谷」」を選ぶ\n",
                "→ 次から こまや で駒谷が最優先。",
            ));
            return;
        };
        let text = match crate::state::register_word(&reading, &surface) {
            Ok(()) => {
                info!(reading = %reading, surface = %surface, "単語登録");
                format!(
                    "✅ 単語登録しました\n「{reading}」→「{surface}」\n\nこの読みで Space 変換すると最優先で出ます。"
                )
            }
            Err(e) => {
                warn!(error = %e, "単語登録に失敗");
                format!("⚠️ 単語登録に失敗しました: {e}")
            }
        };
        self._present_learning(&text);
    }

    /// 学習状況パネルを (必要なら生成して) 前面に表示する。
    fn _present_learning(&self, text: &str) {
        if let Some(mtm) = MainThreadMarker::new() {
            crate::state::ensure_learning_panel(mtm);
        }
        crate::state::with_learning_panel(|p| {
            if let Some(p) = p {
                p.show_text(text);
            }
        });
    }

    /// `handleEvent:client:` の実装 (方式3)。生 NSEvent を分類して既存ロジックへ振り分ける。
    ///
    /// - KeyDown 以外 / Command・Control 併用 (ショートカット) → 素通し (`Bool::NO`)
    /// - keyCode + Shift + composing → `command_for_keycode` で [`KeyAction`] 判定
    ///   - `Command` → `run_command_action` (Enter/Esc/BS/矢印/Shift伸縮/Tab)
    ///   - `Fkey` → `apply_fkey_conversion` (F6/F7/F8)
    ///   - `PassThrough` → `characters()` を文字として `_input_text_impl` (ローマ字/Space/記号/数字)
    fn _handle_event_impl(&self, event: Option<&NSEvent>, sender: Option<&AnyObject>) -> Bool {
        let (Some(event), Some(client)) = (event, sender) else {
            return Bool::NO;
        };
        // KeyDown のみ処理 (FlagsChanged は状態把握用に受けるが消費しない)。
        if event.r#type() != NSEventType::KeyDown {
            return Bool::NO;
        }
        let mods = event.modifierFlags();
        let key_code = event.keyCode();
        let is_composing = self.ivars().state.borrow().is_composing;
        let cmd = mods.contains(NSEventModifierFlags::Command);
        let ctrl = mods.contains(NSEventModifierFlags::Control);
        const KEYCODE_RETURN: u16 = 0x24;
        let is_return = key_code == KEYCODE_RETURN;

        // スコア編集モード (#228, ⇧↑) が有効な間は、このモードがキーボードを占有する:
        // 数字 / Enter / Esc / Backspace を横取りして composition へ流さない。
        // ただし Command 併用 (⌘Q / ⌘Tab 等) はアプリに渡す (握り潰さない)。
        if !cmd && self.ivars().score_edit.borrow().is_some() {
            return self.handle_score_edit_key(key_code, event, client);
        }

        // Command 併用はアプリのショートカット → 常に IME は奪わない。
        // Control も原則アプリへ素通し。**例外は「composing 中の Ctrl+Enter」だけ**で、
        // これは横取りして**通常確定**する (未確定文字がある最中なのでアプリは Enter を
        // 期待しておらず、奪っても send 等を壊さない。素通しすると未確定マークが残ったまま
        // Slack 等が送信してしまう)。⌃⏎=降格 は廃止したので確定の種類は変わらない。
        // 非 composing の Ctrl+Enter は従来どおり素通し (送信等を壊さない)。
        if cmd || (ctrl && !(is_composing && is_return)) {
            return Bool::NO;
        }
        let shift = mods.contains(NSEventModifierFlags::Shift);
        // ここに来る control は「composing 中の Ctrl+Enter」のときだけ true。
        // (command_for_keycode は現在 control を見ない = ⌃⏎ も通常確定。下の引数は規約保持。)
        let control = ctrl;
        // Option (⌥) は矢印キーにのみ効く (⌥←→ = スコア微調整 #228)。composing 中のみ
        // 横取りするので、非 composing の ⌥←→ (アプリの単語移動) は command_for_keycode が
        // 素通しする。Command/Control 併用は上の早期 return で既に除外済み。
        let option = mods.contains(NSEventModifierFlags::Option);

        debug_log(&format!(
            "handleEvent: keyCode={key_code} shift={shift} control={control} option={option} composing={is_composing}"
        ));

        match crate::commit::command_for_keycode(key_code, shift, control, option, is_composing) {
            crate::commit::KeyAction::Command(cmd) => self.run_command_action(cmd, client),
            crate::commit::KeyAction::Fkey(kind) => {
                self.apply_fkey_conversion(client, kind);
                Bool::YES
            }
            crate::commit::KeyAction::Consume => {
                // モードキー (かな/英数): 文字を一切読まずに消費する。
                // これで stray な空白文字が Space 分岐へ漏れない (半角スペース根治)。
                debug_log("handleEvent: consume mode key (kana/eisu), no char emitted");
                Bool::YES
            }
            crate::commit::KeyAction::PassThrough => {
                // 文字キー: characters() が印字文字列。無ければ (ファンクション等) 素通し。
                match event.characters() {
                    Some(s) if !s.to_string().is_empty() => {
                        self._input_text_impl(Some(&s), Some(client))
                    }
                    _ => Bool::NO,
                }
            }
        }
    }

    /// 文字入力の処理 (方式3 handleEvent の PassThrough 経路から呼ぶ)。
    /// 記号・数字を「読みが空」の状態から新規に composition へ seed する。
    ///
    /// 先頭入力、または 変換済みをいったん確定した直後に使う共通処理。
    /// 呼び出し時 state は borrow していないこと (ここで borrow する)。
    /// `is_digit || punct_fw.is_some()` が成り立つ前提。
    fn seed_symbol_at_head(
        &self,
        client: &AnyObject,
        ch: char,
        is_digit: bool,
        punct_fw: Option<&'static str>,
    ) -> Bool {
        let mut state = self.ivars().state.borrow_mut();
        if is_digit {
            // 数字を composition に入れて未確定にする (Space で 全角０/漢数字 に変換可)。
            state.composition.push(ch);
            state.is_composing = true;
            let display = state.display_text();
            drop(state);
            debug_log(&format!("digit-compose(先頭): '{ch}' → '{display}'"));
            Self::set_marked_text_on_client(client, &display);
            return Bool::YES;
        }
        if let Some(variants) = punctuation_variants(ch) {
            // ? ! → 候補メニューを seed (Space で ？/?/⁇/❓ を選べる)。
            let mut list = CandidateList::new();
            for (i, v) in variants.iter().enumerate() {
                list.push(
                    Candidate::new(*v, "")
                        .with_score(-(i as i32))
                        .with_source(CandidateSource::System),
                );
            }
            list.select(0);
            state.composition = variants[0].to_string();
            state.candidates = Some(list);
            state.segmented = None;
            state.is_composing = true;
            drop(state);
            Self::set_marked_text_on_client(client, variants[0]);
            self.show_candidate_panel(client);
            debug_log(&format!("punct-seed: '{ch}' → {variants:?}"));
            return Bool::YES;
        }
        // その他 (、。・~ 等、候補1つ) は composition に seed する。
        // **即挿入 (insertText) は marked text を経由しないため Claude Code 等
        // (Chromium/Electron) では何も入らない** (2026-09 ユーザー報告、落とし穴 #10)。
        // composition に入れて marked text 経由にすると、続けて打った/Enter した
        // ときの確定 (marked を insertText で置換) が効く。パネルは出さない (候補1つ)。
        let fw = punct_fw.unwrap();
        let mut list = CandidateList::new();
        list.push(Candidate::new(fw, "").with_source(CandidateSource::System));
        list.select(0);
        state.composition = fw.to_string();
        state.candidates = Some(list);
        state.segmented = None;
        state.is_composing = true;
        drop(state);
        Self::set_marked_text_on_client(client, fw);
        debug_log(&format!("punct-seed1: '{ch}' → '{fw}'"));
        Bool::YES
    }

    fn _input_text_impl(&self, string: Option<&NSString>, sender: Option<&AnyObject>) -> Bool {
        // 学習状況パネルが出ていれば、打鍵で閉じる (邪魔にならないように)。
        crate::state::with_learning_panel(|p| {
            if let Some(p) = p {
                p.hide();
            }
        });

        let Some(ns_str) = string else {
            return Bool::NO;
        };
        let text = ns_str.to_string();
        debug!("inputText: '{}'", text);

        let japanese_mode = self.ivars().state.borrow().japanese_mode;

        // 英数モードの場合パススルー
        if !japanese_mode {
            return Bool::NO;
        }

        let Some(client) = sender else {
            return Bool::NO;
        };

        let mut state = self.ivars().state.borrow_mut();

        // スペースキー:
        //   - 候補表示中 → 次候補へ巡回
        //   - 未確定文字列がある → 変換実行
        //   - **活性化直後 (150ms 以内) の Space → ソース切替の Ctrl+Space
        //     ショートカット由来の漏れと判定して破棄**
        //   - それ以外 → **Bool::NO でホストにパススルー** (= macOS 標準の半角スペース)
        //
        // 経緯: PR #26 で日本語モード時の Space を U+3000 (全角) 挿入にしていたが
        // (Mozc / Google 日本語入力の慣例に合わせていた)、ユーザーから
        // 「『かな』キーを押すたびに全角スペースが入って不便」「Mac の Space は
        // 本当のスペースの時だけ」(2026-06-09) との指摘を受けて macOS 標準
        // (ことえり相当) の挙動に戻した。全角が欲しい場合は変換中の Space で
        // 候補リストから「　」(全角スペース) を選ぶか、英数 + 全角モード等で。
        //
        // 150ms の活性化ガードは引き続き有効 ("かな" キーが本物の Space と
        // 紛らわしいパスでホストに渡る場合の防御)。
        if text == " " {
            // Space キーの分岐決定は純粋関数 `crate::commit::decide_space_action`
            // に委譲 (テスト基盤 #5)。経過時間の計測だけここで行い、閾値比較を
            // 含む判定ロジックは純粋関数側に集約する。
            let activation_elapsed_ms = state.activated_at.map(|t| t.elapsed().as_millis());
            // かな押下時刻は controller 横断 (thread_local) で参照する (落とし穴 #4 対策)。
            let kana_elapsed_ms = crate::state::kana_press_elapsed_ms();
            let has_cand = state.candidates.is_some();
            let is_comp = state.is_composing;
            let action = crate::commit::decide_space_action(
                has_cand,
                is_comp,
                activation_elapsed_ms,
                kana_elapsed_ms,
            );
            // 到着順レース診断 (2026-11): 「かな切替直後の 1 回目 Space が半角で入る」
            // を採取する。setValue:forTag: のログ行との **前後関係** と kana_ms の値で、
            // 「Space が setValue より先に来てガードが張れていない (kana_ms=None)」のか
            // 「窓 (500ms) を超えている」のかを切り分ける。
            debug_log(&format!(
                "space: has_cand={has_cand} is_composing={is_comp} activation_ms={activation_elapsed_ms:?} kana_ms={kana_elapsed_ms:?} -> {action:?}"
            ));

            match action {
                SpaceAction::DiscardActivationGuard => {
                    // 活性化直後の Space は破棄 (ソース切替の漏れ対策)
                    state.activated_at = None; // 1 shot で消費
                    debug_log("space: discard (activation guard, likely source-switch leak)");
                    return Bool::YES;
                }
                SpaceAction::DiscardKanaGuard => {
                    // 「かな」キー押下直後の Space leak も破棄 (2026-06-10 報告)
                    crate::state::clear_kana_press(); // 1 shot で消費 (thread_local)
                    debug_log("space: discard (kana key guard, likely kana key leak)");
                    return Bool::YES;
                }
                SpaceAction::CycleNextCandidate => {
                    let mut new_idx = None;
                    if let Some(ref mut candidates) = state.candidates {
                        candidates.select_next();
                        new_idx = Some(candidates.selected_index());
                    }
                    drop(state);
                    // segmented モードでは全文表示 (他文節を消さない)。
                    self.refresh_marked_after_selection(client);
                    // パネル内部の青ハイライトも同期 (IMK の default routing が
                    // 効かない環境向けに明示的に呼ぶ)
                    if let Some(idx) = new_idx {
                        self.sync_panel_selection(idx);
                    }
                    return Bool::YES;
                }
                SpaceAction::Convert => {
                    drop(state);
                    self.do_convert(client);
                    return Bool::YES;
                }
                SpaceAction::PassThrough => {
                    // 未確定状態 (= 入力中でない、候補も無い): ホストに任せる。
                    // = macOS 標準の半角スペース挿入 (ことえり相当)。
                    drop(state);
                    debug_log("space: passthrough to host (no composition)");
                    return Bool::NO;
                }
            }
        }

        // (旧「数字キー 1-9 で候補選択」機能は廃止。数字入力を食う不具合が
        //  続いたため — 「数字はまだ駄目だ。」の後の 1 が候補選択になる等。2026-09。
        //  数字は下記の統一処理で常に「入力」する。)

        // 記号・数字の統一処理。**記号・数字では確定しない** (2026-09 ユーザー:
        // 「記号で勝手に確定されるのはおかしい」「数字を打つとかなが確定される」)。
        // libakaza は「にほんご？」→[日本語][？]、「こんにちは1」→[こんにちは][1] の
        // ように記号・数字を独立文節として扱えるので、読みに足して未確定のまま編集を
        // 続けられる。Enter で全体を確定する。
        //
        // - 入力中 (読みがある): 記号/数字を読みに足す。変換済みなら再変換、
        //   生かな入力中なら生のまま表示 (Space 変換前)。
        // - 先頭 (読みが空):
        //     数字 → composition に入れて未確定にする (Space で 全角０/漢数字 に
        //            変換できる。続けて打てば半角、Enter で確定)。
        //     ? ! → 候補メニュー (？/?/⁇/❓) を seed。
        //     その他記号 (、。・「」等) → 全角で直接挿入。
        if text.chars().count() == 1 {
            if let Some(ch) = text.chars().next() {
                let is_digit = ch.is_ascii_digit();
                let punct_fw: Option<&'static str> = punctuation_variants(ch)
                    .map(|v| v[0])
                    .or_else(|| ascii_to_fullwidth_punctuation(ch));
                if is_digit || punct_fw.is_some() {
                    let has_reading =
                        !state.composition.is_empty() || !state.romaji.buffer().is_empty();
                    let converted = state.candidates.is_some() || state.segmented.is_some();

                    match crate::commit::decide_symbol_input(converted, has_reading) {
                        // 変換済み: いまの選択を確定・学習してから記号/数字を新規 seed する。
                        //
                        // これを「読みに足して再変換」でやると、ユーザーの訂正 (いき→行き) が
                        // 既定候補 (生き) に**巻き戻る** (2026-10 不具合)。句読点だけでなく
                        // 顔文字の '(' や数字も同じ経路なので全部に効く。通常文字の打鍵
                        // (下の decide_commit 経路) と同じ「確定してから新規入力」に揃える。
                        crate::commit::SymbolInputAction::CommitThenSeed => {
                            let decision = crate::commit::decide_commit(&state);
                            let ctx_snapshot = state.context.clone();
                            for c in &decision.learn_targets {
                                with_engine_mut(|engine| {
                                    let _ = engine.commit(c, &ctx_snapshot);
                                });
                            }
                            if !decision.commit_text.is_empty() {
                                state.context.push_prev_word(&decision.commit_text);
                            }
                            state.reset();
                            drop(state);
                            Self::hide_candidate_panel();
                            if !decision.commit_text.is_empty() {
                                Self::insert_text_on_client(client, &decision.commit_text);
                            }
                            debug_log(&format!(
                                "symbol-commit-then-seed: '{}' を確定 → '{ch}' を seed",
                                decision.commit_text
                            ));
                            // 確定後は読みが空なので、記号/数字を新規 seed する。
                            return self.seed_symbol_at_head(client, ch, is_digit, punct_fw);
                        }
                        // 生かな入力中 (未変換): 読みに足して未確定のまま表示 (確定しない)。
                        crate::commit::SymbolInputAction::AppendRaw => {
                            let remaining = state.romaji.flush();
                            if !remaining.is_empty() {
                                state.composition.push_str(&remaining);
                            }
                            match punct_fw {
                                Some(fw) => state.composition.push_str(fw),
                                None => state.composition.push(ch),
                            }
                            state.is_composing = true;
                            let display = state.display_text();
                            drop(state);
                            debug_log(&format!("append-raw: '{ch}' → '{display}'"));
                            Self::set_marked_text_on_client(client, &display);
                            return Bool::YES;
                        }
                        // 読みが空 (先頭): そのまま新規 seed する。
                        crate::commit::SymbolInputAction::SeedFresh => {
                            drop(state);
                            return self.seed_symbol_at_head(client, ch, is_digit, punct_fw);
                        }
                    }
                }
            }
        }

        // 候補選択中に文字を打ったら確定して新しい入力開始
        //
        // 決定ロジックは純粋関数 `crate::commit::decide_commit` に委譲。
        // segmented モード時の全文連結 + 全文節の個別学習は decide_commit が保証。
        //
        // 旧コード (PR #51) では commit_text は segmented.current_surface() を使っていたが
        // 学習は candidates.selected (= focused 文節だけ) しか記録しない潜在バグがあった。
        // decide_commit 経由にすることで **全 segment の選択候補を個別に学習** するように。
        if state.candidates.is_some() {
            let decision = crate::commit::decide_commit(&state);

            // 副作用: 各 segment (segmented 時) ないし selected (flat 時) を学習
            let ctx_snapshot = state.context.clone();
            for c in &decision.learn_targets {
                with_engine_mut(|engine| {
                    let _ = engine.commit(c, &ctx_snapshot);
                });
            }
            if !decision.commit_text.is_empty() {
                state.context.push_prev_word(&decision.commit_text);
            }

            state.reset();
            drop(state);
            Self::hide_candidate_panel();
            Self::insert_text_on_client(client, &decision.commit_text);

            // 新しい文字の入力を開始。
            //
            // ★ 数字と全角化する記号は romaji.input に渡さず **直接挿入** する。
            //   渡すと romaji buffer に滞留して「2」→ buffer="2" のまま次入力と結合し
            //   変換が壊れる (2026-09 ユーザー報告「候補中に 2 を打つと変換が強制終了」)。
            //   = 候補表示中は 627 行の digit/記号パススルーが効かないため、ここで補う。
            let mut state = self.ivars().state.borrow_mut();
            let mut passthrough = String::new();
            for c in text.chars() {
                if c.is_ascii_digit() {
                    passthrough.push(c);
                } else if let Some(fw) = ascii_to_fullwidth_punctuation(c) {
                    passthrough.push_str(fw);
                } else if c.is_ascii_graphic() {
                    let kana = state.romaji.input(c);
                    if !kana.is_empty() {
                        state.composition.push_str(&kana);
                    }
                    // F9/F10 用に生 ascii を保持 (この経路は候補確定後の新規入力)。
                    state.raw_input.push(c);
                    state.fkey_alnum_stage = 0;
                }
            }
            let composing = !state.composition.is_empty() || !state.romaji.buffer().is_empty();
            state.is_composing = composing;
            // ライブ変換 ON なら推測漢字を inline 表示 (#229)。OFF / 子音途中は平仮名。
            // (この経路は候補確定直後のリセット後の新規入力＝読みが短く確定計画 0 なので
            //  左確定 commit_live_prefix は通常入力パスのみに配線し、ここには入れない。)
            let display = self.composing_display(&state);
            drop(state);
            if !passthrough.is_empty() {
                Self::insert_text_on_client(client, &passthrough);
            }
            Self::set_marked_text_on_client(client, &display);
            return Bool::YES;
        }

        // 通常の文字入力処理
        let mut any_processed = false;
        for c in text.chars() {
            if c.is_ascii_graphic() {
                let kana = state.romaji.input(c);
                if !kana.is_empty() {
                    state.composition.push_str(&kana);
                }
                // F9/F10 (英数) 用に生 ascii を保持。新規文字が来たので英数サイクルは 0 に戻す。
                state.raw_input.push(c);
                state.fkey_alnum_stage = 0;
                any_processed = true;
            }
        }

        if !any_processed {
            return Bool::NO;
        }

        state.is_composing = true;

        // 左確定型ライブ変換 (#229 Stage 2a): 閾値超過分の先頭文節を確定し、窓を短く保つ。
        self.commit_live_prefix(client, &mut state);
        // ライブ変換 ON なら残りの未確定窓を推測漢字で inline 表示 (#229)。OFF / 子音途中は平仮名。
        let display = self.composing_display(&state);
        drop(state);
        Self::set_marked_text_on_client(client, &display);

        Bool::YES
    }

    /// [`CommandAction`] を実行する (方式3 `handleEvent:` から keyCode 経由で呼ぶ)。
    ///
    /// ロジックは方式1 時代の `didCommandBySelector:` 分岐をそのまま再利用。
    /// `action` の決定は `commit::command_for_keycode` (純粋) が担う。
    fn run_command_action(&self, action: CommandAction, client: &AnyObject) -> Bool {
        match action {
            CommandAction::Commit => {
                // Enter: 確定
                self.do_commit(client);
                Bool::YES
            }
            CommandAction::CommitTeach => {
                // Shift+Enter: 確定しつつ「教える」(選んだ候補をモード無視で絶対1位へ)
                self.do_commit_with_intent(client, CommitIntent::Teach);
                Bool::YES
            }
            CommandAction::Cancel => {
                // Escape: 取消
                self.do_cancel(client);
                Bool::YES
            }
            CommandAction::Backspace => {
                // Backspace: 削除
                self.do_backspace(client);
                Bool::YES
            }
            CommandAction::FocusShiftLeft => {
                // Left: 文節フォーカスを前へ (segmented モードのみ)
                self.handle_segment_focus_shift(client, /*forward=*/ false)
            }
            CommandAction::FocusShiftRight => {
                // Right: 文節フォーカスを後ろへ (segmented モードのみ)
                self.handle_segment_focus_shift(client, /*forward=*/ true)
            }
            CommandAction::SelectNext => {
                // Down: 次候補
                let mut new_idx = None;
                {
                    let mut state = self.ivars().state.borrow_mut();
                    if let Some(ref mut candidates) = state.candidates {
                        candidates.select_next();
                        new_idx = Some(candidates.selected_index());
                    }
                }
                // segmented モードでは全文表示 (他文節を消さない)。
                self.refresh_marked_after_selection(client);
                if let Some(idx) = new_idx {
                    self.sync_panel_selection(idx);
                }
                Bool::YES
            }
            CommandAction::SelectPrev => {
                // Up: 前候補
                let mut new_idx = None;
                {
                    let mut state = self.ivars().state.borrow_mut();
                    if let Some(ref mut candidates) = state.candidates {
                        candidates.select_prev();
                        new_idx = Some(candidates.selected_index());
                    }
                }
                // segmented モードでは全文表示 (他文節を消さない)。
                self.refresh_marked_after_selection(client);
                if let Some(idx) = new_idx {
                    self.sync_panel_selection(idx);
                }
                Bool::YES
            }
            CommandAction::ResizeSegmentLeft => {
                // Shift+Left: focused 文節を縮める (segmented モードのみ)
                self.handle_segment_resize(client, /*extend_right=*/ false)
            }
            CommandAction::ResizeSegmentRight => {
                // Shift+Right: focused 文節を伸ばす (segmented モードのみ)
                self.handle_segment_resize(client, /*extend_right=*/ true)
            }
            CommandAction::ScoreUp => {
                // ⌥→: いま選んでいる候補のスコアを上げる (#228)。刻みは runtime 設定。
                // キーリピートで押しっぱなしにすると蓄積して一気に上がる。
                self.adjust_manual_score(client, crate::state::manual_score_step())
            }
            CommandAction::ScoreDown => {
                // ⌥←: いま選んでいる候補のスコアを下げる (#228)。確定不要のライブ下げ。
                self.adjust_manual_score(client, -crate::state::manual_score_step())
            }
            CommandAction::ScoreEdit => {
                // ⇧↑: スコア編集モードに入る (#228, ポイントを数値で直接指定)。
                self.enter_score_edit(client)
            }
            CommandAction::RegisterWord => {
                // Tab: 今の読みに登録候補があれば「登録してその語を確定」。
                // 無ければ Tab は素通し (Bool::NO)。
                let reading = self.ivars().state.borrow().composition.clone();
                match crate::state::pending_registration_for(&reading) {
                    Some(surface) => {
                        if let Err(e) = crate::state::register_word(&reading, &surface) {
                            warn!(error = %e, "Tab 単語登録に失敗");
                        } else {
                            info!(reading = %reading, surface = %surface, "Tab で単語登録");
                        }
                        // 登録した語をそのまま確定して挿入 (即座に使える満足感)。
                        self.ivars().state.borrow_mut().reset();
                        Self::hide_candidate_panel();
                        Self::insert_text_on_client(client, &surface);
                        Bool::YES
                    }
                    None => Bool::NO,
                }
            }
        }
    }

    fn _candidates_impl(&self) -> Option<Retained<NSArray>> {
        let state = self.ivars().state.borrow();
        let candidates = state.candidates.as_ref()?;

        if candidates.is_empty() {
            return None;
        }

        let ns_strings: Vec<Retained<NSString>> = candidates
            .iter()
            .map(|c| NSString::from_str(&c.surface))
            .collect();

        let array: Retained<NSArray<NSString>> = NSArray::from_retained_slice(&ns_strings);
        Some(unsafe { Retained::cast_unchecked(array) })
    }

    /// F キー (F6/F7/F8) の文字種変換を未確定文字列に適用する (方式3 handleEvent から)。
    ///
    /// composition (かな) を ひらがな/全角カタカナ/半角カタカナ に変換し、単一候補として
    /// 差し替えて marked text を更新する。**確定しない**ので変換状態のまま残り、Enter で確定。
    fn apply_fkey_conversion(&self, client: &AnyObject, kind: crate::commit::FKeyConversion) {
        use crate::commit::FKeyConversion;
        use nuko_core::input::{
            raw_for_kana_range, to_alnum_fkey, to_halfwidth_katakana, to_hiragana, to_katakana,
        };

        // ★ segmented モード: かな系 F キー (F6/F7/F8) は **focused 文節だけ** を変換する。
        //   composition 全体を変換して分割を潰すと「F6 で文全体が平仮名になる」バグになる
        //   (2026-12-01 報告)。英数系 (F9/F10) は per-segment の生ローマ字を保持していない
        //   (Segment は reading=かな のみ) ため、ここでは扱わず従来の whole-composition へ落とす。
        let kana_fkey = matches!(
            kind,
            FKeyConversion::Hiragana | FKeyConversion::Katakana | FKeyConversion::HalfwidthKatakana
        );
        if kana_fkey {
            let result = {
                let mut state = self.ivars().state.borrow_mut();
                if let Some(seg) = state.segmented.as_mut() {
                    if let Some(reading) = seg.focused_segment().map(|s| s.reading.clone()) {
                        let converted = match kind {
                            FKeyConversion::Hiragana => to_hiragana(&reading),
                            FKeyConversion::Katakana => to_katakana(&reading),
                            FKeyConversion::HalfwidthKatakana => to_halfwidth_katakana(&reading),
                            // kana_fkey が true の枝なので英数系は来ない。
                            FKeyConversion::FullwidthAlnum | FKeyConversion::HalfwidthAlnum => {
                                unreachable!("kana_fkey はかな系のみ")
                            }
                        };
                        // reading(かな) を学習キーに保ったまま focused 文節だけ差し替える。
                        seg.set_focused_surface(converted, reading);
                    }
                    let surface = seg.current_surface();
                    let (start, len) = seg.focused_surface_range_utf16();
                    // ★ state.candidates を seg と同期する。do_commit は確定前に
                    //   seg.select(state.candidates.selected_index()) で focused 文節の選択を
                    //   上書きするため、ここで同期しないと「見えている表層と確定が食い違う」
                    //   (2026-12-02 F9/F10 報告の bug 1。F6/F7/F8 も同じ desync を持っていた)。
                    let list = Self::candidate_list_from_segment(seg, seg.focused);
                    Some((surface, start, len, list))
                } else {
                    None
                }
            };
            if let Some((surface, start, len, list)) = result {
                {
                    let mut state = self.ivars().state.borrow_mut();
                    state.candidates = Some(list);
                    // かな系 F キーを押したら英数サイクルはリセットする (flat 経路と同様)。
                    state.fkey_alnum_stage = 0;
                }
                Self::set_marked_text_focused(client, &surface, start, len);
                // パネルを閉じず、文字種変換結果を候補として見せる (ユーザー要望 2026-12-02)。
                self.show_candidate_panel(client);
                return;
            }
        }

        // ★ segmented モード: 英数系 F キー (F9/F10) も **focused 文節だけ** を変換する (#250)。
        //   変換源は「かな」でなく **打った生ローマ字** (raw_input)。Segment は reading(かな) しか
        //   持たないため、focused 文節のかな範囲に対応する生ローマ字を raw_for_kana_range で
        //   切り出す (shi/si などの打ち分けを推測せず復元できる = 案A)。境界がかな単位の途中
        //   等で切り出せない稀なケースは None を返し、従来の whole-composition 経路へ
        //   フォールバックする (推測しない)。
        let alnum_fkey = matches!(
            kind,
            FKeyConversion::FullwidthAlnum | FKeyConversion::HalfwidthAlnum
        );
        if alnum_fkey {
            let seg_raw = {
                let state = self.ivars().state.borrow();
                state.segmented.as_ref().and_then(|seg| {
                    let (ks, ke) = seg.focused_reading_range();
                    raw_for_kana_range(&state.raw_input, ks, ke)
                })
            };
            if let Some(seg_raw) = seg_raw {
                let fullwidth = matches!(kind, FKeyConversion::FullwidthAlnum);
                let stage = self.ivars().state.borrow().fkey_alnum_stage;
                let converted = to_alnum_fkey(&seg_raw, fullwidth, stage);
                let result = {
                    let mut state = self.ivars().state.borrow_mut();
                    if let Some(seg) = state.segmented.as_mut() {
                        // ★ 学習キー(reading) は focused 文節の **かな** を使う。生ローマ字を
                        //   キーにすると文節学習・再分割 (reading=かな 前提) が壊れ、確定後に
                        //   「誰かのﾅﾏｴ が 1 文節化」「再変換で謎ローマ字」になる
                        //   (2026-12-02 の bug 2/3)。表層だけ英数、読みはかなに揃える。
                        let reading = seg
                            .focused_segment()
                            .map(|s| s.reading.clone())
                            .unwrap_or_default();
                        seg.set_focused_surface(converted, reading);
                        let surface = seg.current_surface();
                        let (start, len) = seg.focused_surface_range_utf16();
                        // state.candidates を同期 (かな系と同じ理由。bug 1 対策)。
                        let list = Self::candidate_list_from_segment(seg, seg.focused);
                        Some((surface, start, len, list))
                    } else {
                        None
                    }
                };
                if let Some((surface, start, len, list)) = result {
                    {
                        let mut state = self.ivars().state.borrow_mut();
                        state.candidates = Some(list);
                        // 次の連打で小文字→大文字→先頭大文字 を循環する (段階は focused 移動時に
                        // handle_segment_focus_shift が 0 へリセットする)。
                        state.fkey_alnum_stage = (stage + 1) % 3;
                    }
                    Self::set_marked_text_focused(client, &surface, start, len);
                    // パネルを閉じず、英数変換結果を候補として見せる (ユーザー要望 2026-12-02)。
                    self.show_candidate_panel(client);
                    return;
                }
            }
        }

        let reading = self.ivars().state.borrow().composition.clone();

        // F9/F10 (英数) は「かな」でなく**打った生ローマ字**を変換する。連打で
        // 小文字→大文字→先頭大文字 を循環する (段階は state.fkey_alnum_stage)。
        let (converted, display_reading) = match kind {
            FKeyConversion::FullwidthAlnum | FKeyConversion::HalfwidthAlnum => {
                let raw = self.ivars().state.borrow().raw_input.clone();
                if raw.is_empty() {
                    return;
                }
                let fullwidth = matches!(kind, FKeyConversion::FullwidthAlnum);
                let stage = self.ivars().state.borrow().fkey_alnum_stage;
                let out = to_alnum_fkey(&raw, fullwidth, stage);
                // 次の連打のために段階を 1 つ進める (3 で循環)。
                self.ivars().state.borrow_mut().fkey_alnum_stage = (stage + 1) % 3;
                // reading は学習キーにしないため raw をそのまま使う (かな変換はしない)。
                (out, raw)
            }
            kana_kind => {
                if reading.is_empty() {
                    return;
                }
                // かな系 F キーを押したら英数サイクルはリセットする。
                self.ivars().state.borrow_mut().fkey_alnum_stage = 0;
                let out = match kana_kind {
                    FKeyConversion::Hiragana => to_hiragana(&reading),
                    FKeyConversion::Katakana => to_katakana(&reading),
                    FKeyConversion::HalfwidthKatakana => to_halfwidth_katakana(&reading),
                    // 英数 2 種は上の枝で処理済み。
                    FKeyConversion::FullwidthAlnum | FKeyConversion::HalfwidthAlnum => {
                        unreachable!()
                    }
                };
                (out, reading.clone())
            }
        };
        {
            let mut state = self.ivars().state.borrow_mut();
            state.segmented = None;
            let mut list = CandidateList::new();
            list.push(
                Candidate::new(&converted, &display_reading).with_source(CandidateSource::User),
            );
            state.candidates = Some(list);
        }
        Self::hide_candidate_panel();
        Self::set_marked_text_on_client(client, &converted);
    }

    /// クライアントに setMarkedText を送信
    ///
    /// replacementRange.location = NSNotFound で「現在のマークテキストを置換」を指示。
    /// (0,0) を渡すと macOS はドキュメント先頭に書こうとするため未確定文字列が見えない。
    fn set_marked_text_on_client(client: &AnyObject, text: &str) {
        let text_len = text.encode_utf16().count();
        // カーソルを末尾に置く (= フォーカス文節という概念がない flat 表示)
        Self::set_marked_text_with_selection(client, text, NSRange::new(text_len, 0));
    }

    /// segmented モード用: フォーカス文節を `selectionRange` で示して描画する。
    ///
    /// `focus_start` / `focus_len` は marked text 内の UTF-16 範囲
    /// (`SegmentedConversion` の focused_surface_range_utf16)。多くのアプリは
    /// この範囲を太線/ハイライトで描き、「今どの文節を編集中か」が分かる。
    fn set_marked_text_focused(
        client: &AnyObject,
        text: &str,
        focus_start: usize,
        focus_len: usize,
    ) {
        Self::set_marked_text_with_selection(client, text, NSRange::new(focus_start, focus_len));
    }

    /// 候補選択 (Space / ↑↓) が変わった後に marked text を更新する。
    ///
    /// **日本語 IME の大原則: 変換中の他文節はそのまま、変換対象の文節のみ変わる。**
    /// そのため segmented モードでは、選択を focused 文節に反映した上で
    /// **全文節を連結した文** を表示する (focused をハイライト)。
    /// 選択候補の surface 単体を表示すると他の文節が画面から消えてしまう
    /// (実機バグ報告 2026-06)。flat モードでは選択候補をそのまま表示する。
    fn refresh_marked_after_selection(&self, client: &AnyObject) {
        let mut state = self.ivars().state.borrow_mut();
        let Some(sel_idx) = state.candidates.as_ref().map(CandidateList::selected_index) else {
            return;
        };

        if let Some(segmented) = state.segmented.as_mut() {
            // segmented: focused 文節に選択を反映 → 全文表示 (focused をハイライト)
            if let Some(seg) = segmented.focused_segment_mut() {
                seg.select(sel_idx);
            }
            let surface = segmented.current_surface();
            let (start, len) = segmented.focused_surface_range_utf16();
            drop(state);
            Self::set_marked_text_focused(client, &surface, start, len);
        } else if let Some(surface) = state
            .candidates
            .as_ref()
            .and_then(CandidateList::selected)
            .map(|s| s.surface.clone())
        {
            // flat: 選択候補そのまま
            drop(state);
            Self::set_marked_text_on_client(client, &surface);
        }
    }

    /// `setMarkedText:selectionRange:replacementRange:` の共通ラッパ。
    ///
    /// `replacementRange` は原則 `NSNotFound`(=現在のマーク範囲を置換)。ただし
    /// **Chromium/Electron 系 (Claude Code / VS Code 等) は NSNotFound だと縮小更新
    /// (Backspace) を画面に反映しないことがある**ため、クライアントの現在の
    /// `markedRange` を取得できたら**それを明示的に**渡す (2026-09 実験)。
    /// ネイティブアプリでは両者同義なので回帰しない想定。
    fn set_marked_text_with_selection(client: &AnyObject, text: &str, sel_range: NSRange) {
        let ns_string = NSString::from_str(text);
        // 現在のマーク範囲を明示的な replacementRange にする (取得不能なら NSNotFound)。
        let marked: NSRange = unsafe { msg_send![client, markedRange] };
        let rep_range = if marked.location == NS_NOT_FOUND {
            NSRange::new(NS_NOT_FOUND, 0)
        } else {
            marked
        };
        debug_log(&format!(
            "setMarkedText: '{text}' sel=({},{}) rep=({},{})",
            sel_range.location, sel_range.length, rep_range.location, rep_range.length
        ));
        unsafe {
            let _: () = msg_send![
                client,
                setMarkedText: &*ns_string,
                selectionRange: sel_range,
                replacementRange: rep_range
            ];
        }
    }

    /// クライアントに insertText を送信
    ///
    /// replacementRange.location = NSNotFound で「マークテキストを置換して確定」を指示。
    fn insert_text_on_client(client: &AnyObject, text: &str) {
        let ns_string = NSString::from_str(text);
        let rep_range = NSRange::new(NS_NOT_FOUND, 0);
        debug_log(&format!("insertText: '{text}'"));
        unsafe {
            let _: () = msg_send![
                client,
                insertText: &*ns_string,
                replacementRange: rep_range
            ];
        }
    }

    /// 左確定型ライブ変換 (#229 Stage 2a): `composition`(未確定読み) の**先頭文節**を、
    /// 未確定窓が閾値を超えた分だけ確定する。macOS 標準/Google 型。
    ///
    /// ライブ変換が「読み全体を毎打鍵フル再デコード」する重さ・churn を、左を確定して
    /// 窓を短く保つことで断つ。確定したら client に `insertText` し、`composition` 先頭から
    /// その読みを取り除く (以後の Space/Enter/表示は残りの未確定窓だけに効く)。
    ///
    /// **確定は最終** (Backspace での引き戻しは Stage 2b)。確定しない条件:
    /// ライブ OFF / ローマ字 buffer 非空 (子音入力途中) / composition 空 / 確定計画 0。
    /// 分割に akaza が要るので非 akaza ビルドでは no-op。
    ///
    /// ⚠️ IMK 境界 (insertText) を触るので **実機 smoke 必須** (落とし穴 #9 の smoke ルール)。
    fn commit_live_prefix(&self, client: &AnyObject, state: &mut crate::state::InputState) {
        #[cfg(feature = "akaza")]
        {
            if !crate::state::live_conversion_enabled()
                || !state.romaji.buffer().is_empty()
                || state.composition.is_empty()
            {
                return;
            }
            let threshold = crate::state::live_commit_threshold();
            let n = crate::state::live_commit_stability();
            // N打鍵安定ゲート (難所 A): 直前打鍵の窓セグメンテーション (readings+streak) と比べ、
            // 境界が N 打鍵連続で変わっていない先頭文節だけを確定対象にする。
            let prev_readings = std::mem::take(&mut state.prev_live_readings);
            let prev_streak = std::mem::take(&mut state.prev_live_stable);
            let planned = with_engine(|e| {
                e.convert_segmented(&state.composition)
                    .ok()
                    .flatten()
                    .map(|seg| {
                        let readings: Vec<String> =
                            seg.segments.iter().map(|s| s.reading.clone()).collect();
                        let (streak, n_stable) = nuko_core::conversion::update_stability(
                            &readings,
                            &prev_readings,
                            &prev_streak,
                            n,
                        );
                        let plan = nuko_core::conversion::plan_live_commit_capped(
                            &seg.segments,
                            threshold,
                            n_stable,
                        );
                        (plan, readings, streak)
                    })
            });
            let Some((plan, readings, streak)) = planned else {
                // セグメンテーションが取れない: 次回の安定判定用に空のままにする。
                return;
            };
            if plan.commit_count == 0 || plan.committed_surface.is_empty() {
                // 確定しない: 今回の窓の読み列＋streak を次回の安定判定の基準として保存。
                state.prev_live_readings = readings;
                state.prev_live_stable = streak;
                return;
            }
            // 先頭文節を確定 (client に挿入) → composition 先頭から確定読みを除去。
            Self::insert_text_on_client(client, &plan.committed_surface);
            let remaining: String = state
                .composition
                .chars()
                .skip(plan.committed_reading_chars)
                .collect();
            debug_log(&format!(
                "live-commit: '{}' 確定 / 残り '{}'",
                plan.committed_surface, remaining
            ));
            state.composition = remaining;
            // 次回の安定判定の基準 = 確定後に残った窓の読み列＋streak (前へシフト)。
            state.prev_live_readings = readings.into_iter().skip(plan.commit_count).collect();
            state.prev_live_stable = streak.into_iter().skip(plan.commit_count).collect();
        }
        #[cfg(not(feature = "akaza"))]
        {
            let _ = (client, state);
        }
    }

    /// 変換を実行
    ///
    /// libakaza が利用可能なら `convert_segmented` で文節別の結果を取り、
    /// `state.segmented` に保存。`state.candidates` は **focused 文節の候補リスト**
    /// として用意する (= 既存の Space/↓↑/1-9 ハンドラがそのまま動く)。
    ///
    /// libakaza が無効ないし複数文節を返さない場合は、従来通り `engine.convert`
    /// で flat な候補リストを取得して `state.candidates` のみ設定する。
    /// 打鍵中 (未確定) の marked text に出す文字列を返す。
    ///
    /// 平仮名ライブ変換 (#229) が ON かつ **安定したかな境界** (ローマ字 buffer が空) で
    /// composition が非空なら、`engine.live_convert` の「推測漢字」を返す。それ以外
    /// (ライブ OFF / 子音入力途中 / 空) は従来どおり `state.display_text()` (平仮名)。
    ///
    /// buffer 非空時に変換しないのは、未完成の子音 ("k" 等) を含む読みを変換させない
    /// ため。かなが 1 文字完成するたび (buffer が空になるたび) に推測が更新される。
    /// 表示専用: state.composition は生読みのまま保持し、Space/Backspace/確定は読みに効く。
    fn composing_display(&self, state: &crate::state::InputState) -> String {
        if crate::state::live_conversion_enabled()
            && state.romaji.buffer().is_empty()
            && !state.composition.is_empty()
        {
            with_engine(|e| e.live_convert(&state.composition, &state.context))
        } else {
            state.display_text()
        }
    }

    fn do_convert(&self, client: &AnyObject) {
        let mut state = self.ivars().state.borrow_mut();

        let remaining = state.romaji.flush();
        if !remaining.is_empty() {
            state.composition.push_str(&remaining);
        }

        if state.composition.is_empty() {
            debug_log("do_convert: composition empty, skipping");
            return;
        }

        let composition = state.composition.clone();
        debug_log(&format!("do_convert: input='{composition}'"));

        // 1. 文節別変換を試す (libakaza available + 単一文節超え)。
        //
        // nn 曖昧さ (ん+な行 の語) は原則 flat 変換を使う。flat は原文＋代替読み
        // (ん+母音) の両方を libakaza に変換してマージするので「じかんあるとき」等の
        // ん+母音 候補が出る。segmented はこの代替マージに未対応。
        //
        // **ただし** segmented 側で学習 (Layer 2 訂正) が効いた場合 (corrections_applied)
        // は flat より segmented を優先する。「まつやさんなんとか」は「んな」を含み nn
        // 曖昧扱いだが、学習した「まつやさん→松谷さん」は flat の k-best に無く、segmented
        // でしか出せないため (2026-09 ユーザー報告: 文中の名前が松也のまま直らない)。
        // (nn_ambiguous 判定は libakaza 経路でしか使わないため akaza 枝の中に置く)
        #[cfg(feature = "akaza")]
        let segmented_result = {
            // 経路選択 (segmented を flat より優先するか) は engine.segmented_preferred に
            // 一本化した。ライブ変換 (live_convert, #229) と同じ 1 つの判定を共有し、ロジックが
            // 2 箇所に分裂しないようにする (旧: ここに nn_ambiguous/prefer_flat/use_segmented を
            // インライン展開していた)。判定の中身・根拠は engine.segmented_preferred の doc 参照。
            match with_engine(|engine| engine.convert_segmented(&composition)) {
                Ok(Some(seg)) => {
                    if with_engine(|e| e.segmented_preferred(&composition, &seg)) {
                        Ok(Some(seg))
                    } else {
                        Ok(None)
                    }
                }
                other => other,
            }
        };
        #[cfg(not(feature = "akaza"))]
        let segmented_result: nuko_core::error::Result<
            Option<nuko_core::conversion::SegmentedConversion>,
        > = Ok(None);

        if let Ok(Some(mut segmented)) = segmented_result {
            if segmented.segments.len() >= 2 {
                debug_log(&format!(
                    "do_convert: segmented mode, {} segments",
                    segmented.segments.len()
                ));
                // 再変換 (記号/数字を足した等) のとき、前の文節選択を読み一致で復元する。
                // これが無いと「文節ごとに選んだ候補が追加入力でデフォルトに戻る」
                // (2026-09 ユーザー報告)。旧 segmented が残っているのは append 経路のみ。
                if let Some(old) = state.segmented.as_ref() {
                    Self::restore_segment_selections(&mut segmented, old);
                }
                let surface = segmented.current_surface();
                let (focus_start, focus_len) = segmented.focused_surface_range_utf16();
                let focused_candidates =
                    Self::candidate_list_from_segment(&segmented, segmented.focused);
                state.segmented = Some(segmented);
                state.candidates = Some(focused_candidates);
                drop(state);
                Self::set_marked_text_focused(client, &surface, focus_start, focus_len);
                self.show_candidate_panel(client);
                return;
            }
            // 単一文節時は従来の flat 経路の方が候補揃いが豊富 (k-best + 静的辞書 + かな variants) なので fall through
        }

        // 2. 従来の flat な変換 (libakaza 無効 / 単一文節 / segmented 失敗時)
        let result = with_engine(|engine| engine.convert(&composition, &state.context));
        match result {
            Ok(candidates) => {
                let count = candidates.iter().count();
                let preview: Vec<String> = candidates
                    .iter()
                    .take(5)
                    .map(|c| c.surface.clone())
                    .collect();
                debug_log(&format!("do_convert: got {count} candidates: {preview:?}"));

                if let Some(selected) = candidates.selected() {
                    let surface = selected.surface.clone();
                    state.segmented = None;
                    state.candidates = Some(candidates);
                    drop(state);
                    Self::set_marked_text_on_client(client, &surface);
                    self.show_candidate_panel(client);
                } else {
                    debug_log("do_convert: no selected candidate, showing composition");
                    let display = state.display_text();
                    state.segmented = None;
                    state.candidates = Some(candidates);
                    drop(state);
                    Self::set_marked_text_on_client(client, &display);
                    self.show_candidate_panel(client);
                }
            }
            Err(e) => {
                warn!("変換エラー: {e}");
                debug_log(&format!("do_convert: ERROR {e}"));
                let display = state.display_text();
                drop(state);
                Self::set_marked_text_on_client(client, &display);
            }
        }
    }

    /// 再変換後の `new` に、旧 `old` の文節選択を **読み一致** で復元する。
    ///
    /// 記号/数字を足して再変換したとき、前に文節ごとに選んだ候補がデフォルトに
    /// 戻らないようにする (2026-09 ユーザー要望)。同じ読みの旧文節で選ばれていた
    /// surface が新文節の候補にもあれば、その選択を引き継ぐ。読みが重複する場合は
    /// 先頭一致 (稀なので許容)。
    fn restore_segment_selections(
        new: &mut nuko_core::conversion::SegmentedConversion,
        old: &nuko_core::conversion::SegmentedConversion,
    ) {
        for seg in &mut new.segments {
            let Some(old_seg) = old.segments.iter().find(|o| o.reading == seg.reading) else {
                continue;
            };
            let Some(old_surface) = old_seg
                .candidates
                .get(old_seg.selected)
                .map(|c| c.surface.clone())
            else {
                continue;
            };
            if let Some(idx) = seg.candidates.iter().position(|c| c.surface == old_surface) {
                seg.select(idx);
            }
        }
    }

    /// 指定文節の候補を `CandidateList` に変換 (panel 表示と Space cycle 用)
    fn candidate_list_from_segment(
        segmented: &nuko_core::conversion::SegmentedConversion,
        seg_idx: usize,
    ) -> CandidateList {
        let mut list = CandidateList::new();
        if let Some(segment) = segmented.segments.get(seg_idx) {
            for c in &segment.candidates {
                list.push(c.clone());
            }
            list.select(segment.selected);
        }
        list
    }

    /// 確定を実行
    ///
    /// テスト可能な純粋関数 [`crate::commit::decide_commit`] に commit_text と
    /// learn_targets の決定を委譲する設計。本関数は副作用 (= 学習記録、
    /// state.reset、insertText) だけを担う。
    fn do_commit(&self, client: &AnyObject) {
        self.do_commit_with_intent(client, CommitIntent::Normal);
    }

    /// 確定の本体。`intent` で学習の振る舞いを変える (通常 / 教える)。
    ///
    /// - `Normal`: モード設定どおり `engine.commit` (王冠/累積/頻度のみ)。
    /// - `Teach` (Shift+Enter): `engine.commit_teach` で選んだ候補を絶対1位へ。観察/打ち直し
    ///   等の通常学習経路もそのまま走らせる (正しい候補を教える = 正当な確定なので)。
    ///
    /// (⌃⏎=降格 の手動トリガーは 2026-11 に廃止。下げは ⌥← / 点数指定 / 打ち直し訂正が担う。
    /// 王冠モデルが確定時に他表層のブーストを剥がす処理は `engine.commit` 内で従来どおり動く。)
    fn do_commit_with_intent(&self, client: &AnyObject, intent: CommitIntent) {
        // ライブ変換 (#229) ON で、Space を押さず Enter した場合 (候補も segmented も無い
        // 生読み): 生かなでなく「推測漢字」を確定する。do_convert で state に変換結果を
        // 埋めてから通常確定へ流す (= 学習/観察/文節位置学習の全経路をそのまま再利用)。
        // do_convert → 以降の確定は同一イベント内の同期実行で、間に run loop が回らないため
        // 候補パネルは実質描画されない (ちらつき無し。記号 commit-then-seed 等と同じ原理)。
        //
        // ★ 変換するのは **romaji バッファが空のときだけ**。`composing_display` がライブ推測を
        // 出すのも同条件 (バッファが空＝確定した読み) なので、こうすると「Enter は見えている
        // プレビューを確定する」が常に成り立つ (WYSIWYG)。バッファに未確定の mora が残る間
        // (例「かねちゃん」= ka-ne-cha-**n** で末尾 n が ん 未確定) はプレビューが生かな
        // 「かねちゃん」のままなので、ここで変換すると表示と食い違って「平仮名のはずが
        // カネちゃんになる」事故になる (2026-11 メンテナ報告)。空でないときは通常確定へ流し、
        // バッファを flush した生かなをそのまま確定する (= プレビュー一致)。
        if crate::state::live_conversion_enabled() {
            let needs_convert = {
                let s = self.ivars().state.borrow();
                s.candidates.is_none()
                    && s.segmented.is_none()
                    && s.romaji.buffer().is_empty()
                    && !s.composition.is_empty()
            };
            if needs_convert {
                self.do_convert(client);
            }
        }

        let mut state = self.ivars().state.borrow_mut();

        // segmented モード: focused segment の selected を state.candidates から sync
        // (decide_commit は state を mut しないので呼び出し前に sync しておく)
        let candidates_sel = state.candidates.as_ref().map(|c| c.selected_index());
        if let Some(segmented) = state.segmented.as_mut() {
            if let Some(sel) = candidates_sel {
                let focused = segmented.focused;
                if let Some(seg) = segmented.segments.get_mut(focused) {
                    seg.select(sel);
                }
            }
        }

        // 未変換のかなだけのときに romaji buffer を flush
        // (decide_commit は state を mut しないので、ここで先に flush しておく)
        if state.segmented.is_none() && state.candidates.is_none() {
            let remaining = state.romaji.flush();
            if !remaining.is_empty() {
                state.composition.push_str(&remaining);
            }
        }

        // 純粋関数で commit 決定 (← unit test でカバーする本丸)
        let decision = crate::commit::decide_commit(&state);

        // 学習記録 (副作用)。intent で分岐する。
        let ctx_snapshot = state.context.clone();
        for (i, c) in decision.learn_targets.iter().enumerate() {
            // 文脈つき候補学習 (#228/A): segmented の 2 文節目以降は **直前文節の表層** を
            // 文脈にして記録する (ctx.prev_words の末尾を engine.commit が拾う)。先頭文節は
            // 直前の確定文 (global prev) をそのまま文脈にする。これで「どう の後の しよう は
            // しよう」を覚える。convert 側 apply_segment_frequency と同じ「直前文節表層」キー。
            let ctx_for = if i == 0 {
                ctx_snapshot.clone()
            } else {
                let mut cx = ctx_snapshot.clone();
                cx.push_prev_word(&decision.learn_targets[i - 1].surface);
                cx
            };
            with_engine_mut(|engine| match intent {
                CommitIntent::Normal => {
                    if let Err(e) = engine.commit(c, &ctx_for) {
                        error!("学習記録エラー: {e}");
                    }
                }
                CommitIntent::Teach => {
                    if let Err(e) = engine.commit_teach(c, &ctx_for) {
                        error!("教える確定エラー: {e}");
                    }
                }
            });
        }
        if !decision.commit_text.is_empty() {
            state.context.push_prev_word(&decision.commit_text);
        }

        // Layer 1 観察ログ用に、確定前の読み (かな) を控える (reset で消えるため)。
        let reading = state.composition.clone();

        // ① picked-index: flat 変換のときは、提示候補と選んだ index を控える。
        // 「既定を飛ばして下位候補を選んだ」= 訂正シグナル (extract_corrections が
        // 重み付けする)。
        let (obs_candidates, obs_picked): (Vec<String>, Option<usize>) =
            if state.segmented.is_none() {
                match state.candidates.as_ref() {
                    Some(cl) => (
                        cl.iter().map(|c| c.surface.clone()).collect(),
                        Some(cl.selected_index()),
                    ),
                    None => (Vec::new(), None),
                }
            } else {
                (Vec::new(), None)
            };

        // ★ segmented のときは **文節ごとに** 観察を記録する (2026-09 ユーザー報告:
        // 文節ごとに選んだ候補が学習されない)。各文節の (読み, 選択表層, 候補列, picked)
        // を控える。picked>0 (既定でない選択) は強い訂正シグナルになり、
        // 「あべ→阿部」等が per-segment 訂正として学習される → apply_segment_corrections
        // で効き、nn 曖昧語でも corrections_applied=true で segmented が優先される。
        let seg_observations: Vec<(String, String, Vec<String>, usize)> = state
            .segmented
            .as_ref()
            .map(|seg| {
                seg.segments
                    .iter()
                    .map(|s| {
                        let cands: Vec<String> =
                            s.candidates.iter().map(|c| c.surface.clone()).collect();
                        let surface = s
                            .candidates
                            .get(s.selected)
                            .map(|c| c.surface.clone())
                            .unwrap_or_default();
                        (s.reading.clone(), surface, cands, s.selected)
                    })
                    .collect()
            })
            .unwrap_or_default();

        // 文節位置の学習: この入力を Shift で切り直して確定したなら、切り方を覚える
        // (次から同じ読みでその区切りを再適用。2026-10 ユーザー要望)。
        let learn_segmentation =
            state.segment_resized && state.segmented.is_some() && !reading.is_empty();

        state.reset();
        drop(state);
        // 確定したらスコア編集モードは畳む (フォーカス喪失→deactivateServer 経由で
        // ここに来た場合に stale な編集状態を残さない)。
        *self.ivars().score_edit.borrow_mut() = None;

        if learn_segmentation {
            let seg_readings: Vec<String> = seg_observations
                .iter()
                .map(|(r, _, _, _)| r.clone())
                .collect();
            crate::state::learn_segmentation_and_save(&reading, &seg_readings);
        }

        Self::hide_candidate_panel();

        if !decision.commit_text.is_empty() {
            Self::insert_text_on_client(client, &decision.commit_text);

            // 日付/時刻の生成候補 (きょう→2026年…/いま→10:30 等) は **一過性** なので
            // 学習層に一切流さない。学習すると翌日以降も古い日付が今日の日付より上位に
            // 固定される (2026-11 ユーザー報告「きょう→2026年10月20日」)。候補自体は
            // datetime_candidates が毎回 now で生成するので、学習しなくても正しく出る。
            let is_datetime_commit = nuko_core::conversion::datetime::is_datetime_surface(
                reading.as_str(),
                decision.commit_text.as_str(),
            );
            if is_datetime_commit {
                debug_log("commit: datetime surface (ephemeral), skip learning");
            }

            // Layer 1: 観察ログに確定イベントを記録 (オプトイン無効なら no-op)。
            if !reading.is_empty() && !is_datetime_commit {
                let event = if obs_candidates.is_empty() {
                    ObservationEvent::commit(reading.as_str(), decision.commit_text.as_str())
                } else {
                    ObservationEvent::commit_with_candidates(
                        reading.as_str(),
                        decision.commit_text.as_str(),
                        obs_candidates,
                        obs_picked,
                    )
                };
                // ② 打ち直し検知: 同じ読みを短時間に別の表層で確定し直したら訂正。
                const CORRECTION_WINDOW: std::time::Duration = std::time::Duration::from_secs(30);
                let correction = crate::state::note_commit_detect_correction(
                    reading.as_str(),
                    decision.commit_text.as_str(),
                    CORRECTION_WINDOW,
                );
                with_observation(|log| {
                    // segmented なら文節ごとに記録 (per-segment 訂正学習の素)。
                    // flat なら従来どおり文全体を 1 件記録。
                    if seg_observations.is_empty() {
                        if let Err(e) = log.record(&event) {
                            debug_log(&format!("観察ログ記録エラー: {e}"));
                        }
                    } else {
                        let mut any_non_default = false;
                        for (r, surf, cands, picked) in &seg_observations {
                            if r.is_empty() || surf.is_empty() {
                                continue;
                            }
                            if *picked > 0 {
                                any_non_default = true;
                            }
                            let ev = ObservationEvent::commit_with_candidates(
                                r.as_str(),
                                surf.as_str(),
                                cands.clone(),
                                Some(*picked),
                            );
                            if let Err(e) = log.record(&ev) {
                                debug_log(&format!("観察ログ(文節)記録エラー: {e}"));
                            }
                        }
                        // 複合語の学習: 非既定の選択を含む segmented 確定は、**文全体**の
                        // 読み→表層も記録する。単字の曖昧文節 (か→課) は bare では学習
                        // できない (恒等 か→か が支配するため extract がスキップ) ので、
                        // 文脈ごと (じょうほうこうかいか→情報公開課) で覚える。次回は
                        // has_whole_correction 経由で flat 優先・注入される (だいじょうぶ
                        // と同じ仕組み)。ユーザー報告「情報公開課 が何回選んでも学習されない」。
                        if any_non_default
                            && !reading.is_empty()
                            && reading.as_str() != decision.commit_text.as_str()
                        {
                            let whole = ObservationEvent::commit_with_candidates(
                                reading.as_str(),
                                decision.commit_text.as_str(),
                                Vec::new(),
                                Some(1),
                            );
                            if let Err(e) = log.record(&whole) {
                                debug_log(&format!("観察ログ(複合語)記録エラー: {e}"));
                            }
                        }
                    }
                    if let Some(prev_surface) = &correction {
                        let corr = ObservationEvent::correction(
                            reading.as_str(),
                            prev_surface.as_str(),
                            decision.commit_text.as_str(),
                        );
                        if let Err(e) = log.record(&corr) {
                            debug_log(&format!("訂正イベント記録エラー: {e}"));
                        }
                    }
                });
                // フレーズ予測 (#187 Step③): 複数文節の確定を定型句として記録 (常時ON・
                // オプトイン不要)。次回 Space 変換時に前方一致で候補へ出す土台 (Step④)。
                // datetime は上の is_datetime_commit ガードで既に除外済み。単一文節・短い語は
                // note_phrase_commit 内のゲートで弾く (= Layer 0 に任せる)。
                crate::state::note_phrase_commit(
                    reading.as_str(),
                    decision.commit_text.as_str(),
                    seg_observations.len(),
                );

                // ①② を反映: 確定後に観察ログから訂正選好を再生成して稼働エンジンへ
                // 適用する。これで「選んだら次から上位」が手動 relearn 無しで効く
                // (ユーザー報告「5回選んでも治らない」の修正)。
                // ★ 再学習は observations.jsonl (実機 15MB) を read/parse する重い処理なので
                // **毎確定の同期実行ではなくデバウンス**する。超高速連続確定でメインスレッドが
                // 刻々止まり、クライアントが確定直後テキストを落とす「全消え」を防ぐ
                // (2026-11 メンテナ報告「少し待って欲しい」)。バーストが落ち着いた直後に
                // 1 回走るので「次から上位」は従来どおり効く。
                crate::state::schedule_auto_relearn();
            }
        }
    }

    /// 取消を実行
    fn do_cancel(&self, client: &AnyObject) {
        let mut state = self.ivars().state.borrow_mut();
        state.reset();
        drop(state);
        *self.ivars().score_edit.borrow_mut() = None;

        Self::hide_candidate_panel();

        Self::insert_text_on_client(client, "");
    }

    /// バックスペース処理
    fn do_backspace(&self, client: &AnyObject) {
        let mut state = self.ivars().state.borrow_mut();

        // 削除対象の決定は純粋関数 `crate::commit::decide_backspace` に委譲
        // (テスト基盤 #6)。実際の mutation と描画はここで行う。
        let action = crate::commit::decide_backspace(
            state.candidates.is_some() || state.segmented.is_some(),
            state.romaji.buffer().is_empty(),
            state.composition.chars().count(),
        );

        match action {
            BackspaceAction::ClearConversion => {
                // 変換結果 (flat / segmented 両方) をクリアして未確定表示に戻す
                state.candidates = None;
                state.segmented = None;
                // ライブ変換 ON なら平仮名でなく推測漢字で未確定表示 (#229・打鍵中と一貫)。
                let display = self.composing_display(&state);
                drop(state);
                Self::hide_candidate_panel();
                Self::set_marked_text_on_client(client, &display);
            }
            BackspaceAction::ClearRomajiEndComposing => {
                state.romaji.clear();
                state.is_composing = false;
                drop(state);
                // ★ 最後の1文字/バッファを消して未確定が空になる場合、insertText("") では
                //   一部クライアント (Claude Code 等) がマーク末尾を消さず「最後の1文字だけ
                //   消えない (2回押しが要る)」症状になる。setMarkedText("") で実マーク範囲を
                //   空に置換して確実にクリアする (2026-09 ユーザー報告)。
                Self::set_marked_text_on_client(client, "");
            }
            BackspaceAction::ClearRomajiRedisplay => {
                state.romaji.clear();
                // buffer を消すと安定境界になるので、ライブ ON なら推測漢字で再表示 (#229)。
                let display = self.composing_display(&state);
                drop(state);
                Self::set_marked_text_on_client(client, &display);
            }
            BackspaceAction::PopCompositionEndComposing => {
                state.composition.pop();
                state.is_composing = false;
                drop(state);
                // 最後の1文字を消して空になる → setMarkedText("") で確実にクリア (上記)。
                Self::set_marked_text_on_client(client, "");
            }
            BackspaceAction::PopCompositionRedisplay => {
                state.composition.pop();
                // 1 文字削ったあとの読みを、ライブ ON なら推測漢字で再表示 (#229)。
                let display = self.composing_display(&state);
                drop(state);
                Self::set_marked_text_on_client(client, &display);
            }
            BackspaceAction::EndComposing => {
                state.is_composing = false;
                drop(state);
                Self::set_marked_text_on_client(client, "");
            }
        }
    }

    // --- 候補ウィンドウ (singleton CustomCandidatePanel) ---------------

    /// 候補の出所バッジ文字列 (出所バッジ表示トグル ON のときだけ使う)。
    ///
    /// **自分由来の候補だけ**に印を付ける。`System` (libakaza 統計エンジン / 静的辞書 /
    /// かな・カナ・代替読み = エンジン既定) は大半を占めるので無印にして視覚ノイズを抑える。
    /// 「無印 = 既定、印あり = 自分の履歴/登録」という読み方になる。
    fn source_badge(source: CandidateSource) -> &'static str {
        match source {
            CandidateSource::Learned => "学習", // Layer0 頻度学習 (過去に自分が選んだ)
            CandidateSource::User => "個人",    // 単語登録 / Layer2 訂正選好
            CandidateSource::System => "",      // エンジン既定 (無印)
        }
    }

    /// 候補ウィンドウを表示する (自前 NSPanel)
    ///
    /// 現在の `state.candidates` を CustomPanel に流し、`client` の
    /// `firstRectForCharacterRange:actualRange:` で marked text の screen 座標を
    /// 取得してパネルを直下に配置する。
    /// 候補パネルに出す表示文字列 (surface) を作る。
    ///
    /// スコアは文字列に混ぜず別経路 ([`Self::panel_scores`]) で渡す。こうすることで
    /// パネル側がスコア部分だけに小フォント・色を付けられる (#183 スコア透明化の美化)。
    fn panel_items(candidates: &CandidateList) -> Vec<String> {
        candidates.iter().map(|x| x.surface.clone()).collect()
    }

    /// 候補パネルに併記するスコア列を作る (スコア表示トグル ON のときだけ `Some`)。
    ///
    /// items と同じ長さ・同じ並び。パネルは surface の後に小さい等幅数字で
    /// 正=緑/負=オレンジ に色分けして添える (= `--explain` のパネル版、#183)。
    /// OFF (既定) は `None` = 併記無し。表示専用でエンジン・順位には一切影響しない。
    fn panel_scores(candidates: &CandidateList, score_on: bool) -> Option<Vec<i32>> {
        score_on.then(|| candidates.iter().map(|x| x.score).collect())
    }

    fn show_candidate_panel(&self, client: &AnyObject) {
        let score_on = crate::state::candidate_score_visible();
        let (snapshot, reading) = {
            let state = self.ivars().state.borrow();
            let reading = state.composition.clone();
            let badge_on = crate::state::candidate_source_badge_enabled();
            let snap = state.candidates.as_ref().map(|c| {
                let items = Self::panel_items(c);
                let scores = Self::panel_scores(c, score_on);
                let badges: Option<Vec<String>> = badge_on.then(|| {
                    c.iter()
                        .map(|x| Self::source_badge(x.source).to_string())
                        .collect()
                });
                (
                    items,
                    c.selected_index(),
                    Self::panel_segments(&state),
                    badges,
                    scores,
                )
            });
            (snap, reading)
        };
        let Some((items, selected, seg_info, badges, scores)) = snapshot else {
            return;
        };
        // スコア編集モード (#228, ⇧↑) が有効なら、その入力プロンプトを最優先でフッターに出す。
        // そうでなければ単語登録ヒント: 今の読みが「直前に別読みで出した語」の登録対象なら、
        // 候補ウィンドウ末尾に「⇥ Tab:「駒谷」を登録」を出す。
        let hint = self.score_edit_prompt().or_else(|| {
            crate::state::pending_registration_for(&reading)
                .map(|surface| format!("⇥ Tab:「{surface}」を登録"))
        });
        let position = Self::caret_screen_point(client);
        debug_log(&format!(
            "show_candidate_panel: items={} selected={selected} pos=({:.1},{:.1})",
            items.len(),
            position.x,
            position.y
        ));
        with_custom_panel(|panel| {
            if let Some(panel) = panel {
                panel.set_registration_hint(hint.clone());
                let badges = badges.as_deref();
                let scores = scores.as_deref();
                if let Some((segs, focused)) = &seg_info {
                    panel
                        .set_candidates_segmented(&items, selected, segs, *focused, badges, scores);
                } else {
                    panel.set_candidates(&items, selected, badges, scores);
                }
                let visible = panel.show_at(position);
                debug_log(&format!(
                    "show_candidate_panel: after show_at isVisible={visible}"
                ));
            } else {
                debug_log("show_candidate_panel: panel not initialized");
            }
        });
    }

    /// segmented モードのとき、パネルヘッダ用に全文節の現在 surface と focused を返す。
    /// 単一文節 (segment 数 1) は分割表示の意味がないので `None` (= ヘッダ無し)。
    fn panel_segments(state: &InputState) -> Option<(Vec<String>, usize)> {
        let segmented = state.segmented.as_ref()?;
        if segmented.segments.len() < 2 {
            return None;
        }
        let segs: Vec<String> = segmented
            .segments
            .iter()
            .map(|s| s.surface().unwrap_or_default().to_string())
            .collect();
        Some((segs, segmented.focused))
    }

    /// 候補ウィンドウを隠す (singleton; 全 controller から共有)
    fn hide_candidate_panel() {
        with_custom_panel(|panel| {
            if let Some(panel) = panel {
                if panel.is_visible() {
                    debug_log("hide_candidate_panel");
                    panel.hide();
                }
            }
        });
    }

    /// `state.candidates.selected` の変化をパネル表示に反映する。
    ///
    /// `set_candidates` を呼び直して再描画する (selected も同時に反映)。
    /// state borrow と panel borrow を別スコープに分けて RefCell の二重借用を回避。
    fn sync_panel_selection(&self, _line_number: usize) {
        let score_on = crate::state::candidate_score_visible();
        let snapshot = {
            let state = self.ivars().state.borrow();
            let badge_on = crate::state::candidate_source_badge_enabled();
            state.candidates.as_ref().map(|c| {
                let items = Self::panel_items(c);
                let scores = Self::panel_scores(c, score_on);
                let badges: Option<Vec<String>> = badge_on.then(|| {
                    c.iter()
                        .map(|x| Self::source_badge(x.source).to_string())
                        .collect()
                });
                (
                    items,
                    c.selected_index(),
                    Self::panel_segments(&state),
                    badges,
                    scores,
                )
            })
        };
        let Some((items, selected, seg_info, badges, scores)) = snapshot else {
            return;
        };
        debug_log(&format!("sync_panel_selection: selected={selected}"));
        with_custom_panel(|panel| {
            if let Some(panel) = panel {
                if panel.is_visible() {
                    let badges = badges.as_deref();
                    let scores = scores.as_deref();
                    if let Some((segs, focused)) = &seg_info {
                        panel.set_candidates_segmented(
                            &items, selected, segs, *focused, badges, scores,
                        );
                    } else {
                        panel.set_candidates(&items, selected, badges, scores);
                    }
                }
            }
        });
    }

    /// 文節フォーカスを前後に動かす (segmented モードのみ)。
    ///
    /// `forward = true` で次の文節、`false` で前の文節へ。
    /// 現在の focused の selected を保存してから focus を動かし、
    /// 新しい focused の candidates を `state.candidates` に load する。
    /// marked text は全文節の current_surface() で更新、panel は新文節の候補で再描画。
    ///
    /// segmented モードでない (= 単一文節 or libakaza fail) 場合は Bool::YES を
    /// 返してイベントを消費するだけ (= 何もしない、host にも渡さない)。
    /// これは未確定中に host のカーソル移動を呼ばないため。
    fn handle_segment_focus_shift(&self, client: &AnyObject, forward: bool) -> Bool {
        let mut new_focused: Option<usize> = None;
        let mut new_surface: Option<String> = None;
        let mut new_candidates: Option<CandidateList> = None;
        let mut new_focus_range: Option<(usize, usize)> = None;

        {
            let mut state = self.ivars().state.borrow_mut();
            // sync back + focus 移動の判定は純粋関数
            // `crate::commit::apply_segment_focus_shift` に委譲 (テスト基盤 #7)。
            // (borrow checker 回避のため、まず candidates から index を取り出してから segmented を mut 借用)
            let candidates_sel = state.candidates.as_ref().map(|c| c.selected_index());
            if let Some(segmented) = state.segmented.as_mut() {
                let (focused, surface) =
                    crate::commit::apply_segment_focus_shift(segmented, candidates_sel, forward);
                new_focused = Some(focused);
                new_surface = Some(surface);
                new_focus_range = Some(segmented.focused_surface_range_utf16());
                new_candidates = Some(Self::candidate_list_from_segment(segmented, focused));
            }
            // 文節フォーカスを移したら F9/F10 の英数連打サイクルをリセットする。
            // これが無いと、別の文節へ移って F9 を押したとき前の文節での段階
            // (大文字/先頭大文字) を引き継いでしまう (#250)。
            state.fkey_alnum_stage = 0;
            if let Some(list) = new_candidates.take() {
                state.candidates = Some(list);
            }
        }

        if let (Some(focused), Some(surface), Some((start, len))) =
            (new_focused, new_surface, new_focus_range)
        {
            debug_log(&format!(
                "handle_segment_focus_shift: forward={forward} new_focused={focused}"
            ));
            Self::set_marked_text_focused(client, &surface, start, len);
            // panel を新文節の候補で再描画
            self.show_candidate_panel(client);
        }

        Bool::YES
    }

    /// ⌥←→: いま選んでいる候補のスコアを `delta` だけ微調整し、`manual_score.json` に
    /// 保存して新しい並びを即反映する (#228)。候補が出ていない / 読みが空なら消費して no-op。
    ///
    /// 調整した表層に選択を残すので、押しっぱなしで同じ候補を上げ下げし続けられる。
    /// **現在の mode (flat / segmented) は保ったまま再変換する**: 手動スコアは文節分割に
    /// 影響しないので、同じ読みを同じ経路に通せば同じ分割・同じ flat 列が再現し、候補順だけが
    /// 新しいバイアスで並び替わる (mode を再判定しないので nn 曖昧語が勝手に segmented 化しない)。
    ///
    /// nudge のキーは `apply_*_manual_scores` と揃える: segmented=focused 文節の読み /
    /// flat=composition。両経路に効かせるのが肝 ([[nuko-ime-segment-frequency-gap]] の教訓)。
    /// いまスコア調整すべき対象 = (nudge のキー読み, 選択表層, segmented plan)。
    ///
    /// キーは `apply_*_manual_scores` と揃える: segmented=focused 文節の読み / flat=composition。
    /// `Some((全文読み, focus))` が segmented、`None` が flat。候補が無い / 選択が無い /
    /// focused 文節の読みが空 / flat で composition が空、のときは `None` (= 対象なし)。
    /// ⌥←→ (nudge) と ⇧↑ (スコア編集モード) の両方が同じ対象を使う。
    fn manual_score_target(&self) -> Option<ManualScoreTarget> {
        let state = self.ivars().state.borrow();
        let candidates = state.candidates.as_ref()?;
        let sel = candidates.selected()?;
        let surface = sel.surface.clone();
        match state.segmented.as_ref() {
            Some(seg) => match seg.focused_segment() {
                Some(fseg) if !fseg.reading.is_empty() => Some((
                    fseg.reading.clone(),
                    surface,
                    Some((state.composition.clone(), seg.focused)),
                )),
                _ => None,
            },
            None => {
                if state.composition.is_empty() {
                    return None;
                }
                Some((state.composition.clone(), surface, None))
            }
        }
    }

    fn adjust_manual_score(&self, client: &AnyObject, delta: i32) -> Bool {
        // plan = (nudge のキー読み, 選択表層, Some((全文読み, focus))=segmented / None=flat)
        let Some((nudge_reading, surface, seg_plan)) = self.manual_score_target() else {
            return Bool::YES; // 対象なし → 何もしない
        };

        // nudge + 永続化 (ManualScoreStore は churn-free・冪等)。
        let new_bias = with_engine_mut(|engine| {
            let b = engine.nudge_manual_score(&nudge_reading, &surface, delta);
            if let Some(path) = crate::state::manual_score_path() {
                if let Err(e) = engine.save_manual_scores(&path) {
                    warn!(error = %e, "manual_score.json の保存に失敗");
                }
            }
            b
        });
        debug_log(&format!(
            "adjust_manual_score: reading='{nudge_reading}' surface='{surface}' delta={delta} bias={new_bias} segmented={}",
            seg_plan.is_some()
        ));

        // mode を保ったまま再変換 → 調整した表層に選択を戻す。segmented は分割境界を維持する
        // (whole_reading は使わない: 境界は現在の state.segmented から取る)。
        match seg_plan {
            Some((_whole_reading, focus)) => self.rescore_segmented(client, focus),
            None => self.rescore_flat(client, &nudge_reading, &surface),
        }
        Bool::YES
    }

    /// スコア編集モード (#228, ⇧↑) に入る。選んでいる候補の手動スコアを数値で直接指定する。
    ///
    /// 対象 (読み/表層/segmented plan) を [`Self::manual_score_target`] で確定し、入室時点の
    /// 既存バイアスを `current` に控えてプロンプトに出す。以降 handleEvent は数字 / Enter /
    /// Esc / Backspace を [`Self::handle_score_edit_key`] に横取りさせる。対象が無ければ no-op。
    fn enter_score_edit(&self, client: &AnyObject) -> Bool {
        let Some((reading, surface, seg_plan)) = self.manual_score_target() else {
            return Bool::YES;
        };
        // 入室時点のその候補の実効スコア (= パネルに出ている数値)。選択候補から取る。
        let effective = {
            let state = self.ivars().state.borrow();
            state
                .candidates
                .as_ref()
                .and_then(|c| c.selected())
                .map_or(0, |c| c.score)
        };
        // 素点 = 実効 − 現在の手動バイアス。確定時に「打った値 − base」を手動バイアスに置けば
        // 実効スコアが打った値になる (絶対指定)。
        let bias = with_engine(|e| e.manual_score_bias(&reading, &surface));
        let base = effective.saturating_sub(bias);
        *self.ivars().score_edit.borrow_mut() = Some(ScoreEditState {
            reading,
            surface,
            seg_plan,
            buffer: String::new(),
            effective,
            base,
        });
        // プロンプト (編集中の buffer と現在の実効スコア) をパネル下部に出す。
        self.show_candidate_panel(client);
        Bool::YES
    }

    /// スコア編集モード中のキー。数字 / `-` は buffer へ、Enter=確定・Esc=取消・Backspace=1桁削除。
    /// それ以外は握り潰して (Bool::YES) モードを維持する (composition へは一切流さない)。
    fn handle_score_edit_key(&self, key_code: u16, event: &NSEvent, client: &AnyObject) -> Bool {
        const KEYCODE_RETURN: u16 = 0x24;
        const KEYCODE_ENTER: u16 = 0x4C; // テンキー Enter
        const KEYCODE_ESC: u16 = 0x35;
        const KEYCODE_BACKSPACE: u16 = 0x33;
        match key_code {
            KEYCODE_RETURN | KEYCODE_ENTER => self.score_edit_apply(client),
            KEYCODE_ESC => self.score_edit_cancel(client),
            KEYCODE_BACKSPACE => {
                {
                    let mut edit = self.ivars().score_edit.borrow_mut();
                    if let Some(e) = edit.as_mut() {
                        e.buffer.pop();
                    }
                }
                self.show_candidate_panel(client);
                Bool::YES
            }
            _ => {
                // 生 NSEvent の characters() は IME 前の物理キー文字 → 日本語モードでも "1" "-"。
                if let Some(s) = event.characters() {
                    let mut changed = false;
                    {
                        let mut edit = self.ivars().score_edit.borrow_mut();
                        if let Some(e) = edit.as_mut() {
                            for ch in s.to_string().chars() {
                                if Self::score_edit_push_char(&mut e.buffer, ch) {
                                    changed = true;
                                }
                            }
                        }
                    }
                    if changed {
                        self.show_candidate_panel(client);
                    }
                }
                Bool::YES
            }
        }
    }

    /// buffer に 1 文字取り込む。受理したら true。
    /// 受理: ASCII 数字、先頭のみ `-` (符号)。桁数は i32 の範囲に収まる 8 文字 (符号込み) で打ち止め。
    fn score_edit_push_char(buffer: &mut String, ch: char) -> bool {
        const MAX_LEN: usize = 8; // 例 -2000000 (符号 + 7 桁)
        if buffer.len() >= MAX_LEN {
            return false;
        }
        // 受理: ASCII 数字、または先頭のみ `-` (符号)。
        let accept = ch.is_ascii_digit() || (ch == '-' && buffer.is_empty());
        if accept {
            buffer.push(ch);
        }
        accept
    }

    /// スコア編集モードを確定する。buffer を「目標の実効スコア」と解釈し、手動バイアス=
    /// `目標 − base` を `set_manual_score` で置いて実効スコアを目標値にする (絶対指定)。
    /// 保存後モードを抜けて再変換・パネル更新。buffer が空 / 符号のみ / 解釈不能なら取消 (無変更)。
    fn score_edit_apply(&self, client: &AnyObject) -> Bool {
        let Some(edit) = self.ivars().score_edit.borrow_mut().take() else {
            return Bool::YES;
        };
        // 空 / "-" だけ → 取消 (何もしない)。
        let target: Option<i32> = match edit.buffer.parse::<i64>() {
            Ok(v) => Some(v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32),
            Err(_) => None,
        };
        let Some(target) = target else {
            // 無効入力は取消と同じ (モードは既に take 済み)。
            self.show_candidate_panel(client);
            return Bool::YES;
        };
        // 手動バイアス = 目標実効スコア − 素点。set_manual_score が ±MAX にクランプする。
        let bias = target.saturating_sub(edit.base);
        let new_bias = with_engine_mut(|engine| {
            let b = engine.set_manual_score(&edit.reading, &edit.surface, bias);
            if let Some(path) = crate::state::manual_score_path() {
                if let Err(e) = engine.save_manual_scores(&path) {
                    warn!(error = %e, "manual_score.json の保存に失敗");
                }
            }
            b
        });
        debug_log(&format!(
            "score_edit_apply: reading='{}' surface='{}' target={target} base={} bias={new_bias} segmented={}",
            edit.reading,
            edit.surface,
            edit.base,
            edit.seg_plan.is_some()
        ));
        // モードを保ったまま再変換 → 指定した表層に選択を戻す (adjust_manual_score と同じ)。
        // segmented は分割境界を維持する (whole_reading は使わない)。
        match edit.seg_plan {
            Some((_whole_reading, focus)) => self.rescore_segmented(client, focus),
            None => self.rescore_flat(client, &edit.reading, &edit.surface),
        }
        Bool::YES
    }

    /// スコア編集モードを取消す (無変更)。パネルは通常ヒントに戻して再描画する。
    fn score_edit_cancel(&self, client: &AnyObject) -> Bool {
        *self.ivars().score_edit.borrow_mut() = None;
        self.show_candidate_panel(client);
        Bool::YES
    }

    /// スコア編集モードが有効ならパネル下部に出すプロンプト文字列を返す。
    /// 例: `✎ この候補を何点に? 600000 ｜現在 500335pt  Enter=決定 Esc=やめる BS=1字消す`。
    /// buffer が空なら数値部は `_`。「現在」はその候補の実効スコア (パネル表示値と一致)。
    fn score_edit_prompt(&self) -> Option<String> {
        let edit = self.ivars().score_edit.borrow();
        let e = edit.as_ref()?;
        let typed = if e.buffer.is_empty() {
            "_".to_string()
        } else {
            e.buffer.clone()
        };
        Some(format!(
            "✎ 何点にする? {typed} ｜現在 {}pt   Enter=決定  Esc=やめる  BS=1字消す",
            e.effective
        ))
    }

    /// flat モードで手動スコア調整後に再変換し、`surface` を選択し直して panel/marked を更新する。
    fn rescore_flat(&self, client: &AnyObject, reading: &str, surface: &str) {
        let ctx = self.ivars().state.borrow().context.clone();
        let Ok(mut candidates) = with_engine(|engine| engine.convert(reading, &ctx)) else {
            return;
        };
        let idx = candidates.iter().position(|c| c.surface == surface);
        if let Some(idx) = idx {
            candidates.select(idx);
        }
        let display = candidates
            .selected()
            .map(|c| c.surface.clone())
            .unwrap_or_default();
        {
            let mut state = self.ivars().state.borrow_mut();
            state.segmented = None;
            state.candidates = Some(candidates);
        }
        Self::set_marked_text_on_client(client, &display);
        self.show_candidate_panel(client);
    }

    /// segmented モードで手動スコア調整後に **現在の文節境界を保ったまま** 再変換し、
    /// focus と各文節の選択を復元して panel/marked を更新する。
    ///
    /// 読みから自動分割し直す `convert_segmented` ではなく
    /// [`ConversionEngine::reconvert_segmented_preserving`] を使う。自動分割だと、ユーザーが
    /// Shift+←→ で切り直した (まだ未確定=学習ストア未登録の) 区切りが失われて元の分割に
    /// 戻ってしまうため (2026-11 ユーザー報告)。分割は不変なので focus index は有効。
    fn rescore_segmented(&self, client: &AnyObject, focus: usize) {
        let old = { self.ivars().state.borrow().segmented.clone() };
        let Some(old) = old else {
            return;
        };
        #[cfg(feature = "akaza")]
        let built = with_engine(|engine| engine.reconvert_segmented_preserving(&old));
        #[cfg(not(feature = "akaza"))]
        let built: nuko_core::error::Result<
            Option<nuko_core::conversion::SegmentedConversion>,
        > = Ok(None);
        let Ok(Some(mut seg)) = built else {
            return;
        };
        // 各文節の選択 (focused の scored surface を含む) を読み一致で復元 → focus を戻す。
        Self::restore_segment_selections(&mut seg, &old);
        seg.focus(focus);
        let combined = seg.current_surface();
        let (start, len) = seg.focused_surface_range_utf16();
        let focused_list = Self::candidate_list_from_segment(&seg, seg.focused);
        {
            let mut state = self.ivars().state.borrow_mut();
            state.segmented = Some(seg);
            state.candidates = Some(focused_list);
        }
        Self::set_marked_text_focused(client, &combined, start, len);
        self.show_candidate_panel(client);
    }

    /// flat モード (segmented=None) で Shift+←→ が押されたとき、現在の読みから
    /// 文節分割を組んで **文節編集モードに入る**。
    ///
    /// nn 曖昧語 (ん+な行) 等で flat に落ちた入力は文節が無く、Shift+←→ による
    /// 境界調整も文節ごとの候補選択もできなかった。この押下で `convert_segmented` を
    /// (nn 判定を無視して) 直接呼び、segmented モードに切替える。**辞書登録の有無に
    /// 依らない純粋な機構** (ユーザー要望 2026-09「登録の有無に関わらず割れるべき、
    /// エッジケースは無限」)。
    ///
    /// - **2 文節以上**: 提示のみ (以降の ←→ 移動 / Shift+←→ 伸縮 / 候補選択が使える)。
    /// - **1 文節** (例:「みのさん」): 提示だけでは flat と見分けが付かず「効かない」と
    ///   見えるので、要求された伸縮を即適用して **可視的に分割** する
    ///   (Shift+← で「みのさ|ん」→ さらに「みの|さん」)。extend_left は 1 文節を
    ///   末尾 1 文字で割る (`nuko_core::conversion::extend_clause`)。
    ///
    /// 読みが空 / 0 文節 / libakaza 無効なら何もせず `Bool::YES` で消費する。
    #[cfg(feature = "akaza")]
    fn enter_segmented_from_flat(&self, client: &AnyObject, extend_right: bool) -> Bool {
        let reading = {
            let state = self.ivars().state.borrow();
            state.composition.clone()
        };
        if reading.is_empty() {
            return Bool::YES;
        }
        let built = with_engine(|engine| engine.convert_segmented(&reading));
        let Ok(Some(seg)) = built else {
            return Bool::YES;
        };
        if seg.segments.is_empty() {
            return Bool::YES;
        }
        let single = seg.segments.len() == 1;
        debug_log(&format!(
            "enter_segmented_from_flat: '{reading}' → {} segments (single={single})",
            seg.segments.len()
        ));
        let surface = seg.current_surface();
        let (focus_start, focus_len) = seg.focused_surface_range_utf16();
        let focused_candidates = Self::candidate_list_from_segment(&seg, seg.focused);
        {
            let mut state = self.ivars().state.borrow_mut();
            state.segmented = Some(seg);
            state.candidates = Some(focused_candidates);
        }
        if single {
            // 単一文節はそのまま提示しても flat と同じ見た目 → 要求された伸縮を即適用して
            // 割る。state.segmented は Some になったので通常の伸縮ロジックに委譲。
            return self.handle_segment_resize(client, extend_right);
        }
        Self::set_marked_text_focused(client, &surface, focus_start, focus_len);
        self.show_candidate_panel(client);
        Bool::YES
    }

    /// focused 文節を伸縮する (Shift+→ で伸長 / Shift+← で縮小、segmented モードのみ)。
    ///
    /// libakaza に `force_ranges` で再変換させ、新しい `SegmentedConversion` に
    /// 差し替えて marked text と panel を更新する。
    ///
    /// segmented でない / これ以上伸縮できない / akaza 無効の場合は何もせず
    /// `Bool::YES` で消費する (未確定中に host の選択範囲拡張を呼ばないため)。
    fn handle_segment_resize(&self, client: &AnyObject, extend_right: bool) -> Bool {
        // 1. 現在の segmented を clone で取り出す (engine 呼び出し中に state を借りないため)
        let segmented = {
            let state = self.ivars().state.borrow();
            state.segmented.clone()
        };
        debug_log(&format!(
            "handle_segment_resize: extend_right={extend_right} segmented={} (None=flat→文節生成を試みる)",
            segmented.is_some()
        ));
        let Some(segmented) = segmented else {
            // segmented でない (flat / 単一文節) → その場で文節分割を組んで
            // **文節編集モードに入る**。nn 曖昧語 (ん+な行) 等で flat に落ちた入力でも、
            // 手動で文節を出して境界調整・文節ごとの候補選択ができるようにする
            // (2026-09 ユーザー要望「文節が無いとき文節を追加できない」)。
            #[cfg(feature = "akaza")]
            {
                return self.enter_segmented_from_flat(client, extend_right);
            }
            #[cfg(not(feature = "akaza"))]
            {
                return Bool::YES;
            }
        };

        // 2. エンジンで伸縮再変換 (akaza 有効時のみ実効)
        #[cfg(feature = "akaza")]
        let resized = with_engine(|engine| engine.resize_segment(&segmented, extend_right));
        #[cfg(not(feature = "akaza"))]
        let resized: nuko_core::error::Result<
            Option<nuko_core::conversion::SegmentedConversion>,
        > = {
            let _ = (&segmented, extend_right);
            Ok(None)
        };

        let mut new_seg = match resized {
            Ok(Some(s)) => s,
            Ok(None) => return Bool::YES, // 伸縮不可: 消費して no-op
            Err(e) => {
                debug_log(&format!("handle_segment_resize: error {e}"));
                return Bool::YES;
            }
        };

        // 伸縮した文節以外は、前に選んだ候補を読み一致で復元する。これが無いと
        // 「別の文節を Shift で調整すると、先に選んだ候補 (阿部 等) が既定 (安倍) に
        // 戻る」(2026-09 ユーザー報告)。伸縮した文節は読みが変わるので既定のまま。
        Self::restore_segment_selections(&mut new_seg, &segmented);

        // 3. state 差し替え + UI 更新
        let surface = new_seg.current_surface();
        let focused = new_seg.focused;
        let (focus_start, focus_len) = new_seg.focused_surface_range_utf16();
        let focused_candidates = Self::candidate_list_from_segment(&new_seg, focused);
        {
            let mut state = self.ivars().state.borrow_mut();
            state.segmented = Some(new_seg);
            state.candidates = Some(focused_candidates);
            // この入力は明示的に切り直された → 確定時に文節位置を学習する。
            state.segment_resized = true;
        }
        debug_log(&format!(
            "handle_segment_resize: extend_right={extend_right} focused={focused} surface='{surface}'"
        ));
        Self::set_marked_text_focused(client, &surface, focus_start, focus_len);
        self.show_candidate_panel(client);
        Bool::YES
    }

    /// パネル表示位置を返す (マルチスクリーン対応、マウス近くに配置)。
    ///
    /// ## 経緯
    ///
    /// - PR #34 / #36: `firstRectForCharacterRange:` 経由のカーソル取得 →
    ///   実機で `rect=(0,0,0,0)` を返す client が多く失敗
    /// - PR #37: 常に `NSScreen::mainScreen()` 中央 → マルチスクリーンで
    ///   user が見ていない screen に panel が出る可能性 (ユーザー指摘)
    /// - 本 PR (PR #38, v3.3): **マウスカーソルがある screen を特定して、
    ///   マウス位置の少し下にパネルを置く**
    ///
    /// `NSEvent::mouseLocation()` は **window server から見た global 座標** を返す。
    /// 全 NSScreen をスキャンして、frame に mouseLocation が含まれる screen を
    /// マウスのある screen と判定する。
    ///
    /// `client` 引数は将来の caret 直接追従用に残す (現状は未使用)。
    fn caret_screen_point(_client: &AnyObject) -> NSPoint {
        let mtm =
            MainThreadMarker::new().expect("controller callbacks must run on the main thread");
        let mouse = NSEvent::mouseLocation();
        debug_log(&format!(
            "caret_screen_point: mouseLocation=({:.1},{:.1})",
            mouse.x, mouse.y
        ));

        // 全 screen を走査してマウスのある screen を見つける
        let screens = NSScreen::screens(mtm);
        let target_screen = (0..screens.count())
            .find_map(|i| {
                let screen = screens.objectAtIndex(i);
                let frame = screen.frame();
                if mouse.x >= frame.origin.x
                    && mouse.x < frame.origin.x + frame.size.width
                    && mouse.y >= frame.origin.y
                    && mouse.y < frame.origin.y + frame.size.height
                {
                    Some(screen)
                } else {
                    None
                }
            })
            .or_else(|| NSScreen::mainScreen(mtm));

        let Some(screen) = target_screen else {
            debug_log("caret_screen_point: no screen found, using (400, 400)");
            return NSPoint::new(400.0, 400.0);
        };

        let visible = screen.visibleFrame();
        debug_log(&format!(
            "caret_screen_point: target screen visibleFrame origin=({:.1},{:.1}) size=({:.1},{:.1})",
            visible.origin.x, visible.origin.y, visible.size.width, visible.size.height
        ));

        // パネル top-left をマウス位置の **下** に置く。
        // setFrameTopLeftPoint は y-up 座標 (= y が上方向) なので、
        // マウスの y より小さい y を渡せばマウスの「下」になる。
        // マウス直下 (= y を 4px 下げる) で目障りでない程度に近く。
        let mut x = mouse.x;
        let mut y = mouse.y - 4.0;

        // 画面端でクランプ (panel 幅 280, 想定高さ 220 程度)
        const PANEL_WIDTH: f64 = 280.0;
        const PANEL_HEIGHT_ESTIMATE: f64 = 220.0;
        if x + PANEL_WIDTH > visible.origin.x + visible.size.width {
            x = visible.origin.x + visible.size.width - PANEL_WIDTH;
        }
        if x < visible.origin.x {
            x = visible.origin.x;
        }
        // y は top-left。y - panel_height が画面下 (= visible.origin.y) より
        // 下にならないようにクランプ
        if y - PANEL_HEIGHT_ESTIMATE < visible.origin.y {
            y = visible.origin.y + PANEL_HEIGHT_ESTIMATE;
        }
        // 画面上 (= visible.origin.y + visible.size.height) より上にも行かないよう
        if y > visible.origin.y + visible.size.height {
            y = visible.origin.y + visible.size.height;
        }

        debug_log(&format!("caret_screen_point: final pos=({x:.1},{y:.1})"));
        NSPoint::new(x, y)
    }
}

#[cfg(test)]
mod tests {
    use super::{ascii_to_fullwidth_punctuation, punctuation_variants, NukoInputController};
    use nuko_core::conversion::{Candidate, CandidateSource, Segment, SegmentedConversion};

    fn seg(reading: &str, cands: &[&str]) -> Segment {
        let list: Vec<Candidate> = cands
            .iter()
            .map(|s| Candidate::new(*s, reading).with_source(CandidateSource::System))
            .collect();
        Segment::new(reading, list)
    }

    /// ★ 再変換で文節選択が「読み一致」で復元される (2026-09: 追加入力で選択が
    /// デフォルトに戻る問題の回帰)。
    #[test]
    fn restore_segment_selections_by_reading() {
        // old: [わたし→私(既定でない選択)][の]
        let mut old =
            SegmentedConversion::new(vec![seg("わたし", &["わたし", "私"]), seg("の", &["の"])]);
        old.segments[0].select(1); // 私 を選択

        // new (「。」を足して再変換): 選択はデフォルト(0=わたし)
        let mut new = SegmentedConversion::new(vec![
            seg("わたし", &["わたし", "私"]),
            seg("の", &["の"]),
            seg("。", &["。"]),
        ]);
        assert_eq!(new.segments[0].surface(), Some("わたし"), "復元前は既定");

        NukoInputController::restore_segment_selections(&mut new, &old);

        assert_eq!(
            new.segments[0].surface(),
            Some("私"),
            "★ 読み一致で 私 の選択を復元"
        );
        assert_eq!(
            new.segments[2].surface(),
            Some("。"),
            "新規文節は既定のまま"
        );
    }

    /// ★ 伸縮シナリオ: ある文節を Shift で調整して読みが変わっても、**変わって
    /// いない文節の選択は保持**される (2026-09: 阿部を選んだ後に別文節を Shift
    /// すると安倍に戻る問題の回帰)。
    #[test]
    fn restore_segment_selections_resize_keeps_unchanged() {
        // old: [あべ→阿部(既定でない)][さんにたいして→...]
        let mut old = SegmentedConversion::new(vec![
            seg("あべ", &["安倍", "阿部"]),
            seg("さんにたいして", &["さんに対して"]),
        ]);
        old.segments[0].select(1); // 阿部

        // 伸縮後: [あべ(不変)][さんにた(読み変化)][いして(新)] — 選択は既定
        let mut new = SegmentedConversion::new(vec![
            seg("あべ", &["安倍", "阿部"]),
            seg("さんにた", &["さんにた"]),
            seg("いして", &["いして"]),
        ]);
        NukoInputController::restore_segment_selections(&mut new, &old);
        assert_eq!(
            new.segments[0].surface(),
            Some("阿部"),
            "★ 読み不変の あべ 文節は 阿部 を保持"
        );
    }

    /// ★ 読みが変わった文節には復元しない (誤復元しない)。
    #[test]
    fn restore_segment_selections_skips_reading_mismatch() {
        let mut old = SegmentedConversion::new(vec![seg("き", &["き", "気"])]);
        old.segments[0].select(1); // 気

        let mut new = SegmentedConversion::new(vec![seg("かん", &["かん", "感"])]);
        NukoInputController::restore_segment_selections(&mut new, &old);
        assert_eq!(
            new.segments[0].surface(),
            Some("かん"),
            "★ 読みが違えば既定のまま (誤復元しない)"
        );
    }

    /// ★ 候補を持つ句読点 (? !) は変種リストを返し、第1要素が全角既定。
    #[test]
    fn punctuation_variants_for_question_and_bang() {
        let q = punctuation_variants('?').expect("? は候補あり");
        assert_eq!(q[0], "？", "★ 既定は全角？");
        assert!(q.contains(&"?"), "★ 半角? も選べる");

        let b = punctuation_variants('!').expect("! は候補あり");
        assert_eq!(b[0], "！", "★ 既定は全角！");
        assert!(b.contains(&"!"), "★ 半角! も選べる");

        // 括弧も候補化 (（ ( 「 …)。第1要素が全角既定。
        let open = punctuation_variants('(').expect("( は候補あり");
        assert_eq!(open[0], "（", "★ ( の既定は （");
        assert!(open.contains(&"("), "★ 半角( も選べる");
        assert!(open.contains(&"「"), "★ 「 も選べる");
        let close = punctuation_variants(')').expect(") は候補あり");
        assert_eq!(close[0], "）", "★ ) の既定は ）");
        assert!(close.contains(&"」"), "★ 」 も選べる");

        // 変種の無い句読点は None → 単一候補で seed される (即挿入はしない)
        assert!(
            punctuation_variants(',').is_none(),
            ", は変種なし (単一 seed)"
        );
        assert!(
            punctuation_variants('.').is_none(),
            ". は変種なし (単一 seed)"
        );
        assert!(punctuation_variants('a').is_none(), "英字は対象外");
    }

    /// ? ! は即挿入テーブルにも残るが、実際は punctuation_variants が先に横取りする。
    /// (回帰: 変種テーブルと即挿入テーブルの既定全角が一致していること)
    #[test]
    fn fullwidth_default_matches_variants_first() {
        assert_eq!(ascii_to_fullwidth_punctuation('?'), Some("？"));
        assert_eq!(punctuation_variants('?').unwrap()[0], "？");
        assert_eq!(ascii_to_fullwidth_punctuation('!'), Some("！"));
        assert_eq!(punctuation_variants('!').unwrap()[0], "！");
    }
}

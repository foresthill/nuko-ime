//! テスト可能な commit 決定ロジック (テスト基盤の第 1 弾)
//!
//! ## 経緯
//!
//! ユーザー指摘 (2026-06-10):
//! - 「日本語が打てなくなった」「OSS だったら大事」
//! - 「テスト基盤を作ってほしい」「打てるか? からテスト」
//!
//! controller.rs は `IMKInputController` (NSResponder 系) を継承していて、
//! 直接的な unit test には NSEvent / NSObject の objc2 ランタイムが必要 = ハード。
//!
//! 本モジュールでは「commit 時に何のテキストを確定するか」「どの候補を学習対象
//! とするか」を **純粋関数** として切り出して、ObjC 不要で検証可能にする。
//!
//! ## 設計方針
//!
//! - 入力: `&InputState` (= データの snapshot)
//! - 出力: `CommitDecision` (= commit_text + learn_targets)
//! - 副作用: 一切なし (= state.reset / engine.commit / insert_text は呼び出し側で)
//!
//! controller.rs の `do_commit` / 数字 1-9 ハンドラ / 「他文字打鍵で auto-commit」
//! パスがすべてこの関数を使うように移行することで、データ消失バグ
//! (= focused 文節だけ commit して残り消える系) を unit test で catch できる。

use nuko_core::conversion::{Candidate, SegmentedConversion};

use crate::state::InputState;

/// commit 時に「何を確定するか」と「何を学習するか」を返すデータ
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitDecision {
    /// クライアントに `insertText:` で送る最終文字列
    pub commit_text: String,
    /// `engine.commit` で学習記録する Candidate 群 (順序保持)
    pub learn_targets: Vec<Candidate>,
}

impl CommitDecision {
    /// 何も commit するものが無い (= reset で済む) ケース
    #[must_use]
    pub fn empty() -> Self {
        Self {
            commit_text: String::new(),
            learn_targets: Vec::new(),
        }
    }
}

/// 現在の `InputState` から commit 決定を返す。
///
/// 優先順:
///
/// 1. **segmented モード**: `state.segmented` が `Some` なら、各文節の選択候補を
///    連結した全文を返す。学習は各文節の選択候補を個別に。
///    (= データ消失防止の本丸)
/// 2. **flat 候補モード**: `state.candidates` が `Some` で `selected()` がある
///    なら、その surface を commit。学習は selected を 1 件。
/// 3. **未変換のかなだけ**: `state.composition` (+ romaji buffer flush) を
///    そのまま commit。学習対象なし。
/// 4. **空**: 全て None / 空文字列なら `empty()` を返す。
///
/// `romaji` の buffer は **state を mut で受けないため flush しない**。
/// 呼び出し側で必要なら事前に flush してから本関数に渡すこと。
#[must_use]
pub fn decide_commit(state: &InputState) -> CommitDecision {
    // 1. segmented モード
    if let Some(segmented) = state.segmented.as_ref() {
        let commit_text = segmented.current_surface();
        let learn_targets: Vec<Candidate> = segmented
            .segments
            .iter()
            .filter_map(|s| s.current().cloned())
            .collect();
        return CommitDecision {
            commit_text,
            learn_targets,
        };
    }

    // 2. flat 候補モード
    if let Some(candidates) = state.candidates.as_ref() {
        if let Some(selected) = candidates.selected() {
            return CommitDecision {
                commit_text: selected.surface.clone(),
                learn_targets: vec![selected.clone()],
            };
        }
    }

    // 3. 未変換のかなだけ (= composition そのまま)
    //    romaji buffer の flush は呼び出し側責務 (本関数は state を mut しない)
    let text = state.composition.clone();
    if text.is_empty() {
        return CommitDecision::empty();
    }
    CommitDecision {
        commit_text: text,
        learn_targets: Vec::new(),
    }
}

/// 変換済みの状態で記号・数字を打ったときの振る舞い (テスト基盤)。
///
/// 第 1 要素が既定 (全角)。`?`/`!` のような変種は controller 側で seed する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolInputAction {
    /// **変換済み** (候補 or 文節選択あり): いまの選択を確定・学習してから記号を新規入力。
    ///
    /// これをせず読みに足して再変換すると、ユーザーが選んだ候補 (例: いき→行き) が
    /// 既定候補 (生き) に**巻き戻る** (2026-10 ユーザー報告の不具合)。通常文字の打鍵が
    /// [`decide_commit`] で選択を確定・学習するのと同じ扱いに揃える。
    CommitThenSeed,
    /// **生かな入力中** (未変換だが読みあり): 読みに足して未確定のまま表示。
    ///
    /// 記号・数字で勝手に確定しない (2026-09 ユーザー要望)。Space 変換前の編集を続けられる。
    AppendRaw,
    /// **読みが空** (先頭): 記号・数字を新規に seed する。
    SeedFresh,
}

/// 記号・数字キーを打ったときの振る舞いを決める (純粋関数)。
///
/// - `converted`: 候補 or 文節選択が存在する (= Space 変換済み・ユーザー選択を含みうる)。
/// - `has_reading`: composition か romaji buffer に読みが残っている。
///
/// ## 守りたい不変条件 (過去のバグから抽出)
///
/// 1. **変換済みなら必ず確定してから記号を入れる** — 再変換でユーザーの訂正を
///    巻き戻さない (2026-10)。句読点・顔文字の `(` ・数字すべてに適用。
/// 2. **未変換の生かなは確定しない** — 読みに足して未確定のまま (2026-09)。
#[must_use]
pub fn decide_symbol_input(converted: bool, has_reading: bool) -> SymbolInputAction {
    if converted {
        SymbolInputAction::CommitThenSeed
    } else if has_reading {
        SymbolInputAction::AppendRaw
    } else {
        SymbolInputAction::SeedFresh
    }
}

/// 候補パネル 1 ページに表示する候補数 (数字キー 1-9 に対応)。
///
/// 候補が多いとき、パネルは selected を含む 1 ページ分 (この件数) だけ表示し、
/// 数字キー 1-9 は **現在ページ内の** 候補を選ぶ。候補パネル描画
/// ([`crate::candidate_panel`]) とこの digit 選択ロジックで同じ値を使う。
pub const CANDIDATE_PAGE_SIZE: usize = 9;

/// 数字 1-9 キーが押された時の commit 決定 (テスト基盤 #2)。
///
/// `digit` が `'1'..='9'` で、かつ **現在ページ内** の対応候補が存在するときのみ
/// `Some(CommitDecision)` を返す。現在ページは `selected_index` から決まる
/// (`page = selected / CANDIDATE_PAGE_SIZE`)。digit は **ページ内位置** を指すので、
/// 絶対 index = `page * CANDIDATE_PAGE_SIZE + (digit - '1')`。
///
/// segmented モード時は **focused 文節に絶対 index を反映してから全文連結**
/// (= 既存の数字ハンドラのデータ消失バグを防ぐ。PR #51 で fix した挙動を
/// 純粋関数として固定化)。
///
/// 純粋関数: `state` は immut borrow、segmented mode 時は内部で clone して
/// mutate するため呼び出し側の状態は変わらない。
///
/// # 戻り値
///
/// - `Some(decision)` — 数字選択可能、commit してよい
/// - `None` — 数字でない / 範囲外 / 候補無し
///   呼び出し側は別経路 (= 「他文字打鍵で auto-commit」) にフォールバックする
///
/// **注 (2026-09)**: 「数字キーで候補選択」は controller から**未接続**にした
/// (数字入力を食う不具合が続いたため。数字は常に入力する方針)。ロジックとテストは
/// 将来の限定的な再利用のため残す。
#[must_use]
#[allow(dead_code)]
pub fn decide_digit_select_and_commit(state: &InputState, digit: char) -> Option<CommitDecision> {
    if !('1'..='9').contains(&digit) {
        return None;
    }
    let in_page = (digit as usize) - ('1' as usize);

    let candidates = state.candidates.as_ref()?;
    // 現在表示中ページの先頭 + ページ内位置 = 絶対 index
    let page_start = (candidates.selected_index() / CANDIDATE_PAGE_SIZE) * CANDIDATE_PAGE_SIZE;
    let line_idx = page_start + in_page;
    if line_idx >= candidates.iter().count() {
        return None;
    }

    // segmented モード: focused 文節に line_idx を反映 → 全文連結
    if let Some(segmented) = state.segmented.as_ref() {
        let mut new_segmented = segmented.clone();
        if let Some(seg) = new_segmented.focused_segment_mut() {
            seg.select(line_idx);
        }
        return Some(CommitDecision {
            commit_text: new_segmented.current_surface(),
            learn_targets: new_segmented
                .segments
                .iter()
                .filter_map(|s| s.current().cloned())
                .collect(),
        });
    }

    // flat モード: line_idx の候補だけ
    let picked = candidates.iter().nth(line_idx)?.clone();
    Some(CommitDecision {
        commit_text: picked.surface.clone(),
        learn_targets: vec![picked],
    })
}

/// `didCommandBySelector:` のセレクタ分岐を表す決定 (テスト基盤 #4)。
///
/// controller の `_did_command_impl` は AppKit のセレクタ名 (`insertNewline:` 等)
/// を見て「確定 / 取消 / 削除 / 文節移動 / 候補移動 / パススルー」を分岐していた。
/// この **「セレクタ名 + composing 状態 → アクション」** のマッピングだけを
/// 純粋関数として切り出し、ObjC ランタイム無しで検証可能にする。
///
/// 副作用 (do_commit / do_cancel / 候補移動 / marked text 更新) は引き続き
/// 呼び出し側の責務。本 enum は「何をすべきか」だけを表す。
/// composing 中の特殊キーの動作。方式3 では [`command_for_keycode`] が keyCode から決める。
/// (非 composing・未知キー・文字キーは handleEvent 側で [`KeyAction::PassThrough`] として扱う。)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandAction {
    /// Enter → 確定
    Commit,
    /// Shift+Enter → 確定しつつ「教える」(選んだ候補をモード無視で絶対1位へ)
    CommitTeach,
    /// Escape → 取消
    Cancel,
    /// Backspace → 1 文字削除
    Backspace,
    /// Left → 文節フォーカスを前へ (segmented モードのみ実効)
    FocusShiftLeft,
    /// Right → 文節フォーカスを後ろへ (segmented モードのみ実効)
    FocusShiftRight,
    /// Down → 次候補
    SelectNext,
    /// Up → 前候補
    SelectPrev,
    /// Shift+Left → focused 文節を縮める (segmented のみ)
    ResizeSegmentLeft,
    /// Shift+Right → focused 文節を伸ばす (segmented のみ)
    ResizeSegmentRight,
    /// Option+Right (⌥→) → いま選んでいる候補のスコアを上げる (手動微調整 #228)
    ScoreUp,
    /// Option+Left (⌥←) → いま選んでいる候補のスコアを下げる (手動微調整 #228)
    ScoreDown,
    /// Option+Up (⌥↑) → スコア編集モードに入る (候補パネルでポイントを直接数値指定 #228)
    ScoreEdit,
    /// Tab → 単語登録候補があれば登録 (無ければ素通し)
    RegisterWord,
}

// handleEvent 実装で結線するまで未使用なので dead_code を許可する
// (docs/spikes/method3-migration-plan.md)。純粋関数なので先にテストで固める。
/// ファンクションキー (F6-F10) による文字種変換の種類。
///
/// F6 → ひらがな / F7 → 全角カタカナ / F8 → 半角カタカナ /
/// F9 → 全角英数 / F10 → 半角英数。
///
/// F9/F10 は**かなでなく打った生ローマ字**を変換する (例「howaito」→ ｈｏｗａｉｔｏ / howaito)。
/// 連打で 小文字 → 大文字 → 先頭大文字 を循環する (MS-IME / Google 等の標準)。
/// 出典: Wikipedia "Language input keys" / Microsoft User interface。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FKeyConversion {
    /// F6: ひらがな
    Hiragana,
    /// F7: 全角カタカナ
    Katakana,
    /// F8: 半角カタカナ
    HalfwidthKatakana,
    /// F9: 全角英数 (生ローマ字を全角ラテンへ。連打で大小文字循環)
    FullwidthAlnum,
    /// F10: 半角英数 (生ローマ字を半角ラテンへ。連打で大小文字循環)
    HalfwidthAlnum,
}

/// 方式3 (`handleEvent:`) で keyCode から決まる動作。
///
/// handleEvent 内で NSEvent を分類した結果。`PassThrough` は「特殊キーではない →
/// 呼び出し側が `characters()` を文字として処理する（または非 composing で素通し）」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAction {
    /// 矢印/Enter/Esc/Backspace/Tab 等 → 既存の [`CommandAction`]。
    Command(CommandAction),
    /// F6/F7/F8 → 文字種変換。
    Fkey(FKeyConversion),
    /// モードキー (かな/英数) 等 → **握り潰す** (Bool::YES、副作用なし)。
    /// `characters()` を一切読まないので stray な空白文字が漏れない。
    Consume,
    /// 特殊キーでない（文字として処理）/ 非 composing で素通し。
    PassThrough,
}

/// macOS 仮想キーコード (`NSEvent.keyCode`, kVK_*) + Shift/Control/Option + composing から
/// [`KeyAction`] を決める純粋関数（方式3 移行の中核・テスト可能）。
///
/// 一次ソース: Carbon `HIToolbox/Events.h` の `kVK_*`。実機 handleEvent のログでも確認する。
/// 非 composing 時は特殊キーを横取りしない（未変換状態で特殊キーを奪わない）。
///
/// `option` は矢印キーにのみ効く (⌥←→ = スコア微調整、⌥↑ = スコア編集モード #228)。
/// 他キーでは無視する。矢印の修飾優先順は ⌥ > Shift > 無印 (⌥ は明示のスコアキーなので最優先)。
#[must_use]
pub fn command_for_keycode(
    key_code: u16,
    shift: bool,
    // ⌃⏎=降格 の廃止 (2026-11) で composing キーの判定に Ctrl は使わなくなった。
    // 引数は呼び出し側の修飾キー集合 (shift/ctrl/option) との対称性と ctrl ルーティングの
    // 呼び出し規約を保つため残す (controller の handleEvent ゲートが Ctrl の素通しを担う)。
    _control: bool,
    option: bool,
    is_composing: bool,
) -> KeyAction {
    // モードキー (JIS かな=0x68 / 英数=0x66) は **文字ではない** → composing の有無に
    // 関わらず握り潰す。`!is_composing` の早期リターンより前に判定するのが肝。
    //
    // 2026-11 実機ログで確定した根本原因: かなキー(0x68) の KeyDown は stray な
    // 空白文字 (characters()==" ") を伴って handleEvent に届く。**既に かな モードで**
    // 押すと macOS は `setValue:forTag:` (モード変更通知) を出さないため `note_kana_press()`
    // が走らず、activation/kana ガードの時刻が古いまま → Space 分岐が PassThrough して
    // **半角スペースが入る** (「たまに半角スペース」の正体)。文字経路に流さず消費すれば
    // タイミングに依存せず根治する。実際のモード切替は system が setValue:forTag: 経由で
    // 別途行う (ログで setValue が handleEvent(0x68) より先に来るのを確認済み) ので、
    // この KeyDown を消費してもモード切替は保たれる。
    if key_code == 0x68 || key_code == 0x66 {
        return KeyAction::Consume;
    }
    // 不変条件: 未変換状態では特殊キーを奪わない（F キー含む）。
    if !is_composing {
        return KeyAction::PassThrough;
    }
    match key_code {
        // Return: 通常=確定 / Shift+=教える(絶対1位)。
        // ⌃⏎=降格 は廃止 (2026-11 森岡さん: boost を外すだけで高 count だと大して下がらず
        // 分かりにくい。下げは ⌥← か 点数指定で低い値に。王冠モデルの自動降格は温存)。
        // ⌃⏎ は通常確定として扱う (composing 中の ⌃⏎ は呼び出し側がここへ渡す)。
        0x24 => KeyAction::Command(if shift {
            CommandAction::CommitTeach
        } else {
            CommandAction::Commit
        }),
        0x33 => KeyAction::Command(CommandAction::Backspace), // Delete (Backspace)
        0x35 => KeyAction::Command(CommandAction::Cancel),    // Escape
        0x30 => KeyAction::Command(CommandAction::RegisterWord), // Tab
        // Left: ⌥=スコア下げ / Shift=文節縮小 / 無印=文節フォーカス前へ。
        // ⌥ を最優先 (明示のスコアキー)。⌥ と Shift 同時押しは ⌥ 勝ち。
        0x7B => KeyAction::Command(if option {
            CommandAction::ScoreDown
        } else if shift {
            CommandAction::ResizeSegmentLeft
        } else {
            CommandAction::FocusShiftLeft
        }),
        // Right: ⌥=スコア上げ / Shift=文節伸長 / 無印=文節フォーカス後ろへ。
        0x7C => KeyAction::Command(if option {
            CommandAction::ScoreUp
        } else if shift {
            CommandAction::ResizeSegmentRight
        } else {
            CommandAction::FocusShiftRight
        }),
        0x7D => KeyAction::Command(CommandAction::SelectNext), // Down
        // Up: Shift+↑ = スコア編集モード (ポイント直接指定 #228) / 無印 = 前候補。
        //
        // ★ トリガーに Shift+↑ を選ぶ理由 (2026-11 森岡さん実機): `⌥↑`(縦矢印=会話切替) も
        // `⌥=`(ズーム等) も、Claude Desktop 等が **IME より先にアプリ accelerator として奪う**
        // ため IME に届かなかった。一方 矢印 / Shift+矢印 / Enter / Esc は「テキスト編集キー」で
        // アプリに奪われず IME に確実に届く (ユーザーが候補移動・Shift+←→ 伸縮を使えている事実)。
        // そこで奪われない Shift+↑ を使う。Shift+←→ は文節伸縮なので縦の Shift+↑ を点数に充てる。
        0x7E => KeyAction::Command(if shift {
            CommandAction::ScoreEdit
        } else {
            CommandAction::SelectPrev
        }),
        0x61 => KeyAction::Fkey(FKeyConversion::Hiragana), // F6
        0x62 => KeyAction::Fkey(FKeyConversion::Katakana), // F7
        0x64 => KeyAction::Fkey(FKeyConversion::HalfwidthKatakana), // F8
        0x65 => KeyAction::Fkey(FKeyConversion::FullwidthAlnum), // F9
        0x6D => KeyAction::Fkey(FKeyConversion::HalfwidthAlnum), // F10
        // Space(0x31) や英字は文字として characters() で処理する → PassThrough。
        _ => KeyAction::PassThrough,
    }
}

/// activation guard 閾値 (ms)。IME 活性化直後のこの時間内に来た Space は、
/// ソース切替ショートカット (Ctrl+Space) 由来の「漏れ」と判定して握り潰す。
pub const ACTIVATION_GUARD_MS: u128 = 150;

/// kana guard 閾値 (ms)。「かな」キー押下直後のこの時間内に来た Space は、
/// かなキー由来の「漏れ」と判定して握り潰す (2026-06-10 報告)。
///
/// 300ms では遅いアプリや setValue:forTag: 到着の遅延で漏れが握り潰せず「たまに
/// 半角スペースが入る」(2026-10 報告)。かなガードを idle 限定にした (下記 invariant 2)
/// ことで「変換を食う」副作用が消えたため、窓を広げても安全になり 500ms に拡大。
pub const KANA_GUARD_MS: u128 = 500;

/// Space キーが日本語モードで押されたときに実行すべきアクション (テスト基盤 #5)。
///
/// `_input_text_impl` の Space 分岐は、活性化ガード・かなガードという
/// **タイミング依存の握り潰し** と、候補巡回 / 変換 / パススルーの分岐が
/// 絡んでいて過去にバグを生んできた。判定だけを純粋関数 `decide_space_action`
/// に切り出して固定化する。
///
/// 副作用 (activated_at の消費 / 候補巡回 / do_convert / marked text 更新) は
/// 引き続き呼び出し側の責務。本 enum は「何をすべきか」だけを表す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceAction {
    /// 活性化ガード発火 → `activated_at` を消費して握り潰す (`Bool::YES`)
    DiscardActivationGuard,
    /// かなガード発火 → `kana_pressed_at` を消費して握り潰す (`Bool::YES`)
    DiscardKanaGuard,
    /// 候補表示中 → 次候補へ巡回 (`Bool::YES`)
    CycleNextCandidate,
    /// 未確定文字列あり → 変換実行 (`Bool::YES`)
    Convert,
    /// それ以外 → ホストにパススルー (= macOS 標準の半角スペース, `Bool::NO`)
    PassThrough,
}

/// Space キーの状態から実行すべきアクションを返す。
///
/// `activation_elapsed_ms` / `kana_elapsed_ms` は対応するタイムスタンプが
/// `None` (未設定) なら `None` を渡す。経過時間と閾値の比較は本関数が行う。
///
/// ## 守りたい不変条件 (= 過去のバグから抽出)
///
/// 1. **活性化ガードは「候補も未確定も無い」ときだけ発火** — 変換中や候補表示中の
///    Space を握り潰すと、変換・巡回ができなくなる (= 致命的)。
/// 2. **かなガードも「候補も未確定も無い」ときだけ発火** — かなキー漏れは「かな切替
///    直後・まだ何も打っていない (composition 空)」状況で起きる。候補/未確定がある
///    ときに握り潰すと変換・巡回を食う (= 2026-10 に判明した潜在バグ)。idle 限定に
///    することで、窓を広げても変換を食わなくなる。
/// 3. **優先順は 活性化ガード → かなガード → 候補巡回 → 変換 → パススルー**。
/// 4. **タイムスタンプ未設定 (`None`) ならそのガードはスキップ**。
///
/// 純粋関数: 入力は `bool` と `Option<u128>` のみ。`Instant` / ObjC 不要。
#[must_use]
pub fn decide_space_action(
    has_candidates: bool,
    is_composing: bool,
    activation_elapsed_ms: Option<u128>,
    kana_elapsed_ms: Option<u128>,
) -> SpaceAction {
    // 不変条件 1: 活性化ガードは候補も未確定も無いときだけ
    if let Some(ms) = activation_elapsed_ms {
        if ms < ACTIVATION_GUARD_MS && !has_candidates && !is_composing {
            return SpaceAction::DiscardActivationGuard;
        }
    }
    // 不変条件 2: かなガードも idle (候補も未確定も無い) のときだけ発火。
    // かなキー漏れは「切替直後・composition 空」で起きるので idle 限定で十分で、
    // 変換中/候補中の Space を食わない (変換・巡回を守る)。
    if let Some(ms) = kana_elapsed_ms {
        if ms < KANA_GUARD_MS && !has_candidates && !is_composing {
            return SpaceAction::DiscardKanaGuard;
        }
    }
    // 候補表示中 → 巡回
    if has_candidates {
        return SpaceAction::CycleNextCandidate;
    }
    // 未確定あり → 変換
    if is_composing {
        return SpaceAction::Convert;
    }
    // それ以外 → パススルー
    SpaceAction::PassThrough
}

/// Backspace キーが押されたときに実行すべきアクション (テスト基盤 #6)。
///
/// `do_backspace` は「変換結果クリア → ローマ字バッファ削除 → composition 末尾
/// 削除 → 入力終了」という **どのバッファが残っているかで決まる状態機械**。
/// この分岐だけを純粋関数 `decide_backspace` に切り出して固定化する。
///
/// バッファの実際の mutation (candidates/segmented を None に、romaji.clear、
/// composition.pop) と client への描画は引き続き呼び出し側の責務。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackspaceAction {
    /// 変換結果 (flat / segmented) をクリアして未確定文字列の表示に戻す。
    /// composition 自体は消さない (= 1 段階だけ戻す)。
    ClearConversion,
    /// ローマ字バッファをクリア。composition が残らないので入力終了。
    ClearRomajiEndComposing,
    /// ローマ字バッファをクリアし、残る composition を再表示。
    ClearRomajiRedisplay,
    /// composition 末尾 1 文字を削除した結果、空になり入力終了。
    PopCompositionEndComposing,
    /// composition 末尾 1 文字を削除し、残りを再表示。
    PopCompositionRedisplay,
    /// 削除対象が何も無い → 入力終了 (空文字 insert)。
    EndComposing,
}

/// Backspace 時に削除すべき対象を決める。
///
/// ## 守りたい不変条件
///
/// 1. **変換結果があるときは composition を消さず「変換前」に 1 段階戻すだけ** —
///    変換結果と未確定かなを一気に消すと打ち直しになる (= UX 劣化)。
/// 2. **削除の優先順は 変換結果 → ローマ字バッファ → composition → 入力終了**。
/// 3. **削除して空になったら必ず入力終了 (`is_composing=false`)** — 空の
///    composition のまま composing が残ると以後の入力が壊れる。
///
/// 純粋関数: 入力は `bool` と `usize` のみ。
///
/// # 引数
/// - `has_conversion` — `candidates` か `segmented` のどちらかが存在するか
/// - `romaji_empty` — ローマ字 (子音待ち等) バッファが空か
/// - `composition_char_count` — 未確定かな文字列の **文字数** (バイト数ではない)
#[must_use]
pub fn decide_backspace(
    has_conversion: bool,
    romaji_empty: bool,
    composition_char_count: usize,
) -> BackspaceAction {
    // 1. 変換結果があれば 1 段階戻すだけ
    if has_conversion {
        return BackspaceAction::ClearConversion;
    }
    // 2. ローマ字バッファ (子音待ち等) を削除
    if !romaji_empty {
        return if composition_char_count == 0 {
            BackspaceAction::ClearRomajiEndComposing
        } else {
            BackspaceAction::ClearRomajiRedisplay
        };
    }
    // 3. composition 末尾を 1 文字削除
    if composition_char_count > 0 {
        return if composition_char_count == 1 {
            BackspaceAction::PopCompositionEndComposing
        } else {
            BackspaceAction::PopCompositionRedisplay
        };
    }
    // 4. 何も無い → 入力終了
    BackspaceAction::EndComposing
}

/// 文節フォーカスを動かす (テスト基盤 #7)。
///
/// `handle_segment_focus_shift` の中核ロジック。`←` / `→` で文節フォーカスを
/// 移動する際、**移動する前に現在 focused 文節の選択候補を flat candidates の
/// 選択 index で sync back** してから移動する。この sync back を怠ると、
/// 文節を移動した瞬間に直前の文節で選んでいた候補が捨てられる
/// (= データ消失バグ。PR #51 系の再発防止)。
///
/// 処理:
/// 1. `candidates_selected_index` が `Some(sel)` なら、現在 focused 文節を
///    `sel` 番目の候補に確定 (sync back)。
/// 2. `forward` に従って focus を wrap 移動 (`focus_next` / `focus_prev`)。
/// 3. 移動後の `(focused index, 全文 surface)` を返す。
///
/// 純粋関数: `&mut SegmentedConversion` を mutate するが ObjC / I/O は無く、
/// 入力が同じなら出力も同じ。新文節の候補リスト生成 (UI 関心事) と marked text
/// 更新は呼び出し側の責務。
///
/// # 戻り値
/// `(新しい focused index, 全文節の現在選択を連結した surface)`
#[must_use]
pub fn apply_segment_focus_shift(
    segmented: &mut SegmentedConversion,
    candidates_selected_index: Option<usize>,
    forward: bool,
) -> (usize, String) {
    // 1. 現在 focused 文節に flat candidates の選択を sync back
    //    (= 移動で選択を捨てないための本丸)
    if let Some(sel) = candidates_selected_index {
        let focused = segmented.focused;
        if let Some(seg) = segmented.segments.get_mut(focused) {
            seg.select(sel);
        }
    }

    // 2. focus を wrap 移動
    if forward {
        segmented.focus_next();
    } else {
        segmented.focus_prev();
    }

    (segmented.focused, segmented.current_surface())
}

#[cfg(test)]
mod keycode_tests {
    use super::{command_for_keycode, CommandAction, FKeyConversion, KeyAction};

    /// ★ 非 composing では特殊キーを奪わない（素通し）。
    #[test]
    fn non_composing_passes_through_everything() {
        for kc in [0x24, 0x33, 0x35, 0x7B, 0x62] {
            assert_eq!(
                command_for_keycode(kc, false, false, false, false),
                KeyAction::PassThrough
            );
        }
    }

    /// ★ 編集キーが正しい CommandAction にマップされる。
    #[test]
    fn editing_keys_map_to_commands() {
        let c = |kc, shift| command_for_keycode(kc, shift, false, false, true);
        assert_eq!(c(0x24, false), KeyAction::Command(CommandAction::Commit)); // Return
        assert_eq!(c(0x33, false), KeyAction::Command(CommandAction::Backspace)); // BS
        assert_eq!(c(0x35, false), KeyAction::Command(CommandAction::Cancel)); // Esc
        assert_eq!(
            c(0x30, false),
            KeyAction::Command(CommandAction::RegisterWord)
        ); // Tab
        assert_eq!(
            c(0x7D, false),
            KeyAction::Command(CommandAction::SelectNext)
        ); // Down
        assert_eq!(
            c(0x7E, false),
            KeyAction::Command(CommandAction::SelectPrev)
        ); // Up
    }

    /// ★ 矢印は Shift で文節移動 ⇄ 文節伸縮が切り替わる。
    #[test]
    fn arrows_depend_on_shift() {
        let c = |kc, shift| command_for_keycode(kc, shift, false, false, true);
        assert_eq!(
            c(0x7B, false),
            KeyAction::Command(CommandAction::FocusShiftLeft)
        );
        assert_eq!(
            c(0x7B, true),
            KeyAction::Command(CommandAction::ResizeSegmentLeft)
        );
        assert_eq!(
            c(0x7C, false),
            KeyAction::Command(CommandAction::FocusShiftRight)
        );
        assert_eq!(
            c(0x7C, true),
            KeyAction::Command(CommandAction::ResizeSegmentRight)
        );
    }

    /// ★ Option+矢印 = スコア微調整 (#228)。⌥→ 上げ / ⌥← 下げ。
    /// ⌥ は Shift より優先 (⌥+Shift+矢印 でも ⌥ 勝ち = スコア)。
    #[test]
    fn option_arrows_adjust_score() {
        // option=true, shift=false
        let o = |kc, shift| command_for_keycode(kc, shift, false, true, true);
        assert_eq!(
            o(0x7C, false),
            KeyAction::Command(CommandAction::ScoreUp),
            "⌥→ = スコア上げ"
        );
        assert_eq!(
            o(0x7B, false),
            KeyAction::Command(CommandAction::ScoreDown),
            "⌥← = スコア下げ"
        );
        // ⌥ は Shift より優先 (伸縮でなくスコア)。
        assert_eq!(
            o(0x7C, true),
            KeyAction::Command(CommandAction::ScoreUp),
            "⌥+Shift+→ も ⌥ 勝ちでスコア上げ"
        );
        assert_eq!(
            o(0x7B, true),
            KeyAction::Command(CommandAction::ScoreDown),
            "⌥+Shift+← も ⌥ 勝ちでスコア下げ"
        );
        // Shift+↑ (0x7E) = スコア編集モード (ポイント直接指定)。テキスト編集キーなので
        // アプリ accelerator に奪われず IME に届く (⌥↑/⌥= は奪われた)。
        assert_eq!(
            command_for_keycode(0x7E, true, false, false, true),
            KeyAction::Command(CommandAction::ScoreEdit),
            "Shift+↑ = スコア編集モード"
        );
        // 無印↑ は前候補 (変更なし)。
        assert_eq!(
            command_for_keycode(0x7E, false, false, false, true),
            KeyAction::Command(CommandAction::SelectPrev),
            "無印↑ は前候補"
        );
        // 非 composing では横取りしない (素通し)。
        assert_eq!(
            command_for_keycode(0x7C, false, false, true, false),
            KeyAction::PassThrough,
            "非 composing の ⌥→ は素通し (アプリの単語移動を壊さない)"
        );
        assert_eq!(
            command_for_keycode(0x7E, true, false, false, false),
            KeyAction::PassThrough,
            "非 composing の Shift+↑ は素通し"
        );
    }

    /// ★ F6/F7/F8 が文字種変換にマップされる（方式3 の本命）。
    #[test]
    fn fkeys_map_to_conversion() {
        let c = |kc| command_for_keycode(kc, false, false, false, true);
        assert_eq!(c(0x61), KeyAction::Fkey(FKeyConversion::Hiragana)); // F6
        assert_eq!(c(0x62), KeyAction::Fkey(FKeyConversion::Katakana)); // F7
        assert_eq!(c(0x64), KeyAction::Fkey(FKeyConversion::HalfwidthKatakana));
        // F8
    }

    /// ★ モードキー (JIS かな=0x68 / 英数=0x66) は composing の有無に関わらず Consume。
    ///
    /// 2026-11 実機ログで確定した「たまに半角スペースが入る」の根治。かなキーは stray な
    /// 空白文字を伴って handleEvent に届くので、文字経路 (PassThrough→characters()) に
    /// 流さず **必ず消費** する。`!is_composing` の素通し規則より優先されることを固定する。
    #[test]
    fn mode_keys_are_consumed_regardless_of_composing() {
        for &composing in &[false, true] {
            assert_eq!(
                command_for_keycode(0x68, false, false, false, composing),
                KeyAction::Consume,
                "かなキー(0x68) は composing={composing} でも Consume"
            );
            assert_eq!(
                command_for_keycode(0x66, false, false, false, composing),
                KeyAction::Consume,
                "英数キー(0x66) は composing={composing} でも Consume"
            );
        }
        // Shift 併用でもモードキーは Consume (念のため)。
        assert_eq!(
            command_for_keycode(0x68, true, false, false, false),
            KeyAction::Consume
        );
    }

    /// ★ Enter の修飾キー: Shift=教える / Ctrl=降格 / 無=通常確定。
    #[test]
    fn enter_modifiers_select_commit_variant() {
        // composing 中の Enter のみ (非 composing は PassThrough)。
        assert_eq!(
            command_for_keycode(0x24, false, false, false, true),
            KeyAction::Command(CommandAction::Commit),
            "Enter = 通常確定"
        );
        assert_eq!(
            command_for_keycode(0x24, true, false, false, true),
            KeyAction::Command(CommandAction::CommitTeach),
            "Shift+Enter = 教える"
        );
        // ⌃⏎=降格 は廃止 (2026-11)。Ctrl は確定判定に効かず、Ctrl+Enter は通常確定。
        assert_eq!(
            command_for_keycode(0x24, false, true, false, true),
            KeyAction::Command(CommandAction::Commit),
            "Ctrl+Enter = 通常確定 (降格は廃止)"
        );
        // Shift があれば教える (Ctrl は無視)。
        assert_eq!(
            command_for_keycode(0x24, true, true, false, true),
            KeyAction::Command(CommandAction::CommitTeach),
            "Ctrl+Shift+Enter は教える (Ctrl は効かない)"
        );
    }

    /// ★ 文字キー・Space・未対応 F キーは PassThrough（文字として処理）。
    #[test]
    fn chars_and_space_pass_through() {
        let c = |kc| command_for_keycode(kc, false, false, false, true);
        assert_eq!(c(0x31), KeyAction::PassThrough, "Space は文字扱い");
        assert_eq!(c(0x00), KeyAction::PassThrough, "A キー");
        assert_eq!(
            c(0x65),
            KeyAction::Fkey(FKeyConversion::FullwidthAlnum),
            "F9=全角英数"
        );
        assert_eq!(
            c(0x6D),
            KeyAction::Fkey(FKeyConversion::HalfwidthAlnum),
            "F10=半角英数"
        );
    }
}

#[cfg(test)]
mod tests {
    //! `decide_commit` の不変条件テスト群。
    //!
    //! ## 守りたい不変条件 (= 過去のバグから抽出)
    //!
    //! 1. **segmented モードでは全文節が必ず commit される** (PR #49→#51 で
    //!    発生したデータ消失バグの再発防止)
    //! 2. **focused 文節の候補切替が反映される** (= 学習意図が確定に乗る)
    //! 3. **flat 候補モードでは selected の surface が commit される**
    //! 4. **未変換のかなは composition がそのまま commit される**
    //! 5. **何も無いときは empty が返る**

    use super::*;
    use nuko_core::conversion::{
        Candidate, CandidateList, CandidateSource, ConversionContext, Segment, SegmentedConversion,
    };

    fn cand(surface: &str, reading: &str, score: i32) -> Candidate {
        Candidate::new(surface, reading)
            .with_score(score)
            .with_source(CandidateSource::System)
    }

    /// テスト用に空の `InputState` を作る
    fn empty_state() -> InputState {
        InputState::new()
    }

    /// テスト用に composition (未変換かな) だけの state を作る
    fn composing_state(composition: &str) -> InputState {
        let mut s = InputState::new();
        s.composition = composition.to_string();
        s.is_composing = true;
        s
    }

    /// テスト用に flat 候補がある state を作る
    fn flat_state(candidates: Vec<Candidate>) -> InputState {
        let mut s = InputState::new();
        let mut list = CandidateList::new();
        for c in candidates {
            list.push(c);
        }
        s.candidates = Some(list);
        s.composition = "にほん".to_string();
        s.is_composing = true;
        s
    }

    /// テスト用に segmented モードの state を作る
    fn segmented_state(segments: Vec<Segment>, focused: usize) -> InputState {
        let mut s = InputState::new();
        let mut sc = SegmentedConversion::new(segments);
        sc.focus(focused);
        s.segmented = Some(sc);
        s.composition = "わたしのなまえ".to_string();
        s.is_composing = true;
        s
    }

    // -- 不変条件 1: segmented モードでは全文節が必ず commit される --

    #[test]
    fn segmented_commits_full_sentence_with_initial_selections() {
        let state = segmented_state(
            vec![
                Segment::new("わたし", vec![cand("私", "わたし", 100)]),
                Segment::new("の", vec![cand("の", "の", 100)]),
                Segment::new("なまえ", vec![cand("名前", "なまえ", 100)]),
            ],
            0,
        );

        let d = decide_commit(&state);
        assert_eq!(
            d.commit_text, "私の名前",
            "★ 全 segment の選択候補が連結されて commit_text になる"
        );
        assert_eq!(d.learn_targets.len(), 3, "★ 各 segment の選択を個別に学習");
    }

    #[test]
    fn segmented_fkey_commits_alnum_surface_and_learns_kana_reading() {
        // F9/F10/F6…（文節単位の文字種変換）後の確定不変条件 (#250, 2026-12-02 の 3 バグ):
        //   focused 文節に「表層=英数 / 読み=かな」の候補を先頭挿入して選択した状態で、
        //   ① commit_text は見えている英数表層を連結する（bug 1: 表層と確定の不整合を防ぐ）
        //   ② 学習対象の reading は **かな** のまま（bug 2/3: romaji 読みで文節学習・再分割が
        //      壊れるのを防ぐ）。
        let mut state = segmented_state(
            vec![
                Segment::new("だれか", vec![cand("誰か", "だれか", 100)]),
                Segment::new("の", vec![cand("の", "の", 100)]),
                Segment::new("なまえ", vec![cand("名前", "なまえ", 100)]),
            ],
            2,
        );
        // controller の F9/F10 経路が行う差し替えを再現: focused(なまえ) に
        // 表層=英数 "namae" / 読み=かな "なまえ" を先頭挿入して選択。
        if let Some(seg) = state.segmented.as_mut() {
            seg.set_focused_surface("namae", "なまえ");
        }

        let d = decide_commit(&state);
        assert_eq!(
            d.commit_text, "誰かのnamae",
            "★ 見えている英数表層がそのまま確定される (bug 1)"
        );
        assert_eq!(d.learn_targets.len(), 3);
        let namae = &d.learn_targets[2];
        assert_eq!(namae.surface, "namae");
        assert_eq!(
            namae.reading, "なまえ",
            "★ 学習キーは romaji でなく かな (bug 2/3)"
        );
    }

    #[test]
    fn segmented_commits_full_sentence_even_when_focused_changed() {
        // 「よろしくお願いいたします」パターン: 焦点を最後の segment に動かして
        // その候補を切替えた場合、前半 segment が消失しないことを保証
        let mut state = segmented_state(
            vec![
                Segment::new(
                    "よろしく",
                    vec![
                        cand("宜しく", "よろしく", 100),
                        cand("よろしく", "よろしく", 80),
                    ],
                ),
                Segment::new(
                    "おねがい",
                    vec![
                        cand("お願い", "おねがい", 100),
                        cand("おねがい", "おねがい", 80),
                    ],
                ),
                Segment::new(
                    "いたします",
                    vec![
                        cand("致します", "いたします", 100),
                        cand("いたします", "いたします", 80),
                    ],
                ),
            ],
            2, // 焦点 = 最後の segment
        );

        // 焦点 segment の候補を 2 番目に変える (= 「いたします」)
        if let Some(seg) = state
            .segmented
            .as_mut()
            .and_then(|s| s.focused_segment_mut())
        {
            seg.select(1);
        }

        let d = decide_commit(&state);
        assert_eq!(
            d.commit_text, "宜しくお願いいたします",
            "★ 焦点を動かして候補を切替えても前半 (宜しく / お願い) は維持"
        );
        assert_eq!(d.learn_targets.len(), 3);
    }

    #[test]
    fn segmented_long_input_no_data_loss() {
        // 「こうそくでうってると」パターン: 5 文節入力で 1 つ目だけ選択して commit
        // PR #49 のデータ消失バグ再現入力に対応
        let state = segmented_state(
            vec![
                Segment::new("こうそく", vec![cand("高速", "こうそく", 100)]),
                Segment::new("で", vec![cand("で", "で", 100)]),
                Segment::new("うって", vec![cand("打って", "うって", 100)]),
                Segment::new("る", vec![cand("る", "る", 100)]),
                Segment::new("と", vec![cand("と", "と", 100)]),
            ],
            0, // 焦点 = 最初の segment
        );

        let d = decide_commit(&state);
        assert_eq!(
            d.commit_text, "高速で打ってると",
            "★ 焦点が segment 0 (= 高速) でも全 segment 連結で commit"
        );
    }

    // -- 不変条件 2: focused 文節の候補切替が反映される --

    #[test]
    fn segmented_focused_selection_change_reflected_in_commit_text() {
        let mut state = segmented_state(
            vec![
                Segment::new(
                    "わたし",
                    vec![cand("私", "わたし", 100), cand("渡し", "わたし", 80)],
                ),
                Segment::new("の", vec![cand("の", "の", 100)]),
                Segment::new("なまえ", vec![cand("名前", "なまえ", 100)]),
            ],
            0,
        );

        // 初期状態
        assert_eq!(decide_commit(&state).commit_text, "私の名前");

        // 文節 0 の候補 1 (= 「渡し」) に変更
        if let Some(seg) = state
            .segmented
            .as_mut()
            .and_then(|s| s.focused_segment_mut())
        {
            seg.select(1);
        }
        assert_eq!(decide_commit(&state).commit_text, "渡しの名前");
    }

    // -- 不変条件 3: flat 候補モードでは selected の surface が commit される --

    #[test]
    fn flat_candidates_commit_selected_surface() {
        let state = flat_state(vec![
            cand("日本", "にほん", 100_000),
            cand("二本", "にほん", 99_000),
        ]);

        let d = decide_commit(&state);
        assert_eq!(d.commit_text, "日本", "★ selected = index 0 の surface");
        assert_eq!(d.learn_targets.len(), 1);
        assert_eq!(d.learn_targets[0].surface, "日本");
    }

    #[test]
    fn flat_candidates_select_next_changes_commit_text() {
        let mut state = flat_state(vec![
            cand("日本", "にほん", 100_000),
            cand("二本", "にほん", 99_000),
        ]);
        // selected を index 1 に
        if let Some(c) = state.candidates.as_mut() {
            c.select_next();
        }

        let d = decide_commit(&state);
        assert_eq!(
            d.commit_text, "二本",
            "★ select_next で commit_text が変わる"
        );
    }

    // -- 不変条件 4: 未変換のかなは composition がそのまま commit される --

    #[test]
    fn composing_only_kana_commits_as_is() {
        let state = composing_state("にほん");
        let d = decide_commit(&state);
        assert_eq!(d.commit_text, "にほん", "★ 未変換のかながそのまま");
        assert!(d.learn_targets.is_empty(), "学習対象なし");
    }

    // -- 不変条件 5: 何も無いときは empty --

    #[test]
    fn empty_state_returns_empty() {
        let state = empty_state();
        let d = decide_commit(&state);
        assert_eq!(d, CommitDecision::empty());
        assert!(d.commit_text.is_empty());
        assert!(d.learn_targets.is_empty());
    }

    // -- 優先順位の検証: segmented > candidates > composition --

    #[test]
    fn segmented_takes_priority_over_candidates() {
        // segmented と candidates の両方が Some の場合、segmented を優先 (= 全文 commit)
        let mut state = segmented_state(
            vec![Segment::new("わたし", vec![cand("私", "わたし", 100)])],
            0,
        );
        let mut list = CandidateList::new();
        list.push(cand("にほん固有", "にほん", 100));
        state.candidates = Some(list);

        let d = decide_commit(&state);
        assert_eq!(
            d.commit_text, "私",
            "★ segmented が優先 (= candidates ではなく)"
        );
    }

    #[test]
    fn candidates_take_priority_over_composition() {
        let state = flat_state(vec![cand("日本", "にほん", 100)]);
        // composition = "にほん" だが候補があるので候補優先
        let d = decide_commit(&state);
        assert_eq!(d.commit_text, "日本");
    }

    // -- context 不変条件 (= 副作用なし) --

    #[test]
    fn decide_commit_does_not_mutate_state() {
        let original = segmented_state(
            vec![
                Segment::new("わたし", vec![cand("私", "わたし", 100)]),
                Segment::new("の", vec![cand("の", "の", 100)]),
            ],
            0,
        );
        let original_focused = original.segmented.as_ref().unwrap().focused;

        // 関数呼び出し前後で state は変わらない
        let _ = decide_commit(&original);
        assert_eq!(
            original.segmented.as_ref().unwrap().focused,
            original_focused
        );
        assert_eq!(original.composition, "わたしのなまえ");
    }

    /// `ConversionContext` は decide_commit には不要 (= 学習側で使う)
    /// のサニティチェック
    #[test]
    fn context_field_is_not_referenced() {
        let mut state = composing_state("にほん");
        state.context = ConversionContext::default();
        let _ = decide_commit(&state); // panic しないこと
    }

    // -- decide_digit_select_and_commit のテスト群 ------------------------
    //
    // 守りたい不変条件:
    //
    // a. 数字でないキー入力では `None` を返す
    // b. 範囲外 line (= 候補数 < line_idx) では `None`
    // c. candidates 無しでは `None`
    // d. **segmented モード時は focused 文節に line_idx を反映 → 全文連結**
    //    (= データ消失防止の本丸、PR #51 で fix した挙動)
    // e. **flat モード時は line_idx の候補だけ commit**
    // f. **副作用なし** — 元の state は変わらない

    #[test]
    fn digit_returns_none_for_non_digit() {
        let state = flat_state(vec![cand("日本", "にほん", 100)]);
        assert!(decide_digit_select_and_commit(&state, 'a').is_none());
        assert!(decide_digit_select_and_commit(&state, '0').is_none()); // 0 は対象外
        assert!(decide_digit_select_and_commit(&state, ' ').is_none());
    }

    #[test]
    fn digit_returns_none_when_no_candidates() {
        let state = composing_state("にほん");
        assert!(decide_digit_select_and_commit(&state, '1').is_none());
    }

    #[test]
    fn digit_returns_none_when_out_of_range() {
        // 候補 2 件しか無いのに '3' を押すと None
        let state = flat_state(vec![
            cand("日本", "にほん", 100),
            cand("二本", "にほん", 80),
        ]);
        assert!(decide_digit_select_and_commit(&state, '3').is_none());
    }

    #[test]
    fn digit_flat_mode_selects_line() {
        let state = flat_state(vec![
            cand("日本", "にほん", 100),
            cand("二本", "にほん", 80),
            cand("にほん", "にほん", -100),
        ]);

        let d = decide_digit_select_and_commit(&state, '2').unwrap();
        assert_eq!(d.commit_text, "二本", "★ '2' で line 1 (= 二本) を確定");
        assert_eq!(d.learn_targets.len(), 1);
    }

    /// 数字キーは「現在表示中ページ内」の候補を選ぶ (候補が多くてページ送りした時)。
    #[test]
    fn digit_selects_within_current_page() {
        // 15 候補。page は CANDIDATE_PAGE_SIZE(9) ごと。
        let cands: Vec<Candidate> = (0..15).map(|i| cand(&format!("c{i}"), "x", 100)).collect();
        let mut state = flat_state(cands);
        // selected を index 10 (= 2 ページ目, page_start=9) に移動
        for _ in 0..10 {
            state.candidates.as_mut().unwrap().select_next();
        }
        assert_eq!(state.candidates.as_ref().unwrap().selected_index(), 10);

        // '1' は page_start(9) → c9、'2' → c10
        assert_eq!(
            decide_digit_select_and_commit(&state, '1')
                .unwrap()
                .commit_text,
            "c9",
            "★ '1' は現在ページ先頭 (絶対 index 9)",
        );
        assert_eq!(
            decide_digit_select_and_commit(&state, '2')
                .unwrap()
                .commit_text,
            "c10",
        );
        // 2 ページ目は c9..c14 の 6 件。'7' は範囲外 (9+6=15) → None
        assert!(
            decide_digit_select_and_commit(&state, '7').is_none(),
            "★ ページ内に存在しない番号は None",
        );
    }

    #[test]
    fn digit_segmented_mode_full_sentence_with_chosen_line() {
        // 「わたしのなまえ」: 文節 0 (= わたし) で焦点
        // candidates は focused 文節の候補リスト
        let mut state = segmented_state(
            vec![
                Segment::new(
                    "わたし",
                    vec![cand("私", "わたし", 100), cand("渡し", "わたし", 80)],
                ),
                Segment::new("の", vec![cand("の", "の", 100)]),
                Segment::new("なまえ", vec![cand("名前", "なまえ", 100)]),
            ],
            0,
        );
        // controller は focused 文節の候補リストを state.candidates に load する
        let mut list = CandidateList::new();
        for c in &state.segmented.as_ref().unwrap().segments[0].candidates {
            list.push(c.clone());
        }
        state.candidates = Some(list);

        // '2' で line 1 (= 渡し) を選ぶ → 全文「渡しの名前」になることを保証
        let d = decide_digit_select_and_commit(&state, '2').unwrap();
        assert_eq!(
            d.commit_text, "渡しの名前",
            "★ segmented モード: focused 文節 0 の line 1 (= 渡し) + 他文節 (の / 名前) を連結"
        );
        assert_eq!(d.learn_targets.len(), 3, "★ 各文節の選択を個別に学習");
    }

    #[test]
    fn digit_segmented_mode_no_data_loss_pattern() {
        // 「こうそくでうってると」 PR #49/51 のデータ消失バグパターン
        let mut state = segmented_state(
            vec![
                Segment::new(
                    "こうそく",
                    vec![cand("高速", "こうそく", 100), cand("拘束", "こうそく", 80)],
                ),
                Segment::new("で", vec![cand("で", "で", 100)]),
                Segment::new("うって", vec![cand("打って", "うって", 100)]),
                Segment::new("る", vec![cand("る", "る", 100)]),
                Segment::new("と", vec![cand("と", "と", 100)]),
            ],
            0,
        );
        let mut list = CandidateList::new();
        for c in &state.segmented.as_ref().unwrap().segments[0].candidates {
            list.push(c.clone());
        }
        state.candidates = Some(list);

        // '1' で line 0 (= 高速) を確定 → 全文「高速で打ってると」
        let d = decide_digit_select_and_commit(&state, '1').unwrap();
        assert_eq!(
            d.commit_text, "高速で打ってると",
            "★ 焦点 0 で '1' を押しても残り文節 (で/打って/る/と) は消失しない"
        );
    }

    #[test]
    fn digit_does_not_mutate_state() {
        let state = flat_state(vec![
            cand("日本", "にほん", 100),
            cand("二本", "にほん", 80),
        ]);
        let original_selected = state.candidates.as_ref().unwrap().selected_index();

        let _ = decide_digit_select_and_commit(&state, '2');
        assert_eq!(
            state.candidates.as_ref().unwrap().selected_index(),
            original_selected,
            "★ 純粋関数: state は変化しない"
        );
    }

    #[test]
    fn digit_segmented_does_not_mutate_state() {
        let mut state = segmented_state(
            vec![Segment::new(
                "わたし",
                vec![cand("私", "わたし", 100), cand("渡し", "わたし", 80)],
            )],
            0,
        );
        let mut list = CandidateList::new();
        for c in &state.segmented.as_ref().unwrap().segments[0].candidates {
            list.push(c.clone());
        }
        state.candidates = Some(list);

        let original_focused = state.segmented.as_ref().unwrap().focused;
        let original_seg0_sel = state.segmented.as_ref().unwrap().segments[0].selected;

        let _ = decide_digit_select_and_commit(&state, '2');
        assert_eq!(state.segmented.as_ref().unwrap().focused, original_focused);
        assert_eq!(
            state.segmented.as_ref().unwrap().segments[0].selected,
            original_seg0_sel,
            "★ segmented モードでも state は変化しない (内部で clone)"
        );
    }

    // -- auto-commit (他文字打鍵時) のテスト群 ---------------------------
    //
    // 「候補表示中に新しい文字を打ったら現在の候補を確定して新しい入力を始める」パス。
    // 決定ロジックは `decide_commit` を使い回せるので、ここでは
    // **auto-commit 経路特有の不変条件** を追加検証する:
    //
    // - segmented モード時、auto-commit でも **全 segment が学習対象** になる
    //   (旧コード PR #51 は commit_text だけ全文で、学習は focused 文節のみ
    //   = 潜在バグがあった)
    // - flat モード時は 1 件の selected を学習

    #[test]
    fn auto_commit_segmented_learns_all_segments_not_just_focused() {
        // 「よろしくお願いいたします」で focused=2 (= いたします) で auto-commit
        // 学習対象は **全 3 segment** であるべき (= 文節 0/1 も学習されてしかるべき)
        let state = segmented_state(
            vec![
                Segment::new("よろしく", vec![cand("宜しく", "よろしく", 100)]),
                Segment::new("おねがい", vec![cand("お願い", "おねがい", 100)]),
                Segment::new("いたします", vec![cand("致します", "いたします", 100)]),
            ],
            2, // focus = 最後の segment
        );

        let d = decide_commit(&state);
        assert_eq!(d.commit_text, "宜しくお願い致します");
        assert_eq!(
            d.learn_targets.len(),
            3,
            "★ auto-commit でも全 segment が learn_targets に入る (旧コードは 1 件しか記録してなかった)"
        );
        // 順序保証
        assert_eq!(d.learn_targets[0].surface, "宜しく");
        assert_eq!(d.learn_targets[1].surface, "お願い");
        assert_eq!(d.learn_targets[2].surface, "致します");
    }

    #[test]
    fn auto_commit_flat_mode_learns_only_selected() {
        // flat モードでは learn_targets = 1 件 (selected のみ)
        let state = flat_state(vec![
            cand("日本", "にほん", 100),
            cand("二本", "にほん", 80),
        ]);
        let d = decide_commit(&state);
        assert_eq!(d.learn_targets.len(), 1);
        assert_eq!(d.learn_targets[0].surface, "日本");
    }

    #[test]
    fn auto_commit_after_focus_shift_still_commits_full_sentence() {
        // ←→ で焦点を動かした後でも auto-commit で全文が commit される
        // = 焦点を変えただけで前半 segment が消えるバグの防止
        let mut state = segmented_state(
            vec![
                Segment::new("わたし", vec![cand("私", "わたし", 100)]),
                Segment::new("の", vec![cand("の", "の", 100)]),
                Segment::new("なまえ", vec![cand("名前", "なまえ", 100)]),
            ],
            0,
        );
        // 焦点を 2 に動かす
        state.segmented.as_mut().unwrap().focus(2);

        let d = decide_commit(&state);
        assert_eq!(
            d.commit_text, "私の名前",
            "★ 焦点が末尾でも全文連結 (= 焦点位置に依存しない)"
        );
    }

    // 注: decide_command (セレクタ→アクション, 方式1) のテストは、方式3 移行で
    // command_for_keycode に置き換わったため keycode_tests モジュールへ移った。

    // -- テスト基盤 #5: decide_space_action の不変条件テスト群 --

    /// 不変条件 1: 活性化ガードは「候補も未確定も無い」ときだけ発火
    #[test]
    fn activation_guard_fires_only_when_idle() {
        // 候補なし・未確定なし・閾値内 → 発火
        assert_eq!(
            decide_space_action(false, false, Some(0), None),
            SpaceAction::DiscardActivationGuard,
        );
        assert_eq!(
            decide_space_action(false, false, Some(ACTIVATION_GUARD_MS - 1), None),
            SpaceAction::DiscardActivationGuard,
        );
    }

    /// 不変条件 1 (裏): 変換中・候補表示中は活性化ガードを発火させない
    /// (= 変換中の Space を握り潰して変換不能にするバグの防止)
    #[test]
    fn activation_guard_does_not_fire_while_busy() {
        // 未確定あり → 活性化ガードはスキップ → Convert
        assert_eq!(
            decide_space_action(false, true, Some(0), None),
            SpaceAction::Convert,
            "★ 変換中の Space は握り潰さず変換する"
        );
        // 候補表示中 → 活性化ガードはスキップ → 巡回
        assert_eq!(
            decide_space_action(true, false, Some(0), None),
            SpaceAction::CycleNextCandidate,
            "★ 候補表示中の Space は握り潰さず巡回する"
        );
    }

    /// 活性化ガードは閾値を過ぎたら発火しない
    #[test]
    fn activation_guard_expires_after_threshold() {
        assert_eq!(
            decide_space_action(false, false, Some(ACTIVATION_GUARD_MS), None),
            SpaceAction::PassThrough,
            "★ 閾値ちょうど以降は素の Space としてパススルー",
        );
        assert_eq!(
            decide_space_action(false, false, Some(ACTIVATION_GUARD_MS + 1000), None),
            SpaceAction::PassThrough,
        );
    }

    /// 不変条件 2: かなガードは idle (候補も未確定も無い) のときだけ発火。
    /// 候補中/変換中の Space は食わない (= 変換・巡回を守る、2026-10 の潜在バグ修正)。
    #[test]
    fn kana_guard_fires_only_when_idle() {
        // idle + かな直後 → 漏れとして握り潰す (報告の「かな後の半角スペース」対策)
        assert_eq!(
            decide_space_action(false, false, None, Some(0)),
            SpaceAction::DiscardKanaGuard,
        );
        // 候補表示中は握り潰さず巡回 (★ かなガードを食わせない)
        assert_eq!(
            decide_space_action(true, false, None, Some(0)),
            SpaceAction::CycleNextCandidate,
            "★ 候補中はかなガードより巡回を優先 (変換操作を食わない)",
        );
        // 変換中は握り潰さず変換 (★ かな直後でも Space で変換できる)
        assert_eq!(
            decide_space_action(false, true, None, Some(KANA_GUARD_MS - 1)),
            SpaceAction::Convert,
            "★ 未確定中はかなガードより変換を優先",
        );
    }

    /// かなガードは閾値を過ぎたら発火しない
    #[test]
    fn kana_guard_expires_after_threshold() {
        // 候補なし・未確定なし・かな閾値超過 → パススルー
        assert_eq!(
            decide_space_action(false, false, None, Some(KANA_GUARD_MS)),
            SpaceAction::PassThrough,
        );
    }

    /// 不変条件 3: 優先順は 活性化 → かな → 候補 → 変換 → パススルー
    #[test]
    fn space_action_precedence() {
        // 活性化ガードとかなガードが両方閾値内 (かつ idle) → 活性化が優先
        assert_eq!(
            decide_space_action(false, false, Some(0), Some(0)),
            SpaceAction::DiscardActivationGuard,
            "★ 活性化ガードがかなガードより優先",
        );
        // 候補と未確定が両方真 → 候補巡回が優先 (ガード無し)
        assert_eq!(
            decide_space_action(true, true, None, None),
            SpaceAction::CycleNextCandidate,
            "★ 候補表示が変換より優先",
        );
    }

    /// 不変条件 4: タイムスタンプ未設定ならガードはスキップ
    #[test]
    fn no_timestamps_skips_guards() {
        // 何も無い → パススルー (= macOS 標準の半角スペース)
        assert_eq!(
            decide_space_action(false, false, None, None),
            SpaceAction::PassThrough,
        );
        // 未確定だけ → 変換
        assert_eq!(
            decide_space_action(false, true, None, None),
            SpaceAction::Convert,
        );
    }

    // -- テスト基盤 #6: decide_backspace の不変条件テスト群 --

    /// 不変条件 1+2: 変換結果があれば、他のバッファ状態に関わらず ClearConversion
    /// (= 変換前に 1 段階戻すだけ。composition を一気に消さない)
    #[test]
    fn backspace_conversion_clears_one_step_only() {
        // composition / romaji がどんな状態でも変換結果が最優先
        assert_eq!(
            decide_backspace(true, true, 0),
            BackspaceAction::ClearConversion,
        );
        assert_eq!(
            decide_backspace(true, false, 5),
            BackspaceAction::ClearConversion,
            "★ 変換結果は他バッファより優先 (1 段階だけ戻す)",
        );
    }

    /// ローマ字バッファ削除: composition が残るかで分岐
    #[test]
    fn backspace_romaji_branch() {
        // 変換結果なし・ローマ字あり・composition 空 → 入力終了
        assert_eq!(
            decide_backspace(false, false, 0),
            BackspaceAction::ClearRomajiEndComposing,
        );
        // 変換結果なし・ローマ字あり・composition 残る → 再表示
        assert_eq!(
            decide_backspace(false, false, 3),
            BackspaceAction::ClearRomajiRedisplay,
        );
    }

    /// composition 末尾削除: 削除後に空になるかで分岐
    #[test]
    fn backspace_composition_branch() {
        // 1 文字だけ → 削除すると空 → 入力終了
        assert_eq!(
            decide_backspace(false, true, 1),
            BackspaceAction::PopCompositionEndComposing,
        );
        // 2 文字以上 → 削除しても残る → 再表示
        assert_eq!(
            decide_backspace(false, true, 2),
            BackspaceAction::PopCompositionRedisplay,
        );
        assert_eq!(
            decide_backspace(false, true, 10),
            BackspaceAction::PopCompositionRedisplay,
        );
    }

    /// 不変条件: 何も無ければ入力終了
    #[test]
    fn backspace_nothing_ends_composing() {
        assert_eq!(
            decide_backspace(false, true, 0),
            BackspaceAction::EndComposing,
        );
    }

    /// 不変条件 2 (優先順): ローマ字 > composition
    /// (ローマ字バッファに子音待ちがあるなら先にそれを消す)
    #[test]
    fn backspace_romaji_takes_priority_over_composition() {
        // ローマ字あり かつ composition もある → ローマ字側 (Redisplay)
        assert_eq!(
            decide_backspace(false, false, 3),
            BackspaceAction::ClearRomajiRedisplay,
            "★ 子音待ちのローマ字を composition より先に削除",
        );
    }

    // -- テスト基盤 #7: apply_segment_focus_shift の不変条件テスト群 --

    /// 「わたしのなまえ」3 文節を作る (seg0/seg2 は 2 候補)
    fn three_segments() -> SegmentedConversion {
        SegmentedConversion::new(vec![
            Segment::new(
                "わたし",
                vec![cand("私", "わたし", 100), cand("わたし", "わたし", 90)],
            ),
            Segment::new("の", vec![cand("の", "の", 100)]),
            Segment::new(
                "なまえ",
                vec![cand("名前", "なまえ", 100), cand("生え", "なまえ", 90)],
            ),
        ])
    }

    /// 不変条件: forward は wrap して 0→1→2→0 と巡回
    #[test]
    fn focus_shift_forward_wraps() {
        let mut sc = three_segments();
        sc.focus(0);
        let (f, _) = apply_segment_focus_shift(&mut sc, None, true);
        assert_eq!(f, 1);
        let (f, _) = apply_segment_focus_shift(&mut sc, None, true);
        assert_eq!(f, 2);
        let (f, _) = apply_segment_focus_shift(&mut sc, None, true);
        assert_eq!(f, 0, "★ 末尾から先頭へ wrap");
    }

    /// ★ 移動しても選んだ候補が保持される (2026-09 ユーザー報告: 文節移動で選択が戻る)。
    /// 移動前に「現 focused 文節へ現在の候補選択を sync back」するのが要。
    #[test]
    fn focus_shift_preserves_selection() {
        let mut sc = three_segments();
        sc.focus(0);
        // seg0(わたし) で候補1(=わたし、既定でない) を選んだ状態で前へ移動
        let (f, surface) = apply_segment_focus_shift(&mut sc, Some(1), true);
        assert_eq!(f, 1, "focus は 1 へ");
        assert_eq!(
            sc.segments[0].surface(),
            Some("わたし"),
            "★ 移動しても seg0 の選択(わたし)が保持される"
        );
        assert!(
            surface.starts_with("わたし"),
            "★ 連結先頭が わたし: {surface}"
        );
        // 一周して seg0 に戻っても保持されている
        let _ = apply_segment_focus_shift(&mut sc, None, true); // →2
        let _ = apply_segment_focus_shift(&mut sc, None, true); // →0
        assert_eq!(
            sc.segments[0].surface(),
            Some("わたし"),
            "★ 一周して戻っても保持"
        );
    }

    /// 不変条件: backward は wrap して 0→2→1→0 と巡回
    #[test]
    fn focus_shift_backward_wraps() {
        let mut sc = three_segments();
        sc.focus(0);
        let (f, _) = apply_segment_focus_shift(&mut sc, None, false);
        assert_eq!(f, 2, "★ 先頭から末尾へ wrap");
        let (f, _) = apply_segment_focus_shift(&mut sc, None, false);
        assert_eq!(f, 1);
    }

    /// 不変条件 (本丸): 移動前に現在文節の選択が sync back される
    /// = 文節を移動しても直前の選択が捨てられない (データ消失防止)
    #[test]
    fn focus_shift_syncs_back_current_selection() {
        let mut sc = three_segments();
        sc.focus(0);
        // focused=0 で flat candidates の 2 番目 (= "わたし") を選んだ状態を渡す
        let (focused, surface) = apply_segment_focus_shift(&mut sc, Some(1), true);

        assert_eq!(focused, 1, "focus は次へ移動");
        // seg0 の選択が idx1 (= "わたし") に確定されているはず
        assert_eq!(
            sc.segments[0].current().unwrap().surface,
            "わたし",
            "★ 移動前に focused 文節の選択が sync back された",
        );
        assert_eq!(
            surface, "わたしの名前",
            "★ 全文 surface に sync back した選択が反映される",
        );
    }

    /// candidates_selected_index が None なら sync back せず選択は既定のまま
    #[test]
    fn focus_shift_none_index_does_not_change_selection() {
        let mut sc = three_segments();
        sc.focus(0);
        let _ = apply_segment_focus_shift(&mut sc, None, true);
        assert_eq!(
            sc.segments[0].current().unwrap().surface,
            "私",
            "★ None なら seg0 の選択は既定 (idx0) のまま",
        );
    }

    /// 単一文節なら forward/backward どちらでも focus は自分に留まる
    #[test]
    fn focus_shift_single_segment_stays() {
        let mut sc = SegmentedConversion::new(vec![Segment::new(
            "にほん",
            vec![cand("日本", "にほん", 100)],
        )]);
        sc.focus(0);
        let (f, _) = apply_segment_focus_shift(&mut sc, None, true);
        assert_eq!(f, 0, "★ 単一文節は wrap して自分に戻る");
        let (f, _) = apply_segment_focus_shift(&mut sc, None, false);
        assert_eq!(f, 0);
    }

    // ── decide_symbol_input: 記号・数字打鍵時の確定/再変換の分岐 ──
    //
    // 2026-10 の不具合「いき→行き に訂正後、『、』や『(』を足すと生き、に巻き戻る」
    // の再発防止。変換済みなら必ず確定してから記号を入れる (再変換で訂正を捨てない)。

    /// ★ 核心: **変換済み** (候補あり) で記号/数字を打ったら、まず確定する
    ///    (= 再変換せず選択を保持)。句読点・顔文字の `(`・数字すべてに適用。
    #[test]
    fn symbol_after_conversion_commits_first() {
        // 候補ありの状態で「、」「(」「1」どれを打っても CommitThenSeed。
        assert_eq!(
            decide_symbol_input(true, true),
            SymbolInputAction::CommitThenSeed,
            "★ 変換済み+読みあり → 確定してから記号 (訂正を巻き戻さない)",
        );
        // 変換済みなら読み有無に関わらず確定優先 (理論上 reading 空でも)。
        assert_eq!(
            decide_symbol_input(true, false),
            SymbolInputAction::CommitThenSeed,
        );
    }

    /// 生かな入力中 (未変換) に記号を打っても確定しない (2026-09 要望)。
    #[test]
    fn symbol_during_raw_kana_appends() {
        assert_eq!(
            decide_symbol_input(false, true),
            SymbolInputAction::AppendRaw,
            "★ 未変換の生かなは確定せず読みに足す (Space 変換前の編集を続けられる)",
        );
    }

    /// 読みが空 (先頭) なら記号/数字を新規 seed。
    #[test]
    fn symbol_at_head_seeds_fresh() {
        assert_eq!(
            decide_symbol_input(false, false),
            SymbolInputAction::SeedFresh,
        );
    }
}

//! 文脈つき候補学習 (context-aware frequency, #228 残件③ / A)。
//!
//! 「どうしようかな」の中で `しよう` を選んでも、別の文脈(仕様書など)で `仕様` を 24 回
//! 確定した Layer0 学習が**文脈を持たない**ために適用され、`どう仕様かな` になってしまう
//! (2026-11、メンテナ報告・`learning.json` の `context_hash` が全件 null と実測確認)。
//!
//! これを直すには「**直前の文節**が何か」で候補の選好を分ける軸が要る (メンテナ「多軸の
//! スコアがいるね」)。本ストアは `(読み, 表層, 直前文節の表層)` ごとに確定回数を churn-free
//! な JSON (`context_freq.json`) に溜める。`FrequencyEntry::context_hash` を使わず**独立
//! ストア**にするのは、王冠/boost (`FrequencyEntry`) の機構と絡めず加法的に載せるため
//! (既存の `ManualScoreStore` / `CorrectionStore` / `RetypeStore` と同じ分離方針)。
//!
//! スコアへの反映は `apply_segment_frequency` (conversion::engine) が行う:
//! segmented 変換で各文節の直前文節表層が文脈に一致する候補を、**その文節の他候補の最上位の
//! すぐ上** (= 確実に 1 位) へ持ち上げる。ただし訂正tier (`correction::CORRECTION_BOOST`)
//! **未満**にクランプするので、打ち直し訂正・強い手動スコアは文脈より上に残る (階層を保つ)。
//!
//! 外部送信しない (ローカルのみ)。心の構造でいう「個人的無意識」= 共有しない個人学習
//! (docs/LEARNING_ARCHITECTURE.md §1.5)。

use crate::error::{NukoError, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::SystemTime;

/// 文脈一致候補を持ち上げるときの余裕 (同点負けを防ぐ)。王冠の `OVERTAKE_MARGIN` と同じ値。
pub const CONTEXT_MATCH_MARGIN: i32 = 100;

/// `prev` 文節が「て形」文脈か (〜て / 〜で で終わる活用形。して/やって/進めて/読んで…)。
///
/// 補助動詞「〜ていく」などの**クラス汎化** (#228 ②) に使う。`best_surface_te_form` の
/// フォールバック判定と、apply 側が「て形の後か」を見るのに共用する (単一の真実源)。
/// 1 文字 (助詞 て/で 単体など) は誤爆を避けて除外する。
#[must_use]
pub fn is_te_form_context(prev: &str) -> bool {
    prev.chars().count() >= 2 && (prev.ends_with('て') || prev.ends_with('で'))
}

fn current_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 1 件の文脈つき頻度エントリ。`(reading, surface, prev)` で一意。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextFrequencyEntry {
    /// 読み (この文節のかな)
    pub reading: String,
    /// 表層 (選んだ候補)
    pub surface: String,
    /// 直前文節の表層 (= 文脈)
    pub prev: String,
    /// この文脈で選んだ回数
    pub count: u32,
    /// 最終使用時刻 (UNIX 秒)
    pub last_used: u64,
}

/// 文脈つき頻度ストア (`context_freq.json`)。churn-free (読み/表層/文脈で安定ソートして保存)。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextFrequencyStore {
    entries: Vec<ContextFrequencyEntry>,
}

impl ContextFrequencyStore {
    /// 空ストア。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `context_freq.json` を読む。無ければ空。
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = std::fs::read_to_string(path)?;
        if content.trim().is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_str(&content)
            .map_err(|e| NukoError::Learning(format!("context_freq.json のパースに失敗: {e}")))
    }

    /// `context_freq.json` に保存する (読み→表層→文脈で昇順＝churn-free)。
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let mut sorted = self.clone();
        sorted.entries.sort_by(|a, b| {
            (&a.reading, &a.surface, &a.prev).cmp(&(&b.reading, &b.surface, &b.prev))
        });
        let content = serde_json::to_string_pretty(&sorted)
            .map_err(|e| NukoError::Learning(format!("context_freq.json の直列化に失敗: {e}")))?;
        std::fs::write(path, content)?;
        Ok(())
    }

    /// `(reading, surface, prev)` の確定回数を 1 増やす (無ければ新規)。空キーは無視。
    /// 新しい回数を返す。
    pub fn record(&mut self, reading: &str, surface: &str, prev: &str) -> u32 {
        if reading.is_empty() || surface.is_empty() || prev.is_empty() {
            return 0;
        }
        let now = current_timestamp();
        if let Some(e) = self
            .entries
            .iter_mut()
            .find(|e| e.reading == reading && e.surface == surface && e.prev == prev)
        {
            e.count = e.count.saturating_add(1);
            e.last_used = now;
            e.count
        } else {
            self.entries.push(ContextFrequencyEntry {
                reading: reading.to_string(),
                surface: surface.to_string(),
                prev: prev.to_string(),
                count: 1,
                last_used: now,
            });
            1
        }
    }

    /// `(reading, surface, prev)` の確定回数 (無ければ 0)。
    #[must_use]
    pub fn count_for(&self, reading: &str, surface: &str, prev: &str) -> u32 {
        self.entries
            .iter()
            .find(|e| e.reading == reading && e.surface == surface && e.prev == prev)
            .map_or(0, |e| e.count)
    }

    /// 文脈 `prev` のもとで読み `reading` を最も多く確定した表層 (と回数)。無ければ `None`。
    /// 複数候補のうち count 最大を選ぶ (同数なら最後に見つかったものではなく最初＝安定)。
    #[must_use]
    pub fn best_surface(&self, reading: &str, prev: &str) -> Option<(&str, u32)> {
        self.entries
            .iter()
            .filter(|e| e.reading == reading && e.prev == prev)
            .max_by_key(|e| e.count)
            .map(|e| (e.surface.as_str(), e.count))
    }

    /// 「て形」文脈クラスのフォールバック (#228 ②, 2026-12-09)。
    ///
    /// `prev` の**完全一致**が無いとき、**て形の prev で学んだ**同じ読みの選好を転移する。
    /// 補助動詞「〜ていく」のように、して/やって/進めて… どの て形の後でも同じ選好になる語で、
    /// 「毎回 prev ごとに教え直し」を解消する。て形 prev を持つ entries のうち count 最大の表層
    /// を返す。**exact-prev より弱い** (呼び出し側が exact を先に引き、無いときだけここを使う) ので
    /// 既存の完全一致の挙動は不変＝回帰なし。
    ///
    /// ★汎化するのは **prev 文脈側だけ**。読みは完全一致のまま (`e.reading == reading`) で、
    /// #106 の「接尾/分割への読み流用で常用語を壊す」over-generalization は踏まない。
    #[must_use]
    pub fn best_surface_te_form(&self, reading: &str) -> Option<(&str, u32)> {
        self.entries
            .iter()
            .filter(|e| e.reading == reading && is_te_form_context(&e.prev))
            .max_by_key(|e| e.count)
            .map(|e| (e.surface.as_str(), e.count))
    }

    /// 調整が 1 件も無いか (空なら apply 側は完全に無変化)。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 件数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 全消去。除去件数を返す (「学習を忘れる」用)。
    pub fn forget_all(&mut self) -> usize {
        let n = self.entries.len();
        self.entries.clear();
        n
    }

    /// 読み (と任意で表層) の文脈学習を忘れる。除去件数を返す。
    /// `surface` が `None` ならその読みの全表層・全文脈、`Some(s)` ならその表層の全文脈。
    pub fn forget(&mut self, reading: &str, surface: Option<&str>) -> usize {
        let before = self.entries.len();
        // MSRV 1.75 には Option::is_none_or が無い (1.82 安定) ので match で書く。
        self.entries.retain(|e| {
            let surface_matches = match surface {
                None => true,
                Some(s) => s == e.surface,
            };
            !(e.reading == reading && surface_matches)
        });
        before - self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_and_count() {
        let mut s = ContextFrequencyStore::new();
        assert_eq!(s.record("しよう", "しよう", "どう"), 1);
        assert_eq!(s.record("しよう", "しよう", "どう"), 2);
        assert_eq!(s.count_for("しよう", "しよう", "どう"), 2);
        // 別文脈は別カウント。
        assert_eq!(s.count_for("しよう", "しよう", "この"), 0);
        // 別表層も別。
        assert_eq!(s.count_for("しよう", "仕様", "どう"), 0);
    }

    #[test]
    fn empty_keys_ignored() {
        let mut s = ContextFrequencyStore::new();
        assert_eq!(s.record("", "しよう", "どう"), 0);
        assert_eq!(s.record("しよう", "", "どう"), 0);
        assert_eq!(s.record("しよう", "しよう", ""), 0);
        assert!(s.is_empty());
    }

    #[test]
    fn best_surface_picks_highest_count() {
        let mut s = ContextFrequencyStore::new();
        s.record("しよう", "しよう", "どう");
        s.record("しよう", "しよう", "どう");
        s.record("しよう", "仕様", "どう"); // 1 回だけ
        let (surf, c) = s.best_surface("しよう", "どう").unwrap();
        assert_eq!(surf, "しよう");
        assert_eq!(c, 2);
        assert!(s.best_surface("しよう", "別").is_none());
    }

    #[test]
    fn te_form_context_detection() {
        // 〜て / 〜で で終わる 2 文字以上 = て形。
        assert!(is_te_form_context("して"));
        assert!(is_te_form_context("やって"));
        assert!(is_te_form_context("進めて"));
        assert!(is_te_form_context("読んで"));
        assert!(is_te_form_context("遊んで"));
        // 1 文字 (助詞 て/で 単体) は誤爆回避で除外。
        assert!(!is_te_form_context("て"));
        assert!(!is_te_form_context("で"));
        // て/で で終わらないものは非該当。
        assert!(!is_te_form_context("どう"));
        assert!(!is_te_form_context("私"));
        assert!(!is_te_form_context(""));
    }

    #[test]
    fn te_form_fallback_transfers_across_te_forms() {
        // 「して」で いこう→いこう を 1 回学習。
        let mut s = ContextFrequencyStore::new();
        s.record("いこう", "いこう", "して");

        // exact-prev=して は従来どおり効く。
        assert_eq!(
            s.best_surface("いこう", "して").map(|(x, _)| x),
            Some("いこう")
        );
        // 別の て形 prev (やって/進めて) は exact が無い → クラスフォールバックで転移。
        assert!(
            s.best_surface("いこう", "やって").is_none(),
            "exact は やって に無い"
        );
        assert_eq!(
            s.best_surface_te_form("いこう").map(|(x, _)| x),
            Some("いこう"),
            "て形クラスで転移"
        );
        // て形でない読みには効かない。
        assert!(s.best_surface_te_form("ほう").is_none());
    }

    #[test]
    fn te_form_fallback_picks_highest_count() {
        // て形クラス内で count 最大の表層を選ぶ。
        let mut s = ContextFrequencyStore::new();
        s.record("いこう", "行こう", "卒業して"); // 1 回
        s.record("いこう", "いこう", "して");
        s.record("いこう", "いこう", "やって"); // いこう は計 2 回
        assert_eq!(
            s.best_surface_te_form("いこう").map(|(x, _)| x),
            Some("いこう"),
            "count 最大 (いこう=2 > 行こう=1)"
        );
    }

    #[test]
    fn forget_by_reading_and_surface() {
        let mut s = ContextFrequencyStore::new();
        s.record("しよう", "しよう", "どう");
        s.record("しよう", "仕様", "この");
        s.record("ほう", "方", "いい");
        assert_eq!(s.forget("しよう", Some("しよう")), 1);
        assert_eq!(s.count_for("しよう", "しよう", "どう"), 0);
        assert_eq!(s.count_for("しよう", "仕様", "この"), 1, "別表層は残る");
        assert_eq!(s.forget("しよう", None), 1, "読み全体");
        assert_eq!(s.len(), 1, "ほう/方 だけ残る");
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("nuko_ctx_{}", current_timestamp()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("context_freq.json");
        let mut s = ContextFrequencyStore::new();
        s.record("しよう", "しよう", "どう");
        s.record("しよう", "しよう", "どう");
        s.save(&path).unwrap();
        let loaded = ContextFrequencyStore::load(&path).unwrap();
        assert_eq!(loaded.count_for("しよう", "しよう", "どう"), 2);
        std::fs::remove_dir_all(&dir).ok();
    }
}

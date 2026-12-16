//! 集計カウント store (Layer 1 の有界な置き換え)。
//!
//! # なぜ
//!
//! 旧来の学習は observations.jsonl (生イベント列) を毎回 read/parse →
//! [`extract_corrections`](super::correction::extract_corrections) で fold していた。
//! 生ログは **多用下で肥大が宿命** (実機 27MB/14 万件 → 確定後 relearn が ~228ms。
//! PR #276・`claudedocs/2026-12-17-input-lag-relearn-mainthread.md`)。生ログは
//! ロスレスに自動圧縮できない (identity 再生成が `(weight, seen)` の正確な回数を要求し、
//! per-(読み,表層) cap は勝者表層を変えてしまう = 学習破壊、実測で確認済)。
//!
//! # なにをするか
//!
//! `extract_corrections` が内部で作る tally `読み → 表層 → (生回数, 重み合計)` を
//! **そのまま永続化**する。これは確定が何回積まれても **unique な (読み,表層) ペア数**で
//! 頭打ちになる (= 有界)。回数 (`weight`/`seen`) は **exact のまま**保たれる。
//!
//! - 確定 1 件 = O(1) の加算 ([`record_commit`](CountStore::record_commit))。
//! - 選好の導出 = 集計を 1 回なめるだけ ([`to_corrections`](CountStore::to_corrections))。
//!   27MB の read は不要になる。
//!
//! # drift させない設計
//!
//! `extract_corrections` は **この store へ委譲**する (fold ロジックの唯一の真実源が
//! `CountStore` になる)。したがって既存の `extract_corrections` の全テストが
//! そのまま `CountStore` の等価性テストを兼ねる (CODE_COMMENT_DISCIPLINE: 数値の主張は
//! テストで pin / ロジックを二重化しない)。

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::correction::{CorrectionStore, Preference, CORRECTION_WEIGHT, DELIBERATE_PICK_WEIGHT};
use super::observation::ObservationEvent;

/// 読み → 表層 → `(生回数, 重み合計)` の集計。
///
/// JSON では `{"読み":{"表層":[生回数,重み],...}}` とコンパクトに直列化する
/// (ランタイムファイルなので pretty は不要・パースも軽い)。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CountStore {
    /// `読み → 表層 → (raw, weighted)`。`BTreeMap` で決定論的順序。
    #[serde(default)]
    tally: BTreeMap<String, BTreeMap<String, (u32, u32)>>,
}

impl CountStore {
    /// 空の store。
    pub fn new() -> Self {
        Self::default()
    }

    /// 確定 1 件を加算する。`picked > 0` (既定でない候補を選んだ) なら重みを
    /// [`DELIBERATE_PICK_WEIGHT`] に、それ以外 (先頭確定) は 1 にする
    /// (= `extract_corrections` の Commit 分岐と同一)。
    pub fn record_commit(&mut self, reading: &str, surface: &str, picked: Option<usize>) {
        if reading.is_empty() || surface.is_empty() {
            return;
        }
        let weight = match picked {
            Some(p) if p > 0 => DELIBERATE_PICK_WEIGHT,
            _ => 1,
        };
        let entry = self
            .tally
            .entry(reading.to_string())
            .or_default()
            .entry(surface.to_string())
            .or_default();
        entry.0 = entry.0.saturating_add(1); // 生回数
        entry.1 = entry.1.saturating_add(weight); // 重み合計
    }

    /// 打ち直し訂正 1 件を加算する。訂正後の表層に [`CORRECTION_WEIGHT`] を**重みだけ**
    /// 加える (生回数は Commit 側で数える = `extract_corrections` の Correction 分岐と同一)。
    pub fn record_correction(&mut self, reading: &str, corrected: &str) {
        if reading.is_empty() || corrected.is_empty() {
            return;
        }
        let entry = self
            .tally
            .entry(reading.to_string())
            .or_default()
            .entry(corrected.to_string())
            .or_default();
        entry.1 = entry.1.saturating_add(CORRECTION_WEIGHT);
    }

    /// 観察イベント 1 件を種類に応じて加算する。
    pub fn record_event(&mut self, event: &ObservationEvent) {
        match event {
            ObservationEvent::Commit {
                reading,
                surface,
                picked,
                ..
            } => self.record_commit(reading, surface, *picked),
            ObservationEvent::Correction {
                reading, corrected, ..
            } => self.record_correction(reading, corrected),
        }
    }

    /// 生イベント列から集計を作る (= 既存ログからの一度きりの移行に使う)。
    pub fn from_events(events: &[ObservationEvent]) -> Self {
        let mut s = Self::new();
        for ev in events {
            s.record_event(ev);
        }
        s
    }

    /// 集計から選好 (`CorrectionStore`) を導出する。
    ///
    /// 読みごとに重み合計の降順 (同点は表層昇順) で先頭を選び、恒等選好 (読み==表層) を
    /// 除外し、重み合計が `min_seen` 以上なら採用する
    /// (= `extract_corrections` の後半と**同一ロジック**)。
    pub fn to_corrections(&self, min_seen: u32) -> CorrectionStore {
        let mut preferences = Vec::new();
        for (reading, surfaces) in &self.tally {
            let mut ranked: Vec<(&String, &(u32, u32))> = surfaces.iter().collect();
            ranked.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then_with(|| a.0.cmp(b.0)));
            if let Some((surface, &(raw, weighted))) = ranked.first() {
                if surface.as_str() == reading.as_str() {
                    continue;
                }
                if weighted >= min_seen {
                    preferences.push(Preference {
                        reading: reading.clone(),
                        prefer: (*surface).clone(),
                        weight: weighted,
                        seen: raw,
                    });
                }
            }
        }
        CorrectionStore { preferences }
    }

    /// 集計が空か。
    pub fn is_empty(&self) -> bool {
        self.tally.is_empty()
    }

    /// 記録済みの読みの数。
    pub fn readings(&self) -> usize {
        self.tally.len()
    }

    /// 記録済みの unique な (読み, 表層) ペアの数 (= サイズの上界の指標)。
    pub fn unique_pairs(&self) -> usize {
        self.tally.values().map(BTreeMap::len).sum()
    }

    /// ある読みの学習をすべて忘れる (単語登録の「忘れる」/ `nuko learn forget` 用)。
    /// 消した (読み,表層) ペア数を返す。
    pub fn forget_reading(&mut self, reading: &str) -> usize {
        self.tally.remove(reading).map(|m| m.len()).unwrap_or(0)
    }

    /// JSON から読む。ファイルが無ければ空で返す (初回・移行前)。
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(Self::new());
        }
        let text = std::fs::read_to_string(path)?;
        if text.trim().is_empty() {
            return Ok(Self::new());
        }
        Ok(serde_json::from_str(&text)?)
    }

    /// JSON に (コンパクトに) 保存する。親ディレクトリは作成する。
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string(self)?;
        std::fs::write(path, text)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(reading: &str, surface: &str) -> ObservationEvent {
        ObservationEvent::commit(reading, surface)
    }

    fn picked(reading: &str, surface: &str, idx: usize) -> ObservationEvent {
        ObservationEvent::commit_with_candidates(reading, surface, vec![], Some(idx))
    }

    fn correction(reading: &str, emitted: &str, corrected: &str) -> ObservationEvent {
        ObservationEvent::correction(reading, emitted, corrected)
    }

    /// 集計 → 選好の導出が `extract_corrections` と**完全に一致**する
    /// (委譲により定義上一致するが、委譲が壊れたら赤くなる番犬として置く)。
    #[test]
    fn to_corrections_matches_extract_corrections() {
        let events = vec![
            commit("ほう", "方"),
            commit("ほう", "方"),
            picked("ほう", "法", 2),
            correction("よう", "用", "様"),
            commit("よう", "用"),
            commit("きょう", "きょう"), // 恒等 = 除外されるべき
            commit("a", "A"),           // min_seen 未満 (weighted=1) = 除外
        ];
        for min_seen in [1u32, 2, 3, 5] {
            let via_store = CountStore::from_events(&events).to_corrections(min_seen);
            let via_extract = super::super::correction::extract_corrections(&events, min_seen);
            assert_eq!(
                via_store, via_extract,
                "min_seen={min_seen} で集計経由と extract_corrections が一致すべき"
            );
        }
    }

    /// 増分加算 (record_*) が from_events (一括 fold) と一致する
    /// = 「確定ごとに O(1) で足す」が「全部読み直して fold」と同じ結果になる。
    #[test]
    fn incremental_equals_bulk_fold() {
        let events = vec![
            commit("ほう", "方"),
            picked("ほう", "法", 2),
            correction("よう", "用", "様"),
            commit("よう", "用"),
            commit("よう", "用"),
        ];
        let bulk = CountStore::from_events(&events);
        let mut inc = CountStore::new();
        for ev in &events {
            inc.record_event(ev);
        }
        assert_eq!(inc, bulk);
    }

    /// 重み規則: 先頭確定=+1 / 明示選択(picked>0)=+3 / 訂正=重みに+5・生回数は増えない。
    #[test]
    fn weight_rules_match_spec() {
        let mut s = CountStore::new();
        s.record_commit("ほう", "方", None); // raw 1, w 1
        s.record_commit("ほう", "方", Some(0)); // picked 0 は既定選択 → +1 (raw 2, w 2)
        s.record_commit("ほう", "法", Some(2)); // 明示選択 → raw 1, w 3
        s.record_correction("ほう", "法"); // 訂正 → 法: w +5 (raw 1, w 8)
        let c = s.to_corrections(1);
        // 法: weighted 3+5=8 > 方: weighted 2 → 法 が選好
        let p = c.preferences.iter().find(|p| p.reading == "ほう").unwrap();
        assert_eq!(p.prefer, "法");
        assert_eq!(p.weight, 8);
        assert_eq!(p.seen, 1, "訂正は生回数を増やさない");
    }

    #[test]
    fn save_load_round_trips() {
        let dir =
            std::env::temp_dir().join(format!("nuko_count_store_test_{}", std::process::id()));
        let path = dir.join("counts.json");
        let _ = std::fs::remove_file(&path);
        let mut s = CountStore::new();
        s.record_commit("ほう", "方", None);
        s.record_commit("よう", "様", Some(1));
        s.save(&path).unwrap();
        let loaded = CountStore::load(&path).unwrap();
        assert_eq!(loaded, s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_missing_is_empty() {
        let path = std::env::temp_dir().join("nuko_count_store_absent_xyz.json");
        let _ = std::fs::remove_file(&path);
        assert!(CountStore::load(&path).unwrap().is_empty());
    }

    #[test]
    fn forget_removes_reading() {
        let mut s = CountStore::new();
        s.record_commit("ほう", "方", None);
        s.record_commit("ほう", "法", Some(2));
        s.record_commit("よう", "様", None);
        assert_eq!(s.forget_reading("ほう"), 2);
        assert!(s
            .to_corrections(1)
            .preferences
            .iter()
            .all(|p| p.reading != "ほう"));
        assert_eq!(s.readings(), 1);
        assert_eq!(s.forget_reading("なし"), 0);
    }

    #[test]
    fn unique_pairs_bounded_by_pairs_not_commits() {
        let mut s = CountStore::new();
        for _ in 0..1000 {
            s.record_commit("ほう", "方", None); // 1000 回でも 1 ペア
        }
        s.record_commit("ほう", "法", None);
        assert_eq!(s.unique_pairs(), 2, "確定回数でなく unique ペア数で頭打ち");
    }

    /// 選好の導出コストは「確定回数」でなく「unique ペア数」に比例する = どれだけ打っても速い。
    /// 実機 counts.json 規模 (20k 読み・40k ペア) でも derive は一瞬で終わる
    /// (旧実装の 27MB 全件 read ≈ 200ms を置き換える土台)。CI 非 flaky な緩い上限。
    #[test]
    fn to_corrections_stays_fast_on_many_pairs() {
        let mut s = CountStore::new();
        for i in 0..20_000 {
            let reading = format!("r{i}");
            // 各読みに「勝者 (明示選択=weight3)」+「対立表層 (weight1)」。
            // derive 速度はペア数に依るので、回数を積まなくても規模は同じ。
            s.record_commit(&reading, &format!("W{i}"), Some(1));
            s.record_commit(&reading, &format!("L{i}"), None);
        }
        assert_eq!(s.unique_pairs(), 40_000);
        let t = std::time::Instant::now();
        let corr = s.to_corrections(2);
        let ms = t.elapsed().as_secs_f64() * 1e3;
        assert_eq!(corr.preferences.len(), 20_000, "各読みで勝者が選好になる");
        assert!(ms < 2_000.0, "20k ペアの選好導出が {ms:.1}ms (<2s 想定)");
    }
}

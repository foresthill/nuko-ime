//! Layer 1: 観察ログ (Observation Log)
//!
//! 「入力 → emit → (ユーザーが訂正)」のイベントを **ローカルの JSONL** に追記する。
//! Layer 2(訂正学習)/ Layer 3(AI dreaming)の唯一の入力源。
//!
//! ## プライバシー既定 (最重要)
//!
//! **`enabled = false`(既定)なら 1 バイトも書かない。** オプトインで初めて記録が始まる。
//! 保存先は完全にローカル。外部送信は一切しない(それは Layer 3 の別オプトイン)。
//!
//! 詳細設計: [`docs/LEARNING_ARCHITECTURE.md`](../../../docs/LEARNING_ARCHITECTURE.md)。

use std::cell::Cell;
use std::collections::BTreeSet;
use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{NukoError, Result};

/// 観察ログを縮める判断をする上限 (行数)。これを超えたら [`prune_for_cap`] で間引く。
pub const OBS_CAP_HIGH_WATERMARK: usize = 20_000;

/// 間引き後に残す「非 preference 読み」の commit の直近件数。
/// correction と preference 読みの commit は別途全件残すので、ここは recency 用。
pub const OBS_CAP_KEEP_RECENT_COMMITS: usize = 5_000;

/// 現在時刻を unix エポック秒で返す(既存 controller の debug_log と同じ方式、依存追加なし)。
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 観察イベント(JSONL の 1 行 = 1 イベント)。
///
/// `kind` タグで種別を区別する(人間可読・機械可読の両立)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ObservationEvent {
    /// 変換を確定した。
    Commit {
        /// unix エポック秒
        ts: u64,
        /// 読み(かな)
        reading: String,
        /// 確定した表層
        surface: String,
        /// 提示されていた候補(任意・空なら省略)
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        candidates: Vec<String>,
        /// 確定した候補の index(任意)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        picked: Option<usize>,
    },
    /// 確定直後に訂正した(emit → 直した)。Layer 2 の高価値シグナル。
    Correction {
        /// unix エポック秒
        ts: u64,
        /// 読み(かな)
        reading: String,
        /// 最初に emit されていた表層
        emitted: String,
        /// 訂正後の表層
        corrected: String,
    },
}

impl ObservationEvent {
    /// commit イベントを現在時刻で作る。
    #[must_use]
    pub fn commit(reading: impl Into<String>, surface: impl Into<String>) -> Self {
        Self::Commit {
            ts: now_unix(),
            reading: reading.into(),
            surface: surface.into(),
            candidates: Vec::new(),
            picked: None,
        }
    }

    /// commit イベント(候補リスト付き)を現在時刻で作る。
    #[must_use]
    pub fn commit_with_candidates(
        reading: impl Into<String>,
        surface: impl Into<String>,
        candidates: Vec<String>,
        picked: Option<usize>,
    ) -> Self {
        Self::Commit {
            ts: now_unix(),
            reading: reading.into(),
            surface: surface.into(),
            candidates,
            picked,
        }
    }

    /// correction イベントを現在時刻で作る。
    #[must_use]
    pub fn correction(
        reading: impl Into<String>,
        emitted: impl Into<String>,
        corrected: impl Into<String>,
    ) -> Self {
        Self::Correction {
            ts: now_unix(),
            reading: reading.into(),
            emitted: emitted.into(),
            corrected: corrected.into(),
        }
    }

    /// このイベントの読み(かな)。`Commit` / `Correction` いずれも読みを持つ。
    #[must_use]
    pub fn reading(&self) -> &str {
        match self {
            ObservationEvent::Commit { reading, .. }
            | ObservationEvent::Correction { reading, .. } => reading,
        }
    }
}

/// 観察ログ本体。追記のみ・ローカルのみ。
///
/// `enabled = false` なら [`record`](Self::record) は完全な no-op(ファイルも作らない)。
///
/// `count_cache` は件数表示 ([`count`](Self::count)) を**全件 parse せず O(1)** にするための
/// キャッシュ。巨大な observations.jsonl (実機で 30MB/15.5万件) を入力メニュー組み立てのたびに
/// メインスレッドで全件 parse し「固まる」原因になっていたため導入 (2026-12-24)。真実源は 1 つ:
/// 初回 `count()` で全件数を入れ、以後は `record()` が書き込み成功のたびに +1 する (= ドリフト
/// しない)。thread_local の 1 インスタンスで使い回す前提 (使い捨てインスタンスでは効かない)。
pub struct ObservationLog {
    enabled: bool,
    path: Option<PathBuf>,
    count_cache: Cell<Option<usize>>,
}

impl ObservationLog {
    /// オプトイン状態と保存先を指定して作る。
    ///
    /// `enabled = false` なら記録しない(既定・プライバシー保護)。
    #[must_use]
    pub fn new(enabled: bool, path: impl Into<PathBuf>) -> Self {
        Self {
            enabled,
            path: Some(path.into()),
            count_cache: Cell::new(None),
        }
    }

    /// 常に無効な観察ログ(記録先なし)。テストや opt-out 時に使う。
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            path: None,
            count_cache: Cell::new(Some(0)),
        }
    }

    /// 記録が有効か。
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled && self.path.is_some()
    }

    /// イベントを 1 行追記する。
    ///
    /// **`enabled = false` なら何もしない(ファイルも作らない)。** これが既定。
    pub fn record(&self, event: &ObservationEvent) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let Some(path) = &self.path else {
            return Ok(());
        };

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let line = serde_json::to_string(event)
            .map_err(|e| NukoError::Learning(format!("観察イベントの直列化に失敗: {e}")))?;

        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        writeln!(file, "{line}")?;
        // 件数キャッシュを増分 (既に算出済みのときだけ)。未算出 (None) なら次の
        // count() が全件から求めるので触らない。1 record = 1 行追記に厳密対応。
        if let Some(n) = self.count_cache.get() {
            self.count_cache.set(Some(n + 1));
        }
        Ok(())
    }

    /// 記録済みイベントを全件読む(壊れた行はスキップ)。
    ///
    /// ファイルが無ければ空を返す。
    pub fn read_all(&self) -> Result<Vec<ObservationEvent>> {
        let Some(path) = &self.path else {
            return Ok(Vec::new());
        };
        if !path.exists() {
            return Ok(Vec::new());
        }
        let file = std::fs::File::open(path)?;
        let reader = std::io::BufReader::new(file);
        let mut out = Vec::new();
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            // 壊れた行は無視して読み進める(ログの頑健性)
            if let Ok(ev) = serde_json::from_str::<ObservationEvent>(&line) {
                out.push(ev);
            }
        }
        Ok(out)
    }

    /// ログの現在のバイト長を返す(増分読みのオフセット管理用)。ファイルが無ければ 0。
    pub fn byte_len(&self) -> Result<u64> {
        let Some(path) = &self.path else {
            return Ok(0);
        };
        match std::fs::metadata(path) {
            Ok(m) => Ok(m.len()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(e.into()),
        }
    }

    /// バイトオフセット `offset` **以降**に追記された分だけを読む(増分 fold 用)。
    ///
    /// 返り値は `(新規イベント列, 新しいオフセット = 現在のファイル長)`。append-only の
    /// ログを毎回全部読み直さず、前回からの差分だけを `CountStore` に足すために使う
    /// (27MB の read を消す。PR #276 follow-up)。
    ///
    /// ファイルが縮んでいる (現在長 < `offset`、= rewrite/clear が走った) 場合は先頭から
    /// 読み直す (= 全件再 fold のシグナルとして呼び出し側が offset=0 相当に扱える)。
    /// `enabled` に関わらずファイルがあれば読む (読み取りは opt-in と無関係)。
    pub fn read_from(&self, offset: u64) -> Result<(Vec<ObservationEvent>, u64)> {
        use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
        let Some(path) = &self.path else {
            return Ok((Vec::new(), 0));
        };
        if !path.exists() {
            return Ok((Vec::new(), 0));
        }
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        // ファイルが縮んだ (rewrite/clear) → 先頭から全部読む。
        let start = if offset > len { 0 } else { offset };
        file.seek(SeekFrom::Start(start))?;
        // 捕捉した len までに限定して読む: 読み取り中に追記が来ても取り込まず、
        // 返す新オフセット (= len) と実際に読んだ範囲を一致させる (二重計上の防止)。
        let reader = BufReader::new(file.take(len.saturating_sub(start)));
        let mut out = Vec::new();
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(ev) = serde_json::from_str::<ObservationEvent>(&line) {
                out.push(ev);
            }
        }
        Ok((out, len))
    }

    /// 記録件数(透明性 UI 用)。
    ///
    /// 初回だけ全件数を数え (壊れた行は除く = `read_all` と同義)、以後はキャッシュを返す。
    /// 以降の `record()` がキャッシュを増分するので再 parse は不要。入力メニューの毎回 parse
    /// による「固まる」を解消するための O(1) 化 (2026-12-24、`count_cache` の doc 参照)。
    pub fn count(&self) -> Result<usize> {
        if let Some(n) = self.count_cache.get() {
            return Ok(n);
        }
        let n = self.read_all()?.len();
        self.count_cache.set(Some(n));
        Ok(n)
    }

    /// 件数キャッシュを破棄する (次の [`count`](Self::count) で全件から数え直す)。
    /// `clear()` で全消去した後など、外部からファイルを書き換えたときに使う。
    pub fn invalidate_count_cache(&self) {
        self.count_cache.set(None);
    }

    /// 記録を全消去する(透明性: ユーザーがいつでも消せる)。
    pub fn clear(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        self.count_cache.set(Some(0));
        Ok(())
    }

    /// 与えたイベント列でログを **丸ごと書き直す** (透明性: 特定の学習を忘れる用)。
    ///
    /// `enabled` に関わらず実行する (ユーザー明示操作)。空なら記録は残さない
    /// (追記実装と揃えて、全消去時はファイル自体を消す)。
    pub fn rewrite(&self, events: &[ObservationEvent]) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        // ファイル内容を丸ごと置換するので件数キャッシュを新しい件数に合わせる
        // (でないと count() が古い値を返す、2026-12-24)。
        self.count_cache.set(Some(events.len()));
        if events.is_empty() {
            if path.exists() {
                std::fs::remove_file(path)?;
            }
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut buf = String::new();
        for ev in events {
            let line = serde_json::to_string(ev)
                .map_err(|e| NukoError::Learning(format!("観察イベントの直列化に失敗: {e}")))?;
            buf.push_str(&line);
            buf.push('\n');
        }
        std::fs::write(path, buf)?;
        Ok(())
    }
}

/// 指定した読み (と任意で表層) に一致する観察イベントを **除いた** 列を返す (純粋関数)。
///
/// `surface = None` ならその読みのイベントを全て除去。`Some(s)` なら、その読みのうち
/// `Commit.surface == s` または `Correction.corrected == s` のものだけ除去する。
/// 誤学習を「忘れる」土台 (CLI `learn forget` / 設定窓の「この学習を忘れる」で共用)。
/// 呼び出し側はこの結果で `rewrite` + `extract_corrections` し直すことで、再学習でも
/// 戻らない durable な忘却になる。
#[must_use]
pub fn filter_out_reading(
    events: &[ObservationEvent],
    reading: &str,
    surface: Option<&str>,
) -> Vec<ObservationEvent> {
    events
        .iter()
        .filter(|ev| {
            if ev.reading() != reading {
                return true; // 別の読みは残す
            }
            match surface {
                None => false, // 読み一致は全部忘れる
                Some(s) => match ev {
                    ObservationEvent::Commit { surface, .. } => surface != s,
                    ObservationEvent::Correction { corrected, .. } => corrected != s,
                },
            }
        })
        .cloned()
        .collect()
}

/// 観察ログを「学習を壊さずに」縮めるための候補イベント列を返す (純粋関数)。
///
/// 残すもの:
/// - **`Correction` 全件** (明示訂正=高価値・件数も少ない)。
/// - **`keep_readings` に含まれる読みの `Commit` 全件** (= 現在学習済みの選好の根拠。
///   これを全部残せば、その読みの tally は不変 → 選好も不変)。
/// - 上記以外 (非 preference 読み) の `Commit` のうち **直近 `keep_recent_commits` 件**。
///
/// 元の順序を保つ。呼び出し側は「この結果で再抽出した corrections が元と一致する時だけ
/// 書き戻す」ことで、間引きが学習を一切変えないことを保証する
/// ([`crate::learning::extract_corrections`] の冪等性 + `CorrectionStore: Eq`)。
#[must_use]
pub fn prune_for_cap(
    events: &[ObservationEvent],
    keep_readings: &BTreeSet<String>,
    keep_recent_commits: usize,
) -> Vec<ObservationEvent> {
    // 非 preference 読みの commit の「直近 keep_recent_commits 件」を残すための閾値
    // (イベント位置 index で判定)。preference 読みの commit は無条件で残すので対象外。
    let nonpref_commit_positions: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, e)| match e {
            ObservationEvent::Commit { reading, .. } => !keep_readings.contains(reading),
            ObservationEvent::Correction { .. } => false,
        })
        .map(|(i, _)| i)
        .collect();
    let recent_cutoff = if keep_recent_commits == 0 {
        // 直近0件 = recency では一切残さない (preference 読みと correction のみ残る)。
        usize::MAX
    } else if nonpref_commit_positions.len() > keep_recent_commits {
        nonpref_commit_positions[nonpref_commit_positions.len() - keep_recent_commits]
    } else {
        // 非 preference commit が閾値以下なら全部 recency で残す。
        0
    };

    events
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let keep = match e {
                ObservationEvent::Correction { .. } => true,
                ObservationEvent::Commit { reading, .. } => {
                    keep_readings.contains(reading) || i >= recent_cutoff
                }
            };
            keep.then(|| e.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_path(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "nuko-obs-test-{}-{}.jsonl",
            std::process::id(),
            name
        ));
        p
    }

    #[test]
    fn reading_returns_kana_for_both_variants() {
        assert_eq!(
            ObservationEvent::commit("いって", "言って").reading(),
            "いって"
        );
        assert_eq!(
            ObservationEvent::correction("いって", "言って", "行って").reading(),
            "いって"
        );
    }

    /// ★ forget の土台: 特定の読みを除いて書き直せる (再学習で戻らない durable 忘却)。
    #[test]
    fn rewrite_replaces_log_contents() {
        let path = tmp_path("rewrite");
        let _ = std::fs::remove_file(&path);
        let log = ObservationLog::new(true, &path);
        log.record(&ObservationEvent::commit("いって", "言って"))
            .unwrap();
        log.record(&ObservationEvent::commit("あす", "明日"))
            .unwrap();
        log.record(&ObservationEvent::commit("いって", "言って"))
            .unwrap();

        // いって を除去して書き直す。
        let kept: Vec<_> = log
            .read_all()
            .unwrap()
            .into_iter()
            .filter(|ev| ev.reading() != "いって")
            .collect();
        log.rewrite(&kept).unwrap();

        let after = log.read_all().unwrap();
        assert_eq!(after.len(), 1, "★ いって が消えて あす だけ残る");
        assert_eq!(after[0].reading(), "あす");
        let _ = std::fs::remove_file(&path);
    }

    /// ★ 件数キャッシュ: 初回 count() で全件数を得たあと、record() が +1 し、
    ///   clear()/rewrite() が整合する。全件 parse の繰り返しを避けるための O(1) 化 (2026-12-24)。
    #[test]
    fn count_is_cached_and_record_increments() {
        let path = tmp_path("count-cache");
        let _ = std::fs::remove_file(&path);
        let log = ObservationLog::new(true, &path);
        log.record(&ObservationEvent::commit("あ", "亜")).unwrap();
        log.record(&ObservationEvent::commit("い", "伊")).unwrap();
        // 初回 count() = 全件から 2 (以後キャッシュ)。
        assert_eq!(log.count().unwrap(), 2);
        // record() はキャッシュを増分する (再 parse 不要)。
        log.record(&ObservationEvent::commit("う", "宇")).unwrap();
        assert_eq!(log.count().unwrap(), 3);
        // キャッシュ値がファイル実体と一致する (全件読み直しても同じ)。
        assert_eq!(log.read_all().unwrap().len(), 3);
        // rewrite はキャッシュを新件数へ合わせる。
        log.rewrite(&[ObservationEvent::commit("え", "江")])
            .unwrap();
        assert_eq!(log.count().unwrap(), 1);
        // clear は 0 に戻す。
        log.clear().unwrap();
        assert_eq!(log.count().unwrap(), 0);
        let _ = std::fs::remove_file(&path);
    }

    /// 増分読み: 前回オフセット以降だけ返し、全件 fold と同じ集計になる。
    #[test]
    fn read_from_returns_only_new_and_matches_full_fold() {
        use crate::learning::CountStore;
        let path = tmp_path("read-from");
        let _ = std::fs::remove_file(&path);
        let log = ObservationLog::new(true, &path);
        log.record(&ObservationEvent::commit("ほう", "方")).unwrap();
        log.record(&ObservationEvent::commit("ほう", "方")).unwrap();

        // 1 回目: 先頭から全部。
        let (first, off1) = log.read_from(0).unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(off1, log.byte_len().unwrap());

        // さらに追記 → オフセット以降だけ返る。
        log.record(&ObservationEvent::commit("よう", "様")).unwrap();
        let (delta, off2) = log.read_from(off1).unwrap();
        assert_eq!(delta.len(), 1, "新規 1 件だけ");
        assert_eq!(delta[0].reading(), "よう");
        assert!(off2 > off1);

        // 増分で積んだ CountStore == 全件 fold。
        let mut incremental = CountStore::from_events(&first);
        for ev in &delta {
            incremental.record_event(ev);
        }
        let full = CountStore::from_events(&log.read_all().unwrap());
        assert_eq!(incremental, full, "増分 fold == 全件 fold");
        let _ = std::fs::remove_file(&path);
    }

    /// ファイルが縮んだ (rewrite/clear) ら、offset を無視して先頭から読み直す。
    #[test]
    fn read_from_rereads_when_file_shrinks() {
        let path = tmp_path("read-from-shrink");
        let _ = std::fs::remove_file(&path);
        let log = ObservationLog::new(true, &path);
        for _ in 0..5 {
            log.record(&ObservationEvent::commit("ほう", "方")).unwrap();
        }
        let big_offset = log.byte_len().unwrap();
        // 1 件だけに書き直す (= 縮む)。
        log.rewrite(&[ObservationEvent::commit("よう", "様")])
            .unwrap();
        let (evs, _) = log.read_from(big_offset).unwrap();
        assert_eq!(evs.len(), 1, "縮んだら先頭から読み直し");
        assert_eq!(evs[0].reading(), "よう");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rewrite_empty_removes_file() {
        let path = tmp_path("rewrite-empty");
        let log = ObservationLog::new(true, &path);
        log.record(&ObservationEvent::commit("あ", "亜")).unwrap();
        assert!(path.exists());
        log.rewrite(&[]).unwrap();
        assert!(!path.exists(), "★ 空で書き直すとファイルごと消える");
    }

    /// ★ 既定(disabled)では 1 バイトも書かない = プライバシー既定の担保。
    #[test]
    fn disabled_writes_nothing() {
        let path = tmp_path("disabled");
        let _ = std::fs::remove_file(&path);
        let log = ObservationLog::new(/*enabled=*/ false, &path);
        assert!(!log.is_enabled());
        log.record(&ObservationEvent::commit("はんい", "範囲"))
            .unwrap();
        // ファイルすら作られない
        assert!(!path.exists(), "★ disabled なのにファイルが作られた");
        assert_eq!(log.read_all().unwrap().len(), 0);
    }

    #[test]
    fn enabled_appends_and_reads_in_order() {
        let path = tmp_path("append");
        let _ = std::fs::remove_file(&path);
        let log = ObservationLog::new(true, &path);
        assert!(log.is_enabled());

        log.record(&ObservationEvent::commit("はんい", "範囲"))
            .unwrap();
        log.record(&ObservationEvent::correction(
            "こんばん",
            "今晩",
            "こんばん",
        ))
        .unwrap();

        let events = log.read_all().unwrap();
        assert_eq!(events.len(), 2);
        match &events[0] {
            ObservationEvent::Commit {
                reading, surface, ..
            } => {
                assert_eq!(reading, "はんい");
                assert_eq!(surface, "範囲");
            }
            ev @ ObservationEvent::Correction { .. } => panic!("1件目が Commit でない: {ev:?}"),
        }
        match &events[1] {
            ObservationEvent::Correction {
                emitted, corrected, ..
            } => {
                assert_eq!(emitted, "今晩");
                assert_eq!(corrected, "こんばん");
            }
            ev @ ObservationEvent::Commit { .. } => panic!("2件目が Correction でない: {ev:?}"),
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn clear_removes_all() {
        let path = tmp_path("clear");
        let _ = std::fs::remove_file(&path);
        let log = ObservationLog::new(true, &path);
        log.record(&ObservationEvent::commit("あ", "亜")).unwrap();
        assert_eq!(log.count().unwrap(), 1);
        log.clear().unwrap();
        assert_eq!(log.count().unwrap(), 0);
        assert!(!path.exists());
    }

    /// forget の土台: 読み指定で全除去 / 読み+表層で該当表層だけ除去。
    #[test]
    fn filter_out_reading_removes_matches() {
        let events = vec![
            ObservationEvent::commit("ようです", "用です"), // 誤学習
            ObservationEvent::commit("ようです", "ようです"),
            ObservationEvent::commit("あす", "明日"),
            ObservationEvent::correction("ようです", "用です", "ようです"),
        ];
        // 読みだけ指定 → 「ようです」の commit/correction を全除去。
        let all = filter_out_reading(&events, "ようです", None);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].reading(), "あす");

        // 読み+表層「用です」指定 → その表層の commit だけ除去 (correction の corrected は
        // 「ようです」なので残る、恒等 commit も残る)。
        let only = filter_out_reading(&events, "ようです", Some("用です"));
        assert_eq!(only.len(), 3, "用です の commit だけ消える");
        assert!(
            !only.iter().any(
                |e| matches!(e, ObservationEvent::Commit { surface, .. } if surface == "用です")
            ),
            "用です の commit は消えた",
        );
    }

    /// prune は correction を全件・preference 読みの commit を全件残す。
    #[test]
    fn prune_keeps_corrections_and_preference_commits() {
        let mut keep = BTreeSet::new();
        keep.insert("きしゃ".to_string());
        let events = vec![
            ObservationEvent::commit("きしゃ", "記者"), // preference 読み → 残す
            ObservationEvent::commit("。", "。"),       // 非pref 恒等 (古い) → 落ちうる
            ObservationEvent::correction("いって", "言って", "行って"), // correction → 残す
            ObservationEvent::commit("きしゃ", "記者"), // preference 読み → 残す
        ];
        // 直近0件だけ残す = 非pref commit は全部落とす。
        let pruned = prune_for_cap(&events, &keep, 0);
        assert!(
            pruned
                .iter()
                .all(|e| e.reading() != "。" || matches!(e, ObservationEvent::Correction { .. })),
            "非preferenceの恒等commitは落ちる",
        );
        assert_eq!(
            pruned.iter().filter(|e| e.reading() == "きしゃ").count(),
            2,
            "★ preference読みのcommitは全件残る",
        );
        assert_eq!(
            pruned
                .iter()
                .filter(|e| matches!(e, ObservationEvent::Correction { .. }))
                .count(),
            1,
            "★ correctionは全件残る",
        );
    }

    /// ★ 核心の安全性: prune 後に再抽出した corrections が元と完全一致する
    /// (= 学習は一切変わらない)。呼び出し側はこの一致を実行時にも検証する。
    #[test]
    fn prune_preserves_extracted_corrections() {
        use crate::learning::extract_corrections;
        let mut events = Vec::new();
        // 「きしゃ→記者」を 3 回 (preference 成立)。
        for _ in 0..3 {
            events.push(ObservationEvent::commit("きしゃ", "記者"));
        }
        // 大量の非preference 恒等ノイズ (句読点)。
        for _ in 0..50 {
            events.push(ObservationEvent::commit("。", "。"));
        }
        let full = extract_corrections(&events, 2);
        assert_eq!(full.len(), 1, "きしゃ→記者 のみ学習");

        // preference 読みを残し、非pref は直近5件だけ → 大幅に縮む。
        let mut keep = BTreeSet::new();
        keep.insert("きしゃ".to_string());
        let pruned = prune_for_cap(&events, &keep, 5);
        assert!(pruned.len() < events.len(), "縮んでいる");
        assert_eq!(
            extract_corrections(&pruned, 2),
            full,
            "★ prune しても抽出結果は不変 (学習を壊さない)",
        );
    }

    /// JSONL は 1 行 1 イベントで人間可読(透明性)。
    #[test]
    fn jsonl_is_one_line_per_event() {
        let path = tmp_path("jsonl");
        let _ = std::fs::remove_file(&path);
        let log = ObservationLog::new(true, &path);
        log.record(&ObservationEvent::commit("に", "二")).unwrap();
        log.record(&ObservationEvent::commit("さん", "三")).unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content.lines().count(), 2);
        assert!(content.contains("\"kind\":\"commit\""));
        let _ = std::fs::remove_file(&path);
    }
}

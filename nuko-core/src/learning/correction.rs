//! Layer 2: 訂正学習 (Correction / Preference)
//!
//! 観察ログ(Layer 1、[`super::observation`])から **決定論的に** 個人の変換選好を
//! 抽出し、`corrections.toml`(人間可読・編集可)に保存する。変換時は該当候補へ
//! bias を加える。**AI 不使用・冪等(churn-free)** — 同じ観察ログからは常に同じ
//! corrections が出る。
//!
//! ここは Layer 3(AI dreaming)が研ぎ直す土台でもある。AI はこの store を
//! 「決定論的に再計算」するだけで、提案キューは作らない。
//!
//! 詳細設計: [`docs/LEARNING_ARCHITECTURE.md`](../../../docs/LEARNING_ARCHITECTURE.md)。

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::observation::ObservationEvent;
use crate::error::{NukoError, Result};

/// 選好一致時に候補へ加える bias の基準値。
///
/// frequency 学習の boost(~200_000)を上回るようにして、**確定した個人選好が
/// 頻度・libakaza より優先**されるようにする。重みは僅かな tiebreak。
/// (スケールの厳密なチューニングは変換への配線時に詰める)
///
/// `pub(crate)`: 王冠モード (`frequency::FrequencyEntry::set_crown`) が「王冠は
/// 打ち直し訂正より下に収める」天井としてこの値を参照する。値の複製を避け、
/// 訂正tierの高さの**単一の真実源**をここに置く (CLAUDE.md「コメント乖離防止」)。
pub(crate) const CORRECTION_BOOST: i32 = 300_000;

/// [`CorrectionStore::suffix_targets`] が許可する接尾かな (敬称のみ)。
///
/// libakaza が名前を敬称込み 1 文節に切る (まつやさん / ざびさん) ケースだけを狙う。
/// 一般語尾 (じょうぶ・かつ 等) を許すと `だい→台` の学習が `だいじょうぶ`(大丈夫) を
/// 「台じょうぶ」に壊す (2026-09-29 実測)。ゆえに敬称の閉じたリストに限定する。
const HONORIFIC_SUFFIXES: &[&str] = &["さん", "くん", "ちゃん", "さま", "様", "君"];

/// 個人の変換選好 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preference {
    /// 読み(かな)
    pub reading: String,
    /// 優先する表層
    pub prefer: String,
    /// 重み(観測回数由来。bias の tiebreak に使う)
    #[serde(default)]
    pub weight: u32,
    /// 観測回数(透明性: どれだけの根拠で学習したか)
    #[serde(default)]
    pub seen: u32,
}

/// 訂正学習の結果全体(= `corrections.toml` の中身)。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrectionStore {
    /// 選好の一覧(toml では `[[preference]]` の配列)。
    #[serde(default, rename = "preference")]
    pub preferences: Vec<Preference>,
}

impl CorrectionStore {
    /// `corrections.toml` を読む。ファイルが無ければ空の store。
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = std::fs::read_to_string(path)?;
        toml::from_str(&content)
            .map_err(|e| NukoError::Learning(format!("corrections.toml のパースに失敗: {e}")))
    }

    /// `corrections.toml` に保存する(人間可読)。
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = toml::to_string_pretty(self)
            .map_err(|e| NukoError::Learning(format!("corrections.toml の直列化に失敗: {e}")))?;
        std::fs::write(path, content)?;
        Ok(())
    }

    /// `reading` の候補 `surface` に対する bias を返す(一致する選好が無ければ 0)。
    ///
    /// 変換時に候補スコアへ加算する用途。
    #[must_use]
    pub fn bias(&self, reading: &str, surface: &str) -> i32 {
        for p in &self.preferences {
            if p.reading == reading && p.prefer == surface {
                // 基準 boost + 僅かな重み tiebreak (上限あり)
                return CORRECTION_BOOST + (p.weight as i32).saturating_mul(10).min(50_000);
            }
        }
        0
    }

    /// `reading` ちょうどに対する選好の (表層, bias) を返す(無ければ None)。
    ///
    /// [`Self::bias`] は「その表層が候補にあれば押し上げる」だが、こちらは
    /// **候補に無い表層を注入する**用途。libakaza/辞書に無い語 (例: さわれる→触れる、
    /// 可能形で辞書に無い) をユーザー学習で出せるようにする (2026-09 ユーザー報告)。
    #[must_use]
    pub fn preferred(&self, reading: &str) -> Option<(&str, i32)> {
        self.preferences
            .iter()
            .find(|p| p.reading == reading)
            .map(|p| {
                (
                    p.prefer.as_str(),
                    CORRECTION_BOOST + (p.weight as i32).saturating_mul(10).min(50_000),
                )
            })
    }

    /// 文節読みが「訂正読み + 非空の接尾かな」の形のとき、押し上げるべき
    /// **目標表層** と bias の一覧を返す(完全一致は [`Self::bias`] が担うので除外)。
    ///
    /// libakaza は文中で名前を敬称込み 1 文節に切ることがある
    /// (実測: 「まつやさんと…」→ 文節読み「まつやさん」候補「松也さん/松谷さん/…」)。
    /// このとき「まつや→松谷」の学習は読みが一致せず効かない。そこで
    /// 読み「まつやさん」= 訂正読み「まつや」+ 接尾「さん」を検出し、
    /// 目標表層「松谷さん」= 訂正表層「松谷」+ 接尾「さん」を bias する。
    ///
    /// 接尾は **敬称 (`HONORIFIC_SUFFIXES`) のみ** に限定する。名前+敬称だけを狙い、
    /// 「訂正読み + 任意のかな」に広げると別語を壊す (2026-09-29 実測:
    /// `だい→台` の学習が `だいじょうぶ`(大丈夫) を「台じょうぶ」に押し上げた回帰)。
    #[must_use]
    pub fn suffix_targets(&self, seg_reading: &str) -> Vec<(String, i32)> {
        let mut out = Vec::new();
        for p in &self.preferences {
            // 名前 (2 文字以上) を狙う。1 文字読み (あ→亜 等) は「亜い」のような
            // 無関係表層を作るため除外。
            if p.reading.chars().count() < 2 {
                continue;
            }
            if seg_reading.len() > p.reading.len()
                && !p.reading.is_empty()
                && seg_reading.starts_with(&p.reading)
            {
                let tail = &seg_reading[p.reading.len()..];
                // ★ tail は敬称のみ許可。じょうぶ・かつ 等の一般語尾では発火させない。
                if !HONORIFIC_SUFFIXES.contains(&tail) {
                    continue;
                }
                let target = format!("{}{}", p.prefer, tail);
                let bias = CORRECTION_BOOST + (p.weight as i32).saturating_mul(10).min(50_000);
                out.push((target, bias));
            }
        }
        out
    }

    /// 読みキーで選好を upsert する(打ち直し訂正を既存 corrections へ重ねる用)。
    ///
    /// 同じ `reading` の既存選好は**すべて置き換える** (最新の明示訂正が勝つ)。
    /// 追加後は reading 昇順 (同点は prefer 昇順) で安定させ、`corrections.toml` を
    /// churn-free に保つ。観察ログ opt-in が OFF のユーザーで、手編集/既存の
    /// corrections.toml を尊重しつつ打ち直し分だけを畳み込むために使う。
    pub fn upsert(&mut self, pref: Preference) {
        self.preferences.retain(|p| p.reading != pref.reading);
        self.preferences.push(pref);
        self.preferences
            .sort_by(|a, b| a.reading.cmp(&b.reading).then(a.prefer.cmp(&b.prefer)));
    }

    /// 選好が無いか。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.preferences.is_empty()
    }

    /// 選好の件数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.preferences.len()
    }
}

/// 既定でない候補 (`picked > 0`) を選んで確定したときの重み。
///
/// 「先頭候補は違うので下の候補を選んだ」= 明示的な訂正シグナル (① picked-index)。
/// 単なる反復より強く効かせ、`min_seen = 2` なら **1 回の意図的な選択で** 選好化される。
/// 事故 (うっかり選択) は、以降の実使用で多数決が塗り替えるので self-correcting。
const DELIBERATE_PICK_WEIGHT: u32 = 3;

/// ② 打ち直し (Correction イベント) で訂正後の表層に加える重み。
///
/// 「一度確定したが違ったので、同じ読みを別の字で確定し直した」= 最も強い訂正
/// シグナル。既定でない選択 ([`DELIBERATE_PICK_WEIGHT`]) よりさらに強くし、
/// `min_seen = 2` なら **1 回の打ち直しで確実に** 訂正後が選好になるようにする。
const CORRECTION_WEIGHT: u32 = 5;

/// 観察ログから選好を **決定論的に** 抽出する(Layer 2 の心臓)。
///
/// 各 Commit を重み付きで集計する:
/// - `picked > 0` (既定を飛ばして下位候補を選んだ) → **重み 3** の強い訂正シグナル。
/// - それ以外 (既定確定 / 候補情報なし) → 重み 1 の通常シグナル。
///
/// 判定:
/// - 1 つの `reading` に対し **重み合計が最大の surface** を採用 (同点は surface 昇順)。
/// - その **重み合計が `min_seen` 以上** のものだけを選好化する。よって既定でない
///   選択は 1 回で (3 ≥ 2)、既定確定は `min_seen` 回で学習される。
/// - 恒等 (読み == 表層) は除外。
///
/// `seen` には **生のコミット回数** (透明性用) を、`weight` には重み合計 (bias の
/// tiebreak 用) を入れる。返る `preferences` は reading 昇順で安定し、`corrections.toml`
/// はバイト単位で再現する (churn-free)。
#[must_use]
pub fn extract_corrections(events: &[ObservationEvent], min_seen: u32) -> CorrectionStore {
    // reading -> surface -> (生の回数, 重み合計)。BTreeMap で決定論的順序。
    let mut tally: BTreeMap<String, BTreeMap<String, (u32, u32)>> = BTreeMap::new();
    for ev in events {
        match ev {
            ObservationEvent::Commit {
                reading,
                surface,
                picked,
                ..
            } => {
                if reading.is_empty() || surface.is_empty() {
                    continue;
                }
                let weight = match picked {
                    Some(p) if *p > 0 => DELIBERATE_PICK_WEIGHT,
                    _ => 1,
                };
                let entry = tally
                    .entry(reading.clone())
                    .or_default()
                    .entry(surface.clone())
                    .or_default();
                entry.0 += 1; // 生の回数
                entry.1 += weight; // 重み合計
            }
            // ② 打ち直し: 同じ読みを別の表層で確定し直した = 明示的な訂正。
            // 訂正後の表層に **最強の重み** を加える (生の回数は Commit 側で数える)。
            ObservationEvent::Correction {
                reading, corrected, ..
            } => {
                if reading.is_empty() || corrected.is_empty() {
                    continue;
                }
                let entry = tally
                    .entry(reading.clone())
                    .or_default()
                    .entry(corrected.clone())
                    .or_default();
                entry.1 += CORRECTION_WEIGHT; // 重みだけ強く加算
            }
        }
    }

    let mut preferences = Vec::new();
    for (reading, surfaces) in tally {
        // 重み合計の降順、同点は surface 昇順で安定
        let mut ranked: Vec<(&String, &(u32, u32))> = surfaces.iter().collect();
        ranked.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then_with(|| a.0.cmp(b.0)));
        if let Some((surface, &(raw, weighted))) = ranked.first() {
            let surface = *surface;
            // 恒等選好 (読み == 表層) は除外する。
            // 「かなを打ってそのまま確定」は変換の選好ではなく素通し入力であり、
            // その表層を boost しても並び替えの意味がない (句読点「。」等が典型的なノイズ)。
            if surface.as_str() == reading.as_str() {
                continue;
            }
            if weighted >= min_seen {
                preferences.push(Preference {
                    reading,
                    prefer: surface.clone(),
                    weight: weighted,
                    seen: raw,
                });
            }
        }
    }

    CorrectionStore { preferences }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(reading: &str, surface: &str) -> ObservationEvent {
        ObservationEvent::commit(reading, surface)
    }

    /// 速度回帰ガード: 大きな観察ログでも `extract_corrections` が線形〜準線形に収まることを
    /// 緩い閾値で検知する。確定後 relearn の重さ (2026-12「すごく重い」) の再発を CI で捕える。
    /// ★閾値は実測 (~15ms/50k) に対し桁の余裕を取り、CI のばらつきでは落ちない。O(n²) 等の
    /// 破滅的退行 (50k で分オーダー) だけを捕らえる意図。
    #[test]
    fn extract_corrections_stays_fast_on_large_log() {
        // 現実的な分布: 多数の読みに少数の表層、一部が高頻度。
        let mut events = Vec::with_capacity(50_000);
        for i in 0..50_000u32 {
            let reading = format!("よみ{}", i % 4_000); // 4000 種の読み
            let surface = format!("表{}", i % 3); // 読みあたり最大 3 表層
            events.push(ObservationEvent::commit(&reading, &surface));
        }
        let t = std::time::Instant::now();
        let store = extract_corrections(&events, 2);
        let ms = t.elapsed().as_secs_f64() * 1e3;
        assert!(
            ms < 2_000.0,
            "extract_corrections が 50k イベントで {ms:.0}ms (>2000ms) = 性能退行の疑い"
        );
        // 決定論的に非空 (健全性)。
        assert!(!store.preferences.is_empty());
    }

    #[test]
    fn extract_makes_preference_above_threshold() {
        // 「きしゃ→記者」を 3 回、「きしゃ→汽車」を 1 回
        let events = vec![
            commit("きしゃ", "記者"),
            commit("きしゃ", "記者"),
            commit("きしゃ", "記者"),
            commit("きしゃ", "汽車"),
        ];
        let store = extract_corrections(&events, 3);
        assert_eq!(store.len(), 1);
        assert_eq!(store.preferences[0].reading, "きしゃ");
        assert_eq!(store.preferences[0].prefer, "記者", "★ 最多コミットを採用");
        assert_eq!(store.preferences[0].seen, 3);
    }

    /// ★★ 複合語の学習 (2026-10-05 ユーザー報告「情報公開課 が何回選んでも学習されない」)。
    /// 単字の曖昧文節「か」は素通し(助詞)が支配的なので bare では学習されない(恒等スキップ=
    /// 助詞のかを守る)。だが複合語「じょうほうこうかいか→情報公開課」は 1 回の意図的確定で学習される。
    #[test]
    fn compound_learned_while_bare_ambiguous_char_stays_unlearned() {
        let mut events = Vec::new();
        for _ in 0..10 {
            events.push(commit("か", "か")); // 助詞「か」を多数素通し
        }
        // 「か→課」を意図的に選択 (picked>0) しても…
        events.push(ObservationEvent::commit_with_candidates(
            "か",
            "課",
            vec!["か".into(), "課".into()],
            Some(9),
        ));
        // 文全体 (複合語) も記録 (controller の新ロジックが入れる)
        events.push(ObservationEvent::commit_with_candidates(
            "じょうほうこうかいか",
            "情報公開課",
            Vec::new(),
            Some(1),
        ));
        let store = extract_corrections(&events, 2);

        assert!(
            store.preferred("か").is_none(),
            "★ bare「か」は学習しない (助詞のかを課にしない)"
        );
        assert_eq!(
            store.preferred("じょうほうこうかいか").map(|(s, _)| s),
            Some("情報公開課"),
            "★ 複合語は 1 回の意図的確定で学習される"
        );
    }

    #[test]
    fn below_threshold_makes_no_preference() {
        let events = vec![commit("あ", "亜"), commit("あ", "亜")];
        // min_seen=3 に届かない
        assert!(extract_corrections(&events, 3).is_empty());
    }

    /// ★ ② 打ち直し (Correction) は 1 回で訂正後を選好にし、誤変換に打ち勝つ。
    #[test]
    fn correction_event_wins_over_wrong_commit() {
        // 「いしみね」を石峯で確定 → 違うので打ち直して石峰で確定 (訂正)。
        let events = vec![
            ObservationEvent::commit("いしみね", "石峯"),
            ObservationEvent::commit("いしみね", "石峰"),
            ObservationEvent::correction("いしみね", "石峯", "石峰"),
        ];
        let store = extract_corrections(&events, 2);
        assert_eq!(store.len(), 1);
        assert_eq!(
            store.preferences[0].prefer, "石峰",
            "★ 訂正後 (石峰) が誤変換 (石峯) に勝つ"
        );
    }

    /// ★ ① 既定でない候補を選んだら、min_seen=2 でも 1 回で選好化される。
    #[test]
    fn deliberate_non_default_pick_learns_fast() {
        // 「せんしゅう」の既定は 1000週。ユーザーは 2 番目「先週」を選んで確定 (picked=1)。
        let events = vec![ObservationEvent::commit_with_candidates(
            "せんしゅう",
            "先週",
            vec!["1000週".into(), "先週".into()],
            Some(1),
        )];
        let store = extract_corrections(&events, 2);
        assert_eq!(store.len(), 1, "★ 1 回の意図的選択で選好化");
        assert_eq!(store.preferences[0].reading, "せんしゅう");
        assert_eq!(store.preferences[0].prefer, "先週");
        assert_eq!(store.preferences[0].seen, 1, "★ 生の観測回数は 1 (透明性)");
    }

    /// ★ 既定 (index 0) を 1 回確定しただけでは、まだ選好化しない。
    #[test]
    fn default_pick_still_needs_repetition() {
        let events = vec![ObservationEvent::commit_with_candidates(
            "きしゃ",
            "記者",
            vec!["記者".into()],
            Some(0),
        )];
        assert!(
            extract_corrections(&events, 2).is_empty(),
            "★ 既定の 1 回では学習しない (反復が要る)"
        );
    }

    /// ★ 恒等選好 (読み == 表層) は選好化しない。
    #[test]
    fn identity_preference_is_filtered_out() {
        // 「。→。」を何度確定してもノイズなので選好にしない
        let events = vec![
            commit("。", "。"),
            commit("。", "。"),
            commit("。", "。"),
            // かな素通し (ねこ→ねこ) も同様に除外
            commit("ねこ", "ねこ"),
            commit("ねこ", "ねこ"),
        ];
        assert!(
            extract_corrections(&events, 2).is_empty(),
            "★ 恒等選好は 1 件も残らない"
        );
    }

    /// ★ 恒等コミットが混ざっても、非恒等の本物の選好は残る。
    #[test]
    fn identity_filtered_but_real_preference_kept() {
        let events = vec![
            commit("。", "。"),
            commit("。", "。"),
            commit("ねこ", "猫"),
            commit("ねこ", "猫"),
        ];
        let store = extract_corrections(&events, 2);
        assert_eq!(store.len(), 1, "★ 恒等は除外、本物だけ残る");
        assert_eq!(store.preferences[0].reading, "ねこ");
        assert_eq!(store.preferences[0].prefer, "猫");
    }

    #[test]
    fn picks_majority_surface() {
        let events = vec![
            commit("かえる", "帰る"),
            commit("かえる", "帰る"),
            commit("かえる", "蛙"),
        ];
        let store = extract_corrections(&events, 2);
        assert_eq!(store.preferences[0].prefer, "帰る", "★ 多数決で「帰る」");
    }

    #[test]
    fn bias_matches_reading_and_surface() {
        let events = vec![commit("きしゃ", "記者"), commit("きしゃ", "記者")];
        let store = extract_corrections(&events, 2);
        assert!(store.bias("きしゃ", "記者") > 0, "★ 一致する選好に bias");
        assert_eq!(
            store.bias("きしゃ", "汽車"),
            0,
            "★ 別 surface には bias なし"
        );
        assert_eq!(
            store.bias("でんしゃ", "電車"),
            0,
            "★ 別 reading には bias なし"
        );
    }

    /// ★ 敬称/助詞込みで長く切られた文節読みに対し、目標表層を返す。
    /// (回帰: まつや→松谷 の学習が「まつやさん」文節で無視された #87 実機不発)
    #[test]
    fn suffix_targets_matches_honorific_reading() {
        let events = vec![commit("まつや", "松谷"), commit("まつや", "松谷")];
        let store = extract_corrections(&events, 2);

        // 「まつやさん」= まつや + さん → 目標「松谷さん」
        let targets = store.suffix_targets("まつやさん");
        assert!(
            targets.iter().any(|(s, b)| s == "松谷さん" && *b > 0),
            "★ 敬称込み読みには 松谷さん を目標に返す: {targets:?}"
        );

        // 完全一致 (接尾なし) はここでは返さない (bias() の担当)
        assert!(
            store.suffix_targets("まつや").is_empty(),
            "★ 接尾なしの完全一致は suffix_targets の対象外"
        );
        // 前方一致しない読みは空
        assert!(
            store.suffix_targets("べつのなまえ").is_empty(),
            "★ 前方一致しない読みは対象外"
        );
    }

    /// ★★ 回帰 (2026-09-29): 一般語尾は suffix_targets の対象外。
    /// `だい→台` の学習が `だいじょうぶ`(大丈夫) を「台じょうぶ」に壊してはいけない。
    /// tail「じょうぶ」は敬称でないので発火しない。
    #[test]
    fn suffix_targets_ignores_non_honorific_tail() {
        let events = vec![commit("だい", "台"), commit("だい", "台")];
        let store = extract_corrections(&events, 2);
        assert!(
            store.suffix_targets("だいじょうぶ").is_empty(),
            "★ 敬称でない語尾 (じょうぶ) では発火しない = 台じょうぶ を作らない"
        );
        // 敬称 tail は従来どおり発火する (回帰しない)。
        let events2 = vec![commit("たろう", "太郎"), commit("たろう", "太郎")];
        let store2 = extract_corrections(&events2, 2);
        assert!(
            store2
                .suffix_targets("たろうさん")
                .iter()
                .any(|(s, _)| s == "太郎さん"),
            "★ 敬称 さん は従来どおり 太郎さん を返す"
        );
    }

    /// ★ churn-free: 同じ入力から常に同じ出力(順序も含めバイト一致)。
    #[test]
    fn extraction_is_deterministic() {
        let events = vec![
            commit("に", "二"),
            commit("さん", "三"),
            commit("に", "二"),
            commit("いち", "一"),
            commit("さん", "三"),
            commit("いち", "一"),
        ];
        let a = extract_corrections(&events, 2);
        let b = extract_corrections(&events, 2);
        assert_eq!(a, b, "★ 同じ入力から同じ store");
        // reading 昇順で安定 (いち, さん, に)
        let readings: Vec<&str> = a.preferences.iter().map(|p| p.reading.as_str()).collect();
        assert_eq!(readings, vec!["いち", "さん", "に"], "★ 安定した順序");
        // toml 直列化もバイト一致
        assert_eq!(
            toml::to_string_pretty(&a).unwrap(),
            toml::to_string_pretty(&b).unwrap(),
        );
    }

    #[test]
    fn toml_roundtrip_and_human_readable() {
        let events = vec![commit("きしゃ", "記者"), commit("きしゃ", "記者")];
        let store = extract_corrections(&events, 2);

        let mut path = std::env::temp_dir();
        path.push(format!("nuko-corr-test-{}.toml", std::process::id()));
        store.save(&path).unwrap();

        // 人間可読: [[preference]] と reading/prefer が見える
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("[[preference]]"));
        assert!(content.contains("reading = \"きしゃ\""));
        assert!(content.contains("prefer = \"記者\""));

        let loaded = CorrectionStore::load(&path).unwrap();
        assert_eq!(loaded, store, "★ save→load で往復一致");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn load_missing_returns_empty() {
        let store = CorrectionStore::load("/nonexistent/nuko/corrections.toml").unwrap();
        assert!(store.is_empty());
    }

    /// ★ upsert: 既存選好は保ちつつ、同じ読みは置き換える (打ち直しの畳み込み用)。
    #[test]
    fn upsert_replaces_same_reading_keeps_others() {
        let mut store =
            extract_corrections(&[commit("きしゃ", "記者"), commit("きしゃ", "記者")], 2);
        assert_eq!(store.len(), 1);
        // 別読みを upsert → 両方残る。
        store.upsert(Preference {
            reading: "いしみね".into(),
            prefer: "石峰".into(),
            weight: 5,
            seen: 0,
        });
        assert_eq!(store.len(), 2);
        // 同じ読みを別表層で upsert → 置き換わる (件数不変・最新が勝つ)。
        store.upsert(Preference {
            reading: "いしみね".into(),
            prefer: "石峯".into(),
            weight: 5,
            seen: 0,
        });
        assert_eq!(store.len(), 2);
        assert_eq!(store.preferred("いしみね").map(|(s, _)| s), Some("石峯"));
        assert_eq!(store.preferred("きしゃ").map(|(s, _)| s), Some("記者"));
        // reading 昇順で安定 (いしみね < きしゃ)。
        let readings: Vec<&str> = store
            .preferences
            .iter()
            .map(|p| p.reading.as_str())
            .collect();
        assert_eq!(readings, vec!["いしみね", "きしゃ"]);
    }
}

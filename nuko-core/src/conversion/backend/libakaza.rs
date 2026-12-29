//! libakaza ベースの変換バックエンド (Path B)
//!
//! `BigramWordViterbiEngine` を ぬこIME の `ConversionEngine` に橋渡しする。
//! モデルファイル (`unigram.model` / `bigram.model` / `skip_bigram.model` / `SKK-JISYO.akaza`)
//! の配置はこのモジュールのスコープ外 (Phase 2 のモデル生成パイプラインで配備する)。
//!
//! ## 設計方針
//!
//! - **起動時に 1 度だけ load**: `try_new` で失敗したら呼び出し側は静的辞書にフォールバック
//! - **エラーは握り潰す**: 詳細は spike-2 (`docs/spikes/libakaza-no-model-spike.md`) 参照。
//!   `BigramWordViterbiEngineBuilder::build()` の Err は内部の `io::Error::NotFound`
//!   が見えるだけで、どのファイルが無いかは取れないので、判定は `Err(_)` で十分。
//! - **segments flatten = 案 C**: Phase 1.2 では最良パスを連結した 1 候補を返す。
//!   文節別 API への拡張は Phase 1.3 (`docs/spikes/libakaza-api-survey.md` §4.4)。
//!
//! ## 注意
//!
//! libakaza 自体は MIT (Tokuhiro Matsuno, 2023) でぬこIME のライセンスと
//! 矛盾しないが、**akaza-default-model は SKK-JISYO.L (GPL-2.0) を含むため
//! 同梱・配布してはならない**。モデルは自前のパイプラインで生成すること。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use libakaza::config::EngineConfig;
use libakaza::engine::base::HenkanEngine;
use libakaza::engine::bigram_word_viterbi_engine::{
    BigramWordViterbiEngine, BigramWordViterbiEngineBuilder,
};
use libakaza::graph::reranking::ReRankingWeights;
use libakaza::kana_kanji::marisa_kana_kanji_dict::MarisaKanaKanjiDict;
use libakaza::lm::system_bigram::MarisaSystemBigramLM;
use libakaza::lm::system_unigram_lm::MarisaSystemUnigramLM;
use libakaza::user_side_data::user_data::UserData;

use crate::conversion::{Candidate, CandidateSource, Segment, SegmentedConversion};
use crate::error::{NukoError, Result};

type Engine =
    BigramWordViterbiEngine<MarisaSystemUnigramLM, MarisaSystemBigramLM, MarisaKanaKanjiDict>;

/// libakaza バックエンド
///
/// 統計的かな漢字変換 (Viterbi + bigram + skip-bigram) を提供する。
pub struct LibakazaBackend {
    engine: Engine,
    model_dir: PathBuf,
    /// `whole_word_surfaces(reading)` のメモ化。(model, reading) だけに依存する純関数なので
    /// キャッシュしても結果は不変 (model はロード後 immutable)。実機では共通文節 (です/から/の/
    /// は…) が毎変換で再出現し、apply_segment_layers が文節ごとに 2 フル探索を回していた
    /// (長文で ~110ms, 2026-12-19 計測)。読みキーでメモ化すると 2 回目以降は探索ゼロになる。
    /// `&self` から書くので `Mutex`。有界化のため上限超過で丸ごとクリア (単純・衝突稀)。
    whole_word_cache: Mutex<std::collections::HashMap<String, std::collections::HashSet<String>>>,
    /// `convert_segmented(reading)` (= 強制境界なしの Viterbi 全文復号) のメモ化。
    /// libakaza の復号は (model, reading) だけに依存する純関数 (model はロード後 immutable・
    /// 学習やスコア層は後段 `apply_segment_layers` で乗るので backend 出力は読みだけの関数)
    /// なので、キャッシュしても結果は不変。実機の毎 Space の床 (9 字の句でも ~41ms, 長文 ~65ms,
    /// 2026-12-20 計測) がここ。同じ読みの 2 回目以降 (頻出語・打ち直し・再変換) は復号ゼロになる。
    /// `clone` を返すので呼び出し側の後続ミューテーション (pick_best / apply) はキャッシュを汚さない。
    /// 強制境界版 (`convert_segmented_forced`) は範囲依存なので**キャッシュしない**。
    segmented_cache: Mutex<std::collections::HashMap<String, SegmentedConversion>>,
    /// `best_path_score(reading)` (= k=1 Viterbi の最良パススコア) のメモ化。
    /// (model, reading) だけに依存する純関数なのでキャッシュしても結果は不変。
    /// `pick_best_nn_alternate_segmentation` が原文＋な行代替ごとに呼ぶが、このスコアは
    /// backend 内部の lattice 幅 (= 語彙密度) に比例する未メモ化コストで、語彙を増やすと
    /// 候補数に超線形で膨らむ (2026-12 計測: 4x 語彙で `にほんごにゅうりょく…` warm 25→228ms。
    /// 真因は 100% ここ)。同じ読みの 2 回目以降 (打ち直し・再変換・共通代替) は探索ゼロになる。
    best_path_score_cache: Mutex<std::collections::HashMap<String, i64>>,
}

/// `whole_word_cache` のエントリ上限。超えたら丸ごとクリアして作り直す (session 内の読み異種数は
/// 高々数千なので実質上限に当たらないが、暴走防止の安全弁)。
const WHOLE_WORD_CACHE_CAP: usize = 16_384;

/// `segmented_cache` のエントリ上限。意味は `WHOLE_WORD_CACHE_CAP` と同じ (暴走防止の安全弁)。
const SEGMENTED_CACHE_CAP: usize = 16_384;

/// `best_path_score_cache` のエントリ上限。意味は `WHOLE_WORD_CACHE_CAP` と同じ (暴走防止の安全弁)。
const BEST_PATH_SCORE_CACHE_CAP: usize = 16_384;

impl LibakazaBackend {
    /// モデルディレクトリを指定してバックエンドを構築する。
    ///
    /// `model_dir` は以下のファイルを含むディレクトリ:
    /// - `unigram.model` (必須)
    /// - `bigram.model` (必須)
    /// - `skip_bigram.model` (任意)
    /// - `SKK-JISYO.akaza` (必須)
    ///
    /// # エラー
    ///
    /// いずれかの必須ファイルが見つからない/破損している場合 `NukoError::Conversion` を返す。
    /// 呼び出し側はこのエラーを捕捉して既存の `DictionaryManager` にフォールバックすべき。
    pub fn try_new(model_dir: impl AsRef<Path>) -> Result<Self> {
        let model_dir = model_dir.as_ref().to_path_buf();
        let model_str = model_dir
            .to_str()
            .ok_or_else(|| {
                NukoError::Conversion(format!(
                    "モデルディレクトリのパスを文字列化できません: {}",
                    model_dir.display()
                ))
            })?
            .to_string();

        let config = EngineConfig {
            dicts: vec![],
            dict_cache: false,
            model: model_str,
            reranking_weights: ReRankingWeights::default(),
        };

        let mut builder = BigramWordViterbiEngineBuilder::new(config);
        builder.user_data(Arc::new(Mutex::new(UserData::default())));

        let engine = builder.build().map_err(|e| {
            NukoError::Conversion(format!(
                "libakaza モデルの読み込みに失敗 (model_dir={}): {e}",
                model_dir.display()
            ))
        })?;

        tracing::info!(model_dir = %model_dir.display(), "libakaza バックエンドを初期化しました");

        Ok(Self {
            engine,
            model_dir,
            whole_word_cache: Mutex::new(std::collections::HashMap::new()),
            segmented_cache: Mutex::new(std::collections::HashMap::new()),
            best_path_score_cache: Mutex::new(std::collections::HashMap::new()),
        })
    }

    /// 読み (ひらがな) を変換し、候補リストを返す。
    ///
    /// ## 候補の構成 (2026-06-09 v4 改訂)
    ///
    /// `engine.convert()` の最良分割 + `convert_k_best()` の代替パスを **両方** マージする:
    ///
    /// 1. `convert()` の最良分割の **文節 0 の全候補** を追加
    ///    (= 単一文節入力「しんこう」で「進行 / 振興 / 新興 / 進攻」等の dict 全エントリを救う)
    /// 2. `convert_k_best()` の **上位 k 件文全体パス** を追加
    ///    (= 複数文節入力「わたしのなまえ」で「私の名前 / 渡しの名前」等の代替を救う)
    /// 3. dedup は連結 surface で
    ///
    /// 旧仕様 (PR #40, k-best のみ) では、libakaza segmenter が「しんこう」を
    /// 「しん」+「こう」のように分割した場合、各 k-best path の segment 0 は
    /// 「しん」固有の代替 (= 信、新、深...) しか得られず、しんこう全体の dict
    /// エントリ (= 進行など 41 件) が **完全に失われる** 問題が 2026-06-09 実機
    /// 検証で判明したため、convert() 経路を復活させた。
    pub fn convert(&self, reading: &str) -> Result<Vec<Candidate>> {
        // 単一文節時に dict から拾う候補の上限。
        //
        // 9 だと「き」→「氣」のような **異体字・低頻度漢字** が cost 順で 9 位より
        // 下に沈み、候補リストに載らず **何ページめくっても出てこない** (2026-09
        // 実機で発覚)。候補は cost 昇順なので、上限を上げても頻出語の並びは変わらず
        // 先頭に残り、稀な字が「後ろのページで拾える」ようになるだけ (デメリット無し)。
        // 一度選べば頻度/訂正学習で上位に上がる。
        const MAX_FIRST_SEGMENT_CANDIDATES: usize = 50;
        const K_BEST_PATHS: usize = 9;

        if reading.is_empty() {
            return Ok(Vec::new());
        }

        let mut out: Vec<Candidate> = Vec::new();
        let mut seen_surfaces: std::collections::HashSet<String> = std::collections::HashSet::new();

        // (1) 最良分割を取り、**単一文節時のみ** 文節 0 の全候補を追加
        //
        // 「しんこう」が 1 文節と判定された場合、segment[0].candidates には
        // dict 内の全 「しんこう」 エントリ (= 信仰, 進行, 振興, 新興...) が
        // 並んでいる (cost 順)。これを取り込むことで、ユーザーが
        // 「進行」を Space サイクルで選べるようになる。
        //
        // **複数文節時はこの拡張を行わない**:
        //
        // 「こうそくでうってると」のような長文では segment[0] は「こうそく」
        // 部分しかカバーしない partial 候補なので、Candidate.reading に
        // 全文 reading を入れてしまうと、ユーザーが確定した時に
        // 「composition 全体 → 「高速」だけ」 になって残りが消える **致命的
        // データ消失バグ** が発生する (2026-06-09 実機検証で発覚)。
        //
        // 複数文節時の代替候補は (2) の k-best パス (= 文全体) で得る。
        // 文節ごとの選択 UI は Phase 1.3 Step 3 (文節境界編集) で扱う想定。
        if let Ok(segments) = self.engine.convert(reading, None) {
            if segments.len() == 1 {
                if let Some(first_seg) = segments.first() {
                    for c in first_seg {
                        if out.len() >= MAX_FIRST_SEGMENT_CANDIDATES {
                            break;
                        }
                        let surface = c.surface_with_dynamic();
                        if surface.is_empty() || seen_surfaces.contains(&surface) {
                            continue;
                        }
                        seen_surfaces.insert(surface.clone());
                        out.push(
                            Candidate::new(surface, reading)
                                .with_score(cost_to_score(c.cost))
                                .with_source(CandidateSource::System),
                        );
                    }
                }
            }
        }

        // (2) k-best パスで文全体の代替候補を追加 (複数文節入力で効く)
        let paths = self
            .engine
            .convert_k_best(reading, None, K_BEST_PATHS)
            .map_err(|e| {
                NukoError::Conversion(format!(
                    "libakaza convert_k_best 失敗 (reading={reading}): {e}"
                ))
            })?;

        for path in paths {
            let surface: String = path
                .segments
                .iter()
                .filter_map(|seg| seg.first().map(|c| c.surface_with_dynamic()))
                .collect();
            if surface.is_empty() || seen_surfaces.contains(&surface) {
                continue;
            }
            seen_surfaces.insert(surface.clone());
            out.push(
                Candidate::new(surface, reading)
                    .with_score(cost_to_score(path.cost))
                    .with_source(CandidateSource::System),
            );
        }

        Ok(out)
    }

    /// `reading` 全体の **1-best パス (最尤解釈) のスコア** を返す (無ければ `None`)。
    ///
    /// 「ん+母音」代替読みの採否判定 ([`crate::conversion::engine`] の
    /// `pick_best_nn_alternate_segmentation`) で、原文 vs 各代替の「文全体の尤もらしさ」を
    /// 比較するためだけに使う。候補列は要らずスコアだけ要るので、
    /// [`Self::convert`] (= `engine.convert` k=10 + `convert_k_best` k=9 の **2 探索**) でなく
    /// **k=1 の 1 探索**で済ませる (= 代替 1 件あたりの変換コストを削る。#192 の perf 修正)。
    /// 多文節読みでは `convert` の最大候補スコア = 最良 k-best パス = ここで返す値と一致する。
    #[must_use]
    pub fn best_path_score(&self, reading: &str) -> Option<i64> {
        if reading.is_empty() {
            return None;
        }
        // メモ化ヒット: (model, reading) 純関数なので使い回して可 (結果不変)。
        if let Ok(cache) = self.best_path_score_cache.lock() {
            if let Some(&hit) = cache.get(reading) {
                return Some(hit);
            }
        }
        let paths = self.engine.convert_k_best(reading, None, 1).ok()?;
        let score = paths.first().map(|p| i64::from(cost_to_score(p.cost)))?;
        if let Ok(mut cache) = self.best_path_score_cache.lock() {
            if cache.len() >= BEST_PATH_SCORE_CACHE_CAP {
                cache.clear();
            }
            cache.insert(reading.to_string(), score);
        }
        Some(score)
    }

    /// `reading` ちょうどを **1 語でカバーする「漢字を含む辞書語」** が k-best パスに
    /// あるか (= その読みが実在語か) を返す。
    ///
    /// 代替読み (ん+母音) が実在語のとき **だけ** そのひらがなを候補に出すための判定。
    /// 例: `しんい`→真意 / `はんい`→範囲 は `true`、`こんいちは`/`おんあ` は `false`。
    ///
    /// # なぜ k-best か (forced 分割を使わない理由)
    ///
    /// 「全体を 1 文節に強制」(`convert_segmented_forced(r, &[0..r.len()])`) でも同じ
    /// 判別はできるが、辞書に無い読み (`こんいちは` 等) を強制すると依存先 rsmarisa の
    /// trie が **debug で整数アンダーフロー panic** する (release は wrap で“たまたま”動く
    /// だけ)。通常経路の `convert_k_best` は安全で、debug テストでも使える。
    #[must_use]
    pub fn reading_is_single_dict_word(&self, reading: &str) -> bool {
        if reading.is_empty() {
            return false;
        }
        let Ok(paths) = self.engine.convert_k_best(reading, None, 9) else {
            return false;
        };
        paths.iter().any(|path| {
            path.segments.len() == 1
                && path
                    .segments
                    .first()
                    .and_then(|seg| seg.first())
                    .is_some_and(|c| {
                        c.surface_with_dynamic()
                            .chars()
                            .any(|ch| ('\u{4E00}'..='\u{9FFF}').contains(&ch))
                    })
        })
    }

    /// `reading` 全体を **1 文節 (= 単一の語)** でカバーできる表層の集合を返す。
    ///
    /// 送りがな語 (のむ→飲む / たかい→高い) や全漢字語 (にんい→任意・仁井 / しんい→真意) は
    /// 単一語なので含まれる。一方、libakaza が「完全語＋かな余り」で連結した低品質分割
    /// (にんい→`人`+`い`=人い、しんい→`新`+`い`=新い) は **2 文節のパス**なので含まれない。
    ///
    /// これが #232 の肝: 「人い」(ジャンク) と「高い」(正当な送りがな) は**表層が同型**
    /// (漢字+かな) で表面だけでは区別できないが、「単一語として存在するか」は**辞書が知っている**。
    /// この集合を使えば、送りがな語を壊さずに低品質分割だけを降格できる
    /// ([`crate::conversion::engine`] の相対降格 #232・案2)。
    ///
    /// 構成: (1) 最良分割が単一文節ならその全候補、(2) k-best の単一文節パスの表層。
    #[must_use]
    pub fn whole_word_surfaces(&self, reading: &str) -> std::collections::HashSet<String> {
        if reading.is_empty() {
            return std::collections::HashSet::new();
        }
        // メモ化ヒット: (model, reading) 純関数なので使い回して可 (結果不変)。
        if let Ok(cache) = self.whole_word_cache.lock() {
            if let Some(hit) = cache.get(reading) {
                return hit.clone();
            }
        }
        let set = self.compute_whole_word_surfaces(reading);
        if let Ok(mut cache) = self.whole_word_cache.lock() {
            if cache.len() >= WHOLE_WORD_CACHE_CAP {
                cache.clear();
            }
            cache.insert(reading.to_string(), set.clone());
        }
        set
    }

    /// `whole_word_surfaces` の実体 (メモ化なし)。model + reading の純関数。
    fn compute_whole_word_surfaces(&self, reading: &str) -> std::collections::HashSet<String> {
        let mut set = std::collections::HashSet::new();
        if reading.is_empty() {
            return set;
        }
        // (1) 最良分割が単一文節なら、その全候補 = その読み全体の単一語 (信仰/進行/… の全列)。
        if let Ok(segments) = self.engine.convert(reading, None) {
            if segments.len() == 1 {
                if let Some(first) = segments.first() {
                    for c in first {
                        let s = c.surface_with_dynamic();
                        if !s.is_empty() {
                            set.insert(s);
                        }
                    }
                }
            }
        }
        // (2) k-best のうち **単一文節パス** の表層も単一語 (複数文節パス=連結分割は除外)。
        //     k は convert() の 9 より広めに取り、低頻度の単一語も拾って誤降格を減らす。
        if let Ok(paths) = self.engine.convert_k_best(reading, None, 16) {
            for path in paths {
                if path.segments.len() == 1 {
                    if let Some(c) = path.segments.first().and_then(|seg| seg.first()) {
                        let s = c.surface_with_dynamic();
                        if !s.is_empty() {
                            set.insert(s);
                        }
                    }
                }
            }
        }
        set
    }

    /// 読み (ひらがな) を文節別に変換し、`SegmentedConversion` を返す。
    ///
    /// Phase 1.3 Step 1 で追加 (案 B = 文節別 API)。
    /// 文節ごとに libakaza の全候補を保持するため、候補ウィンドウ表示
    /// (Step 2) や文節境界の編集 (Step 3) の基盤となる。
    ///
    /// 既存の [`convert`](Self::convert) は最良パスを 1 候補に flatten する
    /// 案 C のままで残しているので、`ConversionEngine::convert()`
    /// の最優先候補挿入は引き続き利用できる。
    ///
    /// # 戻り値
    ///
    /// - 入力が空 → 空の `SegmentedConversion`
    /// - libakaza が空文節列を返した → 空の `SegmentedConversion`
    /// - 正常 → 文節ごとに candidates が cost 昇順で並んだ `SegmentedConversion`
    pub fn convert_segmented(&self, reading: &str) -> Result<SegmentedConversion> {
        // 読みキーでメモ化 (強制境界なし経路のみ)。(model, reading) の純関数なので結果不変。
        if let Ok(cache) = self.segmented_cache.lock() {
            if let Some(hit) = cache.get(reading) {
                return Ok(hit.clone());
            }
        }
        let computed = self.convert_segmented_inner(reading, None)?;
        if let Ok(mut cache) = self.segmented_cache.lock() {
            if cache.len() >= SEGMENTED_CACHE_CAP {
                cache.clear();
            }
            cache.insert(reading.to_string(), computed.clone());
        }
        Ok(computed)
    }

    /// 文節境界を **強制** して変換する (文節伸縮 = Shift+←→ 用)。
    ///
    /// `force_ranges` は読み (`reading`) のバイトオフセット範囲列。
    /// [`crate::conversion::extend_clause`] の `extend_right` / `extend_left` が
    /// 返す範囲をそのまま渡す。libakaza は各範囲を 1 文節として変換する。
    pub fn convert_segmented_forced(
        &self,
        reading: &str,
        force_ranges: &[std::ops::Range<usize>],
    ) -> Result<SegmentedConversion> {
        self.convert_segmented_inner(reading, Some(force_ranges))
    }

    /// `convert_segmented` / `convert_segmented_forced` の共通実装。
    fn convert_segmented_inner(
        &self,
        reading: &str,
        force_ranges: Option<&[std::ops::Range<usize>]>,
    ) -> Result<SegmentedConversion> {
        if reading.is_empty() {
            return Ok(SegmentedConversion::default());
        }

        let segments = self.engine.convert(reading, force_ranges).map_err(|e| {
            NukoError::Conversion(format!("libakaza 変換に失敗 (reading={reading}): {e}"))
        })?;

        if segments.is_empty() {
            return Ok(SegmentedConversion::default());
        }

        let mut out: Vec<Segment> = Vec::with_capacity(segments.len());
        for seg_candidates in segments {
            if seg_candidates.is_empty() {
                continue;
            }
            // 文節の読みは候補ごとに一致する想定だが、念のため先頭候補の yomi を採用
            let yomi = seg_candidates[0].yomi.clone();
            let candidates: Vec<Candidate> = seg_candidates
                .iter()
                .map(|c| {
                    Candidate::new(c.surface_with_dynamic(), &c.yomi)
                        .with_score(cost_to_score(c.cost))
                        .with_source(CandidateSource::System)
                })
                .collect();
            out.push(Segment::new(yomi, candidates));
        }

        Ok(SegmentedConversion::new(out))
    }

    /// モデルディレクトリへの参照
    #[must_use]
    pub fn model_dir(&self) -> &Path {
        &self.model_dir
    }
}

/// libakaza cost (f32, 低い=良い) を nuko-core score (i32, 高い=良い) に変換する。
///
/// 経験的なスケーリング: 既存の静的辞書スコア (100, 90, ...) と
/// 同じレンジに収めるため、cost に -100 を掛ける。
/// 厳密な値の最適化は Phase 1.3 以降で調整する。
fn cost_to_score(cost: f32) -> i32 {
    // i32 の境界に近い f32 リテラル (精度範囲内で表現可能な値)。
    // i32::MIN は 2 の冪なので f32 で正確、i32::MAX は最も近い f32 を採用。
    const I32_MAX_AS_F32: f32 = 2_147_483_520.0;
    const I32_MIN_AS_F32: f32 = -2_147_483_648.0;

    let scaled = -cost * 100.0;
    if !scaled.is_finite() {
        return 0;
    }
    if scaled >= I32_MAX_AS_F32 {
        i32::MAX
    } else if scaled <= I32_MIN_AS_F32 {
        i32::MIN
    } else {
        scaled as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn try_new_returns_err_when_model_dir_missing() {
        // spike-2 で確認した挙動: 存在しないモデルディレクトリでは必ず Err。
        // 呼び出し側はこの Err を捕捉して静的辞書にフォールバックする契約。
        let result =
            LibakazaBackend::try_new("/tmp/nuko-ime-test-no-such-model-dir-DOES-NOT-EXIST");
        assert!(
            result.is_err(),
            "存在しないモデルディレクトリは Err を返すべき"
        );
        if let Err(e) = result {
            let msg = e.to_string();
            assert!(
                msg.contains("libakaza モデルの読み込みに失敗"),
                "エラーメッセージに libakaza 失敗の context が含まれるべき: {msg}"
            );
        }
    }

    #[test]
    fn cost_to_score_inverts_sign() {
        // cost が低い = 良い → score が高い = 良い の方向性を確認
        assert!(cost_to_score(1.0) < cost_to_score(0.5));
        assert!(cost_to_score(0.5) < cost_to_score(0.1));
        assert_eq!(cost_to_score(0.0), 0);
    }

    #[test]
    fn cost_to_score_handles_extremes() {
        // 極端な値で panic しない
        let _ = cost_to_score(f32::INFINITY);
        let _ = cost_to_score(f32::NEG_INFINITY);
        let _ = cost_to_score(1e30);
        let _ = cost_to_score(-1e30);
    }
}

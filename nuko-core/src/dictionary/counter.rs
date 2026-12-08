//! 助数詞（カウンター）音便形を **規則から決定論生成** する。
//!
//! 日本語の助数詞の音便は規則的（促音便・濁音・半濁音）で、個別に辞書登録するのは
//! 破綻する（本/杯/匹… × 数 × 音便 で数千通り）。そこで
//! 「数 (1-10, 何) × 助数詞 × 音便規則」から `(表層, 読み)` を網羅生成する。
//! これは「個別パッチ」ではなく **ルールエンジン**。
//! 出力は静的辞書にマージされ、`has_dict_word` 経由で変換候補の 1 位に出せる
//! （再訓練不要）。
//!
//! ## 音便規則
//! - **促音便**: 1,6,8,10 の後、か/さ/た/は行の助数詞で数側が「っ」になる
//!   (いち→いっ, ろく→ろっ, はち→はっ, じゅう→じゅっ/じっ)。
//! - **半濁音**: 促音便が起きた は行助数詞は半濁音化 (ほん→ぽん)。例 いっぽん/じゅっぽん。
//! - **濁音**: 3,何 の後の は行助数詞は濁音化 (ほん→ぼん)。例 さんぼん/なんぼん。促音便なし。
//! - **無変化**: 2,4,5,7,9 と、か/さ行助数詞の濁/半濁は原則なし（数側の促音のみ）。
//!
//! 不規則なもの（分=ぷん・階=がい・人=ひとり・日 など）は本モジュールから除外し、
//! 必要なら静的辞書で個別に扱う。ここは「規則で正しく出せる範囲」に限定する。

use std::collections::{BTreeMap, BTreeSet};

/// 数: (漢数字, 基本読み, 促音読み, 促音を起こす行, は行変化, アラビア数字)。
/// 促音読み `Some` のとき、`促音を起こす行` に該当する助数詞で数側が促音化する。
/// は行変化 `'p'`=半濁音(ぱ)、`'b'`=濁音(ば)、`None`=変化なし。
/// アラビア数字 `Some("1")` のとき、漢数字形に加えて **アラビア数字形** (1個/3本…) も
/// 生成する。`None` (何) はアラビア形を持たない。
type Num = (
    &'static str,
    &'static str,
    Option<&'static str>,
    &'static str,
    Option<char>,
    Option<&'static str>,
);

/// 数の定義（1-10, 何、および 10 の別形 じっ）。
const NUMBERS: &[Num] = &[
    ("一", "いち", Some("いっ"), "HKST", Some('p'), Some("1")),
    ("二", "に", None, "", None, Some("2")),
    ("三", "さん", None, "", Some('b'), Some("3")),
    ("四", "よん", None, "", None, Some("4")),
    ("五", "ご", None, "", None, Some("5")),
    ("六", "ろく", Some("ろっ"), "HK", Some('p'), Some("6")),
    ("七", "なな", None, "", None, Some("7")),
    ("八", "はち", Some("はっ"), "HKST", Some('p'), Some("8")),
    ("九", "きゅう", None, "", None, Some("9")),
    (
        "十",
        "じゅう",
        Some("じゅっ"),
        "HKST",
        Some('p'),
        Some("10"),
    ),
    ("何", "なん", None, "", Some('b'), None),
    ("十", "じゅう", Some("じっ"), "HKST", Some('p'), Some("10")), // 口語別形 じっぽん/じっかい
];

/// 助数詞: (漢字, 基本読み, 行)。行 = H(は行)/K(か行)/S(さ行)/N(無変化)。
/// 不規則 (分/階/人/日…) は含めない。
const COUNTERS: &[(&str, &str, char)] = &[
    ("本", "ほん", 'H'),
    ("杯", "はい", 'H'),
    ("匹", "ひき", 'H'),
    ("票", "ひょう", 'H'),
    ("泊", "はく", 'H'),
    ("編", "へん", 'H'),
    ("回", "かい", 'K'),
    ("個", "こ", 'K'),
    ("課", "か", 'K'),
    ("校", "こう", 'K'),
    ("軒", "けん", 'K'),
    ("冊", "さつ", 'S'),
    ("歳", "さい", 'S'),
    ("足", "そく", 'S'),
    ("隻", "せき", 'S'),
    ("枚", "まい", 'N'),
    ("台", "だい", 'N'),
    ("番", "ばん", 'N'),
    ("円", "えん", 'N'),
    ("年", "ねん", 'N'),
];

/// は行の先頭かなを半濁音化 (は→ぱ)。
fn handaku(c: char) -> char {
    match c {
        'は' => 'ぱ',
        'ひ' => 'ぴ',
        'ふ' => 'ぷ',
        'へ' => 'ぺ',
        'ほ' => 'ぽ',
        other => other,
    }
}

/// は行の先頭かなを濁音化 (は→ば)。
fn daku(c: char) -> char {
    match c {
        'は' => 'ば',
        'ひ' => 'び',
        'ふ' => 'ぶ',
        'へ' => 'べ',
        'ほ' => 'ぼ',
        other => other,
    }
}

/// 助数詞側の読みを音便規則で変換する。
fn counter_yomi(cyomi: &str, row: char, use_sokuon: bool, h_mode: Option<char>) -> String {
    if row != 'H' {
        return cyomi.to_string(); // か/さ/無変化行は先頭変化なし
    }
    let mut chars = cyomi.chars();
    let Some(first) = chars.next() else {
        return cyomi.to_string();
    };
    let rest: String = chars.collect();
    if use_sokuon && h_mode == Some('p') {
        format!("{}{}", handaku(first), rest) // 半濁音
    } else if !use_sokuon && h_mode == Some('b') {
        format!("{}{}", daku(first), rest) // 濁音
    } else {
        cyomi.to_string()
    }
}

/// 1 行分の生成結果: 読み・漢数字表層・アラビア数字表層 (無い数=何 は `None`)。
type GenRow = (String, String, Option<String>);

/// 各 (数 × 助数詞) の `(読み, 漢数字表層, アラビア表層)` を規則から生成する
/// （重複排除・読み昇順）。漢数字とアラビアの**順序付け**は呼び出し側 `counter_entries`
/// が担う（漢数字が既定、アラビアは学習で昇格する方針 #215 と同型）。
fn generate_rows() -> Vec<GenRow> {
    let mut set: BTreeSet<GenRow> = BTreeSet::new();
    for &(kanji_num, base, sokuon, rows, h_mode, arabic) in NUMBERS {
        for &(ckanji, cyomi, row) in COUNTERS {
            let use_sokuon = rows.contains(row) && sokuon.is_some();
            let num_yomi = if use_sokuon { sokuon.unwrap() } else { base };
            let cy = counter_yomi(cyomi, row, use_sokuon, h_mode);
            let yomi = format!("{num_yomi}{cy}");
            let kanji_surface = format!("{kanji_num}{ckanji}");
            // 恒等 (表層==読み) は候補にしない。アラビアは数字始まりなので常に読みと異なる。
            let kanji = (kanji_surface != yomi).then_some(kanji_surface);
            let arabic_surface = arabic.map(|a| format!("{a}{ckanji}"));
            if let Some(k) = kanji {
                set.insert((yomi.clone(), k, arabic_surface));
            } else if let Some(a) = arabic_surface {
                // 稀: 漢数字表層が読みと一致する場合でもアラビア形は出す。
                set.insert((yomi, String::new(), Some(a)));
            }
        }
    }
    set.into_iter().collect()
}

/// `(漢数字表層, 読み)` を規則から生成する（重複排除・読み昇順）。
/// アラビア形を含まない漢数字のみの列。生成の決定論・恒等除外・網羅件数を固定する
/// テスト専用（本番経路は `counter_entries` が `generate_rows` を直接使う）。
#[cfg(test)]
fn generate() -> Vec<(String, String)> {
    let mut set: BTreeSet<(String, String)> = BTreeSet::new();
    for (yomi, kanji, _arabic) in generate_rows() {
        if !kanji.is_empty() {
            set.insert((kanji, yomi));
        }
    }
    set.into_iter().collect()
}

/// 静的辞書マージ用のエントリ列: 読み → [(表層, 品詞)]。
///
/// 同じ読みに複数表層が付くことがある（例: じゅっぽん/じっぽん は別読みだが
/// 十本 を指す）ので、読みごとにまとめて返す。
///
/// **順序**: 各読みで **漢数字形を先に、アラビア数字形を後に** 積む。これにより
/// `一個` が既定（上位）、`1個` は候補として出るが下位 → ユーザーが選べば Layer0/王冠
/// 学習が次回から昇格する（日付形式選好 #215 と同じ「規則で網羅・学習で選好」設計。
/// 既存ユーザーの既定順位は不変＝回帰なし）。
#[must_use]
pub fn counter_entries() -> Vec<(String, Vec<(String, &'static str)>)> {
    let mut map: BTreeMap<String, Vec<(String, &'static str)>> = BTreeMap::new();
    // 1st pass: 漢数字形 (既定・上位)。
    for (yomi, kanji, _arabic) in generate_rows() {
        if !kanji.is_empty() {
            map.entry(yomi).or_default().push((kanji, "名詞"));
        }
    }
    // 2nd pass: アラビア数字形 (下位・学習で昇格)。
    for (yomi, _kanji, arabic) in generate_rows() {
        if let Some(a) = arabic {
            map.entry(yomi).or_default().push((a, "名詞"));
        }
    }
    map.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 読み→表層の検索ヘルパ。
    fn lookup(yomi: &str) -> Vec<String> {
        counter_entries()
            .into_iter()
            .find(|(y, _)| y == yomi)
            .map(|(_, surfaces)| surfaces.into_iter().map(|(s, _)| s).collect())
            .unwrap_or_default()
    }

    /// ★ 音便規則が正しい（促音便・半濁音・濁音・無変化）。
    #[test]
    fn sound_changes_are_correct() {
        // は行 + 促音便 → 半濁音
        assert!(
            lookup("いっぽん").contains(&"一本".to_string()),
            "1本=いっぽん"
        );
        assert!(
            lookup("ろっぽん").contains(&"六本".to_string()),
            "6本=ろっぽん"
        );
        assert!(
            lookup("はっぽん").contains(&"八本".to_string()),
            "8本=はっぽん"
        );
        assert!(
            lookup("じゅっぽん").contains(&"十本".to_string()),
            "10本=じゅっぽん"
        );
        assert!(
            lookup("じっぽん").contains(&"十本".to_string()),
            "10本=じっぽん(別形)"
        );
        // は行 + 3/何 → 濁音
        assert!(
            lookup("さんぼん").contains(&"三本".to_string()),
            "3本=さんぼん"
        );
        assert!(
            lookup("なんぼん").contains(&"何本".to_string()),
            "何本=なんぼん"
        );
        // は行 + 無変化
        assert!(lookup("にほん").contains(&"二本".to_string()), "2本=にほん");
        // 杯/匹 も同規則
        assert!(
            lookup("いっぱい").contains(&"一杯".to_string()),
            "1杯=いっぱい"
        );
        assert!(
            lookup("さんばい").contains(&"三杯".to_string()),
            "3杯=さんばい"
        );
        assert!(
            lookup("さんびき").contains(&"三匹".to_string()),
            "3匹=さんびき"
        );
        // か行 = 促音のみ（先頭変化なし）
        assert!(
            lookup("いっかい").contains(&"一回".to_string()),
            "1回=いっかい"
        );
        assert!(
            lookup("じゅっかい").contains(&"十回".to_string()),
            "10回=じゅっかい"
        );
        assert!(
            lookup("さんかい").contains(&"三回".to_string()),
            "3回=さんかい"
        );
        // さ行 = 促音のみ
        assert!(
            lookup("はっさつ").contains(&"八冊".to_string()),
            "8冊=はっさつ"
        );
        // 無変化行
        assert!(
            lookup("いちまい").contains(&"一枚".to_string()),
            "1枚=いちまい"
        );
        assert!(
            lookup("じゅうまい").contains(&"十枚".to_string()),
            "10枚=じゅうまい"
        );
    }

    /// ★ 決定論・churn-free: 同じ出力が常に返る。
    #[test]
    fn generation_is_deterministic() {
        assert_eq!(generate(), generate());
        assert_eq!(counter_entries(), counter_entries());
        // 一定数以上を生成する（本/杯/… × 数 × 音便）。
        assert!(generate().len() > 150, "十分な網羅: {}", generate().len());
    }

    /// ★ 恒等 (表層==読み) は含めない。
    #[test]
    fn no_identity_entries() {
        assert!(generate().iter().all(|(s, y)| s != y));
    }

    /// ★ アラビア数字形も生成される（1個/3本/10回/1円…）。すうじつ/いっこ の件の
    ///    「アラビア形が圏外」= 生成の穴 を塞ぐ規則クラスの修正。
    #[test]
    fn arabic_forms_are_generated() {
        assert!(lookup("いっこ").contains(&"1個".to_string()), "1個=いっこ");
        assert!(
            lookup("さんぼん").contains(&"3本".to_string()),
            "3本=さんぼん"
        );
        assert!(
            lookup("じゅっかい").contains(&"10回".to_string()),
            "10回=じゅっかい"
        );
        assert!(
            lookup("じっかい").contains(&"10回".to_string()),
            "10回=じっかい(別形)"
        );
        assert!(
            lookup("いっぱい").contains(&"1杯".to_string()),
            "1杯=いっぱい"
        );
        // 何 (なん) は数でないのでアラビア形を持たない。
        assert!(
            !lookup("なんぼん")
                .iter()
                .any(|s| s.starts_with(|c: char| c.is_ascii_digit())),
            "何本 にアラビア形は無い: {:?}",
            lookup("なんぼん")
        );
    }

    /// ★ 漢数字が既定（上位）、アラビアは下位。学習で昇格する方針 (#215 と同型)。
    ///    回帰防止: 既存ユーザーの既定順位 (一個 が 1個 より上) を固定する。
    #[test]
    fn kanji_ranks_before_arabic() {
        let surfaces = lookup("いっこ"); // 既定順 (counter_entries の積み順)
        let kanji_pos = surfaces.iter().position(|s| s == "一個");
        let arabic_pos = surfaces.iter().position(|s| s == "1個");
        assert!(kanji_pos.is_some(), "一個 がある: {surfaces:?}");
        assert!(arabic_pos.is_some(), "1個 がある: {surfaces:?}");
        assert!(
            kanji_pos < arabic_pos,
            "漢数字 一個 はアラビア 1個 より前: {surfaces:?}"
        );
    }
}

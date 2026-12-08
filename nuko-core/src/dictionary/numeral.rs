//! 一般数詞（10 超の数）の **アラビア数字形** を規則から決定論生成する。
//!
//! `counter.rs` は 1-10+何 の助数詞音便を扱うが、**10 を超える数**（百/千/万や
//! にじゅう・ひゃくえん…）のアラビア形は生成していなかった（= 生成の穴。
//! 「ひゃく→100」「せん→1000」「ひゃくえん→100円」が圏外）。本モジュールはその穴を
//! 塞ぐ。個別辞書登録でなく **ルールエンジン**（数 → 読み を音便込みで合成）。
//!
//! ## 方針（[[nuko-ime-counter-arabic-forms]] / #256 と同型）
//! - **アラビア形のみ**を静的辞書へ流し込む。漢数字（百/千/二十…）は libakaza が既に
//!   1 位に出すので、ここでアラビアを **低スコアで到達可能**にするだけ。
//!   → 漢数字が既定、アラビアは候補に出て**学習で昇格**（arabic を #1 に強制しない
//!   = 既存ユーザーの既定順位は不変 = 回帰なし）。
//! - 対象は MVP として **1-99・百の位(100-900)・千の位(1000-9000)・万(10000)** と、
//!   それらに **無変化助数詞**（円/枚/台/番/年＝音便が起きない）を付けた形。
//!   は/か/さ行助数詞の複合数音便（じゅういっぽん 等）は follow-up。
//!
//! ## 音便（百/千の特殊読み）
//! - 百: 300=さんびゃく, 600=ろっぴゃく, 800=はっぴゃく（他は N+ひゃく）。
//! - 千: 1000=せん（いっせんでない）, 3000=さんぜん, 8000=はっせん（他は N+せん）。

use std::collections::{BTreeMap, BTreeSet};

/// 1-9 の基本読み（この位置での代表読み。4=よん/7=なな/9=きゅう を採る）。
const ONES: [(&str, u32); 9] = [
    ("いち", 1),
    ("に", 2),
    ("さん", 3),
    ("よん", 4),
    ("ご", 5),
    ("ろく", 6),
    ("なな", 7),
    ("はち", 8),
    ("きゅう", 9),
];

/// 無変化助数詞（音便が起きない＝複合数でも読みは num+counter の素直な連結）。
/// (漢字, 読み)。円を先頭に（金額が主用途）。
const PLAIN_COUNTERS: [(&str, &str); 5] = [
    ("円", "えん"),
    ("枚", "まい"),
    ("台", "だい"),
    ("番", "ばん"),
    ("年", "ねん"),
];

fn ones_yomi(n: u32) -> &'static str {
    ONES[(n - 1) as usize].0
}

/// 1-99 の読み。0 は空（上位桁専用）。
fn yomi_1_99(n: u32) -> String {
    debug_assert!((1..=99).contains(&n));
    let tens = n / 10;
    let ones = n % 10;
    let mut s = String::new();
    if tens >= 1 {
        if tens >= 2 {
            s.push_str(ones_yomi(tens));
        }
        s.push_str("じゅう");
    }
    if ones >= 1 {
        s.push_str(ones_yomi(ones));
    }
    s
}

/// 百の位 n*100 (1<=n<=9) の読み（音便込み）。
fn yomi_hundred(n: u32) -> String {
    match n {
        1 => "ひゃく".to_string(),
        3 => "さんびゃく".to_string(),
        6 => "ろっぴゃく".to_string(),
        8 => "はっぴゃく".to_string(),
        _ => format!("{}ひゃく", ones_yomi(n)),
    }
}

/// 千の位 n*1000 (1<=n<=9) の読み（音便込み）。
fn yomi_thousand(n: u32) -> String {
    match n {
        1 => "せん".to_string(),
        3 => "さんぜん".to_string(),
        8 => "はっせん".to_string(),
        _ => format!("{}せん", ones_yomi(n)),
    }
}

/// MVP 対象の (値, 読み) 列を決定論生成する（重複排除・値昇順）。
/// 1-99 / 百の位 / 千の位 / 万(10000)。
fn number_readings() -> Vec<(u32, String)> {
    let mut set: BTreeSet<(u32, String)> = BTreeSet::new();
    for n in 1..=99 {
        set.insert((n, yomi_1_99(n)));
    }
    for n in 1..=9 {
        set.insert((n * 100, yomi_hundred(n)));
        set.insert((n * 1000, yomi_thousand(n)));
    }
    set.insert((10000, "いちまん".to_string()));
    set.into_iter().collect()
}

/// 静的辞書マージ用エントリ: 読み → [(アラビア表層, 品詞)]。
///
/// **アラビア形のみ**を返す（漢数字は libakaza 既定に委ねる）。各読みに
/// 「数のみ」と「数+無変化助数詞」を積む。恒等（表層==読み）はあり得ない
/// （アラビアは数字始まり）。
#[must_use]
pub fn numeral_entries() -> Vec<(String, Vec<(String, &'static str)>)> {
    let mut map: BTreeMap<String, Vec<(String, &'static str)>> = BTreeMap::new();
    for (value, yomi) in number_readings() {
        // 数のみ（ひゃく→100, にじゅう→20, せん→1000）。
        map.entry(yomi.clone())
            .or_default()
            .push((value.to_string(), "名詞"));
        // 数 + 無変化助数詞（ひゃくえん→100円, にじゅうまい→20枚）。
        for (ckanji, cyomi) in PLAIN_COUNTERS {
            let combined_yomi = format!("{yomi}{cyomi}");
            let surface = format!("{value}{ckanji}");
            map.entry(combined_yomi)
                .or_default()
                .push((surface, "名詞"));
        }
    }
    map.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(yomi: &str) -> Vec<String> {
        numeral_entries()
            .into_iter()
            .find(|(y, _)| y == yomi)
            .map(|(_, surfaces)| surfaces.into_iter().map(|(s, _)| s).collect())
            .unwrap_or_default()
    }

    /// ★ 読み合成が正しい（音便込み）。1-99 の代表例。
    #[test]
    fn readings_1_99_are_correct() {
        assert_eq!(yomi_1_99(10), "じゅう");
        assert_eq!(yomi_1_99(11), "じゅういち");
        assert_eq!(yomi_1_99(20), "にじゅう");
        assert_eq!(yomi_1_99(35), "さんじゅうご");
        assert_eq!(yomi_1_99(99), "きゅうじゅうきゅう");
    }

    /// ★ 百・千の位の音便が正しい。
    #[test]
    fn hundred_thousand_sound_changes() {
        assert_eq!(yomi_hundred(1), "ひゃく");
        assert_eq!(yomi_hundred(2), "にひゃく");
        assert_eq!(yomi_hundred(3), "さんびゃく");
        assert_eq!(yomi_hundred(6), "ろっぴゃく");
        assert_eq!(yomi_hundred(8), "はっぴゃく");
        assert_eq!(yomi_thousand(1), "せん");
        assert_eq!(yomi_thousand(3), "さんぜん");
        assert_eq!(yomi_thousand(8), "はっせん");
        assert_eq!(yomi_thousand(2), "にせん");
    }

    /// ★ 10 超の数の **アラビア形が到達可能** になる（生成の穴を塞ぐ本命）。
    #[test]
    fn arabic_numbers_are_reachable() {
        assert!(lookup("ひゃく").contains(&"100".to_string()), "ひゃく→100");
        assert!(lookup("せん").contains(&"1000".to_string()), "せん→1000");
        assert!(
            lookup("にじゅう").contains(&"20".to_string()),
            "にじゅう→20"
        );
        assert!(
            lookup("さんびゃく").contains(&"300".to_string()),
            "さんびゃく→300"
        );
        assert!(
            lookup("いちまん").contains(&"10000".to_string()),
            "いちまん→10000"
        );
    }

    /// ★ 数+無変化助数詞（金額の headline: ひゃくえん→100円）。
    #[test]
    fn arabic_with_plain_counter() {
        assert!(
            lookup("ひゃくえん").contains(&"100円".to_string()),
            "ひゃくえん→100円"
        );
        assert!(
            lookup("せんえん").contains(&"1000円".to_string()),
            "せんえん→1000円"
        );
        assert!(
            lookup("にじゅうまい").contains(&"20枚".to_string()),
            "にじゅうまい→20枚"
        );
    }

    /// ★ 決定論・churn-free: 同じ出力が常に返る。
    #[test]
    fn generation_is_deterministic() {
        assert_eq!(numeral_entries(), numeral_entries());
        assert!(
            numeral_entries().len() > 100,
            "十分な網羅: {}",
            numeral_entries().len()
        );
    }

    /// ★ すべてアラビア（数字始まり）。漢数字は混ぜない（libakaza 既定に委ねる方針）。
    #[test]
    fn only_arabic_surfaces() {
        for (_, surfaces) in numeral_entries() {
            for (s, _) in surfaces {
                assert!(
                    s.starts_with(|c: char| c.is_ascii_digit()),
                    "アラビアのみ: {s}"
                );
            }
        }
    }
}

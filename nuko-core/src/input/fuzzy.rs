//! タイポ許容のための「読みの近傍」生成 (#ⓐ, 2026-12-11)。
//!
//! 完全一致で実語が出なかったときの**フォールバック限定**で使う（設計は
//! `claudedocs/2026-12-11-typo-tolerance-design.md`）。ここは純粋関数だけを置き、
//! 実際の変換・採点は呼び出し側 (eval / engine) が行う。
//!
//! スライス① = **削除 + 隣接入替** の編集距離1近傍のみ。挿入/置換 (かな約80種で爆発) は
//! confusable マップで別スライスに回す。

/// かな読み `reading` の「編集距離1近傍」を返す（スライス①: 1文字削除 + 隣接2文字入替）。
///
/// - **削除**: 二重打ち（こんんにちは→こんにちは / べんきょうう→べんきょう）を拾う。
/// - **隣接入替**: 打ち順ミス（がこっう→がっこう 等）を拾う。
///
/// 返り値は重複除去済み・入力自身は含めない。順序は「削除（左から）→入替（左から）」で決定的。
/// 2文字未満は近傍なし（空 Vec）。計算量は文字数 L に対し近傍 ≈ 2L 個（安い）。
#[must_use]
pub fn edit1_neighbors(reading: &str) -> Vec<String> {
    let chars: Vec<char> = reading.chars().collect();
    let n = chars.len();
    if n < 2 {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut push = |s: String, out: &mut Vec<String>| {
        if s != reading && seen.insert(s.clone()) {
            out.push(s);
        }
    };

    // 1文字削除。
    for i in 0..n {
        let mut s = String::with_capacity(reading.len());
        s.extend(chars[..i].iter());
        s.extend(chars[i + 1..].iter());
        push(s, &mut out);
    }
    // 隣接2文字入替。
    for i in 0..n - 1 {
        let mut c = chars.clone();
        c.swap(i, i + 1);
        push(c.into_iter().collect(), &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn too_short_has_no_neighbors() {
        assert!(edit1_neighbors("").is_empty());
        assert!(edit1_neighbors("あ").is_empty());
    }

    #[test]
    fn deletion_recovers_doubled_kana() {
        // 二重打ち「べんきょうう」→ 削除近傍に「べんきょう」が出る。
        let ns = edit1_neighbors("べんきょうう");
        assert!(ns.contains(&"べんきょう".to_string()), "got {ns:?}");
    }

    #[test]
    fn transposition_recovers_swapped_pair() {
        // 打ち順ミス「がこっう」→ 入替近傍に「がっこう」が出る (こ↔っ)。
        let ns = edit1_neighbors("がこっう");
        assert!(ns.contains(&"がっこう".to_string()), "got {ns:?}");
    }

    #[test]
    fn excludes_self_and_dedups() {
        let ns = edit1_neighbors("ああ");
        // 削除は "あ"×2 (dedup で1つ)、入替は "ああ"(自身=除外)。
        assert_eq!(ns, vec!["あ".to_string()]);
    }

    #[test]
    fn neighbor_count_is_about_2l() {
        // L=4: 削除4 + 入替3 = 7 近傍 (重複なしの一般ケース)。
        let ns = edit1_neighbors("あいうえ");
        assert_eq!(ns.len(), 7, "got {ns:?}");
    }
}

//! 入力処理モジュール
//!
//! ローマ字からかなへの変換、かな処理を提供します。

mod fuzzy;
mod kana;
mod mozc_table;
mod romaji;

pub use fuzzy::edit1_neighbors;
pub use kana::{
    to_alnum_fkey, to_fullwidth_ascii, to_halfwidth_ascii, to_halfwidth_katakana, to_hiragana,
    to_katakana, KanaType,
};
pub use romaji::{raw_for_kana_range, RomajiConverter};

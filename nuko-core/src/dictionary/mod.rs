//! 辞書管理モジュール
//!
//! システム辞書とユーザー辞書の管理を提供します。

mod counter;
mod emoji;
mod manager;
mod numeral;
mod system;
mod user;

pub use manager::DictionaryManager;
pub use user::{UserDictionary, UserEntry};

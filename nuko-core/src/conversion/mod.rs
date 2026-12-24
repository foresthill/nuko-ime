//! 変換エンジンモジュール
//!
//! かな→漢字変換の中核機能を提供します。

pub mod backend;
mod candidate;
mod context;
pub mod datetime;
mod engine;
pub mod extend_clause;
pub mod kyujitai;
mod segment;

pub use candidate::{Candidate, CandidateList, CandidateSource};
pub use context::ConversionContext;
pub use datetime::datetime_candidates;
pub use engine::{
    nn_alternate_readings, plan_live_commit, plan_live_commit_capped, sentence_score,
    update_stability, vowel_boundary_alternate_readings, ConversionEngine, LiveCommitPlan,
    LIVE_COMMIT_THRESHOLD_CHARS_DEFAULT,
};
pub use kyujitai::{kyujitai_variant, to_kyujitai};
pub use segment::{Segment, SegmentedConversion};

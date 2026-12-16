//! 毎確定で同期実行される学習ストア save の実コスト計器。
//! engine.commit は確定のたび context_freq.save + learning.save を走らせる。
//!   cargo run --release --example bench_save
use std::time::Instant;

use nuko_core::learning::ContextFrequencyStore;

fn main() {
    let home = std::env::var("HOME").unwrap_or_default();
    let base = format!("{home}/Library/Application Support/nuko-ime");

    // context_freq.json: load → save (sort + to_string_pretty + write)
    let cf_path = format!("{base}/context_freq.json");
    let store = ContextFrequencyStore::load(&cf_path).expect("load context_freq");
    let tmp = std::env::temp_dir().join("nuko_bench_context_freq.json");
    let mut best = f64::MAX;
    for _ in 0..3 {
        let t = Instant::now();
        store.save(&tmp).expect("save");
        best = best.min(t.elapsed().as_secs_f64() * 1e3);
    }
    let bytes = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    println!("context_freq entries = {}", store.len());
    println!(
        "context_freq.save    = {best:.1} ms  (write {} KB, 毎確定に同期実行)",
        bytes / 1024
    );
    let _ = std::fs::remove_file(&tmp);
}

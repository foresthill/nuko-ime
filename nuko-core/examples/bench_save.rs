//! 毎確定で同期実行されていた学習ストア save の実コスト計器。
//! ② 以前の engine.commit は確定のたび context_freq.save + learning.save を走らせていた。
//! この計器は「1 確定あたりホットパスから外した合計コスト」を実データで測る。
//!   cargo run --release --example bench_save
use std::time::Instant;

use nuko_core::learning::{ContextFrequencyStore, LearningManager};

fn bench_ms<F: FnMut()>(mut f: F) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..3 {
        let t = Instant::now();
        f();
        best = best.min(t.elapsed().as_secs_f64() * 1e3);
    }
    best
}

fn main() {
    let home = std::env::var("HOME").unwrap_or_default();
    let base = format!("{home}/Library/Application Support/nuko-ime");

    // context_freq.json: load → save (sort + to_string_pretty + write)
    let cf_path = format!("{base}/context_freq.json");
    let store = ContextFrequencyStore::load(&cf_path).expect("load context_freq");
    let cf_tmp = std::env::temp_dir().join("nuko_bench_context_freq.json");
    let cf_ms = bench_ms(|| store.save(&cf_tmp).expect("save context_freq"));
    let cf_bytes = std::fs::metadata(&cf_tmp).map(|m| m.len()).unwrap_or(0);

    // learning.json: load → set_path(tmp) → save (to_string_pretty + write)
    let lm_path = format!("{base}/learning.json");
    let mut learning = LearningManager::load(&lm_path).expect("load learning");
    let lm_tmp = std::env::temp_dir().join("nuko_bench_learning.json");
    learning.set_path(&lm_tmp);
    let lm_ms = bench_ms(|| learning.save().expect("save learning"));
    let lm_bytes = std::fs::metadata(&lm_tmp).map(|m| m.len()).unwrap_or(0);

    println!("context_freq entries = {}", store.len());
    println!(
        "context_freq.save    = {cf_ms:.1} ms  (write {} KB)",
        cf_bytes / 1024
    );
    println!(
        "learning.save        = {lm_ms:.1} ms  (write {} KB)",
        lm_bytes / 1024
    );
    println!(
        "合計 (② で 1 確定から外した) = {:.1} ms / 確定",
        cf_ms + lm_ms
    );

    let _ = std::fs::remove_file(&cf_tmp);
    let _ = std::fs::remove_file(&lm_tmp);
}

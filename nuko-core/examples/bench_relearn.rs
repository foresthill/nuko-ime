//! 確定後 relearn (observations.jsonl read_all + extract_corrections) の実コスト計器。
//! デバウンス発火のたびにメインスレッドで走る処理の所要を実データで測る。
//!
//!   cargo run --release --example bench_relearn -- "<path to observations.jsonl>"
use std::time::Instant;

use nuko_core::learning::{extract_corrections, ObservationLog, OBS_CAP_HIGH_WATERMARK};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).cloned().unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{home}/Library/Application Support/nuko-ime/observations.jsonl")
    });

    let log = ObservationLog::new(true, &path);

    let t0 = Instant::now();
    let events = log.read_all().expect("read_all");
    let read_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t1 = Instant::now();
    let store = extract_corrections(&events, 2);
    let extract_ms = t1.elapsed().as_secs_f64() * 1e3;

    println!("events        = {}", events.len());
    println!("watermark     = {OBS_CAP_HIGH_WATERMARK}");
    println!("read_all      = {read_ms:.1} ms (parse {path})");
    println!(
        "extract_corr  = {extract_ms:.1} ms  ({} preferences)",
        store.preferences.len()
    );
    println!(
        "→ 確定デバウンス発火 1 回 (read+extract, メインスレッド同期) ≈ {:.0} ms",
        read_ms + extract_ms
    );
}

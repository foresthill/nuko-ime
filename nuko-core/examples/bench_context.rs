//! 文脈頻度ストア (`context_freq.json`) の `best_surface` 走査コストを単離計測する使い捨て計器。
//! 実データで `best_surface` の 1 回あたりコストを測り、per-convert のカクカク原因を定量化する。
//!
//! 使い方:
//!   cargo run --release --example bench_context -- "<path to context_freq.json>" <iterations>
use std::time::Instant;

use nuko_core::learning::ContextFrequencyStore;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).cloned().unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{home}/Library/Application Support/nuko-ime/context_freq.json")
    });
    let iters: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(2000);

    let t0 = Instant::now();
    let store = ContextFrequencyStore::load(&path).expect("load");
    let load_ms = t0.elapsed().as_secs_f64() * 1e3;
    println!("entries = {}", store.len());
    println!("load     = {load_ms:.1} ms (parse {path})");

    // 実在しそうな読み/文脈でルックアップを繰り返す。ヒット有無どちらも全件走査する実装なので
    // キーの当たり外れは走査コストにほぼ影響しない。
    let readings = [
        "しよう",
        "よう",
        "ほう",
        "こう",
        "いく",
        "する",
        "ない",
        "です",
    ];
    let prevs = ["どう", "して", "やって", "この", "その", "と", "を", "が"];

    let t1 = Instant::now();
    let mut hits = 0usize;
    for i in 0..iters {
        let r = readings[i % readings.len()];
        let p = prevs[i % prevs.len()];
        if store.best_surface(r, p).is_some() {
            hits += 1;
        }
    }
    let scan_ms = t1.elapsed().as_secs_f64() * 1e3;
    println!(
        "best_surface x{iters} = {scan_ms:.1} ms  (= {:.3} ms/call, hits {hits})",
        scan_ms / iters as f64
    );
    println!(
        "→ 文 (5 文節, exact+te-form で最大 2 走査/文節) 1 回 ≈ {:.2} ms",
        (scan_ms / iters as f64) * 5.0 * 2.0
    );
}

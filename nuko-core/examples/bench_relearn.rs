//! 確定後 relearn の実コスト計器。**旧 (全件 read+extract)** と **新 (CountStore 増分)** を
//! 実データで並べて測る。デバウンス発火のたびに走る処理の所要を比べる。
//!
//!   cargo run --release --example bench_relearn -- "<path to observations.jsonl>"
use std::time::Instant;

use nuko_core::learning::{extract_corrections, CountStore, ObservationLog};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).cloned().unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{home}/Library/Application Support/nuko-ime/observations.jsonl")
    });

    let log = ObservationLog::new(true, &path);

    // ---- 旧: 毎回 observations.jsonl を全件 read + extract (メインスレッド同期だった) ----
    let t0 = Instant::now();
    let events = log.read_all().expect("read_all");
    let read_ms = t0.elapsed().as_secs_f64() * 1e3;
    let t1 = Instant::now();
    let store_old = extract_corrections(&events, 2);
    let extract_ms = t1.elapsed().as_secs_f64() * 1e3;

    println!("events           = {}", events.len());
    println!("[旧] read_all     = {read_ms:.1} ms");
    println!(
        "[旧] extract_corr = {extract_ms:.1} ms  ({} preferences)",
        store_old.preferences.len()
    );
    println!("[旧] 計           ≈ {:.0} ms / 発火", read_ms + extract_ms);

    // ---- 新: CountStore。① 初回だけの移行 (全件 fold) ② 定常 (増分 read + derive) ----
    let t2 = Instant::now();
    let store = CountStore::from_events(&events); // 初回移行 (1 回だけ)
    let migrate_ms = t2.elapsed().as_secs_f64() * 1e3;

    let t3 = Instant::now();
    let corr = store.to_corrections(2); // 定常の選好導出 (毎発火これだけ)
    let derive_ms = t3.elapsed().as_secs_f64() * 1e3;

    // 定常の増分読み: オフセット = 現在長 なら新規 0 件 (= 入力が途切れた直後の実態)。
    let len = log.byte_len().unwrap_or(0);
    let t4 = Instant::now();
    let (new, _off) = log.read_from(len).expect("read_from");
    let tail_ms = t4.elapsed().as_secs_f64() * 1e3;

    println!("counts pairs     = {}", store.unique_pairs());
    println!("[新] 移行(初回のみ)= {migrate_ms:.1} ms");
    println!(
        "[新] to_corrections= {derive_ms:.2} ms  ({} preferences)",
        corr.preferences.len()
    );
    println!(
        "[新] 増分read(tail) = {tail_ms:.2} ms  ({} new events)",
        new.len()
    );
    println!("[新] 計 (定常/発火)≈ {:.2} ms", derive_ms + tail_ms);
    assert_eq!(
        store_old.preferences.len(),
        corr.preferences.len(),
        "旧 extract と新 CountStore で選好数が一致すべき (学習不変)"
    );
}

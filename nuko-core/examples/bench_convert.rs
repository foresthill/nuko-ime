//! ウォームな `convert_segmented` (実機の毎 Space 経路) のレイテンシを単離計測する使い捨て計器。
//! libakaza backend + 個人学習を **1 回だけ** ロードし、代表読みを warmup 後に多数回変換して
//! min/median/p95 を出す。CLI の `nuko convert`(毎回モデル再ロード=9s) と違い、実機ウォーム相当を測る。
//!
//!   cargo run --release --features akaza --example bench_convert
//!
//! モデル: $NUKO_AKAZA_MODEL_DIR か既定 ~/Library/Application Support/nuko-ime/akaza-model
//! 個人学習: ~/Library/Application Support/nuko-ime/*.json / *.toml (実機と同じ)
use std::path::PathBuf;
use std::time::Instant;

use nuko_core::conversion::ConversionEngine;
use nuko_core::learning::{CorrectionStore, SegmentationStore};

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

fn app_support() -> PathBuf {
    home()
        .join("Library")
        .join("Application Support")
        .join("nuko-ime")
}

fn model_dir() -> PathBuf {
    if let Ok(p) = std::env::var("NUKO_AKAZA_MODEL_DIR") {
        return PathBuf::from(p);
    }
    app_support().join("akaza-model")
}

fn load_personal(engine: &mut ConversionEngine) {
    let dir = app_support();
    engine.set_corrections(CorrectionStore::load(dir.join("corrections.toml")).unwrap_or_default());
    engine.set_segmentations(
        SegmentationStore::load(dir.join("segmentations.toml")).unwrap_or_default(),
    );
    let _ = engine.set_learning_path(dir.join("learning.json"));
    let _ = engine
        .dictionary_mut()
        .load_user_dictionary(dir.join("user_dict.json"));
    let _ = engine.load_date_formats(dir.join("date_format.json"));
    let _ = engine.load_manual_scores(dir.join("manual_score.json"));
    let _ = engine.load_context_freq(dir.join("context_freq.json"));
}

fn pctile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx]
}

fn main() {
    let md = model_dir();
    eprintln!("(model: {})", md.display());
    let t0 = Instant::now();
    let mut engine = ConversionEngine::with_libakaza(&md).expect("with_libakaza");
    load_personal(&mut engine);
    eprintln!(
        "(engine warm-load: {:.0} ms)",
        t0.elapsed().as_secs_f64() * 1e3
    );

    // 代表読み: 短文節 / 中 / 長文。実機で人が打つ長さの分布をざっくり覆う。
    let readings: &[(&str, &str)] = &[
        ("短", "かんじ"),
        ("短", "へんかん"),
        ("短", "にほんご"),
        ("中", "きょうはいいてんき"),
        ("中", "ごかくにいただけ"),
        ("長", "わたしのなまえはなかのです"),
        ("長", "にほんごにゅうりょくはむずかしい"),
        ("長", "あしたのかいぎはじゅうじからです"),
    ];
    let iters = 40usize;

    // cold = 各読みの「初回タッチ」1 回（warmup 前）。実機で人がその語を初めて変換する瞬間相当。
    // warm = warmup 後の median（同じ語を打ち直す/連続変換する瞬間相当）。
    // 「短文でも遅い」が cold なのか warm なのかを切り分けるため両方出す。
    println!(
        "{:<4} {:<22} {:>7} {:>7} {:>7} {:>7} {:>7}",
        "len", "reading", "cold", "min", "med", "p95", "max"
    );
    let mut grand: Vec<f64> = Vec::new();
    for (tag, r) in readings {
        // cold: この読みに触れる最初の 1 回を計測（warmup 前＝キャッシュ miss）
        let tc = Instant::now();
        let _ = engine.convert_segmented(r).expect("convert_segmented");
        let cold = tc.elapsed().as_secs_f64() * 1e3;
        // warmup (キャッシュ・分岐予測を温める)
        for _ in 0..3 {
            let _ = engine.convert_segmented(r);
        }
        let mut ms: Vec<f64> = Vec::with_capacity(iters);
        for _ in 0..iters {
            let t = Instant::now();
            let _ = engine.convert_segmented(r).expect("convert_segmented");
            ms.push(t.elapsed().as_secs_f64() * 1e3);
        }
        ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
        grand.extend_from_slice(&ms);
        println!(
            "{:<4} {:<22} {:>7.1} {:>7.1} {:>7.1} {:>7.1} {:>7.1}",
            tag,
            r,
            cold,
            ms[0],
            pctile(&ms, 0.5),
            pctile(&ms, 0.95),
            ms[ms.len() - 1],
        );
    }
    grand.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!(
        "\n全体: median {:.1} ms / p95 {:.1} ms / max {:.1} ms  (n={})",
        pctile(&grand, 0.5),
        pctile(&grand, 0.95),
        grand[grand.len() - 1],
        grand.len()
    );
}

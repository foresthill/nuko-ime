//! 平仮名ライブ変換 (#229) の「1 打鍵あたり」コストを単離計測する使い捨て計器。
//!
//! ライブ変換 ON のとき、打鍵ごとに `commit_live_prefix` が
//! `convert_segmented(&composition)` を未確定の窓まるごとに掛ける。窓は打鍵のたびに
//! 1 文字ずつ伸びる = 毎回新しい読み = segmented_cache (#284) は必ず miss = cold。
//! よって bench_convert.rs の「ウォーム」計測では live のもたつきは見えない。
//!
//! このベンチは「文を頭から 1 文字ずつ打つ」=各 prefix を cold で変換し、
//! 読み長に対する cold コストの増え方 (= どこで重くなるか) を出す。
//!
//!   cargo run --release --features akaza --example bench_live
//!
//! モデル/個人学習の場所は bench_convert.rs と同じ。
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

    // 「左確定なし」で文をまるごと打ち切るケース (最悪値)。窓が全文まで伸びる。
    let sentences: &[&str] = &[
        "わたしのなまえはなかのです",
        "あしたのかいぎはじゅうじからです",
        "きょうはいいてんきなのでさんぽにいきます",
        "にほんごにゅうりょくはむずかしいとおもっていました",
    ];

    for s in sentences {
        let chars: Vec<char> = s.chars().collect();
        eprintln!("\n=== 「{}」 ({} 文字) ===", s, chars.len());
        println!("{:>4} {:>8} {:<20}", "len", "ms", "prefix");
        let mut total = 0.0;
        let mut worst = 0.0;
        for i in 1..=chars.len() {
            let prefix: String = chars[..i].iter().collect();
            let t = Instant::now();
            let _ = engine.convert_segmented(&prefix);
            let ms = t.elapsed().as_secs_f64() * 1e3;
            total += ms;
            if ms > worst {
                worst = ms;
            }
            println!("{:>4} {:>8.1} {:<20}", i, ms, prefix);
        }
        eprintln!(
            "  合計 {:.0} ms / 最悪の 1 打鍵 {:.1} ms（左確定なしで全文打つ場合）",
            total, worst
        );
    }
}

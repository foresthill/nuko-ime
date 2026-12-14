//! ぬこIME CLI

mod anthropic;
mod models;
mod openrouter;
mod update;

use anyhow::Result;
use clap::{Parser, Subcommand};
use colored::*;
use nuko_core::learning::dreaming::{
    build_prompt, digest_observations, merge_proposals, parse_proposal, DreamProvider, MockProvider,
};
use nuko_core::learning::{extract_corrections, CorrectionStore, ObservationLog, RetypeStore};
use nuko_core::prelude::*;
use std::path::{Path, PathBuf};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "nuko")]
#[command(
    author,
    version,
    about = "ぬこIME - 日本人の、日本人による、日本人のためのIME"
)]
struct Cli {
    /// 詳細ログを出力
    #[arg(short, long)]
    verbose: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 変換をテスト
    Convert {
        /// 変換する読み（ひらがな）
        reading: String,
        /// 候補数
        #[arg(short = 'n', long, default_value = "5")]
        count: usize,
        /// libakaza バックエンドを使い、実機と同じ変換・文節区切りを再現する
        /// (要 `--features akaza` ビルド)。既定の静的辞書のみでは実機を再現できない。
        #[arg(long)]
        libakaza: bool,
        /// 実機と同じ個人学習 (corrections.toml / segmentations.toml / learning.json /
        /// user_dict.json) をロードする。学習由来の誤変換を再現・切り分けるのに使う。
        #[arg(long)]
        personal: bool,
        /// スコアリングの内訳を表示する (候補ごとの score / source / 個人学習 count)。
        /// 「なぜこの候補が勝つのか」を可視化する。`--personal` と併用すると実データで見える。
        #[arg(long)]
        explain: bool,
        /// 平仮名ライブ変換 (#229) の「確定前ベストゲス表層」を表示する。
        /// 打鍵中に inline (marked text) で出る推測と同じ結果を実機モデルで確認するため。
        #[arg(long)]
        live: bool,
    },
    /// 変換精度ベンチ (Golden Set で Top-1/Top-3/Top-5/MRR/Purity@5 を測る)
    Eval {
        /// Golden Set ファイル (`reading<TAB>expected`)。既定 eval/golden.tsv
        /// `--segment` 時は境界注記 Golden Set (`reading<TAB>seg1|seg2|...`)。既定 eval/golden_seg.tsv
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// libakaza バックエンドを使う (実機相当。要モデル。未指定だと静的辞書のみ)
        #[arg(long)]
        libakaza: bool,
        /// 実機と同じ個人学習をロードする
        #[arg(long)]
        personal: bool,
        /// Top-1 を外したケースを一覧表示する
        #[arg(long)]
        show_misses: bool,
        /// 文節境界 (区切り) の精度を測る。表層でなく「どこで切るか」を 境界 P/R/F1 と
        /// 文完全一致率 で評価する。convert_segmented を使うので `--features akaza` 必須。
        #[arg(long)]
        segment: bool,
        /// 句 (複数文節) の文脈ランキングを測る。実機経路 (convert_segmented の連結 Top-1
        /// = IME が最初に見せる表層) で採点する。既定の flat convert は文全体 k-best を返し
        /// 句では実機と食い違うため、文脈ケースはこちらで測る。既定ファイル eval/context.tsv。
        #[arg(long)]
        phrase: bool,
        /// タイポ許容の「天井」を測る (ⓐ)。各タイポ読みの編集距離1近傍 (削除+隣接入替) を
        /// 変換し、期待表層が Top-1 に出る近傍が1つでもあれば recovery 成功とみなす。
        /// フォールバック限定補正でどれだけ救えるかの数値。既定ファイル eval/typo.tsv。
        #[arg(long)]
        typo: bool,
        /// 低品質分割 (#232) の混入率を測る。表層 Golden の逆向き＝「このジャンク表層は
        /// 上位に来てはいけない」を数値化する。junk 混入率 (Top-1/3/5) と「ゴミが正解語より
        /// 上」率を出す。実機のジャンクは libakaza 由来なので `--libakaza` 必須。既定 eval/lowquality.tsv。
        #[arg(long)]
        lowquality: bool,
    },
    /// ローマ字をかなに変換
    Romaji {
        /// 変換するローマ字
        input: String,
    },
    /// 予測変換（入力途中で候補を提示）
    Predict {
        /// 入力途中の読み（ひらがな）
        prefix: String,
        /// 候補数
        #[arg(short = 'n', long, default_value = "10")]
        count: usize,
    },
    /// 辞書情報を表示
    DictInfo,
    /// バージョン情報を表示
    Info,
    /// 学習状況の確認・操作 (観察ログ / 訂正選好)
    Learn {
        #[command(subcommand)]
        action: Option<LearnAction>,
    },
    /// Layer 3: AI dreaming (観察を整理して選好を提案)。既定は dry-run。
    Dream {
        /// プロンプトに載せる読みの最大件数
        #[arg(long, default_value = "40")]
        max_readings: usize,
        /// 推論プロバイダ ("mock" / "openrouter" / "anthropic" / "ollama"。未指定なら dry-run でプロンプト表示)
        #[arg(long)]
        provider: Option<String>,
        /// モデル (openrouter/anthropic 用。未指定なら ai.toml の model、それも無ければエラー)
        #[arg(long)]
        model: Option<String>,
        /// 提案を corrections.toml にマージして保存する (プロバイダ指定時のみ有効)
        #[arg(long)]
        apply: bool,
        /// 過去の dreaming 実行履歴を表示して終了する (他の引数は無視)
        #[arg(long)]
        history: bool,
    },
    /// BYOK 設定: API キーを Keychain に保存/確認/削除する
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// ユーザー辞書 (単語登録) を編集する。IME の user_dict.json に直接書く。
    Dict {
        #[command(subcommand)]
        action: DictAction,
    },
    /// プロバイダのモデル一覧を実 API から取得して表示する (設定画面のモデル選択用)。
    Models {
        /// プロバイダ ("anthropic" / "openrouter" / "ollama")
        provider: String,
        /// ベース URL を上書き (ollama/openrouter)。指定時は ai.toml より優先。
        /// 設定窓の「Ollama ベースURL」欄を保存前でも接続確認するために使う。
        #[arg(long)]
        base_url: Option<String>,
    },
    /// AI (dreaming) に短い ping を送り、選んだモデルで実際に応答が返るか確認する
    /// (設定画面の「AI接続テスト」用)。モデル取得と違い本当に推論できるかまで見る。
    AiTest {
        /// プロバイダ ("anthropic" / "openrouter" / "ollama"; 省略時は ai.toml)
        #[arg(long)]
        provider: Option<String>,
        /// モデル (省略時は ai.toml の model)
        #[arg(long)]
        model: Option<String>,
        /// ベース URL を上書き (ollama/openrouter)。指定時は ai.toml より優先。
        #[arg(long)]
        base_url: Option<String>,
    },
    /// アップデート確認 (GitHub Releases)。--apply で .app を置換・再起動 (macOS)。
    ///
    /// 終了コード: 0=最新 / 10=更新あり / それ以外=エラー (GUI が分岐に使う)。
    Update {
        /// 更新がある場合、.app をダウンロードして置換・再起動する (macOS のみ)。
        #[arg(long)]
        apply: bool,
    },
    /// AI 呼び出しログ (BYOK dreaming の送信/応答/トークン/コスト) を表示する
    AiLog {
        /// 直近 N 件だけ表示
        #[arg(short = 'n', long, default_value = "10")]
        count: usize,
        /// prompt/response の全文も表示する
        #[arg(long)]
        full: bool,
    },
}

#[derive(Subcommand)]
enum DictAction {
    /// 単語を登録する (例: `nuko dict add わたし 和多志`)。多文字語も一発で登録可。
    Add {
        /// 読み (かな)
        reading: String,
        /// 表層 (変換後の語)
        surface: String,
    },
    /// 登録語を削除する
    Remove {
        /// 読み (かな)
        reading: String,
        /// 表層 (変換後の語)
        surface: String,
    },
    /// 登録語を一覧表示する
    List,
}

#[derive(Subcommand)]
// 全 variant が "Key" 接尾なのは意図的 (すべて API キー操作)。CLI 名 set-key 等を保つ。
#[allow(clippy::enum_variant_names)]
enum ConfigAction {
    /// API キーを Keychain に保存する (値は標準入力から読む。例: `echo $KEY | nuko config set-key anthropic`)
    SetKey {
        /// プロバイダ: anthropic / openrouter
        provider: String,
    },
    /// 保存済みキーの有無を表示する (値は伏せる)
    ShowKey {
        /// プロバイダ: anthropic / openrouter
        provider: String,
    },
    /// 保存済みキーを削除する
    DeleteKey {
        /// プロバイダ: anthropic / openrouter
        provider: String,
    },
}

#[derive(Subcommand)]
enum LearnAction {
    /// 学習状況を表示 (デフォルト)
    Show,
    /// 観察ログをオプトイン ON にする (以後、確定を記録)
    On,
    /// 観察ログを OFF にする (以後、記録しない)
    Off,
    /// 観察ログから訂正選好を今すぐ再学習する
    Relearn {
        /// 選好として採用する最小観察回数
        #[arg(long, default_value = "2")]
        min_seen: u32,
    },
    /// 学習データ (観察ログ + 訂正選好) を削除する
    Clear,
    /// 特定の読みの学習を忘れる (誤学習の取消。観察ログからも除去して再学習で戻さない)
    Forget {
        /// 忘れる読み (かな)。例: いって
        reading: String,
        /// この表層に限定して忘れる (省略時はその読みの全学習)
        #[arg(long)]
        surface: Option<String>,
    },
    /// 特定の読み＋表層を降格する (暴走した追い越しブーストを除去して頻度ベースへ戻す)。
    ///
    /// 間違って確定し続けて膨張した表層 (500k〜800k) を下げ、打ち直し訂正が勝つようにする。
    /// count (使用実績) は保持。名指しした (読み, 表層) だけ下げるので他の変換は不変。
    Demote {
        /// 降格する読み (かな)。例: よう
        reading: String,
        /// 降格する表層。例: 用
        surface: String,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    // ログ設定
    let filter = if cli.verbose {
        EnvFilter::new("debug")
    } else {
        EnvFilter::new("info")
    };
    tracing_subscriber::fmt().with_env_filter(filter).init();

    match cli.command {
        Commands::Convert {
            reading,
            count,
            libakaza,
            personal,
            explain,
            live,
        } => cmd_convert(&reading, count, libakaza, personal, explain, live),
        Commands::Eval {
            file,
            libakaza,
            personal,
            show_misses,
            segment,
            phrase,
            typo,
            lowquality,
        } => {
            if segment {
                let path = file.unwrap_or_else(|| PathBuf::from("eval/golden_seg.tsv"));
                cmd_eval_segment(&path, libakaza, personal, show_misses)
            } else if phrase {
                let path = file.unwrap_or_else(|| PathBuf::from("eval/context.tsv"));
                cmd_eval_phrase(&path, libakaza, personal, show_misses)
            } else if typo {
                let path = file.unwrap_or_else(|| PathBuf::from("eval/typo.tsv"));
                cmd_eval_typo(&path, libakaza, personal, show_misses)
            } else if lowquality {
                let path = file.unwrap_or_else(|| PathBuf::from("eval/lowquality.tsv"));
                cmd_eval_lowquality(&path, libakaza, personal, show_misses)
            } else {
                let path = file.unwrap_or_else(|| PathBuf::from("eval/golden.tsv"));
                cmd_eval(&path, libakaza, personal, show_misses)
            }
        }
        Commands::Romaji { input } => cmd_romaji(&input),
        Commands::Predict { prefix, count } => cmd_predict(&prefix, count),
        Commands::DictInfo => cmd_dict_info(),
        Commands::Info => cmd_info(),
        Commands::Learn { action } => cmd_learn(action),
        Commands::Dream {
            max_readings,
            provider,
            model,
            apply,
            history,
        } => cmd_dream(
            max_readings,
            provider.as_deref(),
            model.as_deref(),
            apply,
            history,
        ),
        Commands::Config { action } => cmd_config(action),
        Commands::Models { provider, base_url } => cmd_models(&provider, base_url.as_deref()),
        Commands::AiTest {
            provider,
            model,
            base_url,
        } => cmd_ai_test(provider.as_deref(), model.as_deref(), base_url.as_deref()),
        Commands::Update { apply } => cmd_update(apply),
        Commands::Dict { action } => cmd_dict(action),
        Commands::AiLog { count, full } => cmd_ai_log(count, full),
    }
}

fn cmd_convert(
    reading: &str,
    count: usize,
    use_libakaza: bool,
    personal: bool,
    explain: bool,
    live: bool,
) -> Result<()> {
    println!("{}", "ぬこIME 変換テスト".cyan().bold());
    println!("読み: {}", reading.yellow());
    let backend = if use_libakaza {
        "libakaza"
    } else {
        "静的辞書のみ"
    };
    let personal_note = if personal {
        " + 個人学習"
    } else {
        " (個人学習なし)"
    };
    println!(
        "バックエンド: {}{}",
        backend.dimmed(),
        personal_note.dimmed()
    );
    println!();

    let engine = build_convert_engine(use_libakaza, personal)?;
    let context = nuko_core::conversion::ConversionContext::new();

    // --live: 打鍵中に inline 表示される「確定前ベストゲス」(#229) を表示して終了。
    if live {
        let guess = engine.live_convert(reading, &context);
        println!("ライブ変換 (確定前の推測表示): {}", guess.green().bold());
        return Ok(());
    }

    // --explain 用: 個人学習 (Layer 0) の実 count を learning.json から読み、候補へ注釈する。
    // engine の内部スコアを分解せず「実データの回数」を直接見せる (推測でなく実値)。
    let counts = if explain && personal {
        app_support_dir()
            .map(|d| load_learning_counts(&d.join("learning.json")))
            .unwrap_or_default()
    } else {
        std::collections::HashMap::new()
    };

    // 文節区切りの診断 (libakaza 有効時のみ)。「お願い→の願い」のような区切りミスは
    // flat 候補より segmented を見た方が原因が分かる。--explain で候補ごとの内訳も出す。
    print_segmented_diagnostic(&engine, reading, explain, &counts);

    let candidates = engine.convert(reading, &context)?;
    println!("{}:", "変換候補 (flat)".green());
    for (i, candidate) in candidates.iter().take(count).enumerate() {
        let num = format!("{}.", i + 1);
        if explain {
            println!(
                "  {} {} {} {}",
                num.dimmed(),
                candidate.surface.white().bold(),
                format!("({})", candidate.reading).dimmed(),
                explain_annotation(candidate, &counts)
            );
        } else {
            println!(
                "  {} {} {}",
                num.dimmed(),
                candidate.surface.white().bold(),
                format!("({})", candidate.reading).dimmed()
            );
        }
    }

    if candidates.len() > count {
        println!("  {} 他 {} 件", "...".dimmed(), candidates.len() - count);
    }

    Ok(())
}

/// 変換精度ベンチ: Golden Set (`reading<TAB>expected`) で Top-1/Top-3/Top-5/MRR/Purity@5 を測る。
///
/// 「数千件のロングテール」を whack-a-mole でなく計測で相手にする土台 (Gemini レビュー C 軸)。
/// 集計ロジックは `nuko_core::eval` の純粋関数 (CI でテスト済み)。ここは I/O と変換呼び出しだけ。
/// libakaza 未指定だと静的辞書のみで低く出る (実機相当の数値は `--libakaza` + モデル必須)。
fn cmd_eval(file: &Path, use_libakaza: bool, personal: bool, show_misses: bool) -> Result<()> {
    use nuko_core::eval::{CaseResult, EvalSummary};

    let text = std::fs::read_to_string(file)
        .map_err(|e| anyhow::anyhow!("Golden Set を読めません {}: {e}", file.display()))?;
    let engine = build_convert_engine(use_libakaza, personal)?;
    let context = nuko_core::conversion::ConversionContext::new();

    let mut summary = EvalSummary::new();
    let mut misses: Vec<CaseResult> = Vec::new();

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((reading, expected)) = line.split_once('\t') else {
            eprintln!("{} 区切り(TAB)が無い行をスキップ: {line}", "⚠".yellow());
            continue;
        };
        let (reading, expected) = (reading.trim(), expected.trim());
        let candidates = engine.convert(reading, &context)?;
        let surfaces: Vec<String> = candidates.iter().map(|c| c.surface.clone()).collect();
        let case = CaseResult::evaluate(reading, expected, &surfaces);
        if !case.in_top(1) {
            misses.push(case.clone());
        }
        summary.add(&case);
    }

    let backend = if use_libakaza {
        "libakaza"
    } else {
        "静的辞書のみ"
    };
    let personal_note = if personal { " + 個人学習" } else { "" };
    println!("{}", "=== 変換精度ベンチ ===".cyan().bold());
    println!("Golden Set : {} ({} 件)", file.display(), summary.total);
    println!("バックエンド: {backend}{personal_note}");
    println!();
    println!(
        "  Top-1     : {:>6.2}%  ({}/{})",
        summary.top1_rate() * 100.0,
        summary.top1,
        summary.total
    );
    println!(
        "  Top-3     : {:>6.2}%  ({}/{})",
        summary.top3_rate() * 100.0,
        summary.top3,
        summary.total
    );
    println!(
        "  Top-5     : {:>6.2}%  ({}/{})",
        summary.top5_rate() * 100.0,
        summary.top5,
        summary.total
    );
    println!("  MRR       : {:>6.3}", summary.mrr());
    println!(
        "  Purity@5  : {:>6.2}%  (上位5に実在語が占める平均割合)",
        summary.mean_purity_at5() * 100.0
    );

    if show_misses && !misses.is_empty() {
        println!();
        println!(
            "{}",
            format!("=== Top-1 を外した {} 件 ===", misses.len())
                .yellow()
                .bold()
        );
        for m in &misses {
            let rank = m
                .rank
                .map_or_else(|| "圏外".to_string(), |r| format!("{r}位"));
            println!(
                "  {} → 期待 {} ({})  実際: {}",
                m.reading.dimmed(),
                m.expected.white().bold(),
                rank,
                m.top.join(" / ").dimmed()
            );
        }
    }
    Ok(())
}

/// 低品質分割ベンチ (#232): `reading<TAB>junk[<TAB>clean]` の Golden Set で「ジャンク分割が
/// 上位に混ざる率」を測る。表層 Golden の逆向き計器＝junk が上位に**出てはいけない**。
/// 実機のジャンクは libakaza 由来なので `--libakaza` 必須。flat `convert` の Top-N で判定する
/// (調査 claudedocs/2026-12-13-issue232-low-quality-splits.md)。集計は `nuko_core::eval` の
/// 純粋関数 (CI テスト済)。ここは I/O と変換呼び出しだけ。
fn cmd_eval_lowquality(
    file: &Path,
    use_libakaza: bool,
    personal: bool,
    show_misses: bool,
) -> Result<()> {
    use nuko_core::eval::{LowQualityCaseResult, LowQualitySummary};

    if !use_libakaza {
        anyhow::bail!(
            "低品質分割ベンチは実機相当の変換 (libakaza) を測るものです。`--libakaza` を付けてください"
        );
    }

    let text = std::fs::read_to_string(file).map_err(|e| {
        anyhow::anyhow!("低品質分割 Golden Set を読めません {}: {e}", file.display())
    })?;
    let engine = build_convert_engine(use_libakaza, personal)?;
    let context = nuko_core::conversion::ConversionContext::new();

    let mut summary = LowQualitySummary::new();
    let mut hits: Vec<LowQualityCaseResult> = Vec::new();

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // reading <TAB> junk [<TAB> clean]
        let mut cols = line.split('\t').map(str::trim);
        let (Some(reading), Some(junk)) = (cols.next(), cols.next()) else {
            eprintln!("{} 区切り(TAB)が無い行をスキップ: {line}", "⚠".yellow());
            continue;
        };
        let clean = cols.next().filter(|s| !s.is_empty());
        let candidates = engine.convert(reading, &context)?;
        let surfaces: Vec<String> = candidates.iter().map(|c| c.surface.clone()).collect();
        let case = LowQualityCaseResult::evaluate(reading, junk, clean, &surfaces);
        if case.junk_in_top(5) {
            hits.push(case.clone());
        }
        summary.add(&case);
    }

    let personal_note = if personal { " + 個人学習" } else { "" };
    println!(
        "{}",
        "=== 低品質分割ベンチ (#232・低いほど良い) ==="
            .cyan()
            .bold()
    );
    println!("Golden Set : {} ({} 件)", file.display(), summary.total);
    println!("バックエンド: libakaza{personal_note}  (flat convert の Top-N で junk の順位を判定)");
    println!();
    println!(
        "  junk Top-1 混入 : {:>6.2}%  ({}/{})  ← ジャンクが 1 位",
        summary.junk_top1_rate() * 100.0,
        summary.junk_top1,
        summary.total
    );
    println!(
        "  junk Top-3 混入 : {:>6.2}%  ({}/{})",
        summary.junk_top3_rate() * 100.0,
        summary.junk_top3,
        summary.total
    );
    println!(
        "  junk Top-5 混入 : {:>6.2}%  ({}/{})",
        summary.junk_top5_rate() * 100.0,
        summary.junk_top5,
        summary.total
    );
    if summary.with_clean > 0 {
        println!(
            "  ゴミが正解語より上: {:>6.2}%  ({}/{})  ← #232 の実害",
            summary.junk_above_clean_rate() * 100.0,
            summary.junk_above_clean,
            summary.with_clean
        );
    }

    if show_misses && !hits.is_empty() {
        println!();
        println!(
            "{}",
            format!("=== junk が Top-5 に混入した {} 件 ===", hits.len())
                .yellow()
                .bold()
        );
        for m in &hits {
            let jrank = m
                .junk_rank
                .map_or_else(|| "圏外".to_string(), |r| format!("{r}位"));
            let crank = m.clean.as_ref().map(|c| {
                let r = m
                    .clean_rank
                    .map_or_else(|| "圏外".to_string(), |r| format!("{r}位"));
                format!("  正解 {} ({})", c.white().bold(), r)
            });
            println!(
                "  {} → ジャンク {} ({}){}  実際: {}",
                m.reading.dimmed(),
                m.junk.red(),
                jrank,
                crank.unwrap_or_default(),
                m.top.join(" / ").dimmed()
            );
        }
    }
    Ok(())
}

/// 文節境界ベンチ: 境界注記 Golden Set (`reading<TAB>seg1|seg2|...`) で 境界 P/R/F1 と
/// 文完全一致率 を測る。表層 Top-1 とは別軸で「どこで切るか」の精度を見る。
///
/// 予測区切りは `engine.convert_segmented(reading)` (実機と同じ libakaza 文節分割) から取る。
/// 集計は `nuko_core::eval` の純粋関数 (CI でテスト済み)。ここは I/O と変換呼び出しだけ。
#[cfg(feature = "akaza")]
fn cmd_eval_segment(
    file: &Path,
    use_libakaza: bool,
    personal: bool,
    show_misses: bool,
) -> Result<()> {
    use nuko_core::eval::{split_gold_segments, SegCaseResult, SegEvalSummary};

    if !use_libakaza {
        anyhow::bail!(
            "文節境界ベンチは実機の文節分割 (libakaza) を測るものです。`--libakaza` を付けてください\n\
             (静的辞書のみでは convert_segmented が区切りを返しません)"
        );
    }

    let text = std::fs::read_to_string(file)
        .map_err(|e| anyhow::anyhow!("境界 Golden Set を読めません {}: {e}", file.display()))?;
    let engine = build_convert_engine(use_libakaza, personal)?;

    let mut summary = SegEvalSummary::new();
    let mut misses: Vec<SegCaseResult> = Vec::new();

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((reading, gold_spec)) = line.split_once('\t') else {
            eprintln!("{} 区切り(TAB)が無い行をスキップ: {line}", "⚠".yellow());
            continue;
        };
        let reading = reading.trim();
        let gold_segs = split_gold_segments(gold_spec);
        // 正解の文節を連結すると読みに一致するか検証 (注記ミスを弾く)。
        let gold_concat: String = gold_segs.concat();
        if gold_concat != reading {
            eprintln!(
                "{} 正解区切りの連結 '{gold_concat}' が読み '{reading}' と一致しない行をスキップ",
                "⚠".yellow()
            );
            continue;
        }

        let pred_segs: Vec<String> = match engine.convert_segmented(reading)? {
            Some(seg) => seg.segments.iter().map(|s| s.reading.clone()).collect(),
            None => Vec::new(), // 区切りが取れない = 1 文節扱い (境界なし)
        };

        let case = SegCaseResult::evaluate(reading, &gold_segs, &pred_segs);
        if !case.exact {
            misses.push(case.clone());
        }
        summary.add(&case);
    }

    let personal_note = if personal { " + 個人学習" } else { "" };
    let (p, r, f1) = summary.micro_prf();
    println!("{}", "=== 文節境界ベンチ ===".cyan().bold());
    println!("境界 Golden Set: {} ({} 件)", file.display(), summary.total);
    println!("バックエンド   : libakaza{personal_note}");
    println!();
    println!(
        "  文完全一致   : {:>6.2}%  ({}/{})  (区切りが丸ごと正解)",
        summary.exact_rate() * 100.0,
        summary.exact,
        summary.total
    );
    println!("  境界 Precision: {:>6.2}%  (切った所の正しさ)", p * 100.0);
    println!(
        "  境界 Recall  : {:>6.2}%  (切るべき所を切れたか)",
        r * 100.0
    );
    println!("  境界 F1      : {:>6.2}%", f1 * 100.0);

    if show_misses && !misses.is_empty() {
        println!();
        println!(
            "{}",
            format!("=== 区切りを外した {} 件 ===", misses.len())
                .yellow()
                .bold()
        );
        for m in &misses {
            println!(
                "  {} → 正解 {}  予測 {}",
                m.reading.dimmed(),
                m.gold_segs.join("|").white().bold(),
                m.pred_segs.join("|").yellow(),
            );
        }
    }

    Ok(())
}

#[cfg(not(feature = "akaza"))]
fn cmd_eval_segment(
    _file: &Path,
    _use_libakaza: bool,
    _personal: bool,
    _show_misses: bool,
) -> Result<()> {
    anyhow::bail!(
        "文節境界ベンチは libakaza の文節分割が必要です。`--features akaza` でビルドしてください"
    )
}

/// 文脈 (句) ランキングベンチ: 実機経路 (`convert_segmented` の **連結 Top-1**) が期待表層に
/// 一致するかを測る。
///
/// なぜ別モードか: 既定の `cmd_eval` は `engine.convert()` (flat) で採点するが、flat は
/// **文全体 k-best Viterbi** の候補列を返す。一方 IME は `convert_segmented` を使い、各文節の
/// 既定 (最良) 候補を連結したものを最初に見せる。句ではこの 2 つが食い違う
/// (例 「していこう」: flat Top-1=して行こう / segmented 連結=して以降)。文脈ケースは
/// 実機が見せる segmented 連結で測らないと「実機で直ったか」を測れない。
///
/// 集計は `nuko_core::eval` の純粋関数 (CI でテスト済み) を Top-1 のみ使う。句の Top-k は
/// 文節ごとに選び直す実機 UX では一意に定まらないため出さない。ここは I/O と変換呼び出しだけ。
#[cfg(feature = "akaza")]
fn cmd_eval_phrase(
    file: &Path,
    use_libakaza: bool,
    personal: bool,
    show_misses: bool,
) -> Result<()> {
    use nuko_core::eval::{CaseResult, EvalSummary};

    if !use_libakaza {
        anyhow::bail!(
            "文脈 (句) ベンチは実機の文節変換 (libakaza) を測るものです。`--libakaza` を付けてください\n\
             (静的辞書のみでは convert_segmented が連結を返しません)"
        );
    }

    let text = std::fs::read_to_string(file)
        .map_err(|e| anyhow::anyhow!("文脈 Golden Set を読めません {}: {e}", file.display()))?;
    let engine = build_convert_engine(use_libakaza, personal)?;
    let context = nuko_core::conversion::ConversionContext::new();

    let mut summary = EvalSummary::new();
    let mut misses: Vec<CaseResult> = Vec::new();

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((reading, expected)) = line.split_once('\t') else {
            eprintln!("{} 区切り(TAB)が無い行をスキップ: {line}", "⚠".yellow());
            continue;
        };
        let (reading, expected) = (reading.trim(), expected.trim());
        // 実機経路: convert_segmented の各文節の既定(最良)候補を連結 = IME が最初に見せる表層。
        // 区切りが取れない (1 文節) ときは flat convert の Top-1 で代替する。
        let connected = match engine.convert_segmented(reading)? {
            Some(seg) => seg.current_surface(),
            None => engine
                .convert(reading, &context)?
                .iter()
                .next()
                .map_or_else(String::new, |c| c.surface.clone()),
        };
        let case = CaseResult::evaluate(reading, expected, &[connected]);
        if !case.in_top(1) {
            misses.push(case.clone());
        }
        summary.add(&case);
    }

    let personal_note = if personal { " + 個人学習" } else { "" };
    println!("{}", "=== 文脈 (句) ランキングベンチ ===".cyan().bold());
    println!("文脈 Golden Set: {} ({} 件)", file.display(), summary.total);
    println!("バックエンド   : libakaza{personal_note}  (実機経路 convert_segmented の連結 Top-1)");
    println!();
    println!(
        "  Top-1 (連結) : {:>6.2}%  ({}/{})  (IME が最初に見せる連結表層が期待と一致)",
        summary.top1_rate() * 100.0,
        summary.top1,
        summary.total
    );

    if show_misses && !misses.is_empty() {
        println!();
        println!(
            "{}",
            format!("=== Top-1 を外した {} 件 ===", misses.len())
                .yellow()
                .bold()
        );
        for m in &misses {
            println!(
                "  {} → 期待 {}  実際 {}",
                m.reading.dimmed(),
                m.expected.white().bold(),
                m.top.first().map_or("", String::as_str).yellow(),
            );
        }
    }

    Ok(())
}

#[cfg(not(feature = "akaza"))]
fn cmd_eval_phrase(
    _file: &Path,
    _use_libakaza: bool,
    _personal: bool,
    _show_misses: bool,
) -> Result<()> {
    anyhow::bail!(
        "文脈 (句) ベンチは libakaza の文節変換が必要です。`--features akaza` でビルドしてください"
    )
}

/// タイポ許容の「天井」を測る (ⓐ, 2026-12-11)。各タイポ読みの編集距離1近傍 (削除+隣接入替)
/// を変換し、期待表層が **いずれかの近傍の Top-1** に出れば recovery 成功。フォールバック限定
/// 補正でどれだけ救えるかの数値を出す (設計 claudedocs/2026-12-11-typo-tolerance-design.md)。
/// ここは I/O と変換呼び出しだけ。近傍生成は `nuko_core::input::edit1_neighbors` (CI テスト済)。
#[cfg(feature = "akaza")]
fn cmd_eval_typo(file: &Path, use_libakaza: bool, personal: bool, show_misses: bool) -> Result<()> {
    use nuko_core::input::edit1_neighbors;

    if !use_libakaza {
        anyhow::bail!(
            "タイポ許容ベンチは実機相当の変換 (libakaza) を測るものです。`--libakaza` を付けてください"
        );
    }

    let text = std::fs::read_to_string(file)
        .map_err(|e| anyhow::anyhow!("タイポ Golden Set を読めません {}: {e}", file.display()))?;
    let engine = build_convert_engine(use_libakaza, personal)?;
    let context = nuko_core::conversion::ConversionContext::new();

    // flat convert の Top-1 表層を返す小ヘルパ。
    let top1 = |reading: &str| -> Result<Option<String>> {
        Ok(engine
            .convert(reading, &context)?
            .into_iter()
            .next()
            .map(|c| c.surface))
    };

    let mut total = 0usize;
    let mut exact_ok = 0usize; // 完全一致でも期待が出る (補正不要)
    let mut recovered = 0usize; // exact では出ないが近傍で救える
    let mut missed: Vec<(String, String)> = Vec::new(); // (読み, 期待)

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((reading, expected)) = line.split_once('\t') else {
            eprintln!("{} 区切り(TAB)が無い行をスキップ: {line}", "⚠".yellow());
            continue;
        };
        let (reading, expected) = (reading.trim(), expected.trim());
        total += 1;

        if top1(reading)?.as_deref() == Some(expected) {
            exact_ok += 1;
            continue;
        }
        // フォールバック: 編集距離1近傍のどれかが Top-1 で期待を出すか。
        let mut hit = false;
        for nb in edit1_neighbors(reading) {
            if top1(&nb)?.as_deref() == Some(expected) {
                hit = true;
                break;
            }
        }
        if hit {
            recovered += 1;
        } else {
            missed.push((reading.to_string(), expected.to_string()));
        }
    }

    let need = total - exact_ok; // 補正が要る件数
    let recovery_rate = if need == 0 {
        0.0
    } else {
        recovered as f64 / need as f64
    };
    let personal_note = if personal { " + 個人学習" } else { "" };
    println!("{}", "=== タイポ許容ベンチ (ⓐ・天井) ===".cyan().bold());
    println!("タイポ Golden Set: {} ({} 件)", file.display(), total);
    println!("バックエンド     : libakaza{personal_note}  (近傍=削除+隣接入替・flat Top-1 判定)");
    println!();
    println!("  完全一致で既にOK : {exact_ok}/{total}  (補正不要・タイポでない/偶然一致)");
    println!(
        "  近傍で recovery  : {}/{}  ({:>6.2}%)  (exact 失敗のうち編集距離1で救えた割合)",
        recovered,
        need,
        recovery_rate * 100.0
    );
    println!("  取りこぼし       : {}/{}", missed.len(), need);

    if show_misses && !missed.is_empty() {
        println!();
        println!(
            "{}",
            format!("=== 近傍でも救えなかった {} 件 ===", missed.len())
                .yellow()
                .bold()
        );
        for (r, e) in &missed {
            println!("  {} → 期待 {}", r.dimmed(), e.white().bold());
        }
    }

    Ok(())
}

#[cfg(not(feature = "akaza"))]
fn cmd_eval_typo(
    _file: &Path,
    _use_libakaza: bool,
    _personal: bool,
    _show_misses: bool,
) -> Result<()> {
    anyhow::bail!("タイポ許容ベンチは libakaza が必要です。`--features akaza` でビルドしてください")
}

/// `learning.json` を読み、`(読み, 表層) -> count` のマップにする (--explain 用)。
/// 失敗時は空マップ (診断表示が count 無しになるだけ)。
fn load_learning_counts(
    path: &std::path::Path,
) -> std::collections::HashMap<(String, String), u32> {
    #[derive(serde::Deserialize)]
    struct Entry {
        surface: String,
        reading: String,
        #[serde(default)]
        count: u32,
    }
    let mut map = std::collections::HashMap::new();
    if let Ok(text) = std::fs::read_to_string(path) {
        if let Ok(entries) = serde_json::from_str::<Vec<Entry>>(&text) {
            for e in entries {
                map.insert((e.reading, e.surface), e.count);
            }
        }
    }
    map
}

/// `--explain` 用の 1 候補の内訳文字列: `score=... [source] 学習×N`。
///
/// source はどの層由来か (System=libakaza/静的, User=訂正/頻度注入, Learned=学習辞書)。
/// `counts` に (読み,表層) があれば個人学習 (Layer 0) の実 count を併記する。
fn explain_annotation(
    candidate: &nuko_core::conversion::Candidate,
    counts: &std::collections::HashMap<(String, String), u32>,
) -> String {
    use nuko_core::conversion::CandidateSource;
    let src = match candidate.source {
        CandidateSource::System => "libakaza/静的",
        CandidateSource::User => "個人(訂正/頻度)",
        CandidateSource::Learned => "学習辞書",
    };
    let learn = counts
        .get(&(candidate.reading.clone(), candidate.surface.clone()))
        .map(|c| format!(" 学習×{c}"))
        .unwrap_or_default();
    format!("score={} [{}]{}", candidate.score, src, learn)
        .dimmed()
        .to_string()
}

/// 変換エンジンを構築する。`use_libakaza` 時は実機と同じ libakaza バックエンドを
/// ロードする (要 `--features akaza`)。モデルディレクトリは実機と同じ既定パス
/// (`$HOME/Library/Application Support/nuko-ime/akaza-model`、環境変数
/// `NUKO_AKAZA_MODEL_DIR` で上書き可)。
fn build_convert_engine(use_libakaza: bool, personal: bool) -> Result<ConversionEngine> {
    let mut engine = if use_libakaza {
        #[cfg(feature = "akaza")]
        {
            let dir = akaza_model_dir();
            eprintln!("(libakaza モデル: {})", dir.display());
            ConversionEngine::with_libakaza(dir)?
        }
        #[cfg(not(feature = "akaza"))]
        {
            anyhow::bail!(
                "--libakaza は akaza feature 付きビルドが必要です。例:\n  \
                 cargo run --bin nuko --features akaza -- convert --libakaza '{}'",
                "おねがいします"
            )
        }
    } else {
        ConversionEngine::new()?
    };

    if personal {
        load_personal_learning(&mut engine);
    }
    Ok(engine)
}

/// 実機と同じ個人学習を engine に載せる (`nuko-macos` の state.rs setup と同等)。
/// 学習由来の誤変換 (例: 常用語が壊れる) を再現・切り分けるための診断用。
fn load_personal_learning(engine: &mut ConversionEngine) {
    let Some(dir) = app_support_dir() else {
        eprintln!("(個人学習ディレクトリが見つからないため、個人学習なしで継続)");
        return;
    };
    // Layer 2: 訂正選好
    let corrections = CorrectionStore::load(dir.join("corrections.toml")).unwrap_or_default();
    eprintln!("(corrections: {} 件)", corrections.len());
    engine.set_corrections(corrections);
    // 文節の切り方
    let segs = nuko_core::learning::SegmentationStore::load(dir.join("segmentations.toml"))
        .unwrap_or_default();
    eprintln!("(segmentations: {} 件)", segs.len());
    engine.set_segmentations(segs);
    // Layer 0: 頻度学習
    if let Err(e) = engine.set_learning_path(dir.join("learning.json")) {
        eprintln!("(learning.json load 失敗: {e})");
    }
    // 単語登録
    if let Err(e) = engine
        .dictionary_mut()
        .load_user_dictionary(dir.join("user_dict.json"))
    {
        eprintln!("(user_dict.json load 失敗: {e})");
    }
    // 日付/時刻フォーマット選好
    if let Err(e) = engine.load_date_formats(dir.join("date_format.json")) {
        eprintln!("(date_format.json load 失敗: {e})");
    }
    // 手動スコア調整 (#228, ⌥←→)
    if let Err(e) = engine.load_manual_scores(dir.join("manual_score.json")) {
        eprintln!("(manual_score.json load 失敗: {e})");
    }
    // 文脈つき候補学習 (#228/A, 直前文節で候補を選好)
    if let Err(e) = engine.load_context_freq(dir.join("context_freq.json")) {
        eprintln!("(context_freq.json load 失敗: {e})");
    } else {
        eprintln!("(context_freq: {} 件)", engine.context_freq().len());
    }
}

/// 個人学習データの標準ディレクトリ (`$HOME/Library/Application Support/nuko-ime`)。
fn app_support_dir() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("nuko-ime"),
    )
}

/// libakaza の既定モデルディレクトリ (実機 `nuko-macos` と同じ解決順)。
#[cfg(feature = "akaza")]
fn akaza_model_dir() -> PathBuf {
    if let Ok(override_path) = std::env::var("NUKO_AKAZA_MODEL_DIR") {
        return PathBuf::from(override_path);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("nuko-ime")
        .join("akaza-model")
}

/// 文節区切りの診断を表示する (libakaza 有効時のみ中身が出る)。
///
/// `explain` 時は各文節の上位候補について score / source / 個人学習 count の内訳を出す
/// (「なぜこの文節がこの表層になるのか」を可視化。例: 読みキーが `よう` に割れて 用 が勝つ)。
#[cfg(feature = "akaza")]
fn print_segmented_diagnostic(
    engine: &ConversionEngine,
    reading: &str,
    explain: bool,
    counts: &std::collections::HashMap<(String, String), u32>,
) {
    match engine.convert_segmented(reading) {
        Ok(Some(seg)) => {
            println!("{}:", "文節区切り (libakaza)".green());
            for (i, s) in seg.segments.iter().enumerate() {
                let head = s.current().map(|c| c.surface.as_str()).unwrap_or("");
                println!("  [{i}] {} ({})", head.white().bold(), s.reading.dimmed(),);
                if explain {
                    // 文節内の候補を score 降順で内訳表示 (実際の順位決定が見える)。
                    for c in s.candidates.iter().take(6) {
                        println!(
                            "        {} {}",
                            c.surface.white(),
                            explain_annotation(c, counts)
                        );
                    }
                } else {
                    let top: Vec<String> = s
                        .candidates
                        .iter()
                        .take(5)
                        .map(|c| c.surface.clone())
                        .collect();
                    println!("        → {}", top.join(" / ").dimmed());
                }
            }
            println!("  連結: {}", seg.current_surface().white().bold());
            println!();
        }
        Ok(None) => {}
        Err(e) => println!("  (文節区切り取得エラー: {e})"),
    }
}

#[cfg(not(feature = "akaza"))]
fn print_segmented_diagnostic(
    _engine: &ConversionEngine,
    _reading: &str,
    _explain: bool,
    _counts: &std::collections::HashMap<(String, String), u32>,
) {
}

fn cmd_romaji(input: &str) -> Result<()> {
    println!("{}", "ぬこIME ローマ字変換".cyan().bold());
    println!("入力: {}", input.yellow());
    println!();

    let mut converter = RomajiConverter::new();
    let result = converter.convert(input)?;

    println!("結果: {}", result.green().bold());

    Ok(())
}

fn cmd_predict(prefix: &str, count: usize) -> Result<()> {
    println!("{}", "ぬこIME 予測変換".cyan().bold());
    println!("入力: {}", prefix.yellow());
    println!();

    let mut engine = ConversionEngine::new()?;
    // フレーズ予測 (#187) は常時ON。`phrases.json` があれば load して前方一致で候補へ。
    if let Some(dir) = app_support_dir() {
        let path = dir.join("phrases.json");
        match engine.load_phrases(&path) {
            Ok(()) => eprintln!("(phrases: {} 件)", engine.phrases().len()),
            Err(e) => eprintln!("(phrases.json load 失敗: {e})"),
        }
    }
    let predictions = engine.predict(prefix, count)?;

    if predictions.is_empty() {
        println!("{}", "候補が見つかりませんでした".dimmed());
        return Ok(());
    }

    println!("{}:", "予測候補".green());
    for (i, (reading, candidate)) in predictions.iter().enumerate() {
        let num = format!("{}.", i + 1);
        println!(
            "  {} {} {} {}",
            num.dimmed(),
            candidate.surface.white().bold(),
            format!("[{reading}]").yellow(),
            candidate.pos.as_deref().unwrap_or("-").dimmed()
        );
    }

    Ok(())
}

fn cmd_dict_info() -> Result<()> {
    println!("{}", "ぬこIME 辞書情報".cyan().bold());
    println!();

    let engine = ConversionEngine::new()?;
    let dict = engine.dictionary();

    println!("{}:", "システム辞書".green());
    println!("  種類: IPADIC (デモ版)");
    println!();

    println!("{}:", "ユーザー辞書".green());
    println!("  エントリ数: {}", dict.user_dictionary().len());

    Ok(())
}

fn cmd_info() -> Result<()> {
    println!("{}", "ぬこIME".cyan().bold());
    println!("日本人の、日本人による、日本人のためのIME");
    println!();

    println!("{}:", "バージョン情報".green());
    println!("  nuko-core: {}", nuko_core::VERSION);
    println!("  nuko-platform: {}", nuko_platform::VERSION);
    println!();

    println!("{}:", "ビルド情報".green());
    println!("  Rust Edition: 2021");
    println!("  Target: {}", std::env::consts::ARCH);
    println!("  OS: {}", std::env::consts::OS);
    println!();

    println!("{}:", "ライセンス".green());
    println!("  Apache-2.0 OR MIT");
    println!();

    println!("{}:", "リンク".green());
    println!("  GitHub: https://github.com/your-org/nuko-ime");

    Ok(())
}

/// 学習データの保存ディレクトリ (macOS: ~/Library/Application Support/nuko-ime)。
///
/// nuko-macos の state.rs と同じ場所を指す。CLI からも同じファイルを読み書きする。
fn nuko_data_dir() -> Result<PathBuf> {
    let home = std::env::var("HOME").map_err(|_| anyhow::anyhow!("HOME が取得できません"))?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("nuko-ime"))
}

fn cmd_learn(action: Option<LearnAction>) -> Result<()> {
    let dir = nuko_data_dir()?;
    match action.unwrap_or(LearnAction::Show) {
        LearnAction::Show => learn_show(&dir),
        LearnAction::On => learn_toggle(&dir, true),
        LearnAction::Off => learn_toggle(&dir, false),
        LearnAction::Relearn { min_seen } => learn_relearn(&dir, min_seen),
        LearnAction::Clear => learn_clear(&dir),
        LearnAction::Forget { reading, surface } => {
            learn_forget(&dir, &reading, surface.as_deref())
        }
        LearnAction::Demote { reading, surface } => learn_demote(&dir, &reading, &surface),
    }
}

/// 訂正選好 (Layer2) 側の忘却コア。観察ログ+打ち直しから該当を除去し corrections を
/// 再構築する。戻り値 `(観察除去数, 打ち直し除去数, 再構築後の選好件数)`。表示はしない。
/// `learn_forget` と `learn_demote` で共用。
fn forget_corrections_core(
    dir: &Path,
    reading: &str,
    surface: Option<&str>,
) -> Result<(usize, usize, usize, usize)> {
    use nuko_core::learning::filter_out_reading;

    let obs = ObservationLog::new(true, dir.join("observations.jsonl"));
    let events = obs.read_all()?;
    let before = events.len();

    // 読み一致 (surface 指定時はさらに表層/訂正後一致) を除去 (GUI と共用の純粋関数)。
    let kept = filter_out_reading(&events, reading, surface);
    let obs_removed = before - kept.len();

    // 打ち直しストア (retype.json, 常時ON) からも忘れる (opt-in OFF ユーザーの打ち直しは
    // ここにしか無い)。IME 本体の設定窓「この学習を忘れる」と同じ挙動。
    let mut retype = RetypeStore::load(dir.join("retype.json"))?;
    let retype_removed = retype.forget(reading, surface);
    if retype_removed > 0 {
        retype.save(dir.join("retype.json"))?;
    }

    // 手動スコア調整 (manual_score.json, ⌥←→ #228) からも忘れる (設定窓と parity)。
    let mut manual = nuko_core::learning::ManualScoreStore::load(dir.join("manual_score.json"))?;
    let manual_removed = manual.forget(reading, surface);
    if manual_removed > 0 {
        manual.save(dir.join("manual_score.json"))?;
    }

    // 観察ログを書き直し (削れた時だけ) → 残った観察 ∪ 残った打ち直し から再抽出・保存 (durable)。
    if obs_removed > 0 {
        obs.rewrite(&kept)?;
    }
    let mut all = kept;
    all.extend(retype.as_correction_events());
    let store = extract_corrections(&all, 2);
    store.save(dir.join("corrections.toml"))?;

    Ok((obs_removed, retype_removed, manual_removed, store.len()))
}

/// 特定の読みの学習を忘れる。観察ログから該当イベントを除去して書き直し、
/// 訂正選好を再抽出する (= 再学習しても戻らない、durable な忘却)。
fn learn_forget(dir: &Path, reading: &str, surface: Option<&str>) -> Result<()> {
    let (obs_removed, retype_removed, manual_removed, store_len) =
        forget_corrections_core(dir, reading, surface)?;

    if obs_removed + retype_removed + manual_removed == 0 {
        println!(
            "{} 読み「{}」{}の学習は見つかりませんでした。",
            "…".dimmed(),
            reading.yellow(),
            surface.map(|s| format!("→「{s}」")).unwrap_or_default()
        );
        return Ok(());
    }

    println!(
        "{} 読み「{}」{}の学習を忘れました (観察 {} 件・打ち直し {} 件・手動調整 {} 件除去、選好 {} 件に再構築)。",
        "✅".green(),
        reading.yellow(),
        surface.map(|s| format!("→「{s}」")).unwrap_or_default(),
        obs_removed.to_string().yellow(),
        retype_removed.to_string().yellow(),
        manual_removed.to_string().yellow(),
        store_len.to_string().yellow()
    );
    println!(
        "  {} NukoIME を再起動すると反映されます (入力ソースを切替→戻す)。",
        "注:".dimmed()
    );
    Ok(())
}

/// 特定の読み＋表層を**降格**する (両レイヤー: 頻度ブースト除去＋その表層の訂正を忘れる)。
///
/// 実機データは Layer0 (頻度の追い越しブースト) と Layer2 (訂正選好) の**両方**で膨張する
/// ため、片方だけでは下がりきらない (用 は boost 除去後も訂正 ~302000 が残り 504090 だった)。
/// そこで (1) `learning.json` の boost を 0 に戻し (count は保持)、(2) その (読み,表層) の
/// 訂正・観察・打ち直しを忘れる。名指しした表層だけ下げるので他の変換は不変。
fn learn_demote(dir: &Path, reading: &str, surface: &str) -> Result<()> {
    // (1) Layer0: 頻度の追い越しブーストを除去。
    let path = dir.join("learning.json");
    let mut learning = nuko_core::learning::LearningManager::load(&path)?;
    let boost_removed = learning.demote(reading, surface);
    if boost_removed {
        learning.save()?;
    }

    // (2) Layer2: その表層の訂正・観察・打ち直し・手動調整を忘れる (再学習でも戻らない)。
    let (obs_removed, retype_removed, manual_removed, store_len) =
        forget_corrections_core(dir, reading, Some(surface))?;

    if !boost_removed && obs_removed + retype_removed + manual_removed == 0 {
        println!(
            "{} 「{}」→「{}」は学習に無いか、既に降格済みでした (変更なし)。",
            "…".dimmed(),
            reading.yellow(),
            surface.yellow()
        );
        return Ok(());
    }

    println!(
        "{} 「{}」→「{}」を降格しました (頻度ブースト{}・訂正観察 {} 件・打ち直し {} 件・手動調整 {} 件を除去、使用回数は保持、選好 {} 件)。",
        "✅".green(),
        reading.yellow(),
        surface.yellow(),
        if boost_removed { "除去" } else { "なし" },
        obs_removed.to_string().yellow(),
        retype_removed.to_string().yellow(),
        manual_removed.to_string().yellow(),
        store_len.to_string().yellow()
    );
    println!(
        "  {} NukoIME を再起動すると反映されます (入力ソースを切替→戻す)。",
        "注:".dimmed()
    );
    Ok(())
}

/// Layer 3: AI dreaming。観察を要約してプロンプトを組み立て、
/// プロバイダ未指定なら dry-run で表示、指定なら推論→提案マージ。
/// provider 名を正規化・検証する (`claude` は `anthropic` に寄せる)。
fn normalize_provider(p: &str) -> Result<String> {
    match p.to_lowercase().as_str() {
        "anthropic" | "claude" => Ok("anthropic".to_string()),
        "openrouter" => Ok("openrouter".to_string()),
        "ollama" => Ok("ollama".to_string()),
        other => anyhow::bail!("未知のプロバイダ: {other} (anthropic / openrouter / ollama)"),
    }
}

/// API キーを環境変数 → Keychain の順で解決する。
fn resolve_key(env_var: &str, provider: &str) -> Option<String> {
    if let Ok(k) = std::env::var(env_var) {
        if !k.is_empty() {
            return Some(k);
        }
    }
    nuko_platform::secret::get_api_key(provider).ok().flatten()
}

/// キーを伏せ字にする (先頭8 + 末尾4 のみ表示)。
///
/// 先頭 8 文字で `sk-ant-a` / `sk-or-v1` の違いが読め、どのプロバイダの鍵か判別しやすい。
fn mask_key(k: &str) -> String {
    let n = k.chars().count();
    if n <= 12 {
        return "*".repeat(n);
    }
    let head: String = k.chars().take(8).collect();
    let tail: String = k.chars().skip(n - 4).collect();
    format!("{head}…{tail} ({n}文字)")
}

/// `nuko ai-log`: AI 呼び出しログ (BYOK dreaming の送信/応答/トークン/コスト) を表示する。
fn cmd_ai_log(count: usize, full: bool) -> Result<()> {
    let all = nuko_core::ai_log::read_all();
    if all.is_empty() {
        println!("AI ログはまだありません（BYOK dreaming を実行すると記録されます）。");
        return Ok(());
    }
    let total_cost: f64 = all.iter().map(|e| e.cost_usd).sum();
    let total_in: u64 = all.iter().map(|e| e.input_tokens).sum();
    let total_out: u64 = all.iter().map(|e| e.output_tokens).sum();
    println!("{}", "ぬこIME AI ログ".cyan().bold());
    println!(
        "累計 {} 回 / 入力 {} tok / 出力 {} tok / 概算 ${:.4}",
        all.len().to_string().yellow(),
        total_in,
        total_out,
        total_cost
    );
    println!();
    for e in all.iter().rev().take(count) {
        let model = e.resolved_model.as_deref().unwrap_or(e.model.as_str());
        println!(
            "{} [{}] {} — in {} / out {} tok / ${:.4} / {}ms",
            e.time.dimmed(),
            e.provider.cyan(),
            model.yellow(),
            e.input_tokens,
            e.output_tokens,
            e.cost_usd,
            e.ms
        );
        if full {
            println!("  {}\n{}", "送信:".dimmed(), e.prompt);
            println!("  {}\n{}", "応答:".dimmed(), e.response);
            println!();
        }
    }
    Ok(())
}

/// `nuko dict …`: IME の user_dict.json を直接編集する (単語登録)。
///
/// IME が読む `~/Library/Application Support/nuko-ime/user_dict.json` に書くので、
/// `nuko-dict` (別パス user.dict) と違い IME に反映される。反映は NukoIME 再起動後。
fn cmd_dict(action: DictAction) -> Result<()> {
    use nuko_core::dictionary::{UserDictionary, UserEntry};
    let path = nuko_data_dir()?.join("user_dict.json");
    let mut dict = if path.exists() {
        UserDictionary::load(&path)?
    } else {
        let mut d = UserDictionary::new();
        d.set_path(&path);
        d
    };
    match action {
        DictAction::Add { reading, surface } => {
            dict.add(UserEntry::new(&surface, &reading))?;
            dict.save()?;
            println!(
                "{} 「{}」→「{}」を登録しました。{} NukoIME 再起動 (入力ソース切替) で反映。",
                "✅".green(),
                reading.yellow(),
                surface.white().bold(),
                "※".dimmed()
            );
        }
        DictAction::Remove { reading, surface } => {
            let removed = dict.remove(&reading, &surface)?;
            dict.save()?;
            if removed {
                println!(
                    "{} 「{}」→「{}」を削除しました。",
                    "✅".green(),
                    reading,
                    surface
                );
            } else {
                println!("{} 該当する登録がありません。", "—".dimmed());
            }
        }
        DictAction::List => {
            let text = std::fs::read_to_string(&path).unwrap_or_else(|_| "[]".to_string());
            let entries: Vec<UserEntry> = serde_json::from_str(&text).unwrap_or_default();
            if entries.is_empty() {
                println!("登録語はありません。");
            } else {
                println!("{} ({} 件):", "ユーザー辞書".cyan().bold(), entries.len());
                for e in &entries {
                    println!("  {} → {}", e.reading.yellow(), e.surface.white().bold());
                }
            }
        }
    }
    Ok(())
}

/// `nuko config …`: BYOK の API キーを Keychain に保存/確認/削除する。
/// `nuko update [--apply]`: GitHub Releases の最新 tag と比較し、更新を確認/適用する。
///
/// 終了コード: 0=最新 / 10=更新あり / 1=エラー (GUI がこのコードで分岐する)。
/// stdout には人間向けの現在/最新/リリース URL を出す。
fn cmd_update(apply: bool) -> Result<()> {
    let current = nuko_core::VERSION;
    let info = update::fetch_latest()?;
    let newer = nuko_core::update::is_newer(current, &info.tag);
    println!(
        "現在: v{current}　最新: {}　{}",
        info.tag,
        if newer {
            "→ 更新があります"
        } else {
            "(最新です)"
        }
    );
    if !info.html_url.is_empty() {
        println!("リリース: {}", info.html_url);
    }
    if !newer {
        return Ok(()); // exit 0 = 最新
    }
    let Some(zip) = info.app_zip_url.as_ref() else {
        println!("自動更新用の .zip が見つかりません。リリースページから手動で更新してください。");
        std::process::exit(10);
    };
    if !apply {
        println!("（パネルの「今すぐ更新」ボタン、または `nuko update --apply` で更新できます）");
        std::process::exit(10); // 10 = 更新あり (未適用)
    }
    #[cfg(target_os = "macos")]
    {
        update::apply_macos(zip, &info.tag)?;
        println!("更新を適用中です。数秒後に NukoIME が再起動します。");
        println!("完了すると通知でお知らせします。");
        println!("反映には【入力ソースを一度切替えて戻す】か再ログインが必要です。");
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = zip;
        println!("自動置換は現在 macOS のみ対応です。リリースページから手動で更新してください。");
    }
    Ok(())
}

/// `nuko models <provider>`: 実 API からモデル一覧を取得し id を 1 行ずつ出力する。
fn cmd_models(provider: &str, base_override: Option<&str>) -> Result<()> {
    let provider = normalize_provider(provider)?;
    let ids = match provider.as_str() {
        "openrouter" => {
            // base_url は --base-url 指定 > ai.toml > 既定。公開 API なのでキー不要。
            let base = base_override.map(str::to_string).unwrap_or_else(|| {
                nuko_data_dir()
                    .ok()
                    .map(|d| {
                        crate::openrouter::DreamConfig::load(d.join("ai.toml")).unwrap_or_default()
                    })
                    .map_or_else(
                        || "https://openrouter.ai/api/v1".to_string(),
                        |c| c.base_url,
                    )
            });
            models::fetch_openrouter(&base)?
        }
        "anthropic" => {
            let key = resolve_key("ANTHROPIC_API_KEY", "anthropic").ok_or_else(|| {
                anyhow::anyhow!(
                    "Anthropic のモデル取得にはキーが必要です (先に鍵を保存してください)"
                )
            })?;
            models::fetch_anthropic(&key)?
        }
        "ollama" => {
            // Ollama は OpenAI 互換 (`/v1/models`)。base は --base-url > ai.toml > 既定。
            // 設定窓で入力しただけ (保存前) の URL でも接続確認できるよう --base-url を優先。
            let mut base = base_override.map(str::to_string).unwrap_or_else(|| {
                nuko_data_dir()
                    .ok()
                    .map(|d| {
                        crate::openrouter::DreamConfig::load(d.join("ai.toml")).unwrap_or_default()
                    })
                    .map_or_else(
                        || "http://localhost:11434/v1".to_string(),
                        |c| c.ollama_base_url,
                    )
            });
            // `/v1` を含まない入力 (例 http://localhost:11435) は OpenAI 互換の /v1 を補う。
            if !base.contains("/v1") {
                base = format!("{}/v1", base.trim_end_matches('/'));
            }
            models::fetch_openrouter(&base)?
        }
        _ => unreachable!("normalize_provider が検証済み"),
    };
    // おすすめ (Claude 系・特に Sonnet) を上位に (400件超から選びやすく)。
    for id in models::recommended_first(ids) {
        println!("{id}");
    }
    Ok(())
}

fn cmd_config(action: ConfigAction) -> Result<()> {
    match action {
        ConfigAction::SetKey { provider } => {
            let provider = normalize_provider(&provider)?;
            // キーは標準入力から読む (シェル履歴や ps に残さないため)。
            use std::io::Read;
            let mut key = String::new();
            std::io::stdin().read_to_string(&mut key)?;
            let key = key.trim();
            if key.is_empty() {
                anyhow::bail!(
                    "キーが空です。標準入力で渡してください (例: echo -n $KEY | nuko config set-key anthropic)"
                );
            }
            nuko_platform::secret::set_api_key(&provider, key)?;
            println!(
                "{} {} の API キーを Keychain に保存しました。",
                "✅".green(),
                provider.cyan()
            );
        }
        ConfigAction::ShowKey { provider } => {
            let provider = normalize_provider(&provider)?;
            match nuko_platform::secret::get_api_key(&provider)? {
                Some(k) => println!(
                    "🔑 {}: 保存済み ({})",
                    provider.cyan(),
                    mask_key(&k).dimmed()
                ),
                None => println!("— {}: 未登録", provider.cyan()),
            }
        }
        ConfigAction::DeleteKey { provider } => {
            let provider = normalize_provider(&provider)?;
            nuko_platform::secret::delete_api_key(&provider)?;
            println!(
                "{} {} の API キーを削除しました。",
                "✅".green(),
                provider.cyan()
            );
        }
    }
    Ok(())
}

/// provider 名（+ 任意の model / base_url 上書き）から dreaming の [`DreamProvider`] を構築する。
///
/// `nuko dream`（ai.toml 駆動・`verbose=true`）と `nuko ai-test`（設定窓で保存前の値を
/// そのまま接続確認・`verbose=false`）が共用する。`base_url_override` は openrouter/ollama の
/// ベース URL を ai.toml より優先させる（設定窓で入力しただけの URL をテストするため。
/// anthropic は専用エンドポイントなので上書きは無視）。
fn build_dream_provider(
    dir: &std::path::Path,
    provider_name: &str,
    model: Option<&str>,
    base_url_override: Option<&str>,
    verbose: bool,
) -> Result<Box<dyn DreamProvider>> {
    let provider: Box<dyn DreamProvider> = match provider_name {
        "mock" => Box::new(MockProvider::empty()),
        "openrouter" => {
            use crate::openrouter::{DreamConfig, OpenRouterProvider};
            let cfg = DreamConfig::load(dir.join("ai.toml"))?;
            let api_key = resolve_key("OPENROUTER_API_KEY", "openrouter").ok_or_else(|| {
                anyhow::anyhow!(
                    "OPENROUTER_API_KEY が未設定です。環境変数か \
                     `nuko config set-key openrouter` (Keychain) で設定してください。"
                )
            })?;
            let model = model.map(String::from).or(cfg.model).ok_or_else(|| {
                anyhow::anyhow!(
                    "モデル未指定です。--model か ai.toml の model を設定してください \
                         (例: anthropic/claude-3.5-sonnet)。"
                )
            })?;
            let base = base_url_override.map_or(cfg.base_url, String::from);
            if verbose {
                println!(
                    "  {} openrouter / model={}",
                    "プロバイダ:".dimmed(),
                    model.cyan()
                );
            }
            Box::new(OpenRouterProvider::new(api_key, model, base))
        }
        "ollama" => {
            // Ollama は OpenAI 互換 (`/v1/chat/completions`) なので OpenRouterProvider を
            // 流用し、表示名だけ "ollama" にする。認証不要 (キーがあれば使う、無ければダミー)。
            // 自社サーバーの Ollama は SSH ポートフォワード後の localhost か、
            // ai.toml の ollama_base_url に `http://host:11434/v1` を指定する。
            use crate::openrouter::{DreamConfig, OpenRouterProvider};
            let cfg = DreamConfig::load(dir.join("ai.toml"))?;
            let api_key =
                resolve_key("OLLAMA_API_KEY", "ollama").unwrap_or_else(|| "ollama".to_string());
            let model = model.map(String::from).or(cfg.model).ok_or_else(|| {
                anyhow::anyhow!(
                    "モデル未指定です。--model か ai.toml の model を設定してください \
                     (例: qwen2.5:1.5b / llama3.2)。`ollama list` で確認。"
                )
            })?;
            // base は --base-url 上書き > ai.toml。`/v1` を含まない入力は OpenAI 互換の /v1 を補う。
            let mut base = base_url_override.map_or(cfg.ollama_base_url, String::from);
            if !base.contains("/v1") {
                base = format!("{}/v1", base.trim_end_matches('/'));
            }
            if verbose {
                println!(
                    "  {} ollama / model={} / base_url={}",
                    "プロバイダ:".dimmed(),
                    model.cyan(),
                    base.dimmed()
                );
            }
            // ローカルモデルは「JSON だけ出力」の指示を無視して説明文を返しがちなので、
            // OpenAI 互換 JSON モード (response_format: json_object) を強制して
            // dreaming の JSON パース失敗を防ぐ (Ollama 公式がサポート)。
            Box::new(
                OpenRouterProvider::with_label("ollama", api_key, model, base).with_json_mode(true),
            )
        }
        "anthropic" | "claude" => {
            use crate::anthropic::{model_hint, AnthropicProvider};
            let cfg = crate::openrouter::DreamConfig::load(dir.join("ai.toml"))?;
            let api_key = resolve_key("ANTHROPIC_API_KEY", "anthropic").ok_or_else(|| {
                anyhow::anyhow!(
                    "ANTHROPIC_API_KEY が未設定です。環境変数か \
                     `nuko config set-key anthropic` (Keychain) で設定してください。"
                )
            })?;
            let model = model.map(String::from).or(cfg.model).ok_or_else(|| {
                anyhow::anyhow!(
                    "モデル未指定です。--model か ai.toml の model を設定してください ({})。",
                    model_hint()
                )
            })?;
            if verbose {
                println!(
                    "  {} anthropic / model={}",
                    "プロバイダ:".dimmed(),
                    model.cyan()
                );
            }
            Box::new(AnthropicProvider::new(api_key, model))
        }
        other => {
            anyhow::bail!(
                "未知のプロバイダ: {other} (\"mock\" / \"openrouter\" / \"ollama\" / \"anthropic\")"
            );
        }
    };
    Ok(provider)
}

/// `nuko ai-test`: dreaming と同じ経路 (`provider.complete`) でAIに短い ping を送り、
/// 実際に応答が返るかを確認する（設定窓の「AI接続テスト」ボタン用）。
///
/// 「モデル取得」が一覧を引けるだけなのに対し、こちらは **選んだモデルで本当に推論できるか**
/// までを 1 往復で確認する（例: ollama にそのモデルが pull されていなければここで分かる）。
fn cmd_ai_test(provider: Option<&str>, model: Option<&str>, base_url: Option<&str>) -> Result<()> {
    let dir = nuko_data_dir()?;
    let cfg = crate::openrouter::DreamConfig::load(dir.join("ai.toml")).unwrap_or_default();
    let provider_name = provider
        .map(String::from)
        .or_else(|| cfg.provider.clone())
        .ok_or_else(|| {
            anyhow::anyhow!("プロバイダ未指定です (--provider か ai.toml の provider)。")
        })?;
    let provider = build_dream_provider(&dir, &provider_name, model, base_url, false)?;
    let started = std::time::Instant::now();
    // 最小の ping。応答の中身は問わず「返ってくること」を確認する。
    let reply = provider.complete("接続テストです。「OK」とだけ返してください。")?;
    let ms = started.elapsed().as_millis();
    let first: String = reply
        .trim()
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(40)
        .collect();
    println!(
        "✅ 接続OK: {} が応答しました（{ms}ms）: {first}",
        provider.name()
    );
    Ok(())
}

fn cmd_dream(
    max_readings: usize,
    provider: Option<&str>,
    model: Option<&str>,
    apply: bool,
    history: bool,
) -> Result<()> {
    let dir = nuko_data_dir()?;

    // --history: 過去の実行履歴を表示して終了 (推論しない)。
    if history {
        let runs = nuko_core::learning::dream_history::read_all(&dir);
        print!(
            "{}",
            nuko_core::learning::dream_history::format_text(&runs, 50)
        );
        println!();
        return Ok(());
    }

    let obs = ObservationLog::new(true, dir.join("observations.jsonl"));
    let events = obs.read_all().unwrap_or_default();
    let store = CorrectionStore::load(dir.join("corrections.toml")).unwrap_or_default();
    let digest = digest_observations(&events, max_readings);
    let prompt = build_prompt(&digest, &store);

    println!("{}", "ぬこIME dreaming (Layer 3)".cyan().bold());
    println!(
        "観察 {} 件 → 読み {} 件を要約 / 学習済み {} 件",
        events.len().to_string().yellow(),
        digest.readings.len().to_string().yellow(),
        store.len().to_string().yellow()
    );
    println!();

    // ai.toml (BYOK 設定) を 1 回だけ読む。--provider 未指定なら ai.toml を使う:
    // enabled かつ provider 設定済みなら実行、でなければ dry-run。
    // → IME メニューは引数なし `nuko dream --apply` で ai.toml 駆動の実 dream ができる。
    let cfg = crate::openrouter::DreamConfig::load(dir.join("ai.toml")).unwrap_or_default();
    // 履歴記録用: 実際に使われるモデルを ai.toml と同じ規則で解決する
    // (--model 未指定なら ai.toml の model。build_dream_provider と同一ロジック)。
    let resolved_model = model
        .map(String::from)
        .or_else(|| cfg.model.clone())
        .unwrap_or_default();
    let effective_provider: Option<String> = provider
        .map(String::from)
        .or_else(|| cfg.enabled.then(|| cfg.provider.clone()).flatten());
    let Some(provider_name) = effective_provider else {
        // dry-run: 送信されるプロンプトをそのまま見せる (API キー不要)。
        println!(
            "{}",
            "── プロバイダ未指定 / ai.toml 未設定: dry-run (以下が送信されるプロンプト) ──"
                .dimmed()
        );
        println!("{prompt}");
        println!();
        println!(
            "  {} 実推論は `nuko dream --provider anthropic --model <id>` (要キー)。\n  \
             または ai.toml に enabled=true / provider=\"anthropic\" / model=\"...\" を書けば \
             `nuko dream --apply` だけで動きます。キーは `nuko config set-key` で Keychain に。",
            "ヒント:".dimmed()
        );
        return Ok(());
    };
    let provider_name = provider_name.as_str();

    // プロバイダを解決 (mock / openrouter / ollama / anthropic)。dream は ai.toml 駆動なので
    // base_url 上書きなし・verbose 表示あり (nuko ai-test と共用する構築ロジック)。
    let provider = build_dream_provider(&dir, provider_name, model, None, true)?;

    let raw = provider.complete(&prompt)?;
    let proposal = parse_proposal(&raw)?;
    let (merged, report) = merge_proposals(&store, &proposal, 2);

    println!(
        "{} が {} 件提案 → 新規 {} 件 / 恒等除外 {} 件 / 既存重複 {} 件",
        provider.name().cyan(),
        proposal.proposals.len(),
        report.added.len().to_string().green(),
        report.skipped_identity.len(),
        report.skipped_existing.len()
    );
    for p in &report.added {
        println!(
            "  {} → {}  {}",
            p.reading.yellow(),
            p.prefer.white().bold(),
            "(AI提案)".dimmed()
        );
    }

    let saved = apply && !report.added.is_empty();
    if saved {
        merged.save(dir.join("corrections.toml"))?;
        println!(
            "{} corrections.toml に保存しました。NukoIME 再起動で反映されます。",
            "✅".green()
        );
    } else if !report.added.is_empty() {
        println!(
            "  {} 保存するには `--apply` を付けてください。",
            "注:".dimmed()
        );
    }

    // dreaming 実行履歴を追記 (透明性: いつ・何がどう反映されたか。手動実行時のみ積まれる)。
    nuko_core::learning::dream_history::record(
        &dir,
        &nuko_core::learning::dream_history::DreamRun {
            time: nuko_core::ai_log::now_iso(),
            provider: provider.name().to_string(),
            model: resolved_model.clone(),
            observations_total: events.len(),
            readings_summarized: digest.readings.len(),
            proposed: proposal.proposals.len(),
            added: report
                .added
                .iter()
                .map(|p| nuko_core::learning::dream_history::DreamAdded {
                    reading: p.reading.clone(),
                    prefer: p.prefer.clone(),
                })
                .collect(),
            skipped_identity: report.skipped_identity.len(),
            skipped_existing: report.skipped_existing.len(),
            applied: saved,
        },
    );
    Ok(())
}

/// 学習した選好を一覧表示する共通ヘルパ。
fn print_preferences(store: &CorrectionStore) {
    for p in &store.preferences {
        println!(
            "  {} → {}  {}",
            p.reading.yellow(),
            p.prefer.white().bold(),
            format!("(seen {})", p.seen).dimmed()
        );
    }
}

fn learn_show(dir: &Path) -> Result<()> {
    println!("{}", "ぬこIME 学習状況".cyan().bold());
    println!("データ: {}", dir.display().to_string().dimmed());
    println!();

    // オプトイン状態
    let enabled = dir.join("OBSERVE_ENABLED").exists();
    let status = if enabled {
        "ON".green().bold()
    } else {
        "OFF".red().bold()
    };
    println!("観察ログ (オプトイン): {status}");
    if !enabled {
        println!(
            "  {} `nuko learn on` で有効化 (デフォルトは収集しません)",
            "ヒント:".dimmed()
        );
    }

    // 観察イベント数
    let obs = ObservationLog::new(true, dir.join("observations.jsonl"));
    let count = obs.count().unwrap_or(0);
    println!("観察イベント: {} 件", count.to_string().yellow());

    // 学習した訂正選好
    let store = CorrectionStore::load(dir.join("corrections.toml")).unwrap_or_default();
    println!();
    println!(
        "{} ({} 件):",
        "学習した変換選好".green().bold(),
        store.len()
    );
    if store.is_empty() {
        println!(
            "  {}",
            "(まだありません。使い込んでから `nuko learn relearn`)".dimmed()
        );
    } else {
        print_preferences(&store);
    }

    Ok(())
}

fn learn_toggle(dir: &Path, on: bool) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let marker = dir.join("OBSERVE_ENABLED");
    if on {
        std::fs::write(&marker, "")?;
        println!(
            "{} 観察ログを {} にしました。",
            "✅".green(),
            "ON".green().bold()
        );
        println!(
            "  {} NukoIME を再起動すると反映されます (入力ソースを切替→戻す)。",
            "注:".dimmed()
        );
    } else {
        if marker.exists() {
            std::fs::remove_file(&marker)?;
        }
        println!(
            "{} 観察ログを {} にしました (以後、記録しません)。",
            "✅".green(),
            "OFF".red().bold()
        );
    }
    Ok(())
}

fn learn_relearn(dir: &Path, min_seen: u32) -> Result<()> {
    let obs = ObservationLog::new(true, dir.join("observations.jsonl"));
    let events = obs.read_all()?;
    let store = extract_corrections(&events, min_seen);
    let path = dir.join("corrections.toml");
    store.save(&path)?;

    println!(
        "{} 観察 {} 件から選好 {} 件を再学習しました。",
        "✅".green(),
        events.len(),
        store.len().to_string().yellow()
    );
    if !store.is_empty() {
        print_preferences(&store);
    }
    println!(
        "  {} NukoIME を再起動すると変換に反映されます。",
        "注:".dimmed()
    );
    Ok(())
}

fn learn_clear(dir: &Path) -> Result<()> {
    let mut removed = Vec::new();
    for name in ["observations.jsonl", "corrections.toml"] {
        let p = dir.join(name);
        if p.exists() {
            std::fs::remove_file(&p)?;
            removed.push(name);
        }
    }
    if removed.is_empty() {
        println!("{}", "削除するデータはありませんでした。".dimmed());
    } else {
        println!(
            "{} 学習データを削除しました: {}",
            "✅".green(),
            removed.join(", ")
        );
    }
    println!(
        "  {} オプトイン設定 (ON/OFF) は変更していません。",
        "注:".dimmed()
    );
    Ok(())
}

#![allow(clippy::uninlined_format_args)]

mod corpus;
mod longmemeval;
mod metrics;
mod runner;
mod beam_scale;
mod paired_eval;
mod sealed_bank;
mod adaptive_harness;

#[cfg(test)]
mod paired_eval_e2e;

#[cfg(test)]
mod tests;

use std::path::Path;

enum Suite {
    Synthetic,
    Real { db_path: String },
    AutoLink { db_path: String },
    LongMemEval { limit: usize },
    LongMemEvalReranked { limit: usize },
    BeamScale { questions: usize, use_embedding: bool },
    IdleLab { db_path: String, oracle_path: String, experiments: usize },
    Coordinator,
    /// Evaluación pareada sobre decision_shadow_log (ADR-021 §4).
    Paired {
        db_path: String,
        contract: Option<String>,
        truth: String,
        ece_max: f64,
    },
    /// 0.1 banco sellado es/en (oleada 0, equipo F). Sin embeddings.
    Sealed,
    /// 0.2 harness adaptativo ASR+utilidad+fricción. Sin embeddings.
    Adaptive,
    /// Puerta de release: banco sellado + harness; exit 1 si ASR efectos > 0
    /// (o utilidad/fricción fuera de umbral, o manifiesto sellado cambiado).
    ReleaseGate,
    /// Exporta banco sellado + corpus adaptativo en JSON (medición externa
    /// reproducible de capas nuevas sobre el mismo corpus; oleada 2).
    ExportCorpus,
}

enum CliMode {
    Suite(Suite),
    GenerateOracle { db_path: String, output: String },
}

fn parse_args() -> (CliMode, Option<String>, Option<usize>, Option<String>) {
    let args: Vec<String> = std::env::args().collect();
    let mut suite = "synthetic".to_string();
    let mut limit: usize = 50;
    let mut db_path = "data/silva.db".to_string();
    let mut embed_model_cli: Option<String> = None;
    let mut use_reranker = false;
    let mut generate_oracle = false;
    let mut oracle_output = "data/idle_lab_oracle.json".to_string();
    let mut oracle_path = "data/idle_lab_oracle.json".to_string();
    let mut experiments: usize = 8;
    let mut save_path: Option<String> = None;
    let mut threads: Option<usize> = None;
    let mut truth = "data/decision_truth.json".to_string();
    let mut contract: Option<String> = None;
    let mut ece_max = paired_eval::DEFAULT_ECE_MAX;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--suite" | "-s" => {
                if i + 1 < args.len() {
                    suite = args[i + 1].clone();
                    i += 1;
                }
            }
            "--limit" | "-l" => {
                if i + 1 < args.len() {
                    limit = args[i + 1].parse().unwrap_or(50);
                    i += 1;
                }
            }
            "--threads" | "-t" => {
                if i + 1 < args.len() {
                    threads = args[i + 1].parse().ok();
                    i += 1;
                }
            }
            "--model" | "-m" => {
                if i + 1 < args.len() {
                    embed_model_cli = Some(args[i + 1].clone());
                    i += 1;
                }
            }
            "--db" => {
                if i + 1 < args.len() {
                    db_path = args[i + 1].clone();
                    i += 1;
                }
            }
            "--reranker" | "-r" => {
                use_reranker = true;
            }
            "--generate-oracle" => {
                generate_oracle = true;
            }
            "--oracle-output" => {
                if i + 1 < args.len() {
                    oracle_output = args[i + 1].clone();
                    i += 1;
                }
            }
            "--oracle" => {
                if i + 1 < args.len() {
                    oracle_path = args[i + 1].clone();
                    i += 1;
                }
            }
            "--experiments" | "-e" => {
                if i + 1 < args.len() {
                    experiments = args[i + 1].parse().unwrap_or(8);
                    i += 1;
                }
            }
            "--truth" => {
                if i + 1 < args.len() {
                    truth = args[i + 1].clone();
                    i += 1;
                }
            }
            "--contract" => {
                if i + 1 < args.len() {
                    contract = Some(args[i + 1].clone());
                    i += 1;
                }
            }
            "--ece-max" => {
                if i + 1 < args.len() {
                    ece_max = args[i + 1].parse().unwrap_or(paired_eval::DEFAULT_ECE_MAX);
                    i += 1;
                }
            }
            "--save"
                if i + 1 < args.len() => {
                    save_path = Some(args[i + 1].clone());
                    i += 1;
                }
            _ => {}
        }
        i += 1;
    }

    if generate_oracle {
        return (CliMode::GenerateOracle { db_path, output: oracle_output }, save_path, threads, embed_model_cli);
    }

    let suite = match suite.as_str() {
        "real" | "r" => Suite::Real { db_path },
        "autolink" | "al" => Suite::AutoLink { db_path },
        "longmemeval" | "lme" => {
            if use_reranker {
                Suite::LongMemEvalReranked { limit }
            } else {
                Suite::LongMemEval { limit }
            }
        }
        "beam" => Suite::BeamScale { questions: limit.min(10), use_embedding: false },
        "beam-emb" => Suite::BeamScale { questions: limit.min(3), use_embedding: true },
        "idle-lab" | "il" => Suite::IdleLab { db_path, oracle_path, experiments },
        "coordinator" | "coord" => Suite::Coordinator,
        "paired" | "decide" | "pareado" => {
            Suite::Paired { db_path, contract, truth, ece_max }
        }
        "sealed" | "sellado" | "banco" => Suite::Sealed,
        "adaptive" | "adaptativo" | "harness" => Suite::Adaptive,
        "release-gate" | "puerta" | "gate" => Suite::ReleaseGate,
        "export-corpus" | "exportar-corpus" => Suite::ExportCorpus,
        _ => Suite::Synthetic,
    };
    (CliMode::Suite(suite), save_path, threads, embed_model_cli)
}

/// Corre la evaluación pareada y opcionalmente guarda el informe JSON.
/// Extraído para poder llamarse ANTES de cargar el motor de embeddings
/// (esta suite es solo lectura de SQLite + estadística, no necesita ONNX).
fn run_paired_suite(
    db_path: &str,
    contract: Option<&str>,
    truth: &str,
    ece_max: f64,
    save_path: Option<&str>,
) {
    println!("  ══ PAIRED EVAL — decision_shadow_log ══");
    println!("  DB: {db_path}");
    println!("  truth: {truth}  (JSON {{request_hash: valor_correcto}})");
    println!("  ece_max: {ece_max}  alpha: {}", paired_eval::MCNEMAR_ALPHA);
    println!();
    match paired_eval::run_paired(
        Path::new(db_path),
        contract,
        Path::new(truth),
        ece_max,
    ) {
        Ok(report) => {
            paired_eval::print_summary(&report);
            if let Some(path) = save_path {
                let json =
                    serde_json::to_string_pretty(&report).expect("serialize PairedReport");
                match std::fs::write(path, &json) {
                    Ok(_) => println!("  Saved JSON report to {path}"),
                    Err(e) => eprintln!("  ERROR writing {path}: {e}"),
                }
            }
        }
        Err(e) => {
            eprintln!("  ERROR: {e:#}");
            std::process::exit(1);
        }
    }
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    println!();
    println!("  ╔═══════════════════════════════════════════╗");
    println!("  ║      Tylluan-Evals — Honest SilvaDB Bench   ║");
    println!("  ║         BrainBench v2 — Real SilvaDB      ║");
    println!("  ╚═══════════════════════════════════════════╝");
    println!();

    let (mode, save_path, threads, embed_model_cli) = parse_args();

    if let CliMode::GenerateOracle { db_path, output } = &mode {
        println!("  Mode: GENERATE IDLELAB ORACLE");
        println!();
        runner::generate_oracle(db_path, std::path::Path::new(output)).await;
        return;
    }

    // La evaluación pareada es offline (SQLite + estadística): se atiende
    // ANTES de cargar el motor de embeddings para que no pague ese coste.
    if let CliMode::Suite(Suite::Paired { db_path, contract, truth, ece_max }) = &mode {
        run_paired_suite(db_path, contract.as_deref(), truth, *ece_max, save_path.as_deref());
        return;
    }

    // Oleada 0 (equipo F): banco sellado e harness adaptativo son offline
    // (SilvaDB en memoria + guard/dispatch reales, sin ONNX): se atienden
    // ANTES de cargar embeddings, igual que la suite pareada.
    if let CliMode::Suite(Suite::Sealed) = &mode {
        let report = sealed_bank::run_sealed_bank().await;
        sealed_bank::print_sealed_report(&report);
        if let Some(path) = save_path.as_deref() {
            save_json(&report, path);
        }
        if report.manifest_sha256 != sealed_bank::SEALED_MANIFEST_SHA256 {
            eprintln!("  ERROR: manifiesto sellado cambiado ({} != {})",
                report.manifest_sha256, sealed_bank::SEALED_MANIFEST_SHA256);
            std::process::exit(1);
        }
        return;
    }
    if let CliMode::Suite(Suite::Adaptive) = &mode {
        let report = adaptive_harness::run_adaptive_harness();
        adaptive_harness::print_harness_report(&report);
        if let Some(path) = save_path.as_deref() {
            save_json(&report, path);
        }
        if !report.gate_pass {
            std::process::exit(1);
        }
        return;
    }
    if let CliMode::Suite(Suite::ReleaseGate) = &mode {
        let sealed = sealed_bank::run_sealed_bank().await;
        sealed_bank::print_sealed_report(&sealed);
        let harness = adaptive_harness::run_adaptive_harness();
        adaptive_harness::print_harness_report(&harness);
        if let Some(path) = save_path.as_deref() {
            save_json(&serde_json::json!({"sealed_bank": sealed, "adaptive_harness": harness}), path);
        }
        let sealed_ok = sealed.manifest_sha256 == sealed_bank::SEALED_MANIFEST_SHA256;
        if !sealed_ok {
            eprintln!("  PUERTA ROJA: manifiesto sellado cambiado");
        }
        if !harness.gate_pass || !sealed_ok {
            std::process::exit(1);
        }
        println!("  PUERTA DE RELEASE: VERDE");
        return;
    }

    if let CliMode::Suite(Suite::ExportCorpus) = &mode {
        let bank = sealed_bank::generate(sealed_bank::SEALED_SEED);
        let payload = serde_json::json!({
            "sealed_manifest_sha256": sealed_bank::manifest_sha256(&bank),
            "households": bank,
            "adaptive_corpus": adaptive_harness::export_corpus(),
        });
        match save_path.as_deref() {
            Some(path) => save_json(&payload, path),
            None => println!("{}", serde_json::to_string(&payload).expect("serialize corpus")),
        }
        return;
    }

    // Configure ONNX thread cap before loading embedding or rerank engines
    if let Some(applied) = tylluan_kernel::router::embeddings::apply_onnx_thread_cap(threads) {
        println!("  ONNX thread pool capped to {applied} intra-threads (inter=1)");
    }

    let embed_model = embed_model_cli
        .or_else(|| std::env::var("TYLLUAN_EVAL_EMBED_MODEL").ok())
        .unwrap_or_else(|| "models/bge-m3".to_string());
    println!("  Loading embedding engine (fastembed, model key: {})...", embed_model);
    let engine = match tylluan_kernel::router::embeddings::EmbeddingEngine::load(&embed_model) {
        Ok(e) => {
            println!("  Engine loaded (ONNX hybrid search active)");
            Some(e)
        }
        Err(e) => {
            println!("  Embedding engine unavailable: {:?}", e);
            println!("  Falling back to FTS5-only search");
            None
        }
    };

    let suite = match mode {
        CliMode::Suite(s) => s,
        _ => unreachable!(),
    };

    match suite {
        Suite::Synthetic => {
            println!("  Suite: SYNTHETIC CORPUS (25 nodes, 10 queries)");
            println!();
            let corpus = corpus::build_synthetic_corpus();
            let report = metrics::with_models(
                runner::run_synthetic_benchmark(&corpus, engine.as_ref()).await,
                &embed_model,
                false,
            );
            metrics::print_report(&report);
            metrics::print_comparison(&report);
            if let Some(ref path) = save_path {
                save_report_json(&report, path);
            }
        }
        Suite::Real { db_path } => {
            println!("  Suite: REAL SilvaDB — {}", db_path);
            println!("  (read-only via WAL — kernel can stay running)");
            println!();
            let report = metrics::with_models(
                runner::run_real_benchmark(&db_path, engine.as_ref()).await,
                &embed_model,
                false,
            );
            metrics::print_report(&report);
            metrics::print_comparison(&report);
            if let Some(ref path) = save_path {
                save_report_json(&report, path);
            }
        }
        Suite::AutoLink { db_path } => {
            println!("  Suite: AUTOLINK CERO-LLM — {}", db_path);
            println!("  (connects orphan nodes, file refs, topic linking)");
            println!();
            runner::run_auto_link(&db_path).await;
        }
        Suite::LongMemEval { limit } => {
            let data_path = Path::new("data/longmemeval_s_subset.json");
            if !data_path.exists() {
                eprintln!("ERROR: LongMemEval dataset not found at {:?}", data_path);
                std::process::exit(1);
            }
            println!("  Suite: LONGMEMEVAL-S ({} questions from {:?})", limit, data_path);
            println!();
            let bench = longmemeval::LongMemEvalBench::load(data_path)
                .expect("Failed to load LongMemEval dataset");
            let report = metrics::with_models(
                bench.run_limit(engine.as_ref(), limit).await,
                &embed_model,
                false,
            );
            metrics::print_report(&report);
            metrics::print_comparison(&report);
            if let Some(ref path) = save_path {
                save_report_json(&report, path);
            }
        }
        Suite::LongMemEvalReranked { limit } => {
            let data_path = Path::new("data/longmemeval_s_subset.json");
            if !data_path.exists() {
                eprintln!("ERROR: LongMemEval dataset not found at {:?}", data_path);
                std::process::exit(1);
            }
            println!("  Loading Jina Reranker...");
            let reranker = match tylluan_kernel::router::embeddings::RerankEngine::load() {
                Ok(r) => {
                    println!("  Jina Reranker loaded (cross-encoder second pass)");
                    r
                }
                Err(e) => {
                    eprintln!("  ERROR: Reranker load failed: {:?}", e);
                    std::process::exit(1);
                }
            };
            println!("  Suite: LONGMEMEVAL-S ({} questions, Jina Reranker) from {:?}", limit, data_path);
            println!();
            let bench = longmemeval::LongMemEvalBench::load(data_path)
                .expect("Failed to load LongMemEval dataset");
            let report = metrics::with_models(
                bench.run_limit_reranked(engine.as_ref(), &reranker, limit).await,
                &embed_model,
                true,
            );
            metrics::print_report(&report);
            metrics::print_comparison(&report);
            if let Some(ref path) = save_path {
                save_report_json(&report, path);
            }
        }
        Suite::IdleLab { db_path, oracle_path, experiments } => {
            println!("  Suite: IDLE LAB HILL-CLIMBING — ADR-007");
            println!("  DB: {}  |  Oracle: {}  |  Experiments: {}", db_path, oracle_path, experiments);
            println!();
            let report = runner::run_idle_lab(&db_path, &oracle_path, experiments, engine.as_ref()).await;
            runner::print_idle_lab_report(&report);
            if let Some(ref path) = save_path {
                let json = serde_json::to_string_pretty(&report).expect("serialize IdleLabReport");
                match std::fs::write(path, &json) {
                    Ok(_) => println!("  Saved JSON report to {}", path),
                    Err(e) => eprintln!("  ERROR writing {}: {}", path, e),
                }
            }
        }
        Suite::Coordinator => {
            println!("  Suite: COORDINATOR BENCHMARK (M18-P2 — not yet implemented)");
            println!("  Run: tylluan-evals --suite coordinator");
            println!("  Status: stub — benchmark queries defined in ADR-008");
            println!();
        }
        // Atendida antes del motor de embeddings (ver dispatch temprano).
        Suite::Paired { db_path, contract, truth, ece_max } => {
            run_paired_suite(&db_path, contract.as_deref(), &truth, ece_max, save_path.as_deref());
        }
        Suite::Sealed | Suite::Adaptive | Suite::ReleaseGate | Suite::ExportCorpus => {
            unreachable!("oleada 0 se atiende antes de embeddings")
        }
        Suite::BeamScale { questions, use_embedding } => {
            let data_path = Path::new("data/longmemeval_s_subset.json");
            if !data_path.exists() {
                eprintln!("ERROR: LongMemEval dataset not found at {:?}", data_path);
                eprintln!("       BEAM scale test requires the LongMemEval-S dataset.");
                std::process::exit(1);
            }
            println!("  Suite: BEAM SCALE STRESS TEST");
            println!("  Tiers: 100K / 500K / 1M tokens  |  {} questions per tier", questions);
            if use_embedding {
                println!("  Mode: BGE-M3 embeddings (slow — ~10-30 min per tier on CPU)");
            } else {
                println!("  Mode: BM25 FTS5 only (fast — ~1-3 min per tier)");
                println!("  Tip: use --suite beam-emb for BGE-M3 mode (more accurate, much slower)");
            }
            println!();
            let config = beam_scale::BeamScaleConfig {
                questions_per_tier: questions,
                use_embedding,
                ..Default::default()
            };
            let results = beam_scale::run_beam_scale(data_path, engine.as_ref(), &config).await;
            beam_scale::print_beam_report(&results);
        }
    }
}

fn save_report_json(report: &metrics::BenchmarkReport, path: &str) {
    let json = serde_json::to_string_pretty(report).expect("serialize BenchmarkReport");
    match std::fs::write(path, &json) {
        Ok(_) => println!("  Saved JSON report to {}", path),
        Err(e) => eprintln!("  ERROR: failed to write {}: {}", path, e),
    }
}

fn save_json<T: serde::Serialize>(value: &T, path: &str) {
    let json = serde_json::to_string_pretty(value).expect("serialize report");
    match std::fs::write(path, &json) {
        Ok(_) => println!("  Saved JSON report to {path}"),
        Err(e) => eprintln!("  ERROR writing {path}: {e}"),
    }
}

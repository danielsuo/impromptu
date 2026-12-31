//! `eval`: minimal generic evaluation runner CLI (`run`, `report`, `grid`, `compare`).

use clap::{Args, Parser, Subcommand, ValueEnum};
use impromptu_eval::{
    build_capability_routing_report, build_report, build_throughput_quality_report,
    check_instruction_budgets, compare_grid, compare_grid_paired, compare_records,
    enrich_eval_records, filter_grid_records, format_ablation_report, format_budget_check_report,
    format_capability_matrix_csv, format_capability_matrix_markdown, format_compaction_scorecard,
    format_compare_report, format_grid_report, format_paired_compare_report, format_report,
    format_skill_ablation_report, format_telemetry_report_csv, format_telemetry_report_markdown,
    load_candidates, load_eval_grid, load_tasks, parse_utc_timestamp, read_records,
    resolve_grid_candidates, run_ablation, run_compaction_eval, run_eval, run_eval_grid,
    run_skill_ablation, score_skill_ablation, slice_grid, write_atomic_file,
    write_compaction_eval_artifacts, AblateCliArgs, AblateRunConfig, AblationGatePolicy,
    CompactionEvalConfig, CompareGatePolicy, CompareOptions, GridFilterArgs, GridRunConfig,
    GridSliceQuery, InstructionBudgets, PriceSchedule, RunConfig, SkillAblationConfig, Task,
    TaskCategory, TaskFilterArgs, ABLATION_BASELINE_ID, ABLATION_CANDIDATE_ID, DEFAULT_ALPHA,
    DEFAULT_BOOTSTRAP_RESAMPLES, DEFAULT_STATS_SEED,
};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "eval", about = "Minimal generic agent evaluation runner.")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run tasks x candidates x trials in isolated temp workdirs.
    Run(RunArgs),
    /// Summarize pass@1, pass^k, latency, and tokens/cost from results.jsonl.
    Report {
        results: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Inspect and slice a sparse Task x Candidate eval grid.
    Grid(GridCmdArgs),
    /// Compare candidates on their exact paired task intersection (grid dir or results.jsonl).
    Compare(Box<CompareCmdArgs>),
    /// Run or dry-run a paired L1/L2/L3 protocol ablation from an ExperimentSpec TOML.
    Ablate(Box<AblateCliArgs>),
    /// Analyze model capabilities x task categories and synthesize routing guidance.
    Capabilities(AnalyticsCmdArgs),
    /// Aggregate phase latency, token efficiency, defect/failure taxonomy, and bottlenecks.
    Telemetry(AnalyticsCmdArgs),
    /// Run deterministic multi-workload compaction strategy evaluation & scorecard.
    CompactionBench {
        /// Optional output directory for `results.jsonl`, `scorecard.json`, and `scorecard.txt`.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Multiplier applied to each workload's token threshold (default 1.0).
        #[arg(long, default_value_t = 1.0)]
        threshold_scale: f64,
        /// Emit machine-readable JSON scorecard instead of ASCII table.
        #[arg(long)]
        json: bool,
    },
    /// Run or score paired baseline vs candidate SKILL.md/AGENT.md overlay ablations.
    AblateSkills(AblateSkillsArgs),
    /// Check YAML frontmatter and line/byte budgets across all SKILL.md and AGENT.md roots.
    CheckSkillBudgets {
        /// Repository root directory to scan.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Additional skill/agent root directories (relative to --repo or absolute).
        #[arg(long = "extra-root")]
        extra_roots: Vec<PathBuf>,
        /// Scan only canonical OSS roots (skip downstream `<layer>/` directories).
        #[arg(long)]
        oss_only: bool,
        /// Emit machine-readable JSON report.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args)]
struct AblateSkillsArgs {
    /// Score an existing paired results.jsonl instead of running trials.
    #[arg(long)]
    results: Option<PathBuf>,
    #[arg(long, default_value = ABLATION_BASELINE_ID)]
    baseline_id: String,
    #[arg(long, default_value = ABLATION_CANDIDATE_ID)]
    candidate_id: String,
    /// Repository root containing instruction roots (skills/, clients/web/skills/, packages/*/skills/, agent/profiles/).
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    #[command(flatten)]
    tf: TaskFilterArgs,
    /// Task IDs to exclude from the held-out pack (e.g. the triggering bug task).
    #[arg(long = "exclude-task", value_delimiter = ',')]
    exclude_tasks: Vec<String>,
    /// Candidate shell command invoked identically for baseline and candidate arms.
    #[arg(long)]
    cmd: Option<String>,
    /// Optional overlay directory mirrored onto the baseline instruction tree.
    #[arg(long)]
    baseline_overlay: Option<PathBuf>,
    /// Optional overlay directory mirrored onto the candidate instruction tree.
    #[arg(long)]
    candidate_overlay: Option<PathBuf>,
    /// Repo-relative instruction path(s) to remove from the candidate arm (subtraction ablation).
    #[arg(long = "remove")]
    remove: Vec<PathBuf>,
    /// Additional repo-relative skill/agent root directories.
    #[arg(long = "extra-root")]
    extra_roots: Vec<PathBuf>,
    /// Scan only canonical OSS roots (skip downstream `<layer>/` directories).
    #[arg(long)]
    oss_only: bool,
    #[arg(long, default_value_t = 1)]
    trials: u32,
    #[arg(long, default_value_t = 1)]
    jobs: usize,
    #[arg(long, default_value = "skill_ablation_out")]
    out_dir: PathBuf,
    #[arg(long)]
    resume: bool,
    #[arg(long, value_name = "SECS")]
    timeout_secs: Option<u64>,
    #[arg(long, default_value_t = 0)]
    max_regressed_tasks: usize,
    #[arg(long)]
    max_token_overhead_pct: Option<f64>,
    #[arg(long)]
    max_step_overhead_pct: Option<f64>,
    #[arg(long)]
    no_enforce_budgets: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct RunArgs {
    #[command(flatten)]
    tf: TaskFilterArgs,
    #[arg(long)]
    candidates: Option<PathBuf>,
    #[arg(long = "candidate", value_name = "ID[=CMD]")]
    candidate: Vec<String>,
    #[arg(long, default_value_t = 1)]
    trials: u32,
    #[arg(long, default_value_t = 1)]
    jobs: usize,
    #[arg(long, default_value = "results.jsonl")]
    out: PathBuf,
    #[arg(long)]
    resume: bool,
    #[arg(long)]
    grid: Option<PathBuf>,
    #[arg(long)]
    force: bool,
    #[arg(long, value_name = "CMD")]
    after_trial_cmd: Option<String>,
    #[arg(long, value_name = "SECS")]
    timeout_secs: Option<u64>,
}

#[derive(Args)]
struct GridCmdArgs {
    grid: PathBuf,
    #[command(flatten)]
    gf: GridFilterArgs,
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    tf: TaskFilterArgs,
}

#[derive(Args)]
struct CompareCmdArgs {
    #[command(flatten)]
    base: GridCmdArgs,
    /// Emit recompute-from-raw paired bootstrap/McNemar/Pareto stats (automatic for results.jsonl).
    #[arg(long)]
    paired: bool,
    /// Explicit baseline candidate ID for paired comparison.
    #[arg(long)]
    baseline: Option<String>,
    /// `k` for unbiased `pass@k` and `pass^k` (default 1).
    #[arg(long)]
    k: Option<usize>,
    /// Significance level for paired bootstrap CIs (default 0.05).
    #[arg(long)]
    alpha: Option<f64>,
    /// Number of single-stage paired task-cluster bootstrap resamples (default 10000).
    #[arg(long)]
    bootstrap_resamples: Option<usize>,
    /// Deterministic PRNG seed for bootstrap resampling.
    #[arg(long)]
    seed: Option<u64>,
    /// Optional `PriceSchedule` TOML for attributing missing or $0.00 provider costs.
    #[arg(long)]
    price_schedule: Option<PathBuf>,
    /// Skip re-reading raw `score.json` / `logs/verifier/` files from `artifact_dir`.
    #[arg(long)]
    no_recompute: bool,
}

#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum OutputFormat {
    Md,
    Json,
    Csv,
}

#[derive(Args)]
struct AnalyticsCmdArgs {
    /// Path to results.jsonl file or sparse eval grid directory.
    input: PathBuf,
    #[command(flatten)]
    gf: GridFilterArgs,
    #[command(flatten)]
    tf: TaskFilterArgs,
    #[arg(long, value_enum, default_value_t = OutputFormat::Md)]
    format: OutputFormat,
    /// Filter to a single task category (coding, ui, architecture_docs, review, debugging_triage, vision).
    #[arg(long)]
    category: Option<String>,
    /// Shorthand for --format json.
    #[arg(long)]
    json: bool,
    /// Write rendered report to file atomically (in addition to stdout).
    #[arg(long)]
    out: Option<PathBuf>,
}

fn load_enriched_from_input(
    a: AnalyticsCmdArgs,
) -> Result<(Vec<impromptu_eval::EnrichedEvalRecord>, OutputFormat, Option<PathBuf>), String> {
    let fmt = if a.json { OutputFormat::Json } else { a.format };
    let category_filter = a.category.as_deref().map(TaskCategory::parse).transpose()?;
    let tasks_dir =
        a.tf.tasks
            .clone()
            .or_else(|| a.input.is_dir().then(|| a.input.join("tasks")).filter(|d| d.is_dir()));
    let task_map: Option<BTreeMap<String, Task>> = tasks_dir
        .as_deref()
        .map(|d| {
            load_tasks(d, None).map(|ts| ts.into_iter().map(|t| (t.fm.id.clone(), t)).collect())
        })
        .transpose()?;
    let mut enriched = if a.input.is_dir() {
        let g = load_eval_grid(&a.input, tasks_dir.as_deref())?;
        let q = a.gf.into_query(a.tf.task_ids, a.tf.tags, a.tf.filter, a.tf.kind);
        let (_, _, recs) = filter_grid_records(&g, &q)?;
        enrich_eval_records(&recs, task_map.as_ref(), Some(&g.candidates))
    } else {
        if a.gf.model.is_some()
            || a.gf.runner.is_some()
            || a.gf.revision.is_some()
            || !a.gf.skills.is_empty()
            || a.gf.active_only
        {
            return Err(
                "--model, --runner, --revision, --skill, and --active-only filters require a grid directory (not results.jsonl)"
                    .into(),
            );
        }
        if !a.tf.tags.is_empty() && task_map.is_none() {
            return Err("--tags filter on results.jsonl requires --tasks <DIR>".into());
        }
        let since_dt = a.gf.since.as_deref().map(parse_utc_timestamp).transpose()?;
        let mut recs = read_records(&a.input)?;
        if !a.gf.candidates.is_empty() {
            recs.retain(|r| a.gf.candidates.contains(&r.candidate_id));
        }
        if !a.tf.task_ids.is_empty() {
            recs.retain(|r| a.tf.task_ids.contains(&r.task_id));
        }
        if let Some(f) = a.tf.filter.as_deref() {
            recs.retain(|r| r.task_id.contains(f));
        }
        if let Some(k) = a.tf.kind.as_ref() {
            recs.retain(|r| &r.kind == k);
        }
        if !a.tf.tags.is_empty() {
            let tmap = task_map.as_ref().expect("checked above");
            recs.retain(|r| {
                tmap.get(&r.task_id)
                    .is_some_and(|t| a.tf.tags.iter().all(|req| t.fm.tags.contains(req)))
            });
        }
        if let Some(s) = since_dt {
            recs.retain(|r| parse_utc_timestamp(&r.run_id).is_ok_and(|t| t >= s));
        }
        enrich_eval_records(&recs, task_map.as_ref(), None)
    };
    if let Some(cat) = category_filter {
        enriched.retain(|r| r.category == cat);
    }
    Ok((enriched, fmt, a.out))
}

macro_rules! emit {
    ($json:expr, $val:expr, $fmt:expr) => {{
        let v = $val;
        if $json {
            println!("{}", serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?);
        } else {
            print!("{}", $fmt(&v));
        }
        Ok(())
    }};
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), String> {
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return Ok(());
    }
    match Cli::parse().command {
        Command::Run(a) if a.grid.is_some() => {
            let gd = a.grid.unwrap();
            let td = a.tf.tasks.unwrap_or_else(|| gd.join("tasks"));
            let cands = resolve_grid_candidates(&gd, a.candidates.as_deref(), &a.candidate)?;
            let sel = cands.iter().map(|s| s.id.clone()).collect();
            let cfg = GridRunConfig {
                grid_dir: gd.clone(),
                tasks_dir: td.clone(),
                candidates: cands,
                trials: a.trials,
                jobs: a.jobs,
                filter: a.tf.filter,
                task_ids: a.tf.task_ids,
                tags: a.tf.tags,
                kind: a.tf.kind,
                force: a.force,
                after_trial_cmd: a.after_trial_cmd,
                timeout_secs: a.timeout_secs,
                ..Default::default()
            };
            let n = run_eval_grid(&cfg).await?.len();
            println!("[eval] recorded {n} new trial(s) into {}", gd.display());
            let q = GridSliceQuery { candidates: sel, ..Default::default() };
            emit!(false, slice_grid(&load_eval_grid(&gd, Some(&td))?, &q)?, format_grid_report)
        }
        Command::Run(a) => {
            let cfg = RunConfig {
                tasks_dir: a.tf.tasks.ok_or("--tasks is required when --grid is not set")?,
                candidates: load_candidates(a.candidates.as_deref(), &a.candidate)?,
                trials: a.trials,
                jobs: a.jobs,
                out_path: a.out.clone(),
                resume: a.resume,
                filter: a.tf.filter,
                task_ids: a.tf.task_ids,
                tags: a.tf.tags,
                kind: a.tf.kind,
                after_trial_cmd: a.after_trial_cmd,
                timeout_secs: a.timeout_secs,
            };
            let (n, all) = (run_eval(&cfg).await?.len(), read_records(&a.out)?);
            println!(
                "[eval] recorded {n} new trial(s); {} total in {}",
                all.len(),
                a.out.display()
            );
            emit!(false, build_report(&all), format_report)
        }
        Command::Report { results, json } => {
            emit!(json, build_report(&read_records(&results)?), format_report)
        }
        Command::Capabilities(a) => {
            let (recs, fmt, out_path) = load_enriched_from_input(a)?;
            let rep = build_capability_routing_report(&recs);
            let rendered = match fmt {
                OutputFormat::Json => {
                    format!("{}\n", serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?)
                }
                OutputFormat::Csv => format_capability_matrix_csv(&rep),
                OutputFormat::Md => format_capability_matrix_markdown(&rep),
            };
            if let Some(p) = out_path {
                write_atomic_file(&p, rendered.as_bytes())?;
            }
            write_stdout(&rendered)?;
            Ok(())
        }
        Command::Telemetry(a) => {
            let (recs, fmt, out_path) = load_enriched_from_input(a)?;
            let rep = build_throughput_quality_report(&recs);
            let rendered = match fmt {
                OutputFormat::Json => {
                    format!("{}\n", serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?)
                }
                OutputFormat::Csv => format_telemetry_report_csv(&rep),
                OutputFormat::Md => format_telemetry_report_markdown(&rep),
            };
            if let Some(p) = out_path {
                write_atomic_file(&p, rendered.as_bytes())?;
            }
            write_stdout(&rendered)?;
            Ok(())
        }
        Command::CompactionBench { out, threshold_scale, json } => {
            let cfg = CompactionEvalConfig { threshold_scale, ..CompactionEvalConfig::default() };
            let scorecard = run_compaction_eval(&cfg);
            if let Some(dir) = out {
                write_compaction_eval_artifacts(&dir, "compaction-bench", &scorecard)?;
            }
            emit!(json, scorecard, format_compaction_scorecard)
        }
        Command::AblateSkills(a) => {
            let gate = AblationGatePolicy {
                max_regressed_tasks: a.max_regressed_tasks,
                max_token_overhead_pct: a.max_token_overhead_pct,
                max_step_overhead_pct: a.max_step_overhead_pct,
                enforce_budgets: !a.no_enforce_budgets,
                ..AblationGatePolicy::default()
            };
            let rep = if let Some(results) = a.results {
                let mut recs = read_records(&results)?;
                if !a.exclude_tasks.is_empty() {
                    recs.retain(|r| !a.exclude_tasks.contains(&r.task_id));
                }
                score_skill_ablation(&recs, &a.baseline_id, &a.candidate_id, &gate)?
            } else {
                let cfg = SkillAblationConfig {
                    repo_root: a.repo,
                    tasks_dir: a.tf.tasks.ok_or("--tasks is required unless --results is set")?,
                    cmd: a.cmd.ok_or("--cmd is required unless --results is set")?,
                    baseline_overlay: a.baseline_overlay,
                    candidate_overlay: a.candidate_overlay,
                    candidate_remove: a.remove,
                    extra_roots: a.extra_roots,
                    include_downstream_layers: !a.oss_only,
                    gate,
                    trials: a.trials,
                    jobs: a.jobs,
                    out_dir: a.out_dir,
                    resume: a.resume,
                    filter: a.tf.filter,
                    task_ids: a.tf.task_ids,
                    exclude_task_ids: a.exclude_tasks,
                    tags: a.tf.tags,
                    kind: a.tf.kind,
                    timeout_secs: a.timeout_secs,
                    ..SkillAblationConfig::default()
                };
                run_skill_ablation(&cfg).await?
            };
            let rendered = if a.json {
                format!("{}\n", serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?)
            } else {
                format_skill_ablation_report(&rep)
            };
            write_stdout(&rendered)?;
            if !rep.gate_passed {
                return Err(format!(
                    "skill ablation gate rejected: {}",
                    rep.gate_reasons.join("; ")
                ));
            }
            Ok(())
        }
        Command::CheckSkillBudgets { repo, extra_roots, oss_only, json } => {
            let rep = check_instruction_budgets(
                &repo,
                &extra_roots,
                !oss_only,
                &InstructionBudgets::default(),
            )?;
            let rendered = if json {
                format!("{}\n", serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?)
            } else {
                format_budget_check_report(&rep)
            };
            write_stdout(&rendered)?;
            if !rep.passed {
                return Err(format!(
                    "skill/agent budget check failed with {} error(s)",
                    rep.error_count
                ));
            }
            Ok(())
        }
        Command::Ablate(args) => {
            let cfg = AblateRunConfig::from_cli(&args)?;
            let rep = run_ablation(&cfg).await?;
            emit!(args.json, rep, format_ablation_report)
        }
        Command::Grid(a) => {
            let g = load_eval_grid(&a.grid, a.tf.tasks.as_deref())?;
            let q = a.gf.into_query(a.tf.task_ids, a.tf.tags, a.tf.filter, a.tf.kind);
            emit!(a.json, slice_grid(&g, &q)?, format_grid_report)
        }
        Command::Compare(c) => {
            let use_paired = c.base.grid.is_file()
                || c.paired
                || c.baseline.is_some()
                || c.k.is_some()
                || c.alpha.is_some()
                || c.bootstrap_resamples.is_some()
                || c.seed.is_some()
                || c.price_schedule.is_some();
            if use_paired {
                let price_schedule =
                    c.price_schedule.as_deref().map(PriceSchedule::load).transpose()?;
                let opts = CompareOptions {
                    baseline_id: c.baseline,
                    candidates: c.base.gf.candidates.clone(),
                    k: c.k.unwrap_or(1),
                    seed: c.seed.unwrap_or(DEFAULT_STATS_SEED),
                    gate: CompareGatePolicy {
                        alpha: c.alpha.unwrap_or(DEFAULT_ALPHA),
                        bootstrap_resamples: c
                            .bootstrap_resamples
                            .unwrap_or(DEFAULT_BOOTSTRAP_RESAMPLES),
                        ..CompareGatePolicy::default()
                    },
                    price_schedule,
                    model_by_candidate: BTreeMap::new(),
                    recompute_from_artifacts: !c.no_recompute,
                };
                if c.base.grid.is_file() {
                    let mut recs = read_records(&c.base.grid)?;
                    if !c.base.tf.task_ids.is_empty() {
                        recs.retain(|r| c.base.tf.task_ids.contains(&r.task_id));
                    }
                    if let Some(ref f) = c.base.tf.filter {
                        recs.retain(|r| r.task_id.contains(f));
                    }
                    if let Some(ref k) = c.base.tf.kind {
                        recs.retain(|r| &r.kind == k);
                    }
                    emit!(c.base.json, compare_records(&recs, &opts)?, format_paired_compare_report)
                } else {
                    let g = load_eval_grid(&c.base.grid, c.base.tf.tasks.as_deref())?;
                    let q = c.base.gf.into_query(
                        c.base.tf.task_ids,
                        c.base.tf.tags,
                        c.base.tf.filter,
                        c.base.tf.kind,
                    );
                    emit!(
                        c.base.json,
                        compare_grid_paired(&g, &q, opts)?,
                        format_paired_compare_report
                    )
                }
            } else {
                let a = c.base;
                let g = load_eval_grid(&a.grid, a.tf.tasks.as_deref())?;
                let q = a.gf.into_query(a.tf.task_ids, a.tf.tags, a.tf.filter, a.tf.kind);
                emit!(a.json, compare_grid(&g, &q)?, format_compare_report)
            }
        }
    }
}

fn write_stdout(s: &str) -> Result<(), String> {
    use std::io::Write;
    match std::io::stdout().write_all(s.as_bytes()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

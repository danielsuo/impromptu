//! `eval`: minimal generic evaluation runner CLI (`run`, `report`, `grid`, `compare`).

use clap::{Args, Parser, Subcommand, ValueEnum};
use impromptu_eval::{
    build_capability_routing_report, build_report, build_throughput_quality_report, compare_grid,
    enrich_eval_records, filter_grid_records, format_capability_matrix_csv,
    format_capability_matrix_markdown, format_compaction_scorecard, format_compare_report,
    format_grid_report, format_report, format_telemetry_report_csv,
    format_telemetry_report_markdown, load_candidates, load_eval_grid, load_tasks,
    parse_utc_timestamp, read_records, resolve_grid_candidates, run_compaction_eval, run_eval,
    run_eval_grid, slice_grid, write_atomic_file, write_compaction_eval_artifacts,
    CompactionEvalConfig, GridFilterArgs, GridRunConfig, GridSliceQuery, RunConfig, Task,
    TaskCategory, TaskFilterArgs,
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
    /// Compare candidates on their exact paired task intersection in an eval grid.
    Compare(GridCmdArgs),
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

fn load_enriched_from_input(a: AnalyticsCmdArgs) -> Result<(Vec<impromptu_eval::EnrichedEvalRecord>, OutputFormat, Option<PathBuf>), String> {
    let fmt = if a.json { OutputFormat::Json } else { a.format };
    let category_filter = a.category.as_deref().map(TaskCategory::parse).transpose()?;
    let tasks_dir = a.tf.tasks.clone().or_else(|| a.input.is_dir().then(|| a.input.join("tasks")).filter(|d| d.is_dir()));
    let task_map: Option<BTreeMap<String, Task>> = tasks_dir
        .as_deref()
        .map(|d| load_tasks(d, None).map(|ts| ts.into_iter().map(|t| (t.fm.id.clone(), t)).collect()))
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
    if impromptu_host::plugin::maybe_handle_build_info_flag(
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
        cmd => {
            let cmp = matches!(cmd, Command::Compare(_));
            let (Command::Grid(a) | Command::Compare(a)) = cmd else { unreachable!() };
            let g = load_eval_grid(&a.grid, a.tf.tasks.as_deref())?;
            let q = a.gf.into_query(a.tf.task_ids, a.tf.tags, a.tf.filter, a.tf.kind);
            if cmp {
                emit!(a.json, compare_grid(&g, &q)?, format_compare_report)
            } else {
                emit!(a.json, slice_grid(&g, &q)?, format_grid_report)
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

//! Project-level `imp map` and `imp test` CLI commands delegating to `tools/verify/`.

use super::{style, OutputFormat};
use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use tokio::process::Command;

/// Exit code returned for invalid CLI flag combinations caught before execution.
pub const EXIT_USAGE: u8 = 2;
/// Exit code returned when a required verifier script or runtime binary is missing.
pub const EXIT_TOOL_MISSING: u8 = 127;

const VERIFY_REL_DIR: &str = "tools/verify";
const DEFAULT_RUBRIC_REL: &str = "skills/review/references/ui-rubric.md";
const TEST_PLAN_SCHEMA: &str = "imp.test.plan@v1";
const AGENTIC_PLAN_SCHEMA: &str = "imp.test.agentic_plan@v1";

/// Structured pre-execution failure with an explicit process exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyCliError {
    pub code: u8,
    pub message: String,
}

impl VerifyCliError {
    fn new(code: u8, message: impl Into<String>) -> Self {
        Self { code: code.max(1), message: message.into() }
    }

    fn usage(message: impl Into<String>) -> Self {
        Self::new(EXIT_USAGE, message)
    }

    fn missing(message: impl Into<String>) -> Self {
        Self::new(EXIT_TOOL_MISSING, message)
    }

    fn fail(message: impl Into<String>) -> Self {
        Self::new(1, message)
    }
}

/// Output format forwarded to `tools/verify/map.sh --format`.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapFormat {
    Json,
    Md,
    Both,
}

impl MapFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Md => "md",
            Self::Both => "both",
        }
    }
}

/// Host mode forwarded to `tools/verify/map.sh --live-mode`.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapLiveMode {
    Seeded,
    Imp,
    Url,
}

impl MapLiveMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Seeded => "seeded",
            Self::Imp => "imp",
            Self::Url => "url",
        }
    }
}

/// Color scheme forwarded to `tools/verify/map.sh --scheme`.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapScheme {
    Dark,
    Light,
}

impl MapScheme {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

/// Visual suite tier forwarded to `tools/verify/visual_checks.sh --tier`.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualTier {
    Frontend,
    Server,
    All,
}

impl VisualTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Frontend => "frontend",
            Self::Server => "server",
            Self::All => "all",
        }
    }
}

/// Optional subcommand for `imp map`.
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum MapCommand {
    /// Extract deterministic map.json from code (and optional --live DOM).
    Extract {
        /// Additional arguments forwarded verbatim to tools/verify/map.sh.
        #[arg(last = true, allow_hyphen_values = true, value_name = "ARGS")]
        extra: Vec<String>,
    },
    /// Extract and evaluate direct test coverage and uncovered holes.
    Coverage {
        /// Additional arguments forwarded verbatim to tools/verify/map.sh.
        #[arg(last = true, allow_hyphen_values = true, value_name = "ARGS")]
        extra: Vec<String>,
    },
}

/// CLI arguments for `imp map` (`EngineCommand::Map`).
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct MapArgs {
    #[command(subcommand)]
    pub command: Option<MapCommand>,
    /// Impromptu checkout root containing tools/verify/ (default: search cwd ancestors).
    #[arg(long, global = true, value_name = "DIR")]
    pub repo: Option<PathBuf>,
    /// Target repository root passed to map.sh --root (default: resolved --repo).
    #[arg(long, global = true, value_name = "DIR")]
    pub root: Option<PathBuf>,
    /// Restrict extraction to a subdirectory or external project directory.
    #[arg(long, global = true, value_name = "DIR")]
    pub scope: Option<String>,
    /// Output directory for JSON, Markdown, and PNGs (required for --screenshots).
    #[arg(long, global = true, value_name = "DIR")]
    pub out: Option<PathBuf>,
    /// Explicit path to tsc (overrides TSC_BIN and PATH).
    #[arg(long, global = true, value_name = "PATH")]
    pub tsc: Option<PathBuf>,
    /// Run coverage mode (same as `imp map coverage`).
    #[arg(long, global = true)]
    pub coverage: bool,
    /// Evaluate coverage and print the ranked uncovered holes summary.
    #[arg(long, global = true)]
    pub holes: bool,
    /// Maximum holes shown in Markdown output (default: 200; 0 shows all).
    #[arg(long = "max-holes", global = true, value_name = "N")]
    pub max_holes: Option<usize>,
    /// Exit 1 when one or more uncovered holes remain.
    #[arg(long = "fail-on-holes", global = true)]
    pub fail_on_holes: bool,
    /// Filter to items affected by changed files (optional base ref).
    #[arg(long, global = true, num_args = 0..=1, default_missing_value = "", value_name = "REF")]
    pub affected: Option<String>,
    /// Comma-separated changed file paths (repeatable; implies --affected).
    #[arg(long, global = true, value_name = "PATHS")]
    pub files: Vec<String>,
    /// Emit an agent-ready verification checklist (checklist.json and checklist.md).
    #[arg(long, global = true)]
    pub checklist: bool,
    /// Output format for stdout or --checklist (default: both; --json selects json).
    #[arg(long, global = true, value_enum, value_name = "FMT")]
    pub format: Option<MapFormat>,
    /// Augment map.json with a live headless Chrome CDP DOM and Shadow DOM crawl.
    #[arg(long, global = true)]
    pub live: bool,
    /// Host mode for --live/--screenshots: seeded (default), imp (boots local imp ui), or url.
    #[arg(long = "live-mode", global = true, value_enum, value_name = "MODE")]
    pub live_mode: Option<MapLiveMode>,
    /// Path to imp binary for --live/--screenshots (implies --live-mode imp).
    #[arg(long = "imp-bin", global = true, value_name = "PATH")]
    pub imp_bin: Option<PathBuf>,
    /// Connect to an already-running http(s) server (implies --live-mode url).
    #[arg(long, global = true, value_name = "URL")]
    pub url: Option<String>,
    /// Capture PNGs and index.html gallery from extracted Views/Modals (requires --out).
    #[arg(long, global = true)]
    pub screenshots: bool,
    /// Operate every control on a throwaway server and report what was reached (requires --out).
    #[arg(long, global = true)]
    pub explore: bool,
    /// Run --explore (or --cli), then fail on lost reach or findings missing from map_baseline.json.
    #[arg(long, global = true)]
    pub check: bool,
    /// Run every `imp` command and option in throwaway homes and report what was not run.
    ///
    /// With --check and without --explore, only the command line is checked (no browser).
    #[arg(long, global = true)]
    pub cli: bool,
    /// Comma-separated substring filter for --live/--screenshots/--explore/--cli.
    #[arg(long, global = true, value_name = "TERMS")]
    pub filter: Option<String>,
    /// Comma-separated WxH viewport list (default: 1280x800,390x844).
    #[arg(long, global = true, value_name = "LIST")]
    pub viewports: Option<String>,
    /// Color scheme for CDP capture (default: dark).
    #[arg(long, global = true, value_enum, value_name = "SCHEME")]
    pub scheme: Option<MapScheme>,
    /// Per-view CDP navigation timeout in milliseconds (default: 15000).
    #[arg(long = "timeout-ms", global = true, value_name = "MS")]
    pub timeout_ms: Option<u64>,
    /// Additional arguments forwarded verbatim to tools/verify/map.sh.
    #[arg(last = true, allow_hyphen_values = true, value_name = "ARGS")]
    pub extra: Vec<String>,
}

/// CLI arguments for `imp test` (`EngineCommand::Test`).
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct TestArgs {
    /// Optional crate name, directory, .rs file path, or test filter.
    #[arg(value_name = "TARGET")]
    pub target: Option<String>,
    /// Impromptu checkout root containing tools/verify/ (default: search cwd ancestors).
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,
    /// Fast inner loop (passes --fast to test.sh and --changed-only to checks/compile).
    #[arg(long)]
    pub fast: bool,
    /// Run repo architecture, boundary, and hygiene checks (tools/verify/doctor.sh --strict).
    #[arg(long)]
    pub checks: bool,
    /// Pass --skip-build-fe to repo checks (requires --checks or --all).
    #[arg(long = "skip-build-fe")]
    pub skip_build_fe: bool,
    /// Run clippy and frontend TypeScript checks (tools/verify/compile.sh).
    #[arg(long)]
    pub compile: bool,
    /// Run affected headless Chrome CDP UI suites (tools/verify/test.sh --ui).
    #[arg(long, conflicts_with = "full_ui")]
    pub ui: bool,
    /// Run all active headless Chrome CDP UI suites (tools/verify/test.sh --full-ui).
    #[arg(long = "full-ui", conflicts_with = "ui")]
    pub full_ui: bool,
    /// Fail closed if headless Chrome CDP prerequisites are missing or skipped.
    #[arg(long = "require-cdp")]
    pub require_cdp: bool,
    /// Include quarantined CDP targets in --ui/--full-ui runs.
    #[arg(long = "include-quarantined")]
    pub include_quarantined: bool,
    /// Run mutation and strict boundary checks (tools/verify/mutants.sh).
    #[arg(long)]
    pub mutants: bool,
    /// Run the full programmatic ladder (checks, compile, and test).
    #[arg(long)]
    pub all: bool,
    /// Scope checks and tests to files affected by a diff via `imp map` (optional base ref).
    #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "REF")]
    pub affected: Option<String>,
    /// Comma-separated changed file paths (repeatable; implies --affected).
    #[arg(long, value_name = "PATHS")]
    pub files: Vec<String>,
    /// Restrict `imp map` extraction scope (requires --affected, --files, or --agentic).
    #[arg(long, value_name = "DIR")]
    pub scope: Option<String>,
    /// Exit non-zero when `imp map` reports uncovered holes (requires --affected or --agentic).
    #[arg(long = "fail-on-holes")]
    pub fail_on_holes: bool,
    /// Run headless Chrome CDP visual suites (tools/verify/visual_checks.sh).
    #[arg(long)]
    pub visual: bool,
    /// Visual suite tier for --visual (implies --visual; default: frontend).
    #[arg(long = "visual-tier", value_enum, value_name = "TIER")]
    pub visual_tier: Option<VisualTier>,
    /// Run agentic visual/flow rubric verification over map checklist and screenshots.
    #[arg(long)]
    pub agentic: bool,
    /// Output directory for map, visual, and agentic artifacts (required for --agentic).
    #[arg(long, value_name = "DIR")]
    pub out: Option<PathBuf>,
    /// Rubric Markdown file for --agentic (default: skills/review/references/ui-rubric.md).
    #[arg(long, value_name = "PATH")]
    pub rubric: Option<PathBuf>,
    /// Custom judge command invoked with `<out>/agentic-plan.json` (no shell; requires --agentic).
    #[arg(long = "judge-cmd", value_name = "CMD", conflicts_with = "prepare_only")]
    pub judge_cmd: Option<String>,
    /// Generate screenshots, checklist, and rubric bundle without running a judge.
    #[arg(long = "prepare-only", conflicts_with = "judge_cmd")]
    pub prepare_only: bool,
    /// Skip CDP screenshot capture during --agentic (checklist and rubric only).
    #[arg(long = "no-screenshots")]
    pub no_screenshots: bool,
    /// Comma-separated view/modal filter for --agentic screenshots.
    #[arg(long, value_name = "TERMS")]
    pub filter: Option<String>,
    /// Live http(s) server URL for --agentic screenshot capture.
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Comma-separated WxH viewports for --agentic screenshot capture.
    #[arg(long, value_name = "LIST")]
    pub viewports: Option<String>,
    /// Color scheme for --agentic screenshot capture (default: dark).
    #[arg(long, value_enum, value_name = "SCHEME")]
    pub scheme: Option<MapScheme>,
    /// Print the resolved stage plan without executing scripts or writing files.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Additional arguments forwarded verbatim to tools/verify/test.sh.
    #[arg(last = true, allow_hyphen_values = true, value_name = "ARGS")]
    pub extra: Vec<String>,
}

/// One planned verification stage emitted by `imp test --dry-run`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PlannedStage {
    pub id: &'static str,
    pub program: String,
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Resolved execution plan emitted by `imp test --dry-run --json`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TestPlan {
    pub schema: &'static str,
    pub repo_root: String,
    pub dry_run: bool,
    pub stages: Vec<PlannedStage>,
}

#[derive(Debug, Deserialize)]
struct CoverageReportSubset {
    #[serde(default)]
    affected_files: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StageSelection {
    affected: bool,
    checks: bool,
    compile: bool,
    test: bool,
    mutants: bool,
    visual: bool,
    agentic: bool,
}

impl StageSelection {
    fn from_args(args: &TestArgs) -> Self {
        let affected = args.affected.is_some() || !args.files.is_empty();
        let visual = args.visual || args.visual_tier.is_some();
        let checks = args.checks || args.all;
        let compile = args.compile || args.all;
        let mutants = args.mutants;
        let agentic = args.agentic;
        let explicit_non_test = checks || compile || mutants || visual || agentic;
        let explicit_test_trigger = args.all
            || args.ui
            || args.full_ui
            || args.require_cdp
            || args.include_quarantined
            || (args.target.is_some() && !compile)
            || (args.fast && !checks && !compile);
        let test = !explicit_non_test || explicit_test_trigger;
        Self { affected, checks, compile, test, mutants, visual, agentic }
    }

    fn has_deterministic(self) -> bool {
        self.checks || self.compile || self.test || self.mutants
    }
}

pub(super) fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn is_impromptu_checkout(dir: &Path) -> bool {
    dir.join("Cargo.toml").is_file() && dir.join(VERIFY_REL_DIR).is_dir()
}

/// Resolves an Impromptu checkout root strictly from explicit `--repo` or `cwd` ancestors.
pub fn resolve_repo_root(explicit: Option<&Path>, cwd: &Path) -> Result<PathBuf, VerifyCliError> {
    if let Some(raw) = explicit {
        let candidate = if raw.is_absolute() { raw.to_path_buf() } else { cwd.join(raw) };
        if !candidate.exists() {
            return Err(VerifyCliError::fail(format!(
                "--repo path '{}' does not exist; pass an Impromptu checkout root",
                raw.display()
            )));
        }
        if !candidate.is_dir() {
            return Err(VerifyCliError::fail(format!(
                "--repo path '{}' is not a directory; pass an Impromptu checkout root",
                raw.display()
            )));
        }
        if !is_impromptu_checkout(&candidate) {
            return Err(VerifyCliError::fail(format!(
                "'{}' is not an Impromptu checkout (expected Cargo.toml and {VERIFY_REL_DIR}/); pass --repo <DIR> pointing at the repository root",
                candidate.display()
            )));
        }
        return fs::canonicalize(&candidate).map_err(|e| {
            VerifyCliError::fail(format!("failed to resolve --repo '{}': {e}", candidate.display()))
        });
    }

    for ancestor in cwd.ancestors() {
        if is_impromptu_checkout(ancestor) {
            return fs::canonicalize(ancestor).map_err(|e| {
                VerifyCliError::fail(format!(
                    "failed to resolve repository root '{}': {e}",
                    ancestor.display()
                ))
            });
        }
    }
    Err(VerifyCliError::fail(format!(
        "not inside an Impromptu checkout (searched '{}' and parent directories for Cargo.toml and {VERIFY_REL_DIR}/); run inside a checkout or pass --repo <DIR>",
        cwd.display()
    )))
}

/// Resolves and validates an executable script under `<repo>/tools/verify/`.
pub fn resolve_verifier_script(repo: &Path, name: &str) -> Result<PathBuf, VerifyCliError> {
    let script = repo.join(VERIFY_REL_DIR).join(name);
    if !script.is_file() {
        return Err(VerifyCliError::missing(format!(
            "missing verifier script '{}'; verify the checkout or pass --repo <DIR>",
            script.display()
        )));
    }
    if !is_executable(&script) {
        return Err(VerifyCliError::missing(format!(
            "verifier script '{}' is not executable (run `chmod +x {}`)",
            script.display(),
            script.display()
        )));
    }
    Ok(script)
}

fn resolve_map_script(repo: &Path) -> Result<PathBuf, VerifyCliError> {
    let script = resolve_verifier_script(repo, "map.sh")?;
    let entry = repo.join(VERIFY_REL_DIR).join("map.ts");
    if !entry.is_file() {
        return Err(VerifyCliError::missing(format!(
            "missing map entrypoint '{}'; verify the checkout or pass --repo <DIR>",
            entry.display()
        )));
    }
    Ok(script)
}

fn absolutize(cwd: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn push_opt(argv: &mut Vec<String>, flag: &str, value: Option<&str>) {
    if let Some(v) = value {
        argv.push(flag.to_string());
        argv.push(v.to_string());
    }
}

fn push_path(argv: &mut Vec<String>, flag: &str, path: Option<&Path>) {
    if let Some(p) = path {
        argv.push(flag.to_string());
        argv.push(p.to_string_lossy().into_owned());
    }
}

fn validate_http_url(flag: &str, raw: &str) -> Result<(), VerifyCliError> {
    let parsed = reqwest::Url::parse(raw).map_err(|_| {
        VerifyCliError::usage(format!("{flag} must be a valid http:// or https:// URL"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(VerifyCliError::usage(format!(
            "{flag} must use http:// or https:// (got '{}://')",
            parsed.scheme()
        )));
    }
    Ok(())
}

/// Converts a child [`ExitStatus`] into a POSIX-style `u8` exit code without losing signals.
pub fn exit_code_from_status(status: ExitStatus) -> u8 {
    if let Some(code) = status.code() {
        return u8::try_from(code.clamp(0, 255)).unwrap_or(1);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            let offset = u8::try_from(sig.clamp(1, 127)).unwrap_or(1);
            return 128u8.saturating_add(offset);
        }
    }
    1
}

fn map_spawn_error(program: &str, err: std::io::Error) -> VerifyCliError {
    match err.kind() {
        std::io::ErrorKind::NotFound => VerifyCliError::missing(format!(
            "failed to run '{program}': executable or interpreter not found (ensure it and bash are installed and on PATH)"
        )),
        std::io::ErrorKind::PermissionDenied => VerifyCliError::new(
            126,
            format!("failed to run '{program}': permission denied"),
        ),
        _ => VerifyCliError::fail(format!("failed to spawn '{program}': {err}")),
    }
}

async fn run_inherited(
    program: &str,
    args: &[String],
    cwd: &Path,
) -> Result<u8, VerifyCliError> {
    let status = Command::new(program)
        .args(args)
        .current_dir(cwd)
        // Lets map.ts list this binary's commands in map.json.
        .envs(std::env::current_exe().ok().map(|exe| ("IMP_MAP_BIN", exe)))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .await
        .map_err(|e| map_spawn_error(program, e))?;
    Ok(exit_code_from_status(status))
}

fn split_file_list(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in raw {
        for part in entry.split([',', ';', '\n']) {
            let trimmed = part.trim();
            if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

/// Validates `imp map` flags and builds the argv forwarded to `tools/verify/map.sh`.
pub fn build_map_argv(
    args: &MapArgs,
    repo: &Path,
    cwd: &Path,
    fmt: OutputFormat,
) -> Result<Vec<String>, VerifyCliError> {
    validate_map_args(args)?;
    let mut argv = Vec::new();
    let sub_extra: &[String] = match &args.command {
        Some(MapCommand::Extract { extra }) => {
            argv.push("extract".to_string());
            extra
        }
        Some(MapCommand::Coverage { extra }) => {
            argv.push("coverage".to_string());
            extra
        }
        None => {
            if args.coverage {
                argv.push("coverage".to_string());
            }
            &[]
        }
    };

    let target_root = args.root.as_deref().map_or_else(|| repo.to_path_buf(), |p| absolutize(cwd, p));
    push_path(&mut argv, "--root", Some(&target_root));
    push_opt(&mut argv, "--scope", args.scope.as_deref());
    let out_abs = args.out.as_deref().map(|p| absolutize(cwd, p));
    push_path(&mut argv, "--out", out_abs.as_deref());
    let tsc_abs = args.tsc.as_deref().map(|p| absolutize(cwd, p));
    push_path(&mut argv, "--tsc", tsc_abs.as_deref());
    if args.holes {
        argv.push("--holes".to_string());
    }
    if let Some(n) = args.max_holes {
        push_opt(&mut argv, "--max-holes", Some(&n.to_string()));
    }
    if args.fail_on_holes {
        argv.push("--fail-on-holes".to_string());
    }
    if let Some(ref base) = args.affected {
        argv.push("--affected".to_string());
        if !base.is_empty() {
            argv.push(base.clone());
        }
    }
    for f in &args.files {
        push_opt(&mut argv, "--files", Some(f));
    }
    if args.checklist {
        argv.push("--checklist".to_string());
    }
    let effective_fmt = args.format.or_else(|| {
        matches!(fmt, OutputFormat::Json | OutputFormat::Jsonl).then_some(MapFormat::Json)
    });
    push_opt(&mut argv, "--format", effective_fmt.map(MapFormat::as_str));
    if args.live {
        argv.push("--live".to_string());
    }
    push_opt(&mut argv, "--live-mode", args.live_mode.map(MapLiveMode::as_str));
    let imp_bin_abs = args.imp_bin.as_deref().map(|p| absolutize(cwd, p)).or_else(|| {
        // These modes start `imp` themselves; default to the binary being run.
        (args.explore || args.check || args.cli).then(|| std::env::current_exe().ok()).flatten()
    });
    push_path(&mut argv, "--imp-bin", imp_bin_abs.as_deref());
    push_opt(&mut argv, "--url", args.url.as_deref());
    if args.screenshots {
        argv.push("--screenshots".to_string());
    }
    if args.explore {
        argv.push("--explore".to_string());
    }
    if args.check {
        argv.push("--check".to_string());
    }
    if args.cli {
        argv.push("--cli".to_string());
    }
    push_opt(&mut argv, "--filter", args.filter.as_deref());
    push_opt(&mut argv, "--viewports", args.viewports.as_deref());
    push_opt(&mut argv, "--scheme", args.scheme.map(MapScheme::as_str));
    if let Some(ms) = args.timeout_ms {
        push_opt(&mut argv, "--timeout-ms", Some(&ms.to_string()));
    }
    argv.extend(args.extra.iter().cloned());
    argv.extend(sub_extra.iter().cloned());
    Ok(argv)
}

fn validate_map_args(args: &MapArgs) -> Result<(), VerifyCliError> {
    if args.coverage && matches!(args.command, Some(MapCommand::Extract { .. })) {
        return Err(VerifyCliError::usage(
            "--coverage cannot be combined with `imp map extract`; use `imp map coverage`",
        ));
    }
    if args.screenshots && args.out.is_none() {
        return Err(VerifyCliError::usage("--screenshots requires --out <DIR>"));
    }
    if (args.explore || (args.check && !args.cli)) && args.out.is_none() {
        return Err(VerifyCliError::usage("--explore and --check require --out <DIR>"));
    }
    if (args.explore || (args.check && !args.cli)) && args.url.is_some() {
        return Err(VerifyCliError::usage(
            "--explore operates every control, so it cannot target --url",
        ));
    }
    if args.live_mode == Some(MapLiveMode::Url) && args.url.is_none() {
        return Err(VerifyCliError::usage("--live-mode url requires --url <URL>"));
    }
    if let Some(ref url) = args.url {
        validate_http_url("--url", url)?;
    }
    if args.timeout_ms == Some(0) {
        return Err(VerifyCliError::usage("--timeout-ms must be a positive integer"));
    }
    Ok(())
}

/// Runs `imp map`, returning the child process exit code or a structured pre-run error.
pub async fn run_map_command_typed(
    args: &MapArgs,
    fmt: OutputFormat,
) -> Result<u8, VerifyCliError> {
    validate_map_args(args)?;
    let cwd = std::env::current_dir()
        .map_err(|e| VerifyCliError::fail(format!("failed to read current directory: {e}")))?;
    let repo = resolve_repo_root(args.repo.as_deref(), &cwd)?;
    let script = resolve_map_script(&repo)?;
    let argv = build_map_argv(args, &repo, &cwd, fmt)?;
    let program = script.to_string_lossy().into_owned();
    run_inherited(&program, &argv, &repo).await
}

/// Runs `imp map`, emitting formatted diagnostics on pre-run errors and returning the exit code.
pub async fn run_map_command_exit(args: &MapArgs, fmt: OutputFormat) -> u8 {
    match run_map_command_typed(args, fmt).await {
        Ok(code) => code,
        Err(err) => {
            style::emit_error(&err.message, err.code);
            err.code
        }
    }
}

/// JSON Schema enforced on `imp run --output-schema` for default `imp test --agentic` judging.
pub fn agentic_verdict_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["verdict", "summary", "findings"],
        "properties": {
            "verdict": {
                "type": "string",
                "enum": ["pass", "fail"]
            },
            "summary": {
                "type": "string"
            },
            "findings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["severity", "item", "detail"],
                    "properties": {
                        "severity": {
                            "type": "string",
                            "enum": ["P0", "P1", "P2", "P3"]
                        },
                        "item": { "type": "string" },
                        "detail": { "type": "string" }
                    }
                }
            }
        }
    })
}

fn parse_judge_cmd(raw: &str) -> Result<Vec<String>, VerifyCliError> {
    let words = shlex::split(raw).ok_or_else(|| {
        VerifyCliError::usage("--judge-cmd has invalid quoting (unterminated quote or escape)")
    })?;
    if words.is_empty() || words[0].trim().is_empty() {
        return Err(VerifyCliError::usage("--judge-cmd must specify a non-empty executable"));
    }
    Ok(words)
}

fn validate_test_args(
    args: &TestArgs,
    sel: StageSelection,
) -> Result<Option<Vec<String>>, VerifyCliError> {
    if args.skip_build_fe && !sel.checks {
        return Err(VerifyCliError::usage("--skip-build-fe requires --checks or --all"));
    }
    if args.scope.is_some() && !sel.affected && !sel.agentic {
        return Err(VerifyCliError::usage("--scope requires --affected, --files, or --agentic"));
    }
    if args.fail_on_holes && !sel.affected && !sel.agentic {
        return Err(VerifyCliError::usage(
            "--fail-on-holes requires --affected, --files, or --agentic",
        ));
    }
    if !sel.agentic {
        let agentic_only = [
            ("--rubric", args.rubric.is_some()),
            ("--judge-cmd", args.judge_cmd.is_some()),
            ("--prepare-only", args.prepare_only),
            ("--no-screenshots", args.no_screenshots),
            ("--filter", args.filter.is_some()),
            ("--url", args.url.is_some()),
            ("--viewports", args.viewports.is_some()),
            ("--scheme", args.scheme.is_some()),
        ];
        for (flag, set) in agentic_only {
            if set {
                return Err(VerifyCliError::usage(format!("{flag} requires --agentic")));
            }
        }
    } else if args.out.is_none() {
        return Err(VerifyCliError::usage(
            "--agentic requires --out <DIR> for checklist, screenshot, and rubric artifacts",
        ));
    }
    if let Some(ref url) = args.url {
        validate_http_url("--url", url)?;
    }
    if !args.extra.is_empty() && !sel.test {
        return Err(VerifyCliError::usage(
            "trailing arguments after '--' require a test.sh stage (omit stage-only flags or pass --all)",
        ));
    }
    args.judge_cmd.as_deref().map(parse_judge_cmd).transpose()
}

fn resolve_rubric_path(
    args: &TestArgs,
    repo: &Path,
    cwd: &Path,
) -> Result<Option<PathBuf>, VerifyCliError> {
    if let Some(ref raw) = args.rubric {
        let abs = absolutize(cwd, raw);
        if !abs.is_file() {
            return Err(VerifyCliError::fail(format!(
                "--rubric file '{}' does not exist or is not a regular file",
                abs.display()
            )));
        }
        return Ok(Some(abs));
    }
    let default_rubric = repo.join(DEFAULT_RUBRIC_REL);
    Ok(default_rubric.is_file().then_some(default_rubric))
}

struct ResolvedTestScripts {
    map: Option<PathBuf>,
    checks: Option<PathBuf>,
    compile: Option<PathBuf>,
    test: Option<PathBuf>,
    mutants: Option<PathBuf>,
    visual: Option<PathBuf>,
}

impl ResolvedTestScripts {
    fn resolve(repo: &Path, sel: StageSelection) -> Result<Self, VerifyCliError> {
        Ok(Self {
            map: if sel.affected || sel.agentic { Some(resolve_map_script(repo)?) } else { None },
            checks: if sel.checks {
                Some(resolve_verifier_script(repo, "doctor.sh")?)
            } else {
                None
            },
            compile: if sel.compile {
                Some(resolve_verifier_script(repo, "compile.sh")?)
            } else {
                None
            },
            test: if sel.test { Some(resolve_verifier_script(repo, "test.sh")?) } else { None },
            mutants: if sel.mutants {
                Some(resolve_verifier_script(repo, "mutants.sh")?)
            } else {
                None
            },
            visual: if sel.visual {
                Some(resolve_verifier_script(repo, "visual_checks.sh")?)
            } else {
                None
            },
        })
    }
}

fn build_test_map_argv(
    args: &TestArgs,
    repo: &Path,
    out_dir: &Path,
    checklist: bool,
    screenshots: bool,
) -> Vec<String> {
    let mut argv = vec!["coverage".to_string()];
    push_path(&mut argv, "--root", Some(repo));
    push_opt(&mut argv, "--scope", args.scope.as_deref());
    push_path(&mut argv, "--out", Some(out_dir));
    if let Some(ref base) = args.affected {
        argv.push("--affected".to_string());
        if !base.is_empty() {
            argv.push(base.clone());
        }
    }
    for f in &args.files {
        push_opt(&mut argv, "--files", Some(f));
    }
    if args.fail_on_holes {
        argv.push("--fail-on-holes".to_string());
    }
    if checklist {
        argv.push("--checklist".to_string());
        push_opt(&mut argv, "--format", Some("both"));
    }
    if screenshots {
        argv.push("--screenshots".to_string());
        push_opt(&mut argv, "--filter", args.filter.as_deref());
        push_opt(&mut argv, "--url", args.url.as_deref());
        push_opt(&mut argv, "--viewports", args.viewports.as_deref());
        push_opt(&mut argv, "--scheme", args.scheme.map(MapScheme::as_str));
    }
    argv
}

fn build_checks_argv(args: &TestArgs, affected: bool, files: &[String]) -> Vec<String> {
    let mut argv = vec!["--strict".to_string()];
    if args.fast || affected {
        argv.push("--changed-only".to_string());
    }
    if !files.is_empty() {
        push_opt(&mut argv, "--files", Some(&files.join(",")));
    }
    if args.skip_build_fe {
        argv.push("--skip-build-fe".to_string());
    }
    argv
}

fn build_compile_argv(args: &TestArgs, affected: bool, files: &[String]) -> Vec<String> {
    let mut argv = Vec::new();
    if args.fast || affected {
        argv.push("--changed-only".to_string());
    }
    if !files.is_empty() {
        push_opt(&mut argv, "--files", Some(&files.join(",")));
    }
    if let Some(ref target) = args.target {
        argv.push(target.clone());
    }
    argv
}

fn build_test_sh_argv(args: &TestArgs, affected: bool, files: &[String]) -> Vec<String> {
    let mut argv = Vec::new();
    if (args.fast || affected) && !args.ui && !args.full_ui {
        argv.push("--fast".to_string());
    }
    if args.ui {
        argv.push("--ui".to_string());
    }
    if args.full_ui {
        argv.push("--full-ui".to_string());
    }
    if args.require_cdp {
        argv.push("--require-cdp".to_string());
    }
    if args.include_quarantined {
        argv.push("--include-quarantined".to_string());
    }
    for f in files {
        push_opt(&mut argv, "--changed-file", Some(f));
    }
    if let Some(ref target) = args.target {
        argv.push(target.clone());
    }
    if !args.extra.is_empty() {
        argv.push("--".to_string());
        argv.extend(args.extra.iter().cloned());
    }
    argv
}

fn build_visual_argv(args: &TestArgs, repo: &Path, visual_out: Option<&Path>) -> Vec<String> {
    let tier = args.visual_tier.unwrap_or(VisualTier::Frontend);
    let mut argv = vec!["run".to_string()];
    push_path(&mut argv, "--root", Some(repo));
    push_opt(&mut argv, "--tier", Some(tier.as_str()));
    push_path(&mut argv, "--out-dir", visual_out);
    argv
}

fn build_judge_invocation(
    judge_words: Option<&[String]>,
    out_dir: &Path,
    cfg: Option<&Path>,
    imp_bin: &Path,
) -> (String, Vec<String>, bool) {
    let plan_path = out_dir.join("agentic-plan.json");
    if let Some(words) = judge_words {
        let mut argv = words[1..].to_vec();
        argv.push(plan_path.to_string_lossy().into_owned());
        return (words[0].clone(), argv, false);
    }
    let schema_path = out_dir.join("agentic-schema.json");
    let prompt_path = out_dir.join("agentic-prompt.md");
    let mut argv = Vec::new();
    push_path(&mut argv, "--config", cfg);
    argv.push("run".to_string());
    push_opt(&mut argv, "--output-format", Some("json"));
    push_path(&mut argv, "--output-schema", Some(&schema_path));
    let prompt = format!(
        "Execute the agentic verification instructions in {} using the artifact manifest in {}. Return the structured verdict via return_output.",
        prompt_path.display(),
        plan_path.display()
    );
    push_opt(&mut argv, "-p", Some(&prompt));
    (imp_bin.to_string_lossy().into_owned(), argv, true)
}

fn read_affected_files(coverage_path: &Path) -> Result<Vec<String>, VerifyCliError> {
    let raw = fs::read_to_string(coverage_path).map_err(|e| {
        VerifyCliError::fail(format!(
            "map stage did not produce readable '{}': {e}",
            coverage_path.display()
        ))
    })?;
    let parsed: CoverageReportSubset = serde_json::from_str(&raw).map_err(|e| {
        VerifyCliError::fail(format!(
            "invalid JSON in map coverage report '{}': {e}",
            coverage_path.display()
        ))
    })?;
    let Some(files) = parsed.affected_files else {
        return Err(VerifyCliError::fail(format!(
            "map coverage report '{}' is missing 'affected_files' (expected --affected output)",
            coverage_path.display()
        )));
    };
    Ok(files
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect())
}

struct AgenticBundlePaths<'a> {
    repo: &'a Path,
    out_dir: &'a Path,
    map_dir: &'a Path,
    visual_dir: Option<&'a Path>,
    rubric: Option<&'a Path>,
    screenshots: bool,
}

fn write_agentic_bundle(paths: &AgenticBundlePaths<'_>) -> Result<PathBuf, VerifyCliError> {
    fs::create_dir_all(paths.out_dir).map_err(|e| {
        VerifyCliError::fail(format!(
            "failed to create --out directory '{}': {e}",
            paths.out_dir.display()
        ))
    })?;
    let plan_path = paths.out_dir.join("agentic-plan.json");
    let prompt_path = paths.out_dir.join("agentic-prompt.md");
    let schema_path = paths.out_dir.join("agentic-schema.json");
    let gallery = paths.screenshots.then(|| paths.map_dir.join("index.html"));
    let visual_report = paths.visual_dir.map(|d| d.join("visual-report.json"));
    let schema = agentic_verdict_schema();

    let plan = json!({
        "schema": AGENTIC_PLAN_SCHEMA,
        "repo_root": paths.repo,
        "out_dir": paths.out_dir,
        "rubric": paths.rubric,
        "screenshots_enabled": paths.screenshots,
        "artifacts": {
            "map_json": paths.map_dir.join("map.json"),
            "coverage_json": paths.map_dir.join("coverage.json"),
            "coverage_holes_md": paths.map_dir.join("coverage_holes.md"),
            "checklist_json": paths.map_dir.join("checklist.json"),
            "checklist_md": paths.map_dir.join("checklist.md"),
            "screenshot_gallery": gallery,
            "visual_report_json": visual_report,
        },
        "verdict_schema_path": schema_path,
        "prompt_path": prompt_path,
    });

    let rubric_line = match paths.rubric {
        Some(r) => format!("- Rubric: `{}`", r.display()),
        None => "- Rubric: none found (evaluate checklist flows, visual defects, and layout/accessibility regressions directly)".to_string(),
    };
    let gallery_line = match &gallery {
        Some(g) => format!("- Screenshot gallery: `{}` (plus sibling PNGs in `{}`)", g.display(), paths.map_dir.display()),
        None => "- Screenshots: skipped (`--no-screenshots`)".to_string(),
    };
    let visual_line = match &visual_report {
        Some(v) => format!("- Visual checks report: `{}`\n", v.display()),
        None => String::new(),
    };
    let prompt_md = format!(
        "# Impromptu Agentic Verification\n\n\
         Inspect every artifact below and evaluate affected views, modals, endpoints, and user flows.\n\
         Report `verdict: \"fail\"` on any P0/P1 visual, interaction, accessibility, or flow defect; \
         otherwise report `verdict: \"pass\"` with any P2/P3 notes in `findings`.\n\n\
         ## Inputs\n\
         - Repository root: `{}`\n\
         - Checklist (Markdown): `{}`\n\
         - Checklist (JSON): `{}`\n\
         - Coverage report: `{}`\n\
         {gallery_line}\n\
         {visual_line}\
         {rubric_line}\n\
         - Verdict schema: `{}`\n",
        paths.repo.display(),
        paths.map_dir.join("checklist.md").display(),
        paths.map_dir.join("checklist.json").display(),
        paths.map_dir.join("coverage.json").display(),
        schema_path.display(),
    );

    let write_json = |path: &Path, val: &Value| -> Result<(), VerifyCliError> {
        let mut text = serde_json::to_string_pretty(val)
            .map_err(|e| VerifyCliError::fail(format!("failed to serialize {}: {e}", path.display())))?;
        text.push('\n');
        fs::write(path, text)
            .map_err(|e| VerifyCliError::fail(format!("failed to write '{}': {e}", path.display())))
    };
    write_json(&schema_path, &schema)?;
    write_json(&plan_path, &plan)?;
    fs::write(&prompt_path, prompt_md).map_err(|e| {
        VerifyCliError::fail(format!("failed to write '{}': {e}", prompt_path.display()))
    })?;
    Ok(plan_path)
}

/// Evaluates `imp run --output-format json` stdout for a structured agentic `"pass"` verdict.
pub fn evaluate_agentic_run_output(stdout: &str) -> Result<bool, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err("agentic judge emitted empty stdout (expected JSON verdict)".into());
    }
    let parsed: Value = serde_json::from_str(trimmed)
        .map_err(|e| format!("agentic judge emitted invalid JSON: {e}"))?;
    if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
        let detail = parsed.get("error").and_then(Value::as_str).unwrap_or("ok != true");
        return Err(format!("agentic judge run did not succeed: {detail}"));
    }
    let output = parsed
        .get("output")
        .ok_or_else(|| "agentic judge JSON is missing 'output'".to_string())?;
    let payload: Value = match output {
        Value::Object(_) => output.clone(),
        Value::String(s) => serde_json::from_str(s)
            .map_err(|e| format!("agentic judge output string is not valid JSON: {e}"))?,
        _ => return Err("agentic judge 'output' must be a JSON object".into()),
    };
    match payload.get("verdict").and_then(Value::as_str) {
        Some("pass") => Ok(true),
        Some("fail") => Ok(false),
        _ => Err("agentic judge output is missing verdict ('pass' or 'fail')".into()),
    }
}

async fn run_default_imp_judge(
    program: &str,
    args: &[String],
    cwd: &Path,
) -> Result<u8, VerifyCliError> {
    let output = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
        .await
        .map_err(|e| map_spawn_error(program, e))?;
    if !output.stdout.is_empty() {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&output.stdout);
        let _ = out.flush();
    }
    let code = exit_code_from_status(output.status);
    if code != 0 {
        return Ok(code);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    match evaluate_agentic_run_output(&text) {
        Ok(true) => Ok(0),
        Ok(false) => {
            eprintln!("imp test: agentic verification reported verdict=fail");
            Ok(1)
        }
        Err(msg) => Err(VerifyCliError::fail(msg)),
    }
}

struct PlanContext<'a> {
    args: &'a TestArgs,
    sel: StageSelection,
    repo: &'a Path,
    scripts: &'a ResolvedTestScripts,
    out_dir: Option<&'a Path>,
    map_dir: &'a Path,
    visual_dir: Option<&'a Path>,
    judge_words: Option<&'a [String]>,
    cfg: Option<&'a Path>,
    imp_bin: &'a Path,
}

fn build_dry_run_plan(ctx: &PlanContext<'_>) -> TestPlan {
    let mut stages = Vec::new();
    let explicit_files = split_file_list(&ctx.args.files);
    let screenshots = ctx.sel.agentic && !ctx.args.no_screenshots;
    let split_capture = ctx.sel.affected && ctx.sel.agentic && ctx.sel.has_deterministic();
    let dyn_note = if ctx.sel.affected && explicit_files.is_empty() {
        Some("receives affected files from map coverage.json at runtime".to_string())
    } else {
        None
    };

    if ctx.sel.affected {
        if let Some(ref map_sh) = ctx.scripts.map {
            let include_agentic = ctx.sel.agentic && !split_capture;
            stages.push(PlannedStage {
                id: "map",
                program: map_sh.to_string_lossy().into_owned(),
                args: build_test_map_argv(
                    ctx.args,
                    ctx.repo,
                    ctx.map_dir,
                    include_agentic,
                    include_agentic && screenshots,
                ),
                note: None,
            });
        }
    }
    if let Some(ref sh) = ctx.scripts.checks {
        stages.push(PlannedStage {
            id: "checks",
            program: sh.to_string_lossy().into_owned(),
            args: build_checks_argv(ctx.args, ctx.sel.affected, &explicit_files),
            note: dyn_note.clone(),
        });
    }
    if let Some(ref sh) = ctx.scripts.compile {
        stages.push(PlannedStage {
            id: "compile",
            program: sh.to_string_lossy().into_owned(),
            args: build_compile_argv(ctx.args, ctx.sel.affected, &explicit_files),
            note: dyn_note.clone(),
        });
    }
    if let Some(ref sh) = ctx.scripts.test {
        stages.push(PlannedStage {
            id: "test",
            program: sh.to_string_lossy().into_owned(),
            args: build_test_sh_argv(ctx.args, ctx.sel.affected, &explicit_files),
            note: dyn_note,
        });
    }
    if let Some(ref sh) = ctx.scripts.mutants {
        stages.push(PlannedStage {
            id: "mutants",
            program: sh.to_string_lossy().into_owned(),
            args: Vec::new(),
            note: None,
        });
    }
    if let Some(ref sh) = ctx.scripts.visual {
        stages.push(PlannedStage {
            id: "visual",
            program: sh.to_string_lossy().into_owned(),
            args: build_visual_argv(ctx.args, ctx.repo, ctx.visual_dir),
            note: None,
        });
    }
    if ctx.sel.agentic {
        if !ctx.sel.affected || split_capture {
            if let Some(ref map_sh) = ctx.scripts.map {
                stages.push(PlannedStage {
                    id: "map-capture",
                    program: map_sh.to_string_lossy().into_owned(),
                    args: build_test_map_argv(ctx.args, ctx.repo, ctx.map_dir, true, screenshots),
                    note: None,
                });
            }
        }
        if let Some(out_dir) = ctx.out_dir {
            if !ctx.args.prepare_only {
                let (program, argv, _) =
                    build_judge_invocation(ctx.judge_words, out_dir, ctx.cfg, ctx.imp_bin);
                stages.push(PlannedStage {
                    id: "agentic",
                    program,
                    args: argv,
                    note: Some(format!(
                        "writes agentic-plan.json, agentic-prompt.md, and agentic-schema.json in {}",
                        out_dir.display()
                    )),
                });
            }
        }
    }
    TestPlan {
        schema: TEST_PLAN_SCHEMA,
        repo_root: ctx.repo.to_string_lossy().into_owned(),
        dry_run: true,
        stages,
    }
}

fn print_dry_run_plan(plan: &TestPlan, fmt: OutputFormat) -> Result<(), VerifyCliError> {
    if matches!(fmt, OutputFormat::Json | OutputFormat::Jsonl) {
        return style::print_json(plan).map_err(VerifyCliError::fail);
    }
    println!("imp test (dry-run) repo={}", plan.repo_root);
    for (idx, stage) in plan.stages.iter().enumerate() {
        let joined = if stage.args.is_empty() {
            stage.program.clone()
        } else {
            format!("{} {}", stage.program, stage.args.join(" "))
        };
        println!("  {}. [{}] {joined}", idx + 1, stage.id);
        if let Some(ref note) = stage.note {
            println!("     note: {note}");
        }
    }
    Ok(())
}

/// Runs `imp test`, returning the exact exit code or a structured pre-run error.
pub async fn run_test_command_typed(
    args: &TestArgs,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> Result<u8, VerifyCliError> {
    let sel = StageSelection::from_args(args);
    let judge_words = validate_test_args(args, sel)?;
    let cwd = std::env::current_dir()
        .map_err(|e| VerifyCliError::fail(format!("failed to read current directory: {e}")))?;
    let repo = resolve_repo_root(args.repo.as_deref(), &cwd)?;
    let scripts = ResolvedTestScripts::resolve(&repo, sel)?;
    let rubric = if sel.agentic { resolve_rubric_path(args, &repo, &cwd)? } else { None };
    let out_abs = args.out.as_deref().map(|p| absolutize(&cwd, p));
    let cfg_abs = cfg.map(|p| absolutize(&cwd, p));
    let cfg = cfg_abs.as_deref();
    let visual_dir = out_abs.as_ref().map(|d| {
        if sel.agentic || sel.affected {
            d.join("visual")
        } else {
            d.clone()
        }
    });
    let imp_bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("imp"));

    if args.dry_run {
        let map_dir = out_abs
            .as_ref()
            .map_or_else(|| PathBuf::from("<tmp>/map"), |d| d.join("map"));
        let plan = build_dry_run_plan(&PlanContext {
            args,
            sel,
            repo: &repo,
            scripts: &scripts,
            out_dir: out_abs.as_deref(),
            map_dir: &map_dir,
            visual_dir: visual_dir.as_deref(),
            judge_words: judge_words.as_deref(),
            cfg,
            imp_bin: &imp_bin,
        });
        print_dry_run_plan(&plan, fmt)?;
        return Ok(0);
    }

    let tmp_map = if (sel.affected || sel.agentic) && out_abs.is_none() {
        Some(tempfile::tempdir().map_err(|e| {
            VerifyCliError::fail(format!("failed to create temporary map directory: {e}"))
        })?)
    } else {
        None
    };
    let map_dir = match (&out_abs, &tmp_map) {
        (Some(d), _) => d.join("map"),
        (None, Some(t)) => t.path().join("map"),
        (None, None) => PathBuf::new(),
    };

    let screenshots = sel.agentic && !args.no_screenshots;
    let split_capture = sel.affected && sel.agentic && sel.has_deterministic();
    let mut affected_files: Vec<String> = Vec::new();

    if sel.affected {
        let map_sh = scripts.map.as_deref().ok_or_else(|| {
            VerifyCliError::missing("missing resolved tools/verify/map.sh")
        })?;
        let include_agentic = sel.agentic && !split_capture;
        let argv = build_test_map_argv(
            args,
            &repo,
            &map_dir,
            include_agentic,
            include_agentic && screenshots,
        );
        let code = run_inherited(&map_sh.to_string_lossy(), &argv, &repo).await?;
        if code != 0 {
            return Ok(code);
        }
        affected_files = read_affected_files(&map_dir.join("coverage.json"))?;
    }

    let skip_empty_affected =
        sel.affected && affected_files.is_empty() && args.target.is_none() && !args.ui && !args.full_ui;
    if skip_empty_affected && (sel.checks || sel.compile || sel.test) {
        println!("imp test: 0 affected files reported by map; skipping scoped checks/tests");
    } else {
        if let Some(ref sh) = scripts.checks {
            let argv = build_checks_argv(args, sel.affected, &affected_files);
            let code = run_inherited(&sh.to_string_lossy(), &argv, &repo).await?;
            if code != 0 {
                return Ok(code);
            }
        }
        if let Some(ref sh) = scripts.compile {
            let argv = build_compile_argv(args, sel.affected, &affected_files);
            let code = run_inherited(&sh.to_string_lossy(), &argv, &repo).await?;
            if code != 0 {
                return Ok(code);
            }
        }
        if let Some(ref sh) = scripts.test {
            let argv = build_test_sh_argv(args, sel.affected, &affected_files);
            let code = run_inherited(&sh.to_string_lossy(), &argv, &repo).await?;
            if code != 0 {
                return Ok(code);
            }
        }
    }
    if let Some(ref sh) = scripts.mutants {
        let code = run_inherited(&sh.to_string_lossy(), &[], &repo).await?;
        if code != 0 {
            return Ok(code);
        }
    }
    if let Some(ref sh) = scripts.visual {
        let argv = build_visual_argv(args, &repo, visual_dir.as_deref());
        let code = run_inherited(&sh.to_string_lossy(), &argv, &repo).await?;
        if code != 0 {
            return Ok(code);
        }
    }
    if sel.agentic {
        let out_dir = out_abs
            .as_deref()
            .ok_or_else(|| VerifyCliError::usage("--agentic requires --out <DIR>"))?;
        if !sel.affected || split_capture {
            let map_sh = scripts.map.as_deref().ok_or_else(|| {
                VerifyCliError::missing("missing resolved tools/verify/map.sh")
            })?;
            let argv = build_test_map_argv(args, &repo, &map_dir, true, screenshots);
            let code = run_inherited(&map_sh.to_string_lossy(), &argv, &repo).await?;
            if code != 0 {
                return Ok(code);
            }
        }
        let plan_path = write_agentic_bundle(&AgenticBundlePaths {
            repo: &repo,
            out_dir,
            map_dir: &map_dir,
            visual_dir: sel.visual.then_some(visual_dir.as_deref()).flatten(),
            rubric: rubric.as_deref(),
            screenshots,
        })?;
        if args.prepare_only {
            println!("imp test: prepared agentic verification bundle at {}", plan_path.display());
            return Ok(0);
        }
        let (program, argv, is_default_imp) =
            build_judge_invocation(judge_words.as_deref(), out_dir, cfg, &imp_bin);
        if is_default_imp {
            return run_default_imp_judge(&program, &argv, &repo).await;
        }
        return run_inherited(&program, &argv, &repo).await;
    }
    Ok(0)
}

/// Runs `imp test`, emitting formatted diagnostics on pre-run errors and returning the exit code.
pub async fn run_test_command_exit(
    args: &TestArgs,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> u8 {
    match run_test_command_typed(args, cfg, fmt).await {
        Ok(code) => code,
        Err(err) => {
            style::emit_error(&err.message, err.code);
            err.code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_verify_agentic_schema_passes_core_validator() {
        let schema = agentic_verdict_schema();
        impromptu_core::rpc::validate_schema_definition(&schema)
            .expect("agentic verdict schema must satisfy core::rpc schema rules");
    }

    #[test]
    fn cli_verify_evaluate_agentic_run_output_cases() {
        assert_eq!(
            evaluate_agentic_run_output(
                r#"{"ok":true,"output":{"verdict":"pass","summary":"clean","findings":[]}}"#
            ),
            Ok(true)
        );
        assert_eq!(
            evaluate_agentic_run_output(
                r#"{"ok":true,"output":{"verdict":"fail","summary":"broken","findings":[]}}"#
            ),
            Ok(false)
        );
        assert_eq!(
            evaluate_agentic_run_output(
                r#"{"ok":true,"output":"{\"verdict\":\"pass\",\"summary\":\"ok\",\"findings\":[]}"}"#
            ),
            Ok(true)
        );
        assert!(evaluate_agentic_run_output(r#"{"ok":false,"error":"boom"}"#).is_err());
        assert!(evaluate_agentic_run_output(r#"{"ok":true,"output":{"verdict":"maybe"}}"#).is_err());
        assert!(evaluate_agentic_run_output("").is_err());
        assert!(evaluate_agentic_run_output("not-json").is_err());
    }

    #[test]
    fn cli_verify_resolve_repo_root_walks_ancestors_and_rejects_outside() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let err = resolve_repo_root(None, &outside).unwrap_err();
        assert_eq!(err.code, 1);
        assert!(err.message.contains("--repo"), "{}", err.message);

        let repo = tmp.path().join("repo");
        let nested = repo.join("packages/demo/src");
        fs::create_dir_all(repo.join("tools/verify")).unwrap();
        fs::create_dir_all(&nested).unwrap();
        fs::write(repo.join("Cargo.toml"), "[workspace]\n").unwrap();
        let canon = fs::canonicalize(&repo).unwrap();
        assert_eq!(resolve_repo_root(None, &nested).unwrap(), canon);
        assert_eq!(resolve_repo_root(Some(&repo), &outside).unwrap(), canon);

        let bad_explicit = resolve_repo_root(Some(&outside), &nested).unwrap_err();
        assert!(bad_explicit.message.contains("not an Impromptu checkout"));
    }

    #[test]
    fn cli_verify_build_map_argv_and_validation() {
        let repo = Path::new("/ws/repo");
        let cwd = Path::new("/ws/caller");
        let args = MapArgs {
            command: Some(MapCommand::Coverage { extra: vec!["--flag".into()] }),
            out: Some(PathBuf::from("rel-out")),
            holes: true,
            affected: Some("main".into()),
            files: vec!["a.ts,b.ts".into()],
            checklist: true,
            ..MapArgs::default()
        };
        let argv = build_map_argv(&args, repo, cwd, OutputFormat::Json).unwrap();
        assert_eq!(
            argv,
            vec![
                "coverage",
                "--root",
                "/ws/repo",
                "--out",
                "/ws/caller/rel-out",
                "--holes",
                "--affected",
                "main",
                "--files",
                "a.ts,b.ts",
                "--checklist",
                "--format",
                "json",
                "--flag",
            ]
        );

        let bad_cov = MapArgs {
            command: Some(MapCommand::Extract { extra: vec![] }),
            coverage: true,
            ..MapArgs::default()
        };
        assert_eq!(build_map_argv(&bad_cov, repo, cwd, OutputFormat::Text).unwrap_err().code, 2);

        let bad_shots = MapArgs { screenshots: true, ..MapArgs::default() };
        assert_eq!(build_map_argv(&bad_shots, repo, cwd, OutputFormat::Text).unwrap_err().code, 2);

        let out = Some(PathBuf::from("/tmp/map"));
        let check = MapArgs { check: true, out: out.clone(), ..MapArgs::default() };
        let argv = build_map_argv(&check, repo, cwd, OutputFormat::Text).unwrap();
        assert!(argv.iter().any(|a| a == "--check"));
        assert!(argv.iter().any(|a| a == "--imp-bin"), "explorer defaults to the running binary");

        let cli = MapArgs { cli: true, check: true, ..MapArgs::default() };
        let argv = build_map_argv(&cli, repo, cwd, OutputFormat::Text).unwrap();
        assert!(argv.iter().any(|a| a == "--cli"), "--cli --check needs no --out: {argv:?}");
        assert!(argv.iter().any(|a| a == "--imp-bin"));

        let no_out = MapArgs { explore: true, ..MapArgs::default() };
        assert_eq!(build_map_argv(&no_out, repo, cwd, OutputFormat::Text).unwrap_err().code, 2);
        let remote =
            MapArgs { explore: true, out, url: Some("http://x.test".into()), ..MapArgs::default() };
        assert_eq!(build_map_argv(&remote, repo, cwd, OutputFormat::Text).unwrap_err().code, 2);
    }

    #[cfg(unix)]
    #[test]
    fn cli_verify_exit_code_from_status_preserves_codes_and_signals() {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(exit_code_from_status(ExitStatus::from_raw(0)), 0);
        assert_eq!(exit_code_from_status(ExitStatus::from_raw(42 << 8)), 42);
        assert_eq!(exit_code_from_status(ExitStatus::from_raw(127 << 8)), 127);
        assert_eq!(exit_code_from_status(ExitStatus::from_raw(15)), 143);
    }
}

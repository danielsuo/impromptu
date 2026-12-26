//! Pure `clap` CLI surface and non-agent subcommands, isolated from `Agent` runtime loops.

pub mod inspect;
mod inspect_graph;
pub mod pair;
pub mod plugin;
mod plugin_archive;
mod plugin_check;
mod plugin_compat;
mod plugin_compat_schema;
mod plugin_git;
pub mod plugin_registry;
mod plugin_share;
mod plugin_toml;
pub mod secret;
pub mod setup;
pub mod setup_tailscale;
pub mod ui;
pub mod upgrade;

pub use inspect::{InspectArgs, InspectCommand};
pub use pair::{PairArgs, PairScopeArg, PairSubcommand};
pub use secret::{DoctorArgs, PluginSetupCliArgs, SecretCommand};
pub use setup::SetupCommand;
pub use ui::UiCommand;

use crate::widgets::UiCliArgs;
use clap::{Args, Parser, Subcommand, ValueEnum};
use impromptu_core::rpc::validate_schema_definition;
use crate::build_version;
use serde_json::Value;
use std::path::PathBuf;

pub fn parse_output_schema(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    let text = if trimmed.starts_with('{') {
        trimmed.to_string()
    } else {
        std::fs::read_to_string(trimmed)
            .map_err(|e| format!("failed to read --output-schema '{trimmed}': {e}"))?
    };
    let schema: Value =
        serde_json::from_str(&text).map_err(|e| format!("invalid --output-schema JSON: {e}"))?;
    if !schema.is_object() {
        return Err("--output-schema must be a JSON Schema object".into());
    }
    validate_schema_definition(&schema).map_err(|e| format!("invalid --output-schema: {e}"))?;
    Ok(schema)
}

#[derive(ValueEnum, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
    Jsonl,
}

#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineOpts {
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        value_name = "LABELS",
        help = "Select labeled [[stack]] layers (comma-separated, e.g. --stack base)"
    )]
    pub stack: Option<String>,
    #[arg(long, global = true)]
    pub timeout: Option<u64>,
    #[arg(long, global = true)]
    pub skills: Option<PathBuf>,
    #[arg(long, global = true)]
    pub bashrc: Option<PathBuf>,
    #[arg(long, global = true, value_name = "PATH")]
    pub store: Option<PathBuf>,
    #[arg(long = "stores", global = true, value_name = "ALIAS=PATH")]
    pub stores: Vec<String>,
    #[arg(long, global = true, value_name = "ID")]
    pub principal: Option<String>,
    #[arg(long, global = true, value_name = "TURN_ID")]
    pub fork: Option<String>,
    #[arg(long = "output-format", global = true, value_enum, default_value_t = OutputFormat::Text)]
    pub output_format: OutputFormat,
    #[arg(long = "output-schema", global = true, value_name = "JSON_OR_PATH")]
    pub output_schema: Option<String>,
    #[arg(
        short = 'v',
        long,
        global = true,
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true
    )]
    pub verbose: bool,
    #[arg(long, global = true, help = "Start the HTTP+SSE Store UI alongside the agent")]
    pub ui: bool,
    #[arg(long = "ui-port", global = true, value_name = "PORT", help = "TCP port for --ui")]
    pub ui_port: Option<u16>,
    #[arg(
        long = "store-listen",
        global = true,
        help = "Host a shared Store Unix socket listener for child processes"
    )]
    pub store_listen: bool,
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum EngineCommand {
    /// Run a single turn or keep-alive event loop (temporary `spawn` alias for rolling-upgrade compat).
    #[command(alias = "spawn")]
    Run {
        #[arg(short = 'p', long)]
        prompt: Option<String>,
        #[arg(long)]
        keep_alive: bool,
        #[arg(long)]
        idle_timeout_ms: Option<u64>,
    },
    /// Emit an event locally or to target URIs, or serve a `--stdio` `event/emit` NDJSON loop.
    Emit {
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        payload: Option<String>,
        #[arg(long)]
        target: Option<String>,
        #[arg(long = "targets")]
        targets: Vec<String>,
        #[arg(long, default_value_t = 0)]
        priority: i32,
        #[arg(long = "delay-ms")]
        delay_ms: Option<u64>,
        #[arg(long)]
        bearer_token: Option<String>,
        #[arg(long)]
        stdio: bool,
    },
    /// Serve `/events` endpoints over HTTP or Unix socket.
    Serve {
        #[arg(long)]
        http: Option<String>,
        #[arg(long)]
        unix: Option<PathBuf>,
        #[arg(long)]
        bearer_token: Option<String>,
    },
    /// Start an interactive terminal REPL session.
    Repl,
    /// Run the embedded Store `core::rpc` server (Unix socket or stdio; `sqlite` default or `--backend postgres`).
    Store {
        /// Unix domain socket path to listen on (serves stdio NDJSON when omitted).
        #[arg(long)]
        listen: Option<PathBuf>,
        /// Store backend to serve: `sqlite` (default) or `postgres`.
        #[arg(long)]
        backend: Option<String>,
        /// PostgreSQL connection URL (`postgres://` or `postgresql://`) when `--backend postgres` is selected (prefer `IMP_POSTGRES_URL` when embedding a password so credentials stay out of `argv`).
        #[arg(long)]
        database_url: Option<String>,
        /// Optional default multi-tenant scope when `--backend postgres` is selected (defaults to `default`).
        #[arg(long)]
        scope: Option<String>,
    },
    /// Manage or launch the embedded web UI server.
    Ui(UiCliArgs),
    /// Install, update, inspect, scaffold, and test external plugins.
    Plugin {
        #[command(subcommand)]
        command: PluginCommand,
    },
    /// Inspect live plugins, hooks, tools, MethodSpecs, config provenance, trace, and dry-run calls.
    Inspect(InspectArgs),
    /// Initialize local config/state or configure optional service (`systemd`/`launchd`) & Tailscale HTTPS.
    Setup {
        #[command(subcommand)]
        command: SetupCommand,
    },
    /// Mint single-use mobile/PWA pairing QR codes & short codes, or list/revoke paired devices.
    Pair(PairArgs),
    /// Manage plugin and provider secrets (OS keychain or `0600` AEAD vault; TTY or `--stdin` only).
    Secret {
        #[command(subcommand)]
        command: SecretCommand,
    },
    /// Check secret-store integrity/permissions and plugin `[setup]` readiness.
    Doctor(DoctorArgs),
    /// Check, sync, auto-update, or roll back binaries using the `[upgrade]` pipeline.
    Upgrade {
        #[command(subcommand)]
        command: UpgradeCommand,
    },
    /// Run OSS fast-landing flywheel commands (`diff-stat`, `ui-fast`).
    #[command(disable_help_flag = true, disable_help_subcommand = true)]
    Flywheel {
        /// Arguments forwarded verbatim to the `flywheel` plugin CLI.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum UpgradeCommand {
    /// Probe the configured `[upgrade]` detector once.
    Check {
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Run `Detector -> Updater -> Autoreloader` once from `[upgrade]` in config.toml.
    Sync {
        /// Print planned pipeline actions without applying updates or reloading.
        #[arg(long)]
        dry_run: bool,
        /// Apply and reload even if agents are currently working.
        #[arg(long)]
        force: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Roll back `*.prev` backups in `--bin-dir`.
    Rollback {
        /// Binary directory containing `*.prev` backups.
        #[arg(long)]
        bin_dir: PathBuf,
        /// Specific binary names to roll back (defaults to all `*.prev` backups in `--bin-dir`).
        #[arg(long = "binary")]
        binaries: Vec<String>,
        /// Preview rollback without mutating files.
        #[arg(long)]
        dry_run: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum PluginCommand {
    /// Add a plugin from a Git repo (URL, github:owner/repo, or owner/repo) or local path.
    Add {
        /// Git repo (URL, github:owner/repo, owner/repo) or local directory / plugin.toml path.
        source: String,
        /// Override the installed plugin name.
        #[arg(long)]
        name: Option<String>,
        /// Skip interactive capability confirmation prompt.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Remove a plugin from config.toml and the local plugin data directory.
    Remove {
        /// Installed or configured plugin name.
        name: String,
    },
    /// Update one or all git-installed plugins and re-validate manifests.
    Update {
        /// Plugin name (updates all git-installed plugins when omitted).
        name: Option<String>,
    },
    /// List installed and configured plugins.
    List {
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Report `[setup]` readiness (`ready`, `needs_binary`, `outdated`, `needs_auth`, `needs_secret`, `error`).
    Status {
        /// Optional plugin ID or path (checks all discovered plugins when omitted).
        target: Option<String>,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Inspect or complete declarative `[setup]` steps (binaries, auth, secrets) for a plugin.
    Setup(PluginSetupCliArgs),
    /// Reconcile [plugins.*] git sources in config.toml with the local plugin cache.
    Sync {
        /// Skip confirmation prompts for newly cloned plugins.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Scaffold a minimal working starter plugin (plugin.toml, run.sh, SKILL.md).
    Init {
        /// Plugin name (alphanumeric, '-' or '_').
        name: String,
        /// Target directory to create (defaults to ./<name>).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Run one plugin tool call against an ephemeral temporary Store.
    Test {
        /// Installed plugin name or local plugin directory path.
        target: String,
        /// Tool name declared in plugin.toml.
        tool: String,
        /// JSON object arguments for the tool call.
        #[arg(default_value = "{}")]
        args: String,
    },
    /// Print the canonical JSON Schema for external plugin manifests and wire messages.
    Schema,
    /// Validate plugin.toml manifests, cross-plugin contracts (Agent + Store), and optional live tool schemas.
    Check {
        /// Installed plugin name or local plugin directory / plugin.toml path.
        target: Option<String>,
        /// Check all workspace (`plugins/`) and configured plugins (default when outside a single plugin dir).
        #[arg(long)]
        all: bool,
        /// Spawn runnable plugin binaries to verify live `tools/list` schema & door parity.
        #[arg(long)]
        live: bool,
        /// Treat contract warnings (dangling `on`, orphan `emits`, orphan/dangling/incomplete state keys) as errors.
        #[arg(long)]
        strict: bool,
        /// Optional entity scope filter (`all`, `agent`, or `store`).
        #[arg(long, default_value = "all")]
        scope: String,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Enable a plugin or `[[groups]]` group in config.toml with contract impact preflight.
    Enable {
        /// Plugin or group name (e.g. `safe_shell`, `wake_router`).
        name: String,
        /// Optional entity scope (`agent` or `store`); auto-detected when unambiguous.
        #[arg(long)]
        scope: Option<String>,
        /// Also enable connected required/paired groups in the same scope atomically.
        #[arg(long = "with-connected", visible_alias = "cascade")]
        with_connected: bool,
        /// Apply even when contract preflight reports warnings or broken dependencies.
        #[arg(short = 'y', long, visible_alias = "force")]
        yes: bool,
        /// Print simulated contract impact without writing config.toml.
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Disable a plugin or `[[groups]]` group in config.toml with contract impact preflight.
    Disable {
        /// Plugin or group name (e.g. `safe_shell`, `wake_router`).
        name: String,
        /// Optional entity scope (`agent` or `store`); auto-detected when unambiguous.
        #[arg(long)]
        scope: Option<String>,
        /// Also disable the transitive connected group of dependent plugins in the same scope atomically.
        #[arg(long = "with-connected", visible_alias = "cascade")]
        with_connected: bool,
        /// Apply even when contract preflight reports warnings or broken dependencies.
        #[arg(short = 'y', long, visible_alias = "force")]
        yes: bool,
        /// Print simulated contract impact without writing config.toml.
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Synchronize `[[tools]]` parameters and door metadata in plugin.toml from live plugin metadata.
    SyncManifest {
        /// Installed plugin name or local plugin directory / plugin.toml path.
        target: Option<String>,
        /// Sync all runnable workspace (`plugins/`) and configured plugins.
        #[arg(long)]
        all: bool,
    },
    /// Package and export shareable plugins, skills, .tmux layouts, themes, widgets, sessions, or sanitized configs.
    Share {
        /// Plugin name, local plugin dir, SKILL.md, .tmux layout, .css theme, or widget asset.
        target: Option<String>,
        /// Output directory or .tar.gz archive path (defaults to <name>-bundle.tar.gz).
        #[arg(short = 'o', long)]
        out: Option<PathBuf>,
        /// Export a redacted Store session/thread and linked artifacts into the bundle.
        #[arg(long)]
        session: Option<String>,
        /// Store SQLite path for --session export (defaults to [store].path in config.toml).
        #[arg(long)]
        store: Option<PathBuf>,
        /// Include a secret-redacted config.toml snippet in the bundle.
        #[arg(long)]
        config_snippet: bool,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Manage external plugin repositories in `registry.toml`.
    Registry {
        #[command(subcommand)]
        command: RegistryCommand,
    },
    /// Sweep manifests, registry entries, and MethodSpecs against `core::rpc` v1 and emit patches/issues.
    Compat {
        /// Installed plugin name or local plugin directory / plugin.toml path.
        target: Option<String>,
        /// Check all workspace (`plugins/`) and configured plugins.
        #[arg(long)]
        all: bool,
        /// Check entries listed in a `registry.toml` file (also auto-included by `--all` when present).
        #[arg(long, value_name = "PATH")]
        registry: Option<PathBuf>,
        /// Clone remote Git entries from `registry.toml` into an ephemeral temp dir during sweep.
        #[arg(long)]
        fetch: bool,
        /// Spawn runnable plugin binaries to verify live `tools/list` schema & door parity.
        #[arg(long)]
        live: bool,
        /// Explicit baseline protocol schema JSON path (defaults to `core/tests/rpc_schema_v1.json`).
        #[arg(long = "baseline-schema")]
        baseline_schema: Option<PathBuf>,
        /// Emit deterministic unified-diff auto-fix `.patch` files into this directory (dry-run).
        #[arg(long = "emit-patch")]
        emit_patch: Option<PathBuf>,
        /// Apply deterministic mechanical fixes directly to local `plugin.toml` files (TwoWay local edit only).
        #[arg(long)]
        apply: bool,
        /// Emit structured `.issue.json` and `.issue.md` payloads into this directory (never auto-files externally).
        #[arg(long = "emit-issues")]
        emit_issues: Option<PathBuf>,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum RegistryCommand {
    /// Register or update an external plugin entry in `registry.toml`.
    Add {
        /// Plugin identifier (alphanumeric, '-' or '_').
        #[arg(long)]
        name: String,
        /// Git URL, `github:owner/repo`, `owner/repo`, or local directory path.
        #[arg(long)]
        source: String,
        /// Optional relative subdirectory inside `source` containing `plugin.toml`.
        #[arg(long)]
        subdir: Option<String>,
        /// Optional Git branch, tag, or commit SHA.
        #[arg(long = "ref")]
        git_ref: Option<String>,
        /// Expected `core::rpc` major version (defaults to 1).
        #[arg(long = "rpc-version")]
        rpc_version: Option<u32>,
        /// Required contract versions (`--contract tools=1`).
        #[arg(long = "contract")]
        contracts: Vec<String>,
        /// Maintainer handle(s) or contact(s).
        #[arg(long = "maintainer")]
        maintainers: Vec<String>,
        /// Issue tracker target (`github:owner/repo`, `https://...`, or `mailto:...`).
        #[arg(long = "issue-target")]
        issue_target: Option<String>,
        /// Short plugin description.
        #[arg(long)]
        description: Option<String>,
        /// Target `registry.toml` path.
        #[arg(long)]
        registry: Option<PathBuf>,
    },
    /// Remove a registered plugin entry from `registry.toml`.
    Remove {
        /// Registered plugin name.
        name: String,
        /// Target `registry.toml` path.
        #[arg(long)]
        registry: Option<PathBuf>,
    },
    /// List registered external plugins.
    List {
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
        /// Target `registry.toml` path.
        #[arg(long)]
        registry: Option<PathBuf>,
    },
    /// Validate `registry.toml` schema, sources, contracts, and metadata.
    Validate {
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
        /// Target `registry.toml` path.
        #[arg(long)]
        registry: Option<PathBuf>,
    },
}

impl Default for EngineCommand {
    fn default() -> Self {
        Self::Run { prompt: None, keep_alive: false, idle_timeout_ms: None }
    }
}

#[derive(Parser, Debug, Clone, PartialEq, Eq)]
#[command(
    name = "imp",
    version = build_version(),
    about = "Impromptu open-source CLI and agent runtime built over core + plugins."
)]
pub struct AgentCliWith<C: Subcommand> {
    #[command(flatten)]
    pub opts: EngineOpts,
    #[arg(long, global = true)]
    pub model: Option<String>,
    #[arg(long = "context-tokens", global = true)]
    pub context_tokens: Option<usize>,
    #[arg(long, global = true, value_name = "ROLE")]
    pub role: Option<String>,
    #[arg(long, global = true, value_name = "ID")]
    pub resume: Option<String>,
    #[command(subcommand)]
    pub command: Option<C>,
}

pub type AgentCli = AgentCliWith<EngineCommand>;

impl<C: Subcommand> AgentCliWith<C> {
    /// Splits off the parsed subcommand while preserving all shared top-level flags verbatim.
    pub fn split_command(self) -> (AgentCli, Option<C>) {
        let base = AgentCli {
            opts: self.opts,
            model: self.model,
            context_tokens: self.context_tokens,
            role: self.role,
            resume: self.resume,
            command: None,
        };
        (base, self.command)
    }
}

pub fn is_headless(cmd: &EngineCommand, fmt: OutputFormat) -> bool {
    matches!(
        cmd,
        EngineCommand::Emit { stdio: true, .. }
            | EngineCommand::Serve { .. }
            | EngineCommand::Store { .. }
            | EngineCommand::Setup { .. }
            | EngineCommand::Pair(_)
            | EngineCommand::Secret { .. }
            | EngineCommand::Doctor(_)
            | EngineCommand::Flywheel { .. }
    ) || fmt != OutputFormat::Text
}

pub fn is_remote_only_emit(cmd: &EngineCommand) -> bool {
    match cmd {
        EngineCommand::Emit { stdio: false, target, targets, .. } => {
            let mut has_any = false;
            for t in targets.iter().map(String::as_str).chain(target.as_deref()) {
                let s = t.trim();
                if s.is_empty() {
                    continue;
                }
                if s.eq_ignore_ascii_case("self") {
                    return false;
                }
                has_any = true;
            }
            has_any
        }
        _ => false,
    }
}

/// Executes non-agent CLI commands before any `AgentServices`, `Store`, or `Context` setup.
pub async fn dispatch_cli_command(
    cli: &AgentCli,
    ui: Option<&dyn crate::UiBackend>,
) -> Option<Result<(), String>> {
    match cli.command.as_ref()? {
        EngineCommand::Store { listen, backend, database_url, scope } => Some(
            crate::builtins::run_store_server_with_opts(crate::builtins::StoreServerCliOpts {
                listen: listen.as_deref(),
                backend: backend.as_deref(),
                database_url: database_url.as_deref(),
                scope: scope.as_deref(),
                config_path: cli.opts.config.as_deref(),
            })
            .await,
        ),
        EngineCommand::Plugin { command } => {
            let extra_rpc = ui.map(crate::UiBackend::rpc_contract_methods).unwrap_or_default();
            Some(
                plugin::run_plugin_command(
                    command,
                    cli.opts.config.as_deref(),
                    cli.opts.output_format,
                    &extra_rpc,
                )
                .await,
            )
        }
        EngineCommand::Ui(ui_args) => match ui_args.command.as_ref() {
            Some(command) => Some(
                match ui::run_ui_command_async(
                    command,
                    cli.opts.store.as_deref(),
                    cli.opts.config.as_deref(),
                    cli.opts.output_format,
                )
                .await
                {
                    Ok(()) => Ok(()),
                    Err(e) if e.exit_code <= 1 && !e.as_json => Err(e.message),
                    Err(e) => {
                        use std::io::Write;
                        if e.as_json {
                            if let Ok(s) = serde_json::to_string_pretty(&e.body) {
                                println!("{s}");
                            }
                        } else {
                            eprintln!("Error: [{}] {}", e.code, e.message);
                        }
                        let _ = std::io::stdout().flush();
                        let _ = std::io::stderr().flush();
                        std::process::exit(e.exit_code.max(1));
                    }
                },
            ),
            None => None,
        },
        EngineCommand::Setup { command } => Some(
            setup::run_setup_command(
                command,
                cli.opts.config.as_deref(),
                cli.opts.store.as_deref(),
                cli.opts.principal.as_deref(),
                cli.opts.output_format,
                ui,
            )
            .await,
        ),
        EngineCommand::Pair(args) => Some(pair::run_pair_command(
            args,
            cli.opts.config.as_deref(),
            cli.opts.store.as_deref(),
            cli.opts.principal.as_deref(),
            cli.opts.output_format,
            ui,
        )),
        EngineCommand::Secret { command } => Some(secret::run_secret_command(
            command,
            cli.opts.config.as_deref(),
            cli.opts.output_format,
        )),
        EngineCommand::Doctor(args) => Some(secret::run_doctor_command(
            args,
            cli.opts.config.as_deref(),
            cli.opts.output_format,
        )),
        EngineCommand::Upgrade { command } => Some(
            upgrade::run_upgrade_command(
                command,
                cli.opts.config.as_deref(),
                cli.opts.output_format,
            )
            .await,
        ),
        EngineCommand::Flywheel { args } => Some(
            crate::builtins::run_flywheel_cli(args, cli.opts.output_format == OutputFormat::Json)
                .await,
        ),
        _ => None,
    }
}

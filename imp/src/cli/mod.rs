//! Pure `clap` CLI surface and non-agent subcommands, isolated from `Agent` runtime loops.

pub mod inspect;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
mod inspect_graph;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
pub mod pair;
pub mod pkg;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
mod plugin;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
mod plugin_check;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
mod plugin_compat;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
mod plugin_compat_schema;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
mod plugin_git;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
pub mod plugin_registry;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
mod plugin_toml;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub mod scope;
#[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
pub mod secret;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
pub mod setup;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
pub mod setup_tailscale;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
pub mod setup_wizard;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub mod state;
pub mod ui;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub mod upgrade;

pub use inspect::{InspectArgs, InspectCommand};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
pub use pair::{PairArgs, PairCliError, PairScopeArg, PairSubcommand, EXIT_OWNER_ALREADY_PAIRED};
pub use pkg::{ImpInitArgs, PkgCommand, PkgInstallArgs, PkgStatusArgs, PkgUninstallArgs};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub use scope::{ScopeArgs, ScopeMintArgs, ScopeSubcommand};
#[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
pub use secret::{DoctorArgs, PluginSetupCliArgs, SecretCommand};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
pub use setup::{SetupArgs, SetupCommand};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub use state::{
    StateArgs, StateBackupArgs, StateBackupBackend, StateMigrateArgs, StateMirrorArgs,
    StateSubcommand,
};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub use upgrade::UpgradeCommand;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub use crate::agent_cli::AgentArgs;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub use crate::store_server::StoreArgs;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub use crate::supervise::UpArgs;
pub use ui::UiCommand;

use crate::widgets::UiCliArgs;
use clap::{Args, Subcommand, ValueEnum};
use impromptu_core::rpc::validate_schema_definition;
use crate::build_version;
use serde_json::Value;
use std::path::PathBuf;

/// Trailing-argument sink for CLI subcommands whose backing package feature is not compiled in,
/// allowing `imp` to exit cleanly with a structured `[E_MISSING_PROVIDER]` diagnostic.
#[cfg(not(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents",
    feature = "pkg-turn",
)))]
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct DisabledCommandArgs {
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

#[cfg(not(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents",
    feature = "pkg-turn",
    feature = "pkg-models",
)))]
pub(crate) fn missing_provider_error(command: &str, contract: &str, features: &str) -> String {
    format!(
        "[E_MISSING_PROVIDER] `imp {command}` requires a provider for {contract} (not compiled in; enable Cargo feature(s): {features})"
    )
}

#[cfg(not(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents",
    feature = "pkg-turn",
    feature = "pkg-models",
)))]
pub(crate) fn emit_missing_provider(
    command: &str,
    contract: &str,
    features: &str,
    fmt: OutputFormat,
) -> String {
    let message = missing_provider_error(command, contract, features);
    if matches!(fmt, OutputFormat::Json | OutputFormat::Jsonl) {
        let payload = serde_json::json!({
            "ok": false,
            "code": "E_MISSING_PROVIDER",
            "command": command,
            "contract": contract,
            "required_features": features,
            "message": message,
        });
        println!("{payload}");
    }
    message
}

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

#[derive(Args, Clone, Default, PartialEq, Eq)]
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
    #[arg(long, value_name = "PATH")]
    pub store: Option<PathBuf>,
    #[arg(long = "stores", global = true, value_name = "ALIAS=PATH")]
    pub stores: Vec<String>,
    #[arg(long, global = true, value_name = "ID")]
    pub principal: Option<String>,
    #[arg(
        long = "scope-id",
        global = true,
        value_name = "SCOPE_ID",
        help = "Bind the agent turn's Store handle to a canonical Scope via an HMAC-signed ScopeToken"
    )]
    pub scope_id: Option<String>,
    #[arg(
        long = "scope-token-env",
        global = true,
        value_name = "VAR",
        help = "Environment variable holding a pre-minted signed st1.* ScopeToken (never pass a raw token)"
    )]
    pub scope_token_env: Option<String>,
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

fn debug_safe_env_var_name(raw: &str) -> &str {
    let trimmed = raw.trim();
    let mut bytes = trimmed.bytes();
    let valid = bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if valid {
        trimmed
    } else {
        "<redacted>"
    }
}

impl std::fmt::Debug for EngineOpts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineOpts")
            .field("config", &self.config)
            .field("stack", &self.stack)
            .field("timeout", &self.timeout)
            .field("skills", &self.skills)
            .field("bashrc", &self.bashrc)
            .field(
                "store",
                &self
                    .store
                    .as_deref()
                    .map(impromptu_core::state::redact_store_path),
            )
            .field(
                "stores",
                &self
                    .stores
                    .iter()
                    .map(|s| impromptu_core::state::redact_uri_passwords_in_text(s))
                    .collect::<Vec<_>>(),
            )
            .field("principal", &self.principal)
            .field("scope_id", &self.scope_id)
            .field(
                "scope_token_env",
                &self.scope_token_env.as_deref().map(debug_safe_env_var_name),
            )
            .field("fork", &self.fork)
            .field("output_format", &self.output_format)
            .field("output_schema", &self.output_schema)
            .field("verbose", &self.verbose)
            .field("ui", &self.ui)
            .field("ui_port", &self.ui_port)
            .field("store_listen", &self.store_listen)
            .finish()
    }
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
    /// Boot and supervise the decoupled local triad (`state`, `ui`, `lead` agent) with zero-config defaults.
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
    Up(UpArgs),
    /// Boot and supervise the decoupled local triad (requires `contract:store@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
    Up(DisabledCommandArgs),
    /// Run the externalized Store server over HTTP/SSE (`--http`), Unix socket (`--listen`), or stdio `core::rpc`, or run `seed`/`mirror`/`migrate`/`backup`.
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
    State(StateArgs),
    /// Run the externalized Store server (requires `contract:store@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
    State(DisabledCommandArgs),
    /// Compatibility alias for `imp state` (embedded Store server).
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
    Store(StoreArgs),
    /// Compatibility alias for `imp state` (requires `contract:store@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
    Store(DisabledCommandArgs),
    /// Manage domain-free Store Scopes, monotonic epochs, signed `ScopeToken`s, and opaque `policy:scope:<id>:<pkg>` slices.
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
    Scope(ScopeArgs),
    /// Manage Store Scopes (requires `contract:store@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
    Scope(DisabledCommandArgs),
    /// Run an outbound-only agent peer connected to 1..N HTTP(S) Store servers.
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
    Agent(AgentArgs),
    /// Run an outbound-only agent peer (requires `contract:agent_runtime@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn")))]
    Agent(DisabledCommandArgs),
    /// Manage or launch the embedded web UI server.
    Ui(Box<UiCliArgs>),
    /// Manage six-slot v2 packages and plugin tooling (`install`, `uninstall`, `validate`, `codegen`, `pack`, `list`, `enable`, `disable`, `verify`, `init`, `status`, `setup`, `test`, `schema`, `check`, `sync-manifest`, `registry`, `compat`).
    Pkg {
        #[command(subcommand)]
        command: PkgCommand,
    },
    /// Install or upgrade a v2 package (permanent top-level alias for `imp pkg install`).
    Install(PkgInstallArgs),
    /// Uninstall an installed v2 package (permanent top-level alias for `imp pkg uninstall`).
    Uninstall(PkgUninstallArgs),
    /// Initialize user config and SQLite state directories without overwriting existing files.
    Init(ImpInitArgs),
    /// Report config and installed package status.
    Status(PkgStatusArgs),
    /// Inspect live plugins, hooks, tools, MethodSpecs, config provenance, trace, and dry-run calls.
    Inspect(InspectArgs),
    /// Run guided CLI setup + phone QR pairing, or manage `init`, `service`, and `tailscale`.
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
    Setup(SetupArgs),
    /// Initialize local config/state (requires `contract:store@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http")))]
    Setup(DisabledCommandArgs),
    /// Mint single-use mobile/PWA pairing QR codes & short codes, or list/revoke paired devices.
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
    Pair(PairArgs),
    /// Mint pairing codes or manage paired devices (requires `contract:store@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http")))]
    Pair(DisabledCommandArgs),
    /// Manage plugin and provider secrets (OS keychain or `0600` AEAD vault; TTY or `--stdin` only).
    #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
    Secret {
        #[command(subcommand)]
        command: SecretCommand,
    },
    /// Manage plugin and provider secrets (requires `contract:agent_runtime@1`).
    #[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
    Secret(DisabledCommandArgs),
    /// Check secret-store integrity/permissions and plugin `[setup]` readiness.
    #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
    Doctor(DoctorArgs),
    /// Check secret-store integrity and plugin readiness (requires `contract:agent_runtime@1`).
    #[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
    Doctor(DisabledCommandArgs),
    /// Check, sync, auto-update, or roll back binaries using the `[upgrade]` pipeline.
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
    Upgrade {
        #[command(subcommand)]
        command: UpgradeCommand,
    },
    /// Check, sync, auto-update, or roll back binaries (requires `contract:store@1`).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
    Upgrade(DisabledCommandArgs),
    /// Run OSS fast-landing flywheel commands (`diff-stat`, `ui-fast`).
    #[cfg(feature = "pkg-flywheel")]
    #[command(disable_help_flag = true, disable_help_subcommand = true)]
    Flywheel {
        /// Arguments forwarded verbatim to the `flywheel` plugin CLI.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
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

#[derive(clap::Args, Debug, Clone, PartialEq, Eq)]
struct AgentCliInner<C: Subcommand> {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCliWith<C: Subcommand> {
    pub opts: EngineOpts,
    pub model: Option<String>,
    pub context_tokens: Option<usize>,
    pub role: Option<String>,
    pub resume: Option<String>,
    pub command: Option<C>,
}

fn non_ui_store_arg() -> clap::Arg {
    clap::Arg::new("store")
        .long("store")
        .global(true)
        .value_name("PATH")
        .value_parser(clap::value_parser!(PathBuf))
}

/// Attaches global `--store <PATH>` to every subcommand except `ui` (which defines repeatable
/// `--store <ID=URL>` for static Store endpoints) and to `ui`'s own nested subcommands (`state`,
/// `tools`, `check`, `init-widget`).
pub fn augment_non_ui_global_store(cmd: clap::Command) -> clap::Command {
    cmd.mut_subcommands(|sub| {
        if sub.get_name() == "ui" {
            sub.mut_subcommands(|nested| nested.arg(non_ui_store_arg()))
        } else {
            sub.arg(non_ui_store_arg())
        }
    })
}

/// Copies a subcommand-level `--store <PATH>` into `opts.store` when root `--store` was omitted.
pub fn apply_subcommand_store(opts: &mut EngineOpts, matches: &clap::ArgMatches) {
    let mut cur = matches;
    while let Some((name, sub)) = cur.subcommand() {
        if name == "ui" {
            if opts.store.is_none() {
                if let Ok(ui_args) = <UiCliArgs as clap::FromArgMatches>::from_arg_matches(sub) {
                    if let Some(path) = ui_args.legacy_store_path() {
                        opts.store = Some(path.to_path_buf());
                    }
                }
            }
        } else if let Ok(Some(p)) = sub.try_get_one::<PathBuf>("store") {
            if opts.store.is_none() {
                opts.store = Some(p.clone());
            }
        }
        cur = sub;
    }
}

impl<C: Subcommand> clap::Args for AgentCliWith<C> {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        augment_non_ui_global_store(AgentCliInner::<C>::augment_args(cmd))
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        augment_non_ui_global_store(AgentCliInner::<C>::augment_args_for_update(cmd))
    }
}

impl<C: Subcommand> clap::FromArgMatches for AgentCliWith<C> {
    fn from_arg_matches(matches: &clap::ArgMatches) -> Result<Self, clap::Error> {
        let mut inner = AgentCliInner::<C>::from_arg_matches(matches)?;
        apply_subcommand_store(&mut inner.opts, matches);
        Ok(Self {
            opts: inner.opts,
            model: inner.model,
            context_tokens: inner.context_tokens,
            role: inner.role,
            resume: inner.resume,
            command: inner.command,
        })
    }

    fn update_from_arg_matches(&mut self, matches: &clap::ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl<C: Subcommand> clap::CommandFactory for AgentCliWith<C> {
    fn command() -> clap::Command {
        let cmd = clap::Command::new("imp")
            .version(build_version())
            .about("Impromptu open-source CLI and agent runtime built over core + plugins.");
        <Self as clap::Args>::augment_args(cmd)
    }

    fn command_for_update() -> clap::Command {
        let cmd = clap::Command::new("imp")
            .version(build_version())
            .about("Impromptu open-source CLI and agent runtime built over core + plugins.");
        <Self as clap::Args>::augment_args_for_update(cmd)
    }
}

impl<C: Subcommand> clap::Parser for AgentCliWith<C> {}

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
    if fmt != OutputFormat::Text {
        return true;
    }
    #[cfg(feature = "pkg-flywheel")]
    if matches!(cmd, EngineCommand::Flywheel { .. }) {
        return true;
    }
    matches!(
        cmd,
        EngineCommand::Emit { stdio: true, .. }
            | EngineCommand::Serve { .. }
            | EngineCommand::Up(_)
            | EngineCommand::State(_)
            | EngineCommand::Store(_)
            | EngineCommand::Scope(_)
            | EngineCommand::Agent(_)
            | EngineCommand::Pkg { .. }
            | EngineCommand::Install(_)
            | EngineCommand::Uninstall(_)
            | EngineCommand::Init(_)
            | EngineCommand::Status(_)
            | EngineCommand::Setup { .. }
            | EngineCommand::Pair(_)
            | EngineCommand::Secret { .. }
            | EngineCommand::Doctor(_)
    )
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
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
        EngineCommand::Up(args) => Some(
            match crate::supervise::SuperviseRunner::from_args(
                args,
                cli.opts.config.as_deref(),
                cli.opts.store.as_deref(),
                cli.opts.output_format,
            ) {
                Ok(runner) => runner.run().await,
                Err(e) => Err(e),
            },
        ),
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
        EngineCommand::Up(_) => Some(Err(emit_missing_provider(
            "up",
            "contract:store@1",
            "pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm",
            cli.opts.output_format,
        ))),
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
        EngineCommand::State(args) => {
            if let Some(ref sub) = args.command {
                return Some(
                    crate::state_migrate::run_state_subcommand(sub, args, &cli.opts).await,
                );
            }
            Some(crate::store_server::run_store_server_with_opts(args.as_cli_opts(&cli.opts)).await)
        }
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
        EngineCommand::State(_) => Some(Err(emit_missing_provider(
            "state",
            "contract:store@1",
            "pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm",
            cli.opts.output_format,
        ))),
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
        EngineCommand::Store(args) => {
            if let Some(ref sub) = args.command {
                return Some(match sub {
                    crate::store_cli::StoreSubcommand::Seed(ref seed) => {
                        crate::store_cli::run_store_seed_command(seed.as_ref(), args, &cli.opts).await
                    }
                });
            }
            Some(crate::store_server::run_store_server_with_opts(args.as_cli_opts(&cli.opts)).await)
        }
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
        EngineCommand::Store(_) => Some(Err(emit_missing_provider(
            "store",
            "contract:store@1",
            "pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm",
            cli.opts.output_format,
        ))),
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
        EngineCommand::Scope(args) => Some(scope::run_scope_command(args, &cli.opts).await),
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
        EngineCommand::Scope(_) => Some(Err(emit_missing_provider(
            "scope",
            "contract:store@1",
            "pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm",
            cli.opts.output_format,
        ))),
        EngineCommand::Pkg { command } => {
            let extra_rpc = ui.map(crate::UiBackend::rpc_contract_methods).unwrap_or_default();
            Some(
                pkg::run_pkg_command(
                    command,
                    cli.opts.config.as_deref(),
                    cli.opts.output_format,
                    &extra_rpc,
                )
                .await,
            )
        }
        EngineCommand::Install(args) => {
            Some(pkg::run_install_command(args, cli.opts.config.as_deref(), cli.opts.output_format).await)
        }
        EngineCommand::Uninstall(args) => {
            Some(pkg::run_uninstall_command(args, cli.opts.config.as_deref(), cli.opts.output_format).await)
        }
        EngineCommand::Init(args) => Some(
            pkg::run_imp_init_command(
                args,
                cli.opts.config.as_deref(),
                cli.opts.store.as_deref(),
                cli.opts.principal.as_deref(),
                cli.opts.output_format,
                ui,
            )
            .await,
        ),
        EngineCommand::Status(args) => {
            Some(pkg::run_status_command(args, cli.opts.config.as_deref(), cli.opts.output_format))
        }
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
        EngineCommand::Agent(args) => Some(
            crate::agent_cli::run_agent_cli(args.as_cli_opts(&cli.opts, cli.role.as_deref()))
                .await,
        ),
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn")))]
        EngineCommand::Agent(_) => Some(Err(emit_missing_provider(
            "agent",
            "contract:agent_runtime@1",
            "pkg-agents, pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm, pkg-turn",
            cli.opts.output_format,
        ))),
        EngineCommand::Ui(ui_args) => match ui_args.command.as_ref() {
            Some(command) => {
                if ui_args.has_static_flags() {
                    return Some(Err(
                        "static imp ui flags cannot be combined with ui subcommands".into(),
                    ));
                }
                Some(
                match ui::run_ui_command_async(
                    command,
                    cli.opts.store.as_deref().or_else(|| ui_args.legacy_store_path()),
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
            )
            }
            None if ui_args.is_static_mode() => {
                if cli.opts.store.is_some() || !cli.opts.stores.is_empty() {
                    return Some(Err(
                        "root --store / --stores cannot be combined with static imp ui; use ui --store <ID=URL>"
                            .into(),
                    ));
                }
                let has_br = cli.resume.is_some() || cli.opts.fork.is_some();
                let plan = match crate::resolve_static_ui_plan(
                    ui_args,
                    cli.opts.output_format,
                    has_br,
                ) {
                    Ok(p) => p,
                    Err(e) => return Some(Err(e)),
                };
                match ui {
                    Some(backend) => Some(backend.run_static_subcommand(plan).await),
                    None => Some(Err(
                        "UI backend is not attached; attach a UiBackend via Agent::with_ui(...)"
                            .to_string(),
                    )),
                }
            }
            None => None,
        },
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
        EngineCommand::Setup(args) => Some(
            setup::run_setup_args(
                args,
                cli.opts.config.as_deref(),
                cli.opts.store.as_deref(),
                cli.opts.principal.as_deref(),
                cli.opts.output_format,
                ui,
            )
            .await,
        ),
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http")))]
        EngineCommand::Setup(_) => Some(Err(emit_missing_provider(
            "setup",
            "contract:store@1",
            "pkg-store, pkg-store-http",
            cli.opts.output_format,
        ))),
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
        EngineCommand::Pair(args) => Some(
            match pair::run_pair_command_typed_async(
                args,
                cli.opts.config.as_deref(),
                cli.opts.store.as_deref(),
                cli.opts.principal.as_deref(),
                cli.opts.output_format,
                ui,
            )
            .await
            {
                Ok(()) => Ok(()),
                Err(e) if e.exit_code <= 1 && !e.as_json => {
                    if e.code == "E_PAIR_FAILED" {
                        Err(e.message)
                    } else {
                        Err(format!("[{}] {}", e.code, e.message))
                    }
                }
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
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http")))]
        EngineCommand::Pair(_) => Some(Err(emit_missing_provider(
            "pair",
            "contract:store@1",
            "pkg-store, pkg-store-http",
            cli.opts.output_format,
        ))),
        #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
        EngineCommand::Secret { command } => Some(secret::run_secret_command(
            command,
            cli.opts.config.as_deref(),
            cli.opts.output_format,
        )),
        #[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
        EngineCommand::Secret(_) => Some(Err(emit_missing_provider(
            "secret",
            "contract:agent_runtime@1",
            "pkg-services, pkg-turn",
            cli.opts.output_format,
        ))),
        #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
        EngineCommand::Doctor(args) => Some(secret::run_doctor_command(
            args,
            cli.opts.config.as_deref(),
            cli.opts.output_format,
        )),
        #[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
        EngineCommand::Doctor(_) => Some(Err(emit_missing_provider(
            "doctor",
            "contract:agent_runtime@1",
            "pkg-services, pkg-turn",
            cli.opts.output_format,
        ))),
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
        EngineCommand::Upgrade { command } => Some(
            upgrade::run_upgrade_command(
                command,
                cli.opts.config.as_deref(),
                cli.opts.store.as_deref(),
                cli.opts.output_format,
            )
            .await,
        ),
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
        EngineCommand::Upgrade(_) => Some(Err(emit_missing_provider(
            "upgrade",
            "contract:store@1",
            "pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm",
            cli.opts.output_format,
        ))),
        #[cfg(feature = "pkg-flywheel")]
        EngineCommand::Flywheel { args } => Some(
            crate::builtins::run_flywheel_cli(args, cli.opts.output_format == OutputFormat::Json)
                .await,
        ),
        _ => None,
    }
}

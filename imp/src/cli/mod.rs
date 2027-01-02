//! Pure `clap` CLI surface and non-agent subcommands, isolated from `Agent` runtime loops.

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub mod agent;
pub mod doctor;
pub mod inspect;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
mod inspect_graph;
pub mod lifecycle;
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
pub mod style;
pub mod ui;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub mod upgrade;
pub mod verify;
pub mod version;

pub use doctor::{CheckStatus, DoctorArgs, DoctorCheck, DoctorReport, DoctorSummary};
pub use inspect::{InspectArgs, InspectCommand};
pub use lifecycle::{ServeSubcommand, ServeUiArgs, StatusArgs};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub use lifecycle::{DownArgs, ServeStateArgs};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub use agent::{AgentMcpArgs, AgentMcpConfigArgs, AgentMcpSubcommand, AgentSubcommand};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub use lifecycle::ServeAgentArgs;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
pub use pair::{PairArgs, PairCliError, EXIT_OWNER_ALREADY_PAIRED};
pub use pkg::{PkgCommand, PkgInstallArgs, PkgStatusArgs, PkgUninstallArgs};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub use scope::{ScopeArgs, ScopeMintArgs, ScopeSubcommand};
#[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
pub use secret::{PluginSetupCliArgs, SecretCommand};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
pub use setup::{SetupArgs, SetupCommand};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub use state::{
    StateArgs, StateBackupArgs, StateBackupBackend, StateMigrateArgs, StateMirrorArgs,
    StateSubcommand,
};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub use upgrade::{UpgradeArgs, UpgradeCommand};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub use crate::agent_cli::AgentArgs;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub use crate::supervise::{UpArgs, UpTarget};
pub use ui::UiCommand;
pub use verify::{
    MapArgs, MapCommand, MapFormat, MapLiveMode, MapScheme, PlannedStage, TestArgs, TestPlan,
    VerifyCliError, VisualTier,
};
pub use version::VersionArgs;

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
    feature = "pkg-automations",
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
    feature = "pkg-automations",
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
    feature = "pkg-automations",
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

// The 4 visible global CLI flags on `imp` (`--config`, `--json`, `--agent`, `-v/--verbose`),
// plus hidden 1-release compatibility shims for root `--state` (alias `--store`) and
// `--output-format` so live promotion cutovers and JSONL supervisor banners stay compatible.
// (Plain comment so clap `#[command(flatten)]` does not overwrite the parent command's `about`.)
#[derive(Args, Clone, Default, PartialEq, Eq)]
pub struct GlobalOpts {
    #[arg(long, global = true, value_name = "PATH", help = "Path to config.toml")]
    pub config: Option<PathBuf>,
    #[arg(long, global = true, default_value_t = false, help = "Emit machine-readable JSON")]
    pub json: bool,
    #[arg(
        long,
        global = true,
        default_value_t = false,
        help = "Compact, ANSI-free JSON output (or IMP_AGENT=1)"
    )]
    pub agent: bool,
    #[arg(
        short = 'v',
        long,
        global = true,
        default_value_t = false,
        help = "Verbose diagnostic output"
    )]
    pub verbose: bool,
    #[arg(long = "state", alias = "store", hide = true, value_name = "PATH", help = "State database path or URL")]
    pub store: Option<PathBuf>,
    #[arg(
        long = "output-format",
        global = true,
        hide = true,
        value_enum,
        default_value_t = OutputFormat::Text,
        value_name = "FMT",
        hide_possible_values = true,
        hide_default_value = true,
        help = "Output format: text, json, jsonl [default: text]"
    )]
    pub output_format: OutputFormat,
}

impl std::fmt::Debug for GlobalOpts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlobalOpts")
            .field("config", &self.config)
            .field("json", &self.json)
            .field("agent", &self.agent)
            .field("verbose", &self.verbose)
            .field(
                "store",
                &self
                    .store
                    .as_deref()
                    .map(impromptu_core::state::redact_store_path),
            )
            .field("output_format", &self.output_format)
            .finish()
    }
}

/// Turn and agent runtime options attached to `imp run` (and relevant subsets on
/// `state`, `ui`, `agent`, `inspect`, and hidden `serve`).
#[derive(Args, Clone, Default, PartialEq, Eq)]
pub struct RunOpts {
    #[arg(long, help_heading = "Runtime Options", value_name = "ID", help = "Model identifier override")]
    pub model: Option<String>,
    #[arg(
        long = "context-tokens",
        help_heading = "Runtime Options",
        value_name = "N",
        help = "Context window token budget before compaction"
    )]
    pub context_tokens: Option<usize>,
    #[arg(
        long,
        help_heading = "Runtime Options",
        value_name = "ROLE",
        help = "Agent role profile override"
    )]
    pub role: Option<String>,
    #[arg(
        long,
        help_heading = "Runtime Options",
        value_name = "ID",
        help = "Resume an existing session by ID"
    )]
    pub resume: Option<String>,
    #[arg(
        long,
        conflicts_with = "resume",
        help_heading = "Runtime Options",
        value_name = "TURN_ID",
        help = "Fork a new session from an existing turn ID"
    )]
    pub fork: Option<String>,
    #[arg(
        long,
        help_heading = "Runtime Options",
        value_name = "SECS",
        help = "Command/turn timeout override in seconds"
    )]
    pub timeout: Option<u64>,
    #[arg(
        long,
        help_heading = "Runtime Options",
        value_name = "PATH",
        help = "Skills manifest or directory override"
    )]
    pub skills: Option<PathBuf>,
    #[arg(
        long,
        help_heading = "Runtime Options",
        value_name = "PATH",
        help = "Shell rc file sourced for shell tool commands"
    )]
    pub bashrc: Option<PathBuf>,
    #[arg(
        long,
        help_heading = "Runtime Options",
        value_name = "LABELS",
        help = "Select labeled [[stack]] layers (comma-separated)"
    )]
    pub stack: Option<String>,
    #[arg(
        long = "states",
        alias = "stores",
        help_heading = "Runtime Options",
        value_name = "ALIAS=PATH",
        help = "Attach additional named State (repeatable)"
    )]
    pub stores: Vec<String>,
    #[arg(
        long,
        help_heading = "Runtime Options",
        value_name = "ID",
        help = "Caller principal identifier"
    )]
    pub principal: Option<String>,
    #[arg(
        long = "scope-id",
        help_heading = "Runtime Options",
        value_name = "ID",
        help = "Bind Store handle to a Scope via ScopeToken"
    )]
    pub scope_id: Option<String>,
    #[arg(
        long = "scope-token-env",
        help_heading = "Runtime Options",
        value_name = "VAR",
        help = "Env var with signed st1.* ScopeToken (never raw)"
    )]
    pub scope_token_env: Option<String>,
    #[arg(
        long = "output-schema",
        help_heading = "Runtime Options",
        value_name = "SPEC",
        help = "JSON Schema object (inline JSON or file path)"
    )]
    pub output_schema: Option<String>,
    #[arg(long, help_heading = "Runtime Options", help = "Start the web UI alongside the agent")]
    pub ui: bool,
    #[arg(
        long = "ui-port",
        help_heading = "Runtime Options",
        value_name = "PORT",
        help = "TCP port for --ui"
    )]
    pub ui_port: Option<u16>,
    #[arg(
        long = "state-listen",
        alias = "store-listen",
        help_heading = "Runtime Options",
        help = "Host shared State Unix socket for child procs"
    )]
    pub store_listen: bool,
}

#[derive(Args, Clone, Default, PartialEq, Eq)]
pub struct EngineOpts {
    #[arg(long, global = true, value_name = "PATH", help = "Config file path")]
    pub config: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        hide = true,
        help_heading = "Runtime Options",
        value_name = "LABELS",
        help = "Select labeled [[stack]] layers (comma-separated)"
    )]
    pub stack: Option<String>,
    #[arg(
        long,
        global = true,
        hide = true,
        help_heading = "Runtime Options",
        value_name = "SECS",
        help = "Command/turn timeout override in seconds"
    )]
    pub timeout: Option<u64>,
    #[arg(
        long,
        global = true,
        hide = true,
        help_heading = "Runtime Options",
        value_name = "PATH",
        help = "Skills manifest or directory override"
    )]
    pub skills: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        hide = true,
        help_heading = "Runtime Options",
        value_name = "PATH",
        help = "Shell rc file sourced for shell tool commands"
    )]
    pub bashrc: Option<PathBuf>,
    #[arg(long = "state", alias = "store", value_name = "PATH", help = "State database path or URL")]
    pub store: Option<PathBuf>,
    #[arg(
        long = "states",
        alias = "stores",
        global = true,
        hide = true,
        help_heading = "Runtime Options",
        value_name = "ALIAS=PATH",
        help = "Attach additional named State (repeatable)"
    )]
    pub stores: Vec<String>,
    #[arg(
        long,
        global = true,
        hide = true,
        help_heading = "Runtime Options",
        value_name = "ID",
        help = "Caller principal identifier"
    )]
    pub principal: Option<String>,
    #[arg(
        long = "scope-id",
        global = true,
        hide = true,
        help_heading = "Runtime Options",
        value_name = "ID",
        help = "Bind Store handle to a Scope via ScopeToken"
    )]
    pub scope_id: Option<String>,
    #[arg(
        long = "scope-token-env",
        global = true,
        hide = true,
        help_heading = "Runtime Options",
        value_name = "VAR",
        help = "Env var with signed st1.* ScopeToken (never raw)"
    )]
    pub scope_token_env: Option<String>,
    #[arg(
        long,
        global = true,
        hide = true,
        help_heading = "Runtime Options",
        value_name = "TURN_ID",
        help = "Fork a new session from an existing turn ID"
    )]
    pub fork: Option<String>,
    #[arg(
        long = "output-format",
        global = true,
        value_enum,
        default_value_t = OutputFormat::Text,
        value_name = "FMT",
        hide_possible_values = true,
        hide_default_value = true,
        help = "Output format: text, json, jsonl [default: text]"
    )]
    pub output_format: OutputFormat,
    #[arg(
        long,
        global = true,
        default_value_t = false,
        help = "Emit machine-readable JSON"
    )]
    pub json: bool,
    #[arg(
        long,
        global = true,
        default_value_t = false,
        help = "Compact, ANSI-free JSON output (or IMP_AGENT=1)"
    )]
    pub agent: bool,
    #[arg(
        long = "output-schema",
        global = true,
        hide = true,
        help_heading = "Runtime Options",
        value_name = "SPEC",
        help = "JSON Schema object (inline JSON or file path)"
    )]
    pub output_schema: Option<String>,
    #[arg(
        short = 'v',
        long,
        global = true,
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true,
        value_name = "BOOL",
        hide_possible_values = true,
        hide_default_value = true,
        help = "Enable verbose logging"
    )]
    pub verbose: bool,
    #[arg(long, global = true, help = "Start the web UI alongside the agent")]
    pub ui: bool,
    #[arg(
        long = "ui-port",
        global = true,
        hide = true,
        help_heading = "Runtime Options",
        value_name = "PORT",
        help = "TCP port for --ui"
    )]
    pub ui_port: Option<u16>,
    #[arg(
        long = "state-listen",
        alias = "store-listen",
        global = true,
        hide = true,
        help_heading = "Runtime Options",
        help = "Host shared State Unix socket for child procs"
    )]
    pub store_listen: bool,
}

/// Validates that `raw` is a POSIX-style environment variable identifier without echoing
/// the raw input (so an accidentally supplied secret value is never leaked in diagnostics).
pub fn validate_cli_env_var_name<'a>(field: &str, raw: &'a str) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    let mut bytes = trimmed.bytes();
    let valid = bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid {
        return Err(format!(
            "{field} must be an environment variable name matching [A-Za-z_][A-Za-z0-9_]* (never pass a raw secret value)"
        ));
    }
    Ok(trimmed)
}

/// Reads a required, non-empty secret token from the environment variable named by `raw_var`.
pub fn read_cli_token_from_env(field: &str, raw_var: &str) -> Result<String, String> {
    let name = validate_cli_env_var_name(field, raw_var)?;
    let raw = std::env::var(name).map_err(|err| match err {
        std::env::VarError::NotPresent => {
            format!("{field} environment variable '{name}' is not set")
        }
        std::env::VarError::NotUnicode(_) => {
            format!("{field} environment variable '{name}' is not valid UTF-8")
        }
    })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} environment variable '{name}' is empty"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!(
            "{field} environment variable '{name}' must not contain control characters"
        ));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn debug_safe_env_var_name(raw: &str) -> &str {
    validate_cli_env_var_name("env", raw).unwrap_or("<redacted>")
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
            .field("json", &self.json)
            .field("agent", &self.agent)
            .field("output_schema", &self.output_schema)
            .field("verbose", &self.verbose)
            .field("ui", &self.ui)
            .field("ui_port", &self.ui_port)
            .field("store_listen", &self.store_listen)
            .finish()
    }
}

/// CLI arguments for `imp automation` (`EngineCommand::Automation`).
#[cfg(feature = "pkg-automations")]
#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct AutomationArgs {
    /// Reach the `--state` Store through a running State daemon's Unix socket (or IMP_STORE_SOCKET).
    #[arg(long, global = true, value_name = "PATH")]
    pub socket: Option<PathBuf>,
    /// Tenant ID (default: default).
    #[arg(long, global = true, value_name = "ID")]
    pub tenant: Option<String>,
    /// Caller principal (defaults to IMP_PRINCIPAL or cron).
    #[arg(long, global = true, value_name = "ID")]
    pub principal: Option<String>,
    #[command(subcommand)]
    pub command: AutomationCommand,
}

/// Subcommands for `imp automation`, forwarded to the `cron` package CLI.
#[cfg(feature = "pkg-automations")]
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum AutomationCommand {
    /// Create an automation rule from a JSON file.
    Create {
        #[arg(long, value_name = "FILE", help = "Path to automation rule JSON")]
        file: PathBuf,
    },
    /// List persisted automation rules.
    List {
        #[arg(long, value_name = "STATUS", help = "Filter: enabled, paused, or all")]
        status: Option<String>,
        #[arg(long, value_name = "KIND", help = "Filter by source kind")]
        source: Option<String>,
        #[arg(long, value_name = "QUERY", help = "Substring filter on ID or title")]
        query: Option<String>,
        #[arg(long, value_name = "N", help = "Maximum rules to return")]
        limit: Option<usize>,
        #[arg(long, value_name = "CURSOR", help = "Pagination cursor")]
        cursor: Option<String>,
    },
    /// Fetch one automation rule and optional recent runs.
    Get {
        #[arg(value_name = "ID", help = "Automation ID")]
        id: String,
        #[arg(long, value_name = "N", help = "Include up to N recent runs")]
        runs: Option<usize>,
    },
    /// Update an automation rule from a JSON patch file.
    Update {
        #[arg(value_name = "ID", help = "Automation ID")]
        id: String,
        #[arg(long, value_name = "FILE", help = "Path to automation patch JSON")]
        file: PathBuf,
        #[arg(long, value_name = "V", help = "Expected CAS node version")]
        expected_version: Option<u64>,
    },
    /// Pause an automation rule (idempotent).
    Pause {
        #[arg(value_name = "ID", help = "Automation ID")]
        id: String,
        #[arg(long, value_name = "V", help = "Expected CAS node version")]
        expected_version: Option<u64>,
    },
    /// Resume a paused automation rule.
    Resume {
        #[arg(value_name = "ID", help = "Automation ID")]
        id: String,
        #[arg(long, value_name = "V", help = "Expected CAS node version")]
        expected_version: Option<u64>,
    },
    /// Soft-delete an automation rule while retaining run history.
    Delete {
        #[arg(value_name = "ID", help = "Automation ID")]
        id: String,
        #[arg(long, value_name = "V", help = "Expected CAS node version")]
        expected_version: Option<u64>,
        #[arg(short = 'y', long, help = "Confirm deletion")]
        yes: bool,
    },
    /// Evaluate and run an automation rule once immediately.
    #[command(name = "run-now", alias = "run")]
    RunNow {
        #[arg(value_name = "ID", help = "Automation ID")]
        id: String,
        #[arg(long, value_name = "JSON", help = "Trigger event payload JSON")]
        event: Option<String>,
        #[arg(long, help = "Skip the `when` predicate and run `do` directly")]
        skip_when: bool,
    },
    /// List recorded runs for an automation rule.
    Runs {
        #[arg(value_name = "ID", help = "Automation ID")]
        id: String,
        #[arg(long, value_name = "N", help = "Maximum runs to return")]
        limit: Option<usize>,
    },
}

#[cfg(feature = "pkg-automations")]
impl AutomationArgs {
    /// Serializes parsed `imp automation` arguments for the `cron` package CLI.
    pub(crate) fn to_forwarded_argv(&self, as_json: bool) -> Vec<String> {
        let mut out = Vec::new();
        let push_opt = |v: &mut Vec<String>, flag: &str, val: Option<String>| {
            if let Some(s) = val {
                v.push(flag.to_string());
                v.push(s);
            }
        };
        push_opt(&mut out, "--tenant", self.tenant.clone());
        push_opt(&mut out, "--principal", self.principal.clone());
        if as_json {
            out.push("--json".to_string());
        }
        match &self.command {
            AutomationCommand::Create { file } => {
                out.push("create".to_string());
                push_opt(&mut out, "--file", Some(file.to_string_lossy().into_owned()));
            }
            AutomationCommand::List { status, source, query, limit, cursor } => {
                out.push("list".to_string());
                push_opt(&mut out, "--status", status.clone());
                push_opt(&mut out, "--source", source.clone());
                push_opt(&mut out, "--query", query.clone());
                push_opt(&mut out, "--limit", limit.map(|n| n.to_string()));
                push_opt(&mut out, "--cursor", cursor.clone());
            }
            AutomationCommand::Get { id, runs } => {
                out.extend(["get".to_string(), id.clone()]);
                push_opt(&mut out, "--runs", runs.map(|n| n.to_string()));
            }
            AutomationCommand::Update { id, file, expected_version } => {
                out.extend(["update".to_string(), id.clone()]);
                push_opt(&mut out, "--file", Some(file.to_string_lossy().into_owned()));
                push_opt(&mut out, "--expected-version", expected_version.map(|v| v.to_string()));
            }
            AutomationCommand::Pause { id, expected_version } => {
                out.extend(["pause".to_string(), id.clone()]);
                push_opt(&mut out, "--expected-version", expected_version.map(|v| v.to_string()));
            }
            AutomationCommand::Resume { id, expected_version } => {
                out.extend(["resume".to_string(), id.clone()]);
                push_opt(&mut out, "--expected-version", expected_version.map(|v| v.to_string()));
            }
            AutomationCommand::Delete { id, expected_version, yes } => {
                out.extend(["delete".to_string(), id.clone()]);
                push_opt(&mut out, "--expected-version", expected_version.map(|v| v.to_string()));
                if *yes {
                    out.push("--yes".to_string());
                }
            }
            AutomationCommand::RunNow { id, event, skip_when } => {
                out.extend(["run-now".to_string(), id.clone()]);
                push_opt(&mut out, "--event", event.clone());
                if *skip_when {
                    out.push("--skip-when".to_string());
                }
            }
            AutomationCommand::Runs { id, limit } => {
                out.extend(["runs".to_string(), id.clone()]);
                push_opt(&mut out, "--limit", limit.map(|n| n.to_string()));
            }
        }
        out
    }
}

#[derive(Subcommand, Clone, PartialEq, Eq)]
pub enum EngineCommand {
    /// Run a single agent turn or keep-alive event loop.
    #[command(alias = "spawn", hide = true)]
    Run {
        #[arg(short = 'p', long, help = "Prompt text for a single turn")]
        prompt: Option<String>,
        #[arg(long, help = "Keep the event loop alive after the initial turn")]
        keep_alive: bool,
        #[arg(long, value_name = "MS", help = "Exit keep-alive loop after idle milliseconds")]
        idle_timeout_ms: Option<u64>,
    },
    /// Hidden 1-release compatibility shim for `imp serve {state,ui,agent}` (live upgrade, LKG
    /// rollback, and existing service units) plus legacy `imp serve --http/--unix` net dispatch.
    #[command(hide = true)]
    Serve {
        #[command(subcommand)]
        command: Option<Box<ServeSubcommand>>,
        #[arg(long, hide = true, value_name = "ADDR", help = "Serve the agent protocol over HTTP on this address")]
        http: Option<String>,
        #[arg(long, hide = true, value_name = "PATH", help = "Serve the agent protocol on this Unix socket")]
        unix: Option<PathBuf>,
        #[arg(
            long = "bearer-token-env",
            value_name = "VAR",
            hide = true,
            help = "Env var holding the bearer token (never a raw token)"
        )]
        bearer_token_env: Option<String>,
    },
    /// Run the State server, or seed/backup/migrate/mirror/scope state.
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
    #[command(display_order = 20)]
    State(Box<ServeStateArgs>),
    /// Run the State server (needs state).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
    #[command(display_order = 20)]
    State(DisabledCommandArgs),
    /// Run the web UI server (embedded --state or remote --endpoint).
    #[command(display_order = 21)]
    Ui(Box<ServeUiArgs>),
    /// Run an outbound-only agent peer against State servers.
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
    #[command(display_order = 22)]
    Agent(Box<ServeAgentArgs>),
    /// Run an outbound-only agent peer (needs agent_runtime).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn")))]
    #[command(display_order = 22)]
    Agent(DisabledCommandArgs),
    /// Run the external-agent MCP server (alias for `imp agent mcp`).
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
    #[command(display_order = 23)]
    Mcp(Box<AgentMcpArgs>),
    /// Run the external-agent MCP server (needs agent_runtime).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn")))]
    #[command(display_order = 23)]
    Mcp(DisabledCommandArgs),
    /// (re)start Impromptu (auto-configures on first run).
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
    #[command(display_order = 10)]
    Up(UpArgs),
    /// (re)start Impromptu (needs state).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
    #[command(display_order = 10)]
    Up(DisabledCommandArgs),
    /// Stop Impromptu (preserves data).
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
    #[command(display_order = 11)]
    Down(DownArgs),
    /// Stop Impromptu (needs state).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
    #[command(display_order = 11)]
    Down(DisabledCommandArgs),
    /// Install, remove, and manage packages.
    #[command(display_order = 32)]
    Pkg {
        #[command(subcommand)]
        command: PkgCommand,
    },
    /// Create, run, and manage automations.
    #[cfg(feature = "pkg-automations")]
    #[command(display_order = 33)]
    Automation(AutomationArgs),
    /// Create, run, and manage automations (needs cron).
    #[cfg(not(feature = "pkg-automations"))]
    #[command(display_order = 33)]
    Automation(DisabledCommandArgs),
    /// Show running processes, URLs, version, and health.
    #[command(display_order = 12)]
    Status(StatusArgs),
    /// Diagnose live instance health, config, auth, and agents.
    #[command(display_order = 13)]
    Doctor(DoctorArgs),
    /// Inspect plugins, hooks, tools, config, and traces.
    #[command(hide = true)]
    Inspect(InspectArgs),
    /// Pair a phone or browser, or manage paired devices.
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
    #[command(display_order = 30)]
    Pair(PairArgs),
    /// Pair a phone or browser (needs state).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http")))]
    #[command(display_order = 30)]
    Pair(DisabledCommandArgs),
    /// Store, list, or delete API keys and secrets.
    #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
    #[command(display_order = 31)]
    Secret {
        #[command(subcommand)]
        command: SecretCommand,
    },
    /// Store, list, or delete API keys and secrets (needs agent_runtime).
    #[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
    #[command(display_order = 31)]
    Secret(DisabledCommandArgs),
    /// Update Impromptu and reload if running.
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
    #[command(display_order = 14)]
    Upgrade(Box<UpgradeArgs>),
    /// Update Impromptu or roll back (needs state).
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
    #[command(display_order = 14)]
    Upgrade(DisabledCommandArgs),
    /// Show detailed version, commit, and build info.
    #[command(display_order = 15)]
    Version(VersionArgs),
    /// Extract code/DOM map, coverage holes, and diff impact.
    #[command(display_order = 40)]
    Map(Box<MapArgs>),
    /// Run programmatic and agentic project verification.
    #[command(display_order = 41)]
    Test(Box<TestArgs>),
}

impl std::fmt::Debug for EngineCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Run { prompt, keep_alive, idle_timeout_ms } => f
                .debug_struct("Run")
                .field("prompt", prompt)
                .field("keep_alive", keep_alive)
                .field("idle_timeout_ms", idle_timeout_ms)
                .finish(),
            Self::Serve { command, http, unix, bearer_token_env } => f
                .debug_struct("Serve")
                .field("command", command)
                .field("http", http)
                .field("unix", unix)
                .field(
                    "bearer_token_env",
                    &bearer_token_env.as_deref().map(debug_safe_env_var_name),
                )
                .finish(),
            Self::State(args) => f.debug_tuple("State").field(args).finish(),
            Self::Ui(args) => f.debug_tuple("Ui").field(args).finish(),
            Self::Agent(args) => f.debug_tuple("Agent").field(args).finish(),
            Self::Mcp(args) => f.debug_tuple("Mcp").field(args).finish(),
            Self::Up(args) => f.debug_tuple("Up").field(args).finish(),
            Self::Down(args) => f.debug_tuple("Down").field(args).finish(),
            Self::Pkg { command } => f.debug_struct("Pkg").field("command", command).finish(),
            Self::Automation(args) => f.debug_tuple("Automation").field(args).finish(),
            Self::Status(args) => f.debug_tuple("Status").field(args).finish(),
            Self::Doctor(args) => f.debug_tuple("Doctor").field(args).finish(),
            Self::Inspect(args) => f.debug_tuple("Inspect").field(args).finish(),
            Self::Pair(args) => f.debug_tuple("Pair").field(args).finish(),
            #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
            Self::Secret { command } => f.debug_struct("Secret").field("command", command).finish(),
            #[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
            Self::Secret(args) => f.debug_tuple("Secret").field(args).finish(),
            Self::Upgrade(args) => f.debug_tuple("Upgrade").field(args).finish(),
            Self::Version(args) => f.debug_tuple("Version").field(args).finish(),
            Self::Map(args) => f.debug_tuple("Map").field(args).finish(),
            Self::Test(args) => f.debug_tuple("Test").field(args).finish(),
        }
    }
}

impl EngineCommand {
    /// Returns `true` for top-level `state`/`ui`/`agent`/`mcp` or the hidden `serve {state,ui,agent}` shim.
    pub fn is_service_command(&self) -> bool {
        matches!(
            self,
            Self::State(_)
                | Self::Ui(_)
                | Self::Agent(_)
                | Self::Mcp(_)
                | Self::Serve { command: Some(_), .. }
        )
    }

    /// Unwraps the hidden 1-release `serve {state,ui,agent}` shim into its top-level variant.
    pub fn into_canonical_service(self) -> Self {
        match self {
            Self::Serve { command: Some(sub), .. } => match *sub {
                ServeSubcommand::State(args) => Self::State(args),
                ServeSubcommand::Ui(args) => Self::Ui(args),
                ServeSubcommand::Agent(args) => Self::Agent(args),
            },
            other => other,
        }
    }

    /// Returns `state` service arguments for `imp state` or hidden `imp serve state`.
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
    pub fn as_state_args(&self) -> Option<&ServeStateArgs> {
        match self {
            Self::State(args) => Some(args),
            Self::Serve { command: Some(sub), .. } => match sub.as_ref() {
                ServeSubcommand::State(args) => Some(args),
                _ => None,
            },
            _ => None,
        }
    }

    /// Returns `ui` service arguments for `imp ui` or hidden `imp serve ui`.
    pub fn as_ui_args(&self) -> Option<&ServeUiArgs> {
        match self {
            Self::Ui(args) => Some(args),
            Self::Serve { command: Some(sub), .. } => match sub.as_ref() {
                ServeSubcommand::Ui(args) => Some(args),
                _ => None,
            },
            _ => None,
        }
    }

    /// Returns `agent` service arguments for `imp agent` or hidden `imp serve agent`.
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
    pub fn as_agent_args(&self) -> Option<&ServeAgentArgs> {
        match self {
            Self::Agent(args) => Some(args),
            Self::Serve { command: Some(sub), .. } => match sub.as_ref() {
                ServeSubcommand::Agent(args) => Some(args),
                _ => None,
            },
            _ => None,
        }
    }
}

impl Default for EngineCommand {
    fn default() -> Self {
        Self::Run { prompt: None, keep_alive: false, idle_timeout_ms: None }
    }
}

const ROOT_HELP_TEMPLATE: &str =
    "{before-help}{name} {version} - {about}\n{usage-heading} {usage}\n\n{all-args}{after-help}\n";
const SUBCOMMAND_HELP_TEMPLATE: &str =
    "{before-help}{about-with-newline}{usage-heading} {usage}\n\n{all-args}{after-help}\n";
const ROOT_AFTER_HELP: &str = "Run `imp <command> --help` for details.";

const STORE_VISIBLE_SUBCOMMANDS: &[&str] = &[
    "up", "status", "doctor", "pair", "run", "state", "inspect", "agent", "mcp", "automation",
];

const SCOPE_RUNTIME_ARG_IDS: &[&str] = &["principal", "scope_id", "scope_token_env"];
const UI_RUNTIME_ARG_IDS: &[&str] = &["stores", "store_listen", "principal"];
const INSPECT_RUNTIME_ARG_IDS: &[&str] = &[
    "stack",
    "role",
    "model",
    "context_tokens",
    "principal",
    "stores",
    "bashrc",
];

#[derive(clap::Args, Debug, Clone, PartialEq, Eq)]
struct AgentCliInner<C: Subcommand> {
    #[command(flatten)]
    pub globals: GlobalOpts,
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
        .long("state")
        .alias("store")
        .global(true)
        .value_name("PATH")
        .help("State database path or URL")
        .value_parser(clap::value_parser!(PathBuf))
}

fn apply_subcommand_help_template(cmd: clap::Command) -> clap::Command {
    cmd.mut_subcommands(|sub| {
        let sub = sub.help_template(SUBCOMMAND_HELP_TEMPLATE);
        apply_subcommand_help_template(sub)
    })
}

fn configure_help_presentation(mut cmd: clap::Command) -> clap::Command {
    cmd = cmd.styles(style::clap_styles()).help_template(ROOT_HELP_TEMPLATE);
    if cmd.get_after_help().is_none() {
        cmd = cmd.after_help(ROOT_AFTER_HELP);
    }
    apply_subcommand_help_template(cmd)
}

fn has_explicit_output_format(matches: &clap::ArgMatches) -> bool {
    let mut cur = matches;
    loop {
        if cur.value_source("output_format") == Some(clap::parser::ValueSource::CommandLine) {
            return true;
        }
        match cur.subcommand() {
            Some((_, sub)) => cur = sub,
            None => return false,
        }
    }
}

fn has_subcommand_json_flag(matches: &clap::ArgMatches) -> bool {
    let mut cur = matches;
    while let Some((_, sub)) = cur.subcommand() {
        if sub.try_get_one::<bool>("json").ok().flatten() == Some(&true) {
            return true;
        }
        cur = sub;
    }
    false
}

/// Promotes global `--json` (including a nested boolean `--json` on downstream folded commands)
/// and `--agent` / `IMP_AGENT=1` into `opts.output_format` when text output would otherwise run.
pub fn apply_global_output_format(opts: &mut EngineOpts, matches: &clap::ArgMatches) {
    if has_subcommand_json_flag(matches) {
        opts.json = true;
    }
    let agent_json =
        (opts.agent || style::env_agent_enabled()) && !has_explicit_output_format(matches);
    if opts.json || (opts.output_format == OutputFormat::Text && agent_json) {
        opts.output_format = OutputFormat::Json;
    }
}

fn add_run_opt_args(
    mut sub: clap::Command,
    template: &[clap::Arg],
    ids: Option<&[&str]>,
    global: bool,
    hide: bool,
) -> clap::Command {
    for arg in template {
        let id = arg.get_id().as_str();
        if ids.is_some_and(|allow| !allow.contains(&id)) {
            continue;
        }
        sub = sub.arg(arg.clone().global(global).hide(hide));
    }
    sub
}

fn augment_subcommand_runtime_opts_with(
    cmd: clap::Command,
    template: &[clap::Arg],
) -> clap::Command {
    cmd.mut_subcommands(|sub| match sub.get_name() {
        "run" => add_run_opt_args(sub, template, None, false, false),
        "agent" | "mcp" => {
            add_run_opt_args(sub, template, Some(SCOPE_RUNTIME_ARG_IDS), false, false)
        }
        "state" => add_run_opt_args(sub, template, Some(SCOPE_RUNTIME_ARG_IDS), true, false),
        "ui" => add_run_opt_args(sub, template, Some(UI_RUNTIME_ARG_IDS), false, false),
        "inspect" => add_run_opt_args(sub, template, Some(INSPECT_RUNTIME_ARG_IDS), true, false),
        "serve" => {
            let sub = add_run_opt_args(sub, template, None, false, true);
            augment_subcommand_runtime_opts_with(sub, template)
        }
        _ => sub,
    })
}

fn augment_subcommand_runtime_opts(cmd: clap::Command) -> clap::Command {
    let proto = RunOpts::augment_args(clap::Command::new("_run_opts"));
    let template: Vec<clap::Arg> = proto.get_arguments().cloned().collect();
    augment_subcommand_runtime_opts_with(cmd, &template)
}

fn fill_opt<T: Clone + Send + Sync + 'static>(
    slot: &mut Option<T>,
    matches: &clap::ArgMatches,
    id: &str,
) {
    if slot.is_none() {
        if let Ok(Some(v)) = matches.try_get_one::<T>(id) {
            *slot = Some(v.clone());
        }
    }
}

fn apply_subcommand_runtime_opts<C: Subcommand>(
    cli: &mut AgentCliWith<C>,
    matches: &clap::ArgMatches,
) {
    let Some((top, _)) = matches.subcommand() else {
        return;
    };
    if !matches!(top, "run" | "state" | "ui" | "agent" | "mcp" | "inspect" | "serve") {
        return;
    }
    let mut cur = matches;
    while let Some((name, sub)) = cur.subcommand() {
        fill_opt(&mut cli.model, sub, "model");
        fill_opt(&mut cli.context_tokens, sub, "context_tokens");
        if name != "agent" {
            fill_opt(&mut cli.role, sub, "role");
        }
        fill_opt(&mut cli.resume, sub, "resume");
        fill_opt(&mut cli.opts.fork, sub, "fork");
        fill_opt(&mut cli.opts.timeout, sub, "timeout");
        fill_opt(&mut cli.opts.skills, sub, "skills");
        fill_opt(&mut cli.opts.bashrc, sub, "bashrc");
        fill_opt(&mut cli.opts.stack, sub, "stack");
        if cli.opts.stores.is_empty() {
            if let Ok(Some(vals)) = sub.try_get_many::<String>("stores") {
                cli.opts.stores = vals.cloned().collect();
            }
        }
        fill_opt(&mut cli.opts.principal, sub, "principal");
        fill_opt(&mut cli.opts.scope_id, sub, "scope_id");
        fill_opt(&mut cli.opts.scope_token_env, sub, "scope_token_env");
        fill_opt(&mut cli.opts.output_schema, sub, "output_schema");
        if sub.try_get_one::<bool>("ui").ok().flatten() == Some(&true) {
            cli.opts.ui = true;
        }
        fill_opt(&mut cli.opts.ui_port, sub, "ui_port");
        if sub.try_get_one::<bool>("store_listen").ok().flatten() == Some(&true) {
            cli.opts.store_listen = true;
        }
        cur = sub;
    }
}

/// Attaches `--state <PATH>` (with hidden 1-release `--store` alias) to every subcommand except
/// `ui` (which defines its own `--state` / `--endpoint` args) and to `ui`'s own nested subcommands
/// (`state`, `tools`, `check`, `init-widget`). Visible only on subcommands that accept State directly.
pub fn augment_non_ui_global_store(cmd: clap::Command) -> clap::Command {
    cmd.mut_subcommands(|sub| {
        let name = sub.get_name();
        if name == "ui" {
            sub.mut_subcommands(|nested| nested.arg(non_ui_store_arg()))
        } else if name == "serve" {
            augment_non_ui_global_store(sub.arg(non_ui_store_arg().global(false).hide(true)))
        } else {
            let hide = !STORE_VISIBLE_SUBCOMMANDS.contains(&name);
            sub.arg(non_ui_store_arg().hide(hide))
        }
    })
}

/// Copies a subcommand-level `--state <PATH>` into `opts.store` when root `--state` was omitted.
pub fn apply_subcommand_store(opts: &mut EngineOpts, matches: &clap::ArgMatches) {
    let mut cur = matches;
    while let Some((name, sub)) = cur.subcommand() {
        if name == "ui" {
            let has_endpoint = sub
                .try_get_many::<String>("endpoint")
                .ok()
                .flatten()
                .is_some_and(|mut it| it.next().is_some());
            if opts.store.is_none() && !has_endpoint {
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
        configure_help_presentation(augment_subcommand_runtime_opts(augment_non_ui_global_store(
            AgentCliInner::<C>::augment_args(cmd),
        )))
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        configure_help_presentation(augment_subcommand_runtime_opts(augment_non_ui_global_store(
            AgentCliInner::<C>::augment_args_for_update(cmd),
        )))
    }
}

impl<C: Subcommand> clap::FromArgMatches for AgentCliWith<C> {
    fn from_arg_matches(matches: &clap::ArgMatches) -> Result<Self, clap::Error> {
        let inner = AgentCliInner::<C>::from_arg_matches(matches)?;
        let mut cli = Self {
            opts: EngineOpts {
                config: inner.globals.config,
                store: inner.globals.store,
                output_format: inner.globals.output_format,
                json: inner.globals.json,
                agent: inner.globals.agent,
                verbose: inner.globals.verbose,
                ..EngineOpts::default()
            },
            model: None,
            context_tokens: None,
            role: None,
            resume: None,
            command: inner.command,
        };
        apply_subcommand_store(&mut cli.opts, matches);
        apply_subcommand_runtime_opts(&mut cli, matches);
        apply_global_output_format(&mut cli.opts, matches);
        Ok(cli)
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
            .about("Impromptu local & cloud agent runtime.")
            .override_usage("imp <command> [options]");
        <Self as clap::Args>::augment_args(cmd)
    }

    fn command_for_update() -> clap::Command {
        let cmd = clap::Command::new("imp")
            .version(build_version())
            .about("Impromptu local & cloud agent runtime.")
            .override_usage("imp <command> [options]");
        <Self as clap::Args>::augment_args_for_update(cmd)
    }
}

impl<C: Subcommand> clap::Parser for AgentCliWith<C> {}

pub type AgentCli = AgentCliWith<EngineCommand>;

/// Outcome of [`parse_cli_from_env`] for the `imp` binary entrypoint.
pub enum CliParseOutcome {
    /// Proceed with the parsed [`AgentCli`].
    Run(Box<AgentCli>),
    /// Help, version, `--build-info`, or a formatted parse error was already emitted.
    Exit(std::process::ExitCode),
}

fn hide_help_subcommands(cmd: clap::Command) -> clap::Command {
    cmd.mut_subcommands(|sub| {
        if sub.get_name() == "help" {
            sub.hide(true)
        } else {
            hide_help_subcommands(sub)
        }
    })
}

/// Builds the `imp` [`clap::Command`] tuned for interactive/binary parsing,
/// hiding redundant `help` rows while keeping `imp help` functional.
fn build_display_command() -> clap::Command {
    use clap::CommandFactory;
    let out_theme = style::Theme::stdout();
    let mut cmd = AgentCli::command().color(out_theme.color_choice());
    cmd.build();
    hide_help_subcommands(cmd)
}

/// Parses `imp` CLI arguments from the process environment, honoring
/// `--build-info`, styled/grouped `--help`, `NO_COLOR`/`CLICOLOR_FORCE`/`FORCE_COLOR`,
/// and structured `imp.error@v1` parse errors when `--agent` or `IMP_AGENT=1` is set.
pub fn parse_cli_from_env() -> CliParseOutcome {
    use clap::error::ErrorKind;
    use clap::FromArgMatches;
    use std::process::ExitCode;

    if impromptu_core::plugin::maybe_handle_build_info_flag(env!("CARGO_PKG_NAME"), build_version())
    {
        return CliParseOutcome::Exit(ExitCode::SUCCESS);
    }
    style::init_from_env_args();
    let mut cmd = build_display_command();
    let matches = match cmd.try_get_matches_from_mut(std::env::args_os()) {
        Ok(m) => m,
        Err(err) => {
            if err.kind() == ErrorKind::DisplayHelp {
                let theme = style::Theme::stdout();
                let plain = err.render().to_string();
                let is_root = plain
                    .lines()
                    .next()
                    .is_some_and(|l| l.starts_with("imp ") && l.contains(" - "));
                let raw = if theme.is_human() {
                    err.render().ansi().to_string()
                } else {
                    plain
                };
                print!("{}", style::decorate_help(&raw, theme, is_root));
                return CliParseOutcome::Exit(ExitCode::SUCCESS);
            }
            if err.kind() == ErrorKind::DisplayVersion {
                print!("{}", err.render());
                return CliParseOutcome::Exit(ExitCode::SUCCESS);
            }
            style::emit_clap_error(&err);
            let code = u8::try_from(err.exit_code().clamp(1, 255)).unwrap_or(2);
            return CliParseOutcome::Exit(ExitCode::from(code));
        }
    };
    match AgentCli::from_arg_matches(&matches) {
        Ok(cli) => {
            style::set_agent_mode(cli.opts.agent);
            CliParseOutcome::Run(Box::new(cli))
        }
        Err(err) => {
            let formatted = err.format(&mut cmd);
            style::emit_clap_error(&formatted);
            let code = u8::try_from(formatted.exit_code().clamp(1, 255)).unwrap_or(2);
            CliParseOutcome::Exit(ExitCode::from(code))
        }
    }
}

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
    matches!(
        cmd,
        EngineCommand::Serve { .. }
            | EngineCommand::State(_)
            | EngineCommand::Ui(_)
            | EngineCommand::Agent(_)
            | EngineCommand::Mcp(_)
            | EngineCommand::Up(_)
            | EngineCommand::Down(_)
            | EngineCommand::Pkg { .. }
            | EngineCommand::Automation(_)
            | EngineCommand::Status(_)
            | EngineCommand::Doctor(_)
            | EngineCommand::Pair(_)
            | EngineCommand::Secret { .. }
            | EngineCommand::Upgrade(_)
            | EngineCommand::Version(_)
            | EngineCommand::Map(_)
            | EngineCommand::Test(_)
    )
}

/// Executes non-agent CLI commands that return an exact process exit code (having already
/// emitted their own output or formatted error diagnostics).
pub async fn dispatch_cli_command_exit(
    cli: &AgentCli,
    ui: Option<&dyn crate::UiBackend>,
) -> Option<u8> {
    if cli.opts.agent {
        style::set_agent_mode(true);
    }
    match cli.command.as_ref()? {
        EngineCommand::Doctor(args) => Some(
            doctor::run_doctor_command_exit(
                args,
                cli.opts.config.as_deref(),
                cli.opts.store.as_deref(),
                cli.opts.output_format,
                ui,
            )
            .await,
        ),
        EngineCommand::Map(args) => {
            Some(verify::run_map_command_exit(args, cli.opts.output_format).await)
        }
        EngineCommand::Test(args) => Some(
            verify::run_test_command_exit(args, cli.opts.config.as_deref(), cli.opts.output_format)
                .await,
        ),
        _ => None,
    }
}

pub(crate) fn exit_code_to_result(cmd: &str, code: u8) -> Result<(), String> {
    if code == 0 {
        Ok(())
    } else {
        Err(format!("`imp {cmd}` exited with status {code}"))
    }
}

/// Executes non-agent CLI commands before any `AgentServices`, `Store`, or `Context` setup.
pub async fn dispatch_cli_command(
    cli: &AgentCli,
    ui: Option<&dyn crate::UiBackend>,
) -> Option<Result<(), String>> {
    if cli.opts.agent {
        style::set_agent_mode(true);
    }
    match cli.command.as_ref()? {
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
        EngineCommand::Up(args) => Some(lifecycle::run_up_command(args, cli, ui).await),
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
        EngineCommand::Up(_) => Some(Err(emit_missing_provider(
            "up",
            "contract:store@1",
            "pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm",
            cli.opts.output_format,
        ))),
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
        EngineCommand::Down(args) => Some(
            lifecycle::run_down_command(
                args,
                cli.opts.config.as_deref(),
                cli.opts.store.as_deref(),
                cli.opts.output_format,
            )
            .await,
        ),
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
        EngineCommand::Down(_) => Some(Err(emit_missing_provider(
            "down",
            "contract:store@1",
            "pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm",
            cli.opts.output_format,
        ))),
        EngineCommand::State(args) => dispatch_state_command(args, cli).await,
        EngineCommand::Ui(args) => dispatch_ui_command(args, cli, ui).await,
        EngineCommand::Agent(args) => dispatch_agent_command(args, cli).await,
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
        EngineCommand::Mcp(args) => Some(agent::run_agent_mcp(args, &cli.opts).await),
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn")))]
        EngineCommand::Mcp(_) => Some(Err(emit_missing_provider(
            "mcp",
            "contract:agent_runtime@1",
            "pkg-agents, pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm, pkg-turn",
            cli.opts.output_format,
        ))),
        EngineCommand::Serve { command: Some(sub), .. } => match sub.as_ref() {
            ServeSubcommand::State(args) => dispatch_state_command(args, cli).await,
            ServeSubcommand::Ui(args) => dispatch_ui_command(args, cli, ui).await,
            ServeSubcommand::Agent(args) => dispatch_agent_command(args, cli).await,
        },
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
        #[cfg(feature = "pkg-automations")]
        EngineCommand::Automation(args) => {
            Some(crate::builtins::run_automation_cli_command(args, &cli.opts).await)
        }
        #[cfg(not(feature = "pkg-automations"))]
        EngineCommand::Automation(_) => Some(Err(emit_missing_provider(
            "automation",
            "protocol:automations@1",
            "pkg-automations",
            cli.opts.output_format,
        ))),
        EngineCommand::Status(args) => Some(
            lifecycle::run_unified_status_command(
                args,
                cli.opts.config.as_deref(),
                cli.opts.store.as_deref(),
                cli.opts.output_format,
                ui,
            )
            .await,
        ),
        EngineCommand::Version(args) => Some(version::run_version_command(
            args,
            cli.opts.config.as_deref(),
            cli.opts.output_format,
            ui.is_some(),
        )),
        EngineCommand::Doctor(args) => Some(exit_code_to_result(
            "doctor",
            doctor::run_doctor_command_exit(
                args,
                cli.opts.config.as_deref(),
                cli.opts.store.as_deref(),
                cli.opts.output_format,
                ui,
            )
            .await,
        )),
        EngineCommand::Map(args) => Some(exit_code_to_result(
            "map",
            verify::run_map_command_exit(args, cli.opts.output_format).await,
        )),
        EngineCommand::Test(args) => Some(exit_code_to_result(
            "test",
            verify::run_test_command_exit(args, cli.opts.config.as_deref(), cli.opts.output_format)
                .await,
        )),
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
                        let _ = style::print_json(&e.body);
                    } else {
                        let code = u8::try_from(e.exit_code.clamp(1, 255)).unwrap_or(1);
                        style::emit_error(&format!("[{}] {}", e.code, e.message), code);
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
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
        EngineCommand::Upgrade(args) => Some(
            upgrade::run_upgrade_args(
                args,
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
        _ => None,
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
async fn dispatch_state_command(args: &ServeStateArgs, cli: &AgentCli) -> Option<Result<(), String>> {
    if args.service {
        return Some(lifecycle::run_serve_state_service(args, &cli.opts));
    }
    if let Some(ref st_sub) = args.state.command {
        return Some(
            crate::state_migrate::run_state_subcommand(st_sub, &args.state, &cli.opts).await,
        );
    }
    Some(crate::store_server::run_store_server_with_opts(args.state.as_cli_opts(&cli.opts)).await)
}

#[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
async fn dispatch_state_command(
    _args: &DisabledCommandArgs,
    cli: &AgentCli,
) -> Option<Result<(), String>> {
    Some(Err(emit_missing_provider(
        "state",
        "contract:store@1",
        "pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm",
        cli.opts.output_format,
    )))
}

async fn dispatch_ui_command(
    args: &ServeUiArgs,
    cli: &AgentCli,
    ui: Option<&dyn crate::UiBackend>,
) -> Option<Result<(), String>> {
    if args.service {
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
        return Some(lifecycle::run_serve_ui_service(args, &cli.opts));
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http")))]
        return Some(Err(emit_missing_provider(
            "ui --service",
            "contract:store@1",
            "pkg-store, pkg-store-http",
            cli.opts.output_format,
        )));
    }
    let ui_args = match args.to_ui_cli_args() {
        Ok(a) => a,
        Err(e) => return Some(Err(e)),
    };
    dispatch_ui_cli_args(&ui_args, cli, ui).await
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
async fn dispatch_agent_command(args: &ServeAgentArgs, cli: &AgentCli) -> Option<Result<(), String>> {
    if args.service {
        if args.agent.command.is_some() {
            return Some(Err(
                "`--service` cannot be combined with an `imp agent` subcommand".into(),
            ));
        }
        return Some(lifecycle::run_serve_agent_service(args, &cli.opts, cli.role.as_deref()));
    }
    if let Some(ref sub) = args.agent.command {
        return Some(agent::run_agent_subcommand(sub, &args.agent, &cli.opts).await);
    }
    Some(crate::agent_cli::run_agent_cli(args.agent.as_cli_opts(&cli.opts, cli.role.as_deref())).await)
}

#[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn")))]
async fn dispatch_agent_command(
    _args: &DisabledCommandArgs,
    cli: &AgentCli,
) -> Option<Result<(), String>> {
    Some(Err(emit_missing_provider(
        "agent",
        "contract:agent_runtime@1",
        "pkg-agents, pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm, pkg-turn",
        cli.opts.output_format,
    )))
}

async fn dispatch_ui_cli_args(
    ui_args: &UiCliArgs,
    cli: &AgentCli,
    ui: Option<&dyn crate::UiBackend>,
) -> Option<Result<(), String>> {
    match ui_args.command.as_ref() {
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
                            let _ = style::print_json(&e.body);
                        } else {
                            let code = u8::try_from(e.exit_code.clamp(1, 255)).unwrap_or(1);
                            style::emit_error(&format!("[{}] {}", e.code, e.message), code);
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
                    "root --state / --states cannot be combined with static imp ui; use --endpoint <ID=URL>"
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
    }
}

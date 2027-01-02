//! Unified lifecycle CLI commands: `imp down`, `imp up` setup/service/Tailscale orchestration,
//! `imp status [--check] [--strict]`, and `imp {state,ui,agent} [--service]`.

use super::{pkg, style, OutputFormat};
#[cfg(not(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents",
    feature = "pkg-turn",
)))]
use super::DisabledCommandArgs;
use crate::pkg::{list_packages, PkgPaths};
use crate::widgets::UiCliArgs;
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::fmt;
use std::path::{Path, PathBuf};

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
use super::setup::{
    resolve_devices_db_path, resolve_service_unit_path_for_role, setup_service_for_role,
    setup_service_status_for_role, setup_tailscale_status, ServiceOpts, ServiceReport,
    ServiceRole, SetupEnv, TailscaleOpts, DEFAULT_HTTPS_PORT,
};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
use std::time::Duration;

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
use super::setup::{
    has_service_manager, print_service_report, run_setup_args, run_setup_command, setup_service,
    setup_service_restart, setup_service_stop_for_role, setup_service_uninstall_for_role,
    setup_tailscale_off_async, unit_configured_port, unit_matches_state_dir,
    ServiceStopReport, ServiceUninstallReport, SetupArgs, SetupCommand, TailscaleOffReport,
};
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
use crate::supervise::{
    format_local_browser_url, inspect_cli_slot_drift, list_quarantined_slots,
    remove_stale_supervise_socket, send_supervise_request, LeadAgentState, ManagedProcSnapshot,
    SuperviseLayout, SuperviseRequest, SuperviseRunner, UpArgs, UpForegroundOpts, UpReadyBannerCtx,
    UpReadyPairMode, UpReplMode, ENV_SUPERVISE_DETACHED,
};
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
use serde::Serialize;

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
const IPC_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
const DOWN_WAIT_TIMEOUT: Duration = Duration::from_secs(12);
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
const DOWN_POLL_INTERVAL: Duration = Duration::from_millis(50);
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
const TAILSCALE_STATUS_TIMEOUT: Duration = Duration::from_secs(2);

// ---------------------------------------------------------------------------
// `imp {state,ui,agent}` (and hidden 1-release `imp serve {state,ui,agent}` shim)
// ---------------------------------------------------------------------------

/// Standalone triad service subcommands under the hidden `imp serve` compatibility shim.
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum ServeSubcommand {
    /// Run the standalone State server or seed/mirror/migrate/backup/scope state.
    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    State(Box<ServeStateArgs>),
    /// Run the standalone State server (needs state).
    #[cfg(not(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    )))]
    State(DisabledCommandArgs),
    /// Run the standalone web UI server (embedded `--state <PATH>` or static `--endpoint <ID=URL>`).
    Ui(Box<ServeUiArgs>),
    /// Run a standalone outbound-only agent peer against State servers.
    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
        feature = "pkg-agents",
        feature = "pkg-turn",
    ))]
    Agent(Box<ServeAgentArgs>),
    /// Run a standalone outbound-only agent peer (needs agent_runtime).
    #[cfg(not(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
        feature = "pkg-agents",
        feature = "pkg-turn",
    )))]
    Agent(DisabledCommandArgs),
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct ServeStateArgs {
    #[command(flatten)]
    pub state: super::StateArgs,
    /// Install/update and start a dedicated OS user background service (`impromptu-state`).
    #[arg(long)]
    pub service: bool,
    /// Preview the service unit/plist and commands without modifying the host.
    #[arg(long = "dry-run", requires = "service")]
    pub dry_run: bool,
}

#[derive(Args, Clone, Default, PartialEq, Eq)]
pub struct ServeUiArgs {
    #[command(flatten)]
    pub ui: UiCliArgs,
    /// Repeatable discoverable State endpoint (`<id>=<url>`) for static-only UI hosting.
    #[arg(long = "endpoint", value_name = "ID=URL")]
    pub endpoint: Vec<String>,
    /// Install/update and start a dedicated OS user background service (`impromptu-ui`).
    #[arg(long)]
    pub service: bool,
    /// Preview the service unit/plist and commands without modifying the host.
    #[arg(long = "dry-run", requires = "service")]
    pub dry_run: bool,
}

impl fmt::Debug for ServeUiArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted: Vec<String> = self
            .endpoint
            .iter()
            .map(|raw| match raw.split_once('=') {
                Some((id, url)) if !id.contains("://") && !id.contains('/') => {
                    format!("{id}={}", crate::ui_static::redact_store_uri(url))
                }
                _ => crate::ui_static::redact_store_uri(raw),
            })
            .collect();
        f.debug_struct("ServeUiArgs")
            .field("ui", &self.ui)
            .field("endpoint", &redacted)
            .field("service", &self.service)
            .field("dry_run", &self.dry_run)
            .finish()
    }
}

impl ServeUiArgs {
    /// Returns `true` when static-only UI hosting is requested (via `--endpoint` or static flags).
    pub fn is_static_mode(&self) -> bool {
        self.ui.command.is_none() && (self.ui.has_static_flags() || !self.endpoint.is_empty())
    }

    /// Converts into [`UiCliArgs`], merging validated `--endpoint <ID=URL>` entries into the
    /// static-host endpoint list while rejecting mixed embedded `--state <PATH>` + `--endpoint`.
    pub fn to_ui_cli_args(&self) -> Result<UiCliArgs, String> {
        let mut out = self.ui.clone();
        if self.endpoint.is_empty() {
            return Ok(out);
        }
        if self.ui.command.is_some() {
            return Err("static `--endpoint` cannot be combined with ui subcommands".into());
        }
        if self.ui.legacy_store_path().is_some()
            || self.ui.store.iter().any(|s| {
                let t = s.trim();
                !t.contains('=')
                    || t.starts_with('/')
                    || t.starts_with("./")
                    || t.starts_with("../")
                    || t.starts_with("~/")
            })
        {
            return Err(
                "--state <PATH> cannot be combined with --endpoint <ID=URL> on static `imp ui`"
                    .into(),
            );
        }
        for raw in &self.endpoint {
            let trimmed = raw.trim();
            let valid_shape = trimmed
                .split_once('=')
                .is_some_and(|(id, url)| {
                    !id.is_empty()
                        && !id.contains("://")
                        && !id.contains('/')
                        && !url.trim().is_empty()
                });
            if !valid_shape {
                return Err("invalid --endpoint value: expected <ID=URL>".into());
            }
            out.store.push(raw.clone());
        }
        Ok(out)
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents",
    feature = "pkg-turn",
))]
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct ServeAgentArgs {
    #[command(flatten)]
    pub agent: super::AgentArgs,
    /// Install/update and start a dedicated OS user background service (`impromptu-agent`).
    #[arg(long)]
    pub service: bool,
    /// Preview the service unit/plist and commands without modifying the host.
    #[arg(long = "dry-run", requires = "service")]
    pub dry_run: bool,
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
fn push_opt_str(argv: &mut Vec<String>, flag: &str, val: Option<&str>) {
    if let Some(v) = val {
        argv.push(flag.to_string());
        argv.push(v.to_string());
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
fn absolutize_clean(env: &SetupEnv, path: &Path) -> PathBuf {
    env.absolutize(path)
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect()
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
fn push_opt_path(
    env: &SetupEnv,
    argv: &mut Vec<String>,
    flag: &str,
    val: Option<&Path>,
) -> Result<(), String> {
    if let Some(p) = val {
        let abs = absolutize_clean(env, p);
        let s = super::setup::path_to_utf8(&abs, flag)?;
        argv.push(flag.to_string());
        argv.push(s.to_string());
    }
    Ok(())
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
fn emit_serve_service_report(
    role: ServiceRole,
    report: &ServiceReport,
    as_json: bool,
) -> Result<(), String> {
    if as_json {
        return style::print_json(report);
    }
    let t = style::Theme::stdout();
    if report.dry_run {
        if t.is_human() {
            let badge = t.warn("dry-run");
            let rows = [
                ("Service", t.code(&report.service_name)),
                ("Manager", t.dim(report.manager)),
                ("Unit", t.accent(&report.unit_path.display().to_string())),
                ("Target", t.dim(&report.listen_url)),
            ];
            println!("{}", t.card(&format!("imp {}", role.as_str()), Some(&badge), &rows));
            for c in &report.commands {
                println!("{}", t.step_line(&format!("would run: {c}")));
            }
            print!("\n{}", report.unit_content);
        } else {
            println!(
                "[dry-run] service {} ({}): {}",
                report.service_name,
                report.manager,
                report.unit_path.display()
            );
            println!("[dry-run] target: {}", report.listen_url);
            for c in &report.commands {
                println!("[dry-run] would run: {c}");
            }
            print!("\n{}", report.unit_content);
        }
    } else {
        let state = if report.unit_changed { "installed/updated" } else { "already up-to-date" };
        println!(
            "{}",
            t.ok_line(&format!(
                "service {} ({}, {state}): {}",
                t.code(&report.service_name),
                report.manager,
                t.accent(&report.unit_path.display().to_string())
            ))
        );
    }
    Ok(())
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
pub fn run_serve_state_service(
    args: &ServeStateArgs,
    opts: &super::EngineOpts,
) -> Result<(), String> {
    let st = &args.state;
    if st.command.is_some() {
        return Err("`--service` cannot be combined with an `imp state` subcommand".into());
    }
    if st.http.is_none() && st.listen.is_none() {
        return Err(
            "`imp state --service` requires `--http <ADDR>` or `--listen <SOCK>` (stdio cannot run as a background service)"
                .into(),
        );
    }
    // Validate argv-secret rules, env-var names, and flag conflicts before resolving paths
    // or rendering any service unit.
    crate::store_server::validate_store_cli_flags(&st.as_cli_opts(opts))?;
    let env = SetupEnv::from_process()?;
    let cfg_file = super::setup::resolve_config_file(&env, opts.config.as_deref())?;
    let mut argv = vec!["state".to_string()];
    push_opt_path(&env, &mut argv, "--config", Some(&cfg_file))?;
    // Emit `--state` only when explicitly passed so `[store]` in `config.toml` (e.g. Postgres
    // or a plugin backend) and `--backend` / `--database-url*` are never silently overridden
    // to local SQLite by `infer_http_backend_kind`.
    if let Some(explicit_store) = opts.store.as_deref() {
        let hints = super::setup::read_existing_hints(&cfg_file)?;
        let store_file =
            super::setup::resolve_store_file(&env, Some(explicit_store), hints.as_ref())?;
        push_opt_path(&env, &mut argv, "--state", Some(&store_file))?;
    }
    push_opt_str(&mut argv, "--principal", opts.principal.as_deref());
    push_opt_path(&env, &mut argv, "--listen", st.listen.as_deref())?;
    push_opt_str(&mut argv, "--http", st.http.as_deref());
    push_opt_str(&mut argv, "--backend", st.backend.as_deref());
    push_opt_str(&mut argv, "--database-url", st.database_url.as_deref());
    push_opt_path(&env, &mut argv, "--database-url-file", st.database_url_file.as_deref())?;
    push_opt_str(&mut argv, "--scope", st.scope.as_deref());
    push_opt_str(&mut argv, "--auth-token-env", st.auth_token_env.as_deref());
    push_opt_path(&env, &mut argv, "--auth-config", st.auth_config.as_deref())?;
    for origin in &st.cors_origins {
        push_opt_str(&mut argv, "--cors-origin", Some(origin));
    }
    let listen_label = if let Some(ref addr) = st.http {
        format!("http://{addr}")
    } else if let Some(ref sock) = st.listen {
        format!("unix://{}", absolutize_clean(&env, sock).display())
    } else {
        "state".to_string()
    };
    let report = setup_service_for_role(
        &env,
        ServiceRole::State,
        &ServiceOpts {
            config: opts.config.clone(),
            store: opts.store.clone(),
            port: None,
            imp_bin: None,
            dry_run: args.dry_run,
        },
        &argv,
        listen_label,
    )?;
    emit_serve_service_report(
        ServiceRole::State,
        &report,
        opts.output_format == OutputFormat::Json,
    )
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
pub fn run_serve_ui_service(args: &ServeUiArgs, opts: &super::EngineOpts) -> Result<(), String> {
    let ui = &args.ui;
    if ui.command.is_some() {
        return Err("`--service` cannot be combined with an `imp ui` subcommand".into());
    }
    if let Some(ref var) = ui.auth_token_env {
        let _ = super::validate_cli_env_var_name("--auth-token-env", var)?;
    }
    let resolved_ui = args.to_ui_cli_args()?;
    let env = SetupEnv::from_process()?;
    let cfg_file = super::setup::resolve_config_file(&env, opts.config.as_deref())?;
    let mut argv = vec!["ui".to_string()];
    push_opt_path(&env, &mut argv, "--config", Some(&cfg_file))?;
    let mut embedded_store_src: Option<PathBuf> = None;
    if args.is_static_mode() {
        if opts.store.is_some() || !opts.stores.is_empty() {
            return Err(
                "root --state / --states cannot be combined with static `imp ui`; use `--endpoint <ID=URL>`"
                    .into(),
            );
        }
        let _ = crate::ui_static::resolve_static_ui_plan(
            &resolved_ui,
            opts.output_format,
            opts.fork.is_some(),
        )?;
        push_opt_str(&mut argv, "--listen", ui.listen.as_deref());
        if ui.allow_remote {
            argv.push("--allow-remote".into());
        }
        for s in &ui.store {
            push_opt_str(&mut argv, "--endpoint", Some(s));
        }
        for ep in &args.endpoint {
            push_opt_str(&mut argv, "--endpoint", Some(ep));
        }
        push_opt_str(&mut argv, "--default-state", ui.default_store.as_deref());
        push_opt_path(&env, &mut argv, "--ui-dir", ui.ui_dir.as_deref())?;
        if ui.same_origin_proxy {
            argv.push("--same-origin-proxy".into());
        }
        for origin in &ui.cors_origin {
            push_opt_str(&mut argv, "--cors-origin", Some(origin));
        }
        push_opt_path(&env, &mut argv, "--ui-config", ui.ui_config.as_deref())?;
        for cidr in &ui.trusted_proxy {
            push_opt_str(&mut argv, "--trusted-proxy", Some(cidr));
        }
    } else {
        if ui.port == 0 {
            return Err("`imp ui --service` requires a non-zero `--port`".into());
        }
        let hints = super::setup::read_existing_hints(&cfg_file)?;
        let store_src = opts.store.as_deref().or_else(|| ui.legacy_store_path());
        embedded_store_src = store_src.map(Path::to_path_buf);
        let store_file = super::setup::resolve_store_file(&env, store_src, hints.as_ref())?;
        push_opt_path(&env, &mut argv, "--state", Some(&store_file))?;
        push_opt_str(&mut argv, "--bind", Some(&ui.bind));
        argv.push("--port".into());
        argv.push(ui.port.to_string());
        if ui.allow_remote {
            argv.push("--allow-remote".into());
        }
        if ui.no_auth {
            argv.push("--no-auth".into());
        }
        push_opt_str(&mut argv, "--auth-token-env", ui.auth_token_env.as_deref().map(str::trim));
        if ui.hot_reload {
            argv.push("--hot-reload".into());
        }
        if ui.no_hot_reload {
            argv.push("--no-hot-reload".into());
        }
    }
    let listen_label = if let Some(ref addr) = ui.listen {
        format!("http://{addr}")
    } else {
        format!("http://{}:{}", ui.bind, ui.port)
    };
    let report = setup_service_for_role(
        &env,
        ServiceRole::Ui,
        &ServiceOpts {
            config: opts.config.clone(),
            store: embedded_store_src,
            port: (!args.is_static_mode() && ui.port > 0).then_some(ui.port),
            imp_bin: None,
            dry_run: args.dry_run,
        },
        &argv,
        listen_label,
    )?;
    emit_serve_service_report(
        ServiceRole::Ui,
        &report,
        opts.output_format == OutputFormat::Json,
    )
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-agents",
    feature = "pkg-turn",
))]
pub fn run_serve_agent_service(
    args: &ServeAgentArgs,
    opts: &super::EngineOpts,
    global_role: Option<&str>,
) -> Result<(), String> {
    let ag = &args.agent;
    if ag.once {
        return Err("`imp agent --service` cannot be combined with `--once`".into());
    }
    if ag.store_url.is_none() && ag.store_url_file.is_none() && ag.stores_config.is_none() {
        return Err(
            "`imp agent --service` requires `--state-url`, `--state-url-file`, or `--states-config`"
                .into(),
        );
    }
    crate::agent_cli::validate_agent_cli_flags(&ag.as_cli_opts(opts, global_role))?;
    let env = SetupEnv::from_process()?;
    let cfg_file = super::setup::resolve_config_file(&env, opts.config.as_deref())?;
    let mut argv = vec!["agent".to_string()];
    push_opt_path(&env, &mut argv, "--config", Some(&cfg_file))?;
    push_opt_str(&mut argv, "--state-url", ag.store_url.as_deref());
    push_opt_path(&env, &mut argv, "--state-url-file", ag.store_url_file.as_deref())?;
    push_opt_path(&env, &mut argv, "--state-password-file", ag.store_password_file.as_deref())?;
    push_opt_str(&mut argv, "--state-token-env", ag.store_token_env.as_deref());
    push_opt_str(&mut argv, "--state-uid", ag.store_uid.as_deref());
    for s in &ag.secondary_stores {
        push_opt_str(&mut argv, "--secondary-state", Some(s));
    }
    for s in &ag.secondary_token_envs {
        push_opt_str(&mut argv, "--secondary-token-env", Some(s));
    }
    push_opt_path(&env, &mut argv, "--states-config", ag.stores_config.as_deref())?;
    push_opt_str(&mut argv, "--name", ag.name.as_deref());
    push_opt_str(&mut argv, "--role", ag.role.as_deref().or(global_role));
    if ag.allow_insecure_http {
        argv.push("--allow-insecure-http".into());
    }
    if ag.allow_insecure_tls {
        argv.push("--allow-insecure-tls".into());
    }
    if ag.keep_alive {
        argv.push("--keep-alive".into());
    }
    let target_label = ag
        .store_url
        .as_deref()
        .map(crate::ui_static::redact_store_uri)
        .or_else(|| ag.stores_config.as_ref().map(|p| absolutize_clean(&env, p).display().to_string()))
        .or_else(|| ag.store_url_file.as_ref().map(|p| absolutize_clean(&env, p).display().to_string()))
        .unwrap_or_else(|| "outbound".to_string());
    let report = setup_service_for_role(
        &env,
        ServiceRole::Agent,
        &ServiceOpts {
            config: opts.config.clone(),
            store: None,
            port: None,
            imp_bin: None,
            dry_run: args.dry_run,
        },
        &argv,
        target_label,
    )?;
    emit_serve_service_report(
        ServiceRole::Agent,
        &report,
        opts.output_format == OutputFormat::Json,
    )
}

// ---------------------------------------------------------------------------
// `imp up` (orchestrating `--setup`, `--service`, `--tailscale`, `--pair`)
// ---------------------------------------------------------------------------

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn validate_nonzero_port(port: Option<u16>, flag: &str) -> Result<Option<u16>, String> {
    match port {
        Some(0) => Err(format!("`imp up {flag}` requires a non-zero `--port`")),
        other => Ok(other),
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AutoUpEnvFlags {
    no_tailscale: bool,
    no_setup: bool,
    in_ci: bool,
    in_test: bool,
    is_tty: bool,
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
impl AutoUpEnvFlags {
    fn from_process() -> Self {
        use std::io::IsTerminal;
        let truthy = |key: &str| {
            std::env::var(key).ok().is_some_and(|v| {
                matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
            })
        };
        let non_empty = |key: &str| std::env::var_os(key).is_some_and(|v| !v.is_empty());
        Self {
            no_tailscale: truthy("IMP_NO_TAILSCALE"),
            no_setup: truthy("IMP_NO_SETUP"),
            in_ci: truthy("CI"),
            in_test: crate::runtime::is_die_with_parent_enabled()
                || non_empty("TEST_TMPDIR")
                || non_empty("CARGO_MANIFEST_DIR")
                || non_empty("NEXTEST"),
            is_tty: std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        }
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn should_bootstrap_starter_config(
    args: &UpArgs,
    cfg_exists: bool,
    env_flags: &AutoUpEnvFlags,
) -> bool {
    !cfg_exists
        && !args.dry_run
        && !args.supervised
        && !args.no_setup
        && !env_flags.no_setup
        && args.data_dir.is_none()
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn should_run_interactive_provider_setup(
    args: &UpArgs,
    fmt: OutputFormat,
    is_first_run: bool,
    env_flags: &AutoUpEnvFlags,
) -> bool {
    is_first_run
        && !args.detach
        && !args.service
        && !args.supervised
        && !args.pair
        && !args.non_interactive
        && !args.no_setup
        && !args.dry_run
        && !args.init_only
        && args.data_dir.is_none()
        && fmt == OutputFormat::Text
        && env_flags.is_tty
        && !env_flags.no_setup
        && !env_flags.in_ci
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn should_auto_enable_tailscale(
    args: &UpArgs,
    layout_port: u16,
    env_flags: &AutoUpEnvFlags,
) -> bool {
    !args.tailscale
        && !args.no_tailscale
        && !args.localhost_only
        && !args.dry_run
        && !args.init_only
        && !args.supervised
        && args.data_dir.is_none()
        && layout_port != 0
        && !env_flags.no_tailscale
        && !env_flags.in_ci
        && !env_flags.in_test
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn is_detached_supervisor_child() -> bool {
    std::env::var_os(ENV_SUPERVISE_DETACHED).is_some()
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn should_restart_existing(args: &UpArgs, is_detached_child: bool) -> bool {
    !args.dry_run && !args.init_only && !args.supervised && !is_detached_child
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn setup_env_with_ui(ui: Option<&dyn crate::UiBackend>) -> Result<SetupEnv, String> {
    let mut env = SetupEnv::from_process()?;
    env.has_env_ui_token |= ui.is_some_and(crate::UiBackend::has_env_auth_token);
    Ok(env)
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn print_tailscale_enabled_summary(
    rep: &super::setup_tailscale::TailscaleReport,
    fmt: OutputFormat,
) {
    if fmt != OutputFormat::Text {
        return;
    }
    let t = style::Theme::stdout();
    let verb = if rep.already_configured { "active" } else { "enabled" };
    let msg = format!("Tailscale HTTPS {verb}: {} -> {}", rep.https_url, rep.target_url);
    if t.is_human() {
        println!("{}", t.ok_line(&msg));
    } else {
        println!("[imp-setup] {msg}");
    }
    if !rep.updated_keys.is_empty() {
        println!(
            "[imp-setup] Updated {} (0600): {}",
            rep.config_path.display(),
            rep.updated_keys.join(", ")
        );
    }
    if let Some(ref notice) = rep.ct_notice {
        println!("[imp-setup] {notice}");
    }
    if let Some(ref warn) = rep.warning {
        let te = style::Theme::stderr();
        if te.is_human() {
            eprintln!("{}", te.warn_line(warn));
        } else {
            eprintln!("[imp-setup] warning: {warn}");
        }
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn maybe_auto_enable_tailscale(
    env: &SetupEnv,
    cfg: Option<&Path>,
    store: Option<&Path>,
    port: u16,
    https_port: u16,
    fmt: OutputFormat,
) -> bool {
    if !super::setup_tailscale::probe_tailscale_running(env, TAILSCALE_STATUS_TIMEOUT).await {
        return false;
    }
    let mut config_changed = false;
    match super::setup_tailscale::setup_tailscale_auto_async(
        env,
        &TailscaleOpts {
            config: cfg.map(Path::to_path_buf),
            store: store.map(Path::to_path_buf),
            port: Some(port),
            https_port,
            pair: false,
            force: false,
            dry_run: false,
            ..Default::default()
        },
        &mut config_changed,
    )
    .await
    {
        Ok(rep) => {
            print_tailscale_enabled_summary(&rep, fmt);
            true
        }
        Err(err) => {
            if fmt == OutputFormat::Text {
                let msg = format!(
                    "Skipped automatic Tailscale HTTPS ({err}); continuing on localhost (pass --no-tailscale to skip)."
                );
                let te = style::Theme::stderr();
                if te.is_human() {
                    eprintln!("{}", te.warn_line(&msg));
                } else {
                    eprintln!("[imp-setup] warning: {msg}");
                }
            }
            config_changed
        }
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn maybe_prepare_first_run_and_tailscale(
    args: &UpArgs,
    layout: &SuperviseLayout,
    cfg: Option<&Path>,
    store: Option<&Path>,
    https_port: u16,
    fmt: OutputFormat,
    ui: Option<&dyn crate::UiBackend>,
) -> Result<(bool, bool), String> {
    let env_flags = AutoUpEnvFlags::from_process();
    let cfg_exists = layout.config_path.is_some();
    let default_cfg = layout.config_dir.join("config.toml");
    let cfg_path = layout.config_path.as_deref().unwrap_or(&default_cfg);
    let is_first_run = !cfg_exists
        || (!layout.store_path.exists()
            && !super::setup_wizard::has_any_configured_provider(cfg_path));
    let want_bootstrap = should_bootstrap_starter_config(args, cfg_exists, &env_flags);
    let want_migrate_bind = cfg_exists
        && !args.dry_run
        && !args.localhost_only
        && !args.no_setup
        && !env_flags.no_setup;
    let want_walkthrough =
        should_run_interactive_provider_setup(args, fmt, is_first_run, &env_flags);
    let want_auto_ts = should_auto_enable_tailscale(args, layout.ui_port, &env_flags);
    if !want_bootstrap && !want_migrate_bind && !want_walkthrough && !want_auto_ts {
        return Ok((false, false));
    }

    let mut changed = false;
    if want_migrate_bind && super::setup::migrate_legacy_starter_loopback_bind(cfg_path)? {
        changed = true;
        if fmt == OutputFormat::Text {
            println!(
                "[imp-setup] Removed legacy starter [ui].bind = \"127.0.0.1\" in {} so imp up allows device-auth-gated LAN & Tailscale access (set bind = \"127.0.0.1\" or pass --localhost-only to stay local).",
                cfg_path.display()
            );
        }
    }
    if !want_bootstrap && !want_walkthrough && !want_auto_ts {
        return Ok((changed, false));
    }

    let env = setup_env_with_ui(ui)?;
    let mut active_cfg_path = cfg_path.to_path_buf();
    let mut active_state_dir = layout.state_dir.clone();

    if want_bootstrap {
        let init = super::setup::setup_init(
            &env,
            &super::setup::InitOpts {
                config: cfg.map(Path::to_path_buf),
                store: store.map(Path::to_path_buf),
                port: args.port.filter(|&p| p > 0),
                dry_run: false,
            },
        )?;
        active_cfg_path = init.config_path;
        active_state_dir = init.state_dir;
        if init.config_created {
            changed = true;
            if fmt == OutputFormat::Text {
                println!(
                    "[imp-setup] Initialized config (0600, device_auth = true): {}",
                    active_cfg_path.display()
                );
            }
        }
    }

    if want_walkthrough && active_cfg_path.is_file() {
        changed |= super::setup_wizard::run_provider_walkthrough_interactive(
            &env,
            &active_cfg_path,
            &active_state_dir,
        )
        .await?;
    }

    if want_auto_ts
        && maybe_auto_enable_tailscale(&env, cfg, store, layout.ui_port, https_port, fmt).await
    {
        changed = true;
    }

    Ok((changed, want_auto_ts))
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
pub async fn run_up_command(
    args: &UpArgs,
    cli: &super::AgentCli,
    ui: Option<&dyn crate::UiBackend>,
) -> Result<(), String> {
    let mut normalized_args;
    let args = if args.target == Some(crate::supervise::UpTarget::Tailscale) && !args.tailscale {
        normalized_args = args.clone();
        normalized_args.tailscale = true;
        &normalized_args
    } else {
        args
    };
    let cfg = cli.opts.config.as_deref();
    let store = cli.opts.store.as_deref();
    let principal = cli.opts.principal.as_deref();
    let fmt = cli.opts.output_format;
    let as_json = fmt == OutputFormat::Json;

    if args.setup {
        let port = validate_nonzero_port(args.port, "--setup")?;
        let setup_args = SetupArgs {
            command: None,
            port,
            url: args.url.clone(),
            non_interactive: args.non_interactive,
            no_wait: args.non_interactive,
            qr: false,
            dry_run: args.dry_run,
        };
        return run_setup_args(&setup_args, cfg, store, principal, fmt, ui).await;
    }

    if args.init_only && !args.tailscale && !args.pair {
        let port = validate_nonzero_port(args.port, "--init-only")?;
        return run_setup_command(
            &SetupCommand::Init { port, dry_run: args.dry_run },
            cfg,
            store,
            principal,
            fmt,
            ui,
        )
        .await;
    }

    let https_port = args.https_port.unwrap_or(DEFAULT_HTTPS_PORT);
    let is_detached_child = is_detached_supervisor_child();
    let can_restart = should_restart_existing(args, is_detached_child);
    if args.service {
        if args.data_dir.is_some() {
            return Err(
                "`imp up --service` does not accept `--data-dir`; set `XDG_STATE_HOME` or `--state` to choose the service state directory"
                    .into(),
            );
        }
        let port = validate_nonzero_port(args.port, "--service")?;
        let env = setup_env_with_ui(ui)?;
        let mut restarted = false;
        if !args.dry_run {
            let init = super::setup::setup_init(
                &env,
                &super::setup::InitOpts {
                    config: cfg.map(Path::to_path_buf),
                    store: store.map(Path::to_path_buf),
                    port,
                    dry_run: true,
                },
            )?;
            if can_restart {
                restarted =
                    prepare_restart_for_service(&env, &init, cfg, store, port, fmt).await?;
            }
            if !args.tailscale {
                let env_flags = AutoUpEnvFlags::from_process();
                if should_auto_enable_tailscale(args, init.port, &env_flags) {
                    let _ = maybe_auto_enable_tailscale(
                        &env, cfg, store, init.port, https_port, fmt,
                    )
                    .await;
                }
            }
        }
        let svc_opts = ServiceOpts {
            config: cfg.map(Path::to_path_buf),
            store: store.map(Path::to_path_buf),
            port,
            imp_bin: None,
            dry_run: args.dry_run,
        };
        let svc = if can_restart {
            setup_service_restart(&env, &svc_opts)?
        } else {
            setup_service(&env, &svc_opts)?
        };
        if (args.tailscale || (args.pair && !args.dry_run)) && as_json {
            let mut out = json!({ "ok": true, "service": svc });
            let mut pair_base_url: Option<String> = None;
            let mut should_pair = args.pair && !args.dry_run;
            if args.tailscale {
                let ts = super::setup_tailscale::setup_tailscale_cli_async(
                    &env,
                    &TailscaleOpts {
                        config: cfg.map(Path::to_path_buf),
                        store: store.map(Path::to_path_buf),
                        port,
                        https_port,
                        pair: args.pair,
                        force: args.force,
                        dry_run: args.dry_run,
                        ..Default::default()
                    },
                    false,
                    false,
                )
                .await?;
                should_pair = args.pair && ts.cert_ready == Some(true);
                pair_base_url = Some(ts.https_url.clone());
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("tailscale".into(), serde_json::to_value(&ts).map_err(|e| e.to_string())?);
                }
            }
            if should_pair {
                let ui_backend = ui.ok_or_else(|| {
                    "UI backend is not attached; --pair requires a UiBackend".to_string()
                })?;
                let effective_principal = principal
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| impromptu_store::human_caller().principal);
                let pair_out = ui_backend.pair_create(crate::widgets::PairCreateRequest {
                    config_path: crate::runtime::resolve_config_path(cfg),
                    store_paths: super::pair::collect_store_paths(cfg, store),
                    principal: effective_principal,
                    scope: crate::widgets::PairScope::Owner,
                    ttl_secs: super::pair::DEFAULT_PAIR_TTL_SECS,
                    label: None,
                    base_url_override: pair_base_url,
                })?;
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("pairing".into(), serde_json::to_value(&pair_out).map_err(|e| e.to_string())?);
                }
            }
            return style::print_json(&out);
        }
        print_service_report(&svc, as_json, restarted)?;
        if args.tailscale {
            let mut ts_env = setup_env_with_ui(ui)?;
            ts_env.stdin_is_tty &= !args.non_interactive;
            let ts_opts = TailscaleOpts {
                config: cfg.map(Path::to_path_buf),
                store: store.map(Path::to_path_buf),
                port,
                https_port,
                pair: args.pair,
                force: args.force,
                dry_run: args.dry_run,
                ..Default::default()
            };
            super::setup_tailscale::run_tailscale_subcommand(
                &ts_env, &ts_opts, cfg, store, principal, as_json, ui,
            )
            .await?;
        } else if args.pair && !args.dry_run {
            run_up_pair(cfg, store, principal, fmt, args.non_interactive, ui).await?;
        }
        return Ok(());
    }

    if args.tailscale || args.pair {
        let port = if args.tailscale {
            validate_nonzero_port(args.port, "--tailscale")?
        } else {
            args.port
        };
        if args.tailscale {
            let ts_sub_opts = TailscaleOpts {
                config: cfg.map(Path::to_path_buf),
                store: store.map(Path::to_path_buf),
                port,
                https_port,
                pair: args.pair,
                force: args.force,
                dry_run: args.dry_run,
                ..Default::default()
            };
            let run_ts_sub = || async {
                let mut ts_env = setup_env_with_ui(ui)?;
                ts_env.stdin_is_tty &= !args.non_interactive;
                super::setup_tailscale::run_tailscale_subcommand(
                    &ts_env,
                    &ts_sub_opts,
                    cfg,
                    store,
                    principal,
                    as_json,
                    ui,
                )
                .await
            };
            if !args.dry_run && !args.init_only {
                let layout = SuperviseLayout::resolve(cfg, store, args.data_dir.as_deref(), port)?;
                let was_live = probe_supervisor_status(&layout.supervise_sock).await.is_some();
                if can_restart || !was_live {
                    let runner = SuperviseRunner::from_args(args, cfg, store, fmt)?;
                    let allow_non_loopback =
                        crate::supervise::validate_supervised_ui_bind(&runner.layout)?;
                    if can_restart {
                        precheck_ui_port_before_restart(&runner.layout).await?;
                    } else {
                        ensure_ui_port_available(
                            &runner.layout.ui_bind,
                            runner.layout.ui_port,
                            allow_non_loopback,
                        )
                        .await?;
                    }
                    // Harden `[ui]` auth and configure `tailscale serve` before stopping or
                    // spawning the triad so it boots with the hardened config (and non-auth
                    // Tailscale errors neither stop a live supervisor nor leave a stray triad).
                    let env = setup_env_with_ui(ui)?;
                    let ts_opts = TailscaleOpts {
                        config: cfg.map(Path::to_path_buf),
                        store: store.map(Path::to_path_buf),
                        port,
                        https_port,
                        pair: false,
                        force: args.force,
                        dry_run: false,
                        ..Default::default()
                    };
                    let show_progress = fmt == OutputFormat::Text;
                    let allow_interactive = !as_json && !args.non_interactive;
                    let ts_banner =
                        resolve_up_ready_pair_mode(args, fmt, style::is_agent(), is_detached_child)
                            .map(|mode| UpReadyBannerCtx {
                                ui,
                                cfg,
                                store,
                                principal,
                                mode,
                                allow_tailscale_probe: false,
                                interactive_repl: false,
                            });
                    let (pre_ts, retry_ready) = match super::setup_tailscale::setup_tailscale_cli_async(
                        &env,
                        &ts_opts,
                        show_progress,
                        allow_interactive,
                    )
                    .await
                    {
                        Ok(rep) => (rep, None),
                        Err(err)
                            if can_restart
                                && err.contains(
                                    super::setup_tailscale::LIVE_UNAUTH_GATE_MARKER,
                                ) =>
                        {
                            // Setup hardened config.toml and hit the fail-closed live-auth
                            // gate on the old UI; restart cleanly onto the hardened config
                            // and retry once.
                            let stopped =
                                prepare_restart_for_layout(&runner.layout, cfg, store, fmt).await?;
                            if !stopped {
                                return Err(err);
                            }
                            let ready = spawn_detached_for_up(
                                args,
                                cfg,
                                store,
                                fmt,
                                as_json,
                                ts_banner.filter(|_| args.pair),
                            )
                            .await?;
                            if args.pair {
                                return run_ts_sub().await;
                            }
                            (
                                super::setup_tailscale::setup_tailscale_cli_async(
                                    &env,
                                    &ts_opts,
                                    show_progress,
                                    allow_interactive,
                                )
                                .await?,
                                Some(ready),
                            )
                        }
                        Err(err) => return Err(err),
                    };
                    if retry_ready.is_none() {
                        if can_restart {
                            let _ =
                                prepare_restart_for_layout(&runner.layout, cfg, store, fmt).await?;
                        }
                        let _ =
                            spawn_detached_for_up(args, cfg, store, fmt, as_json, ts_banner).await?;
                    }
                    if args.pair {
                        return run_ts_sub().await;
                    }
                    if as_json {
                        return style::print_json(&pre_ts);
                    }
                    print_tailscale_enabled_summary(&pre_ts, fmt);
                    if let (Some(ready), Some(ctx)) = (retry_ready.as_ref(), ts_banner) {
                        let fresh_layout =
                            SuperviseLayout::resolve(cfg, store, args.data_dir.as_deref(), port)?;
                        let ui_url = ready["ui_url"].as_str().unwrap_or("");
                        let ui_bind = ready["ui_bind"]
                            .as_str()
                            .unwrap_or(&fresh_layout.ui_bind);
                        print_up_ready_access_banner(&fresh_layout, ui_url, ui_bind, ctx).await;
                    }
                    return Ok(());
                }
                // `--supervised` (or detached child) with a live supervisor: never stop or
                // self-kill; if setup hit the fail-closed running-auth gate, reload once and retry.
                match run_ts_sub().await {
                    Err(err) if err.contains(super::setup_tailscale::LIVE_UNAUTH_GATE_MARKER) => {
                        let reloaded = send_supervise_request(
                            &layout.supervise_sock,
                            &SuperviseRequest::Reload,
                        )
                        .await;
                        if reloaded.is_ok_and(|r| r.ok) {
                            return run_ts_sub().await;
                        }
                        return Err(err);
                    }
                    other => return other,
                }
            }
            return run_ts_sub().await;
        }
        let layout = SuperviseLayout::resolve(cfg, store, args.data_dir.as_deref(), port)?;
        let already_live = probe_supervisor_status(&layout.supervise_sock).await.is_some();
        if args.dry_run {
            let would_restart =
                already_live && !args.supervised && !args.init_only && !is_detached_child;
            if as_json {
                return style::print_json(&json!({
                    "ok": true,
                    "dry_run": true,
                    "already_running": already_live,
                    "would_restart": would_restart,
                    "would_pair": true,
                    "state_dir": layout.state_dir,
                    "ui_port": layout.ui_port,
                }));
            }
            let t = style::Theme::stdout();
            println!(
                "{} imp up --pair (already_running={already_live}, would_restart={would_restart}, port={})",
                t.warn("[dry-run]"),
                layout.ui_port
            );
            return Ok(());
        }
        if !args.init_only && (can_restart || !already_live) {
            let runner = SuperviseRunner::from_args(args, cfg, store, fmt)?;
            let allow_non_loopback =
                crate::supervise::validate_supervised_ui_bind(&runner.layout)?;
            if can_restart {
                let _ = prepare_restart_for_layout(&runner.layout, cfg, store, fmt).await?;
            } else {
                ensure_ui_port_available(
                    &runner.layout.ui_bind,
                    runner.layout.ui_port,
                    allow_non_loopback,
                )
                .await?;
            }
            let _ = maybe_prepare_first_run_and_tailscale(
                args, &runner.layout, cfg, store, https_port, fmt, ui,
            )
            .await?;
            let pair_banner =
                resolve_up_ready_pair_mode(args, fmt, style::is_agent(), is_detached_child).map(
                    |mode| UpReadyBannerCtx {
                        ui,
                        cfg,
                        store,
                        principal,
                        mode,
                        allow_tailscale_probe: false,
                        interactive_repl: false,
                    },
                );
            let _ = spawn_detached_for_up(args, cfg, store, fmt, as_json, pair_banner).await?;
        }
        return run_up_pair(cfg, store, principal, fmt, args.non_interactive || args.detach, ui)
            .await;
    }

    let mut runner = SuperviseRunner::from_args(args, cfg, store, fmt)?;
    let already_live = probe_supervisor_status(&runner.layout.supervise_sock).await.is_some();
    if args.dry_run {
        let would_restart =
            already_live && !args.supervised && !args.init_only && !is_detached_child;
        if as_json {
            return style::print_json(&json!({
                "ok": true,
                "dry_run": true,
                "already_running": already_live,
                "would_restart": would_restart,
                "detach": runner.detach,
                "supervised": runner.supervised,
                "state_dir": runner.layout.state_dir,
                "store_path": runner.layout.store_path,
                "supervise_sock": runner.layout.supervise_sock,
                "ui_bind": runner.layout.ui_bind,
                "ui_port": runner.layout.ui_port,
            }));
        }
        let t = style::Theme::stdout();
        println!(
            "{} imp up: {}:{} (state_dir={}, detach={}, already_running={already_live}, would_restart={would_restart})",
            t.warn("[dry-run]"),
            runner.layout.ui_bind,
            runner.layout.ui_port,
            runner.layout.state_dir.display(),
            runner.detach,
        );
        return Ok(());
    }
    if can_restart {
        let _ = prepare_restart_for_layout(&runner.layout, cfg, store, fmt).await?;
    } else if !already_live {
        let allow_non_loopback = crate::supervise::validate_supervised_ui_bind(&runner.layout)?;
        ensure_ui_port_available(&runner.layout.ui_bind, runner.layout.ui_port, allow_non_loopback)
            .await?;
    }
    let mut probed_tailscale = false;
    if can_restart || !already_live {
        let (changed, probed) = maybe_prepare_first_run_and_tailscale(
            args,
            &runner.layout,
            cfg,
            store,
            https_port,
            fmt,
            ui,
        )
        .await?;
        probed_tailscale = probed;
        if changed {
            let prev_bind = runner.layout.ui_bind.clone();
            let prev_port = runner.layout.ui_port;
            runner = SuperviseRunner::from_args(args, cfg, store, fmt)?;
            if runner.layout.ui_bind != prev_bind || runner.layout.ui_port != prev_port {
                let allow_non_loopback =
                    crate::supervise::validate_supervised_ui_bind(&runner.layout)?;
                ensure_ui_port_available(
                    &runner.layout.ui_bind,
                    runner.layout.ui_port,
                    allow_non_loopback,
                )
                .await?;
            }
        }
    }
    let env_flags = AutoUpEnvFlags::from_process();
    let is_agent = style::is_agent();
    let interactive_repl =
        should_run_up_repl(args, fmt, is_agent, is_detached_child, &env_flags);
    let ready_banner = resolve_up_ready_pair_mode(args, fmt, is_agent, is_detached_child)
        .map(|mode| UpReadyBannerCtx {
            ui,
            cfg,
            store,
            principal,
            mode,
            allow_tailscale_probe: should_probe_tailscale_for_ready_banner(
                args,
                &env_flags,
                probed_tailscale,
            ),
            interactive_repl,
        });
    runner
        .run_with_foreground_opts(UpForegroundOpts {
            banner: ready_banner,
            repl: if interactive_repl {
                UpReplMode::Stdio
            } else {
                UpReplMode::Disabled
            },
        })
        .await
}

/// Returns `true` only when foreground `imp up` should open the interactive
/// `imp>` command REPL (human text mode on a real interactive TTY, never in
/// detached/service/supervised/agent/non-interactive/CI/test runs).
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn should_run_up_repl(
    args: &UpArgs,
    fmt: OutputFormat,
    is_agent: bool,
    is_detached_child: bool,
    env_flags: &AutoUpEnvFlags,
) -> bool {
    fmt == OutputFormat::Text
        && !is_agent
        && !is_detached_child
        && !args.detach
        && !args.service
        && !args.supervised
        && !args.init_only
        && !args.dry_run
        && !args.non_interactive
        && !args.pair
        && !args.setup
        && env_flags.is_tty
        && !env_flags.in_ci
        && !env_flags.in_test
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn resolve_up_ready_pair_mode(
    args: &UpArgs,
    fmt: OutputFormat,
    is_agent: bool,
    is_detached_child: bool,
) -> Option<UpReadyPairMode> {
    if fmt != OutputFormat::Text
        || is_agent
        || args.dry_run
        || args.service
        || args.supervised
        || args.init_only
        || is_detached_child
    {
        return None;
    }
    if args.pair {
        return Some(UpReadyPairMode::LocalOnly);
    }
    if args.non_interactive {
        return Some(UpReadyPairMode::CompactOnly);
    }
    Some(UpReadyPairMode::AutoWhenUnpaired)
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn should_probe_tailscale_for_ready_banner(
    args: &UpArgs,
    env_flags: &AutoUpEnvFlags,
    already_probed: bool,
) -> bool {
    !already_probed
        && !args.tailscale
        && !args.no_tailscale
        && !args.localhost_only
        && !env_flags.no_tailscale
        && !env_flags.in_ci
        && !env_flags.in_test
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn count_active_paired_devices(
    devices: &[crate::widgets::PairedDeviceSummary],
    now_ms: i64,
) -> usize {
    devices
        .iter()
        .filter(|d| d.revoked_at_ms.is_none() && now_ms < d.refresh_expires_at_ms)
        .count()
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn build_up_pair_link(out: &crate::widgets::PairCreateOutput) -> String {
    if let Some(ref web) = out.web_pair_url {
        return web.clone();
    }
    let clean = out.base_url.trim_end_matches('/');
    if super::pair::classify_pair_url(&out.base_url)
        .is_some_and(|(_, kind)| kind == super::pair::PairHostKind::Lan)
    {
        return format!("{clean}/pair#code={}", out.qr_code);
    }
    format!("{clean}/pair")
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
enum UpReadyRemoteSection<'a> {
    Hidden,
    LocalOnlyHint,
    Paired {
        base_url: &'a str,
    },
    Offer {
        pair_link: &'a str,
        code: &'a str,
        expires_in: u64,
        qr: &'a super::pair::QrDisplay,
    },
    MintFailed {
        base_url: &'a str,
    },
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn render_up_ready_access_text(
    local_url: &str,
    local_no_pairing: bool,
    remote: &UpReadyRemoteSection<'_>,
    interactive_repl: bool,
    theme: style::Theme,
) -> String {
    let human = theme.is_human();
    let pad = if human { "  " } else { "" };
    let mut buf = if human { String::from("\n") } else { String::new() };
    let local_label = if local_no_pairing {
        "This computer (no pairing needed):"
    } else {
        "This computer:"
    };
    buf.push_str(&format!("{pad}{} {}\n", theme.bold(local_label), theme.code(local_url)));
    match remote {
        UpReadyRemoteSection::Hidden => {}
        UpReadyRemoteSection::LocalOnlyHint => {
            let hint = if interactive_repl {
                "local-only (run 'pair' or 'imp up --tailscale' to connect another device)"
            } else {
                "local-only (run 'imp up --tailscale' or 'imp pair' to connect another device)"
            };
            buf.push_str(&format!(
                "{pad}{} {}\n",
                theme.bold("Phone / other device:"),
                theme.dim(hint),
            ));
        }
        UpReadyRemoteSection::Paired { base_url } => {
            if interactive_repl {
                buf.push_str(&format!(
                    "{pad}{} {} {}\n",
                    theme.bold("Phone / other device:"),
                    theme.code(base_url),
                    theme.dim("— run 'pair' (or 'imp pair') to add a device"),
                ));
            } else {
                buf.push_str(&format!(
                    "{pad}{} {}\n",
                    theme.bold("Phone / other device:"),
                    theme.code(base_url),
                ));
                buf.push_str(&format!("{pad}{}\n", theme.dim("Run imp pair to add another device")));
            }
        }
        UpReadyRemoteSection::MintFailed { base_url } => {
            if interactive_repl {
                buf.push_str(&format!(
                    "{pad}{} {} {}\n",
                    theme.bold("Phone / other device:"),
                    theme.code(base_url),
                    theme.dim("— run 'pair' (or 'imp pair') to connect a device"),
                ));
            } else {
                buf.push_str(&format!(
                    "{pad}{} {}\n",
                    theme.bold("Phone / other device:"),
                    theme.code(base_url),
                ));
                buf.push_str(&format!(
                    "{pad}{}\n",
                    theme.dim("Run imp pair to connect a phone or other device"),
                ));
            }
        }
        UpReadyRemoteSection::Offer { pair_link, code, expires_in, qr } => {
            buf.push_str(&format!(
                "{pad}{} {}\n",
                theme.bold("Phone / other device (scan QR or open link):"),
                theme.code(pair_link),
            ));
            let ttl_note =
                format!("(expires in {}; single use)", super::pair::format_ttl_human(*expires_in));
            buf.push_str(&format!(
                "{pad}{} {} {}\n",
                theme.bold("Short code:"),
                theme.code(code),
                theme.dim(&ttl_note),
            ));
            match qr {
                super::pair::QrDisplay::Rendered { text, .. } => {
                    buf.push('\n');
                    buf.push_str(text);
                    if !text.ends_with('\n') {
                        buf.push('\n');
                    }
                }
                super::pair::QrDisplay::SuppressedNarrow { cols, needed, is_ascii } => {
                    let kind = if *is_ascii { "ASCII" } else { "UTF-8" };
                    buf.push_str(&format!(
                        "{pad}Terminal QR suppressed (terminal is {cols} cols wide; {kind} QR needs {needed} cols — widen the terminal or use the link and short code above).\n"
                    ));
                }
                super::pair::QrDisplay::Unavailable => {}
            }
        }
    }
    buf
}

/// Prints the human-facing local/remote access lines (and, when `device_auth` is
/// enabled with zero active paired devices, a non-blocking single-use pairing QR
/// and link) inside `imp up`'s text ready banner. Never fails a running triad.
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
pub(crate) async fn print_up_ready_access_banner(
    layout: &SuperviseLayout,
    ui_url: &str,
    ui_bind: &str,
    ctx: UpReadyBannerCtx<'_>,
) {
    let (local_url, is_loopback) = format_local_browser_url(ui_url);
    let auth_mode = crate::store_server::resolve_supervised_auth_mode(
        layout.config_path.as_deref(),
        &layout.config_dir,
    );
    let has_env_ui_token = ctx.ui.is_some_and(crate::UiBackend::has_env_auth_token);
    let local_no_pairing = is_loopback
        && !has_env_ui_token
        && auth_mode.as_ref().is_ok_and(|m| m.allow_auto_bearer);
    let device_auth_enabled = auth_mode.as_ref().is_ok_and(|m| m.device_auth_dir.is_some());
    let theme = style::Theme::stdout();
    let emit = |remote: &UpReadyRemoteSection<'_>| {
        print!(
            "{}",
            render_up_ready_access_text(
                &local_url,
                local_no_pairing,
                remote,
                ctx.interactive_repl,
                theme,
            )
        );
    };
    if ctx.mode == UpReadyPairMode::LocalOnly || !device_auth_enabled {
        emit(&UpReadyRemoteSection::Hidden);
        return;
    }

    let cfg_path = layout
        .config_path
        .clone()
        .or_else(|| crate::runtime::resolve_config_path(ctx.cfg));
    let live_ui = reqwest::Url::parse(ui_url)
        .ok()
        .and_then(|u| u.port_or_known_default())
        .filter(|&p| p > 0)
        .map(|port| super::pair::LiveUiEndpoint {
            bind_host: ui_bind.to_string(),
            port,
            base_path: String::new(),
        });
    let reachable_url = super::pair::resolve_auto_pair_endpoint_for_ui_with_probe(
        cfg_path.as_deref(),
        live_ui.as_ref(),
        None,
        ctx.allow_tailscale_probe,
    )
    .await
    .ok()
    .and_then(|(url, _)| url)
    .filter(|u| {
        super::pair::classify_pair_url(u)
            .is_some_and(|(_, kind)| kind != super::pair::PairHostKind::Loopback)
    });
    let Some(base_url) = reachable_url else {
        emit(&UpReadyRemoteSection::LocalOnlyHint);
        return;
    };
    if ctx.mode == UpReadyPairMode::CompactOnly {
        emit(&UpReadyRemoteSection::Paired { base_url: &base_url });
        return;
    }

    let Some(ui) = ctx.ui else {
        emit(&UpReadyRemoteSection::MintFailed { base_url: &base_url });
        return;
    };
    let store_paths = super::pair::collect_store_paths(ctx.cfg, ctx.store);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    let active_devices = match ui.pair_list(cfg_path.as_deref(), &store_paths) {
        Ok(devices) => count_active_paired_devices(&devices, now_ms),
        Err(_) => {
            emit(&UpReadyRemoteSection::MintFailed { base_url: &base_url });
            return;
        }
    };
    if active_devices > 0 {
        emit(&UpReadyRemoteSection::Paired { base_url: &base_url });
        return;
    }

    let effective_principal = ctx
        .principal
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| impromptu_store::human_caller().principal);
    let minted = ui
        .pair_create(crate::widgets::PairCreateRequest {
            config_path: cfg_path,
            store_paths,
            principal: effective_principal,
            scope: crate::widgets::PairScope::Owner,
            ttl_secs: super::pair::DEFAULT_PAIR_TTL_SECS,
            label: None,
            base_url_override: Some(base_url.clone()),
        })
        .and_then(|out| {
            let (payload, _) = super::pair::select_qr_payload(&out, false);
            let qr = super::pair::select_and_render_qr(
                ui,
                payload,
                false,
                super::pair::TerminalCaps::detect(),
                Vec::new,
            )?;
            Ok((out, qr))
        });
    match minted {
        Ok((out, qr)) => {
            let pair_link = build_up_pair_link(&out);
            emit(&UpReadyRemoteSection::Offer {
                pair_link: &pair_link,
                code: &out.code,
                expires_in: out.expires_in,
                qr: &qr,
            });
        }
        Err(_) => emit(&UpReadyRemoteSection::MintFailed { base_url: &base_url }),
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn spawn_detached_for_up(
    args: &UpArgs,
    cfg: Option<&Path>,
    store: Option<&Path>,
    fmt: OutputFormat,
    as_json: bool,
    banner: Option<UpReadyBannerCtx<'_>>,
) -> Result<Value, String> {
    let mut runner = SuperviseRunner::from_args(args, cfg, store, fmt)?;
    runner.detach = true;
    if as_json {
        runner.spawn_detached_until_ready()
    } else {
        runner.run_detached_parent(banner).await
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn run_up_pair(
    cfg: Option<&Path>,
    store: Option<&Path>,
    principal: Option<&str>,
    fmt: OutputFormat,
    no_wait: bool,
    ui: Option<&dyn crate::UiBackend>,
) -> Result<(), String> {
    let pair_args = super::PairArgs {
        no_wait,
        ..Default::default()
    };
    super::pair::run_pair_command_typed_async(&pair_args, cfg, store, principal, fmt, ui)
        .await
        .map_err(|e| e.message)
}

// ---------------------------------------------------------------------------
// `imp down`
// ---------------------------------------------------------------------------

/// CLI arguments for `imp down` (`EngineCommand::Down`).
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct DownArgs {
    /// Also disable and remove installed Impromptu user service unit(s)/plist(s) (preserves data).
    #[arg(long = "uninstall-service")]
    pub uninstall_service: bool,
    /// Remove only Impromptu's Tailscale Serve mapping (preserves login and local state).
    #[arg(long = "tailscale-off")]
    pub tailscale_off: bool,
    /// Tailscale Serve HTTPS port used with `--tailscale-off` (defaults to 443).
    #[arg(long = "https-port", hide = true, value_name = "PORT", value_parser = clap::value_parser!(u16).range(1..))]
    pub https_port: Option<u16>,
    /// Override supervisor state/data directory (defaults to `$XDG_STATE_HOME/impromptu`).
    #[arg(long = "data-dir", value_name = "PATH")]
    pub data_dir: Option<PathBuf>,
    /// Preview planned stop actions without stopping processes or modifying files.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DownReport {
    pub ok: bool,
    pub dry_run: bool,
    pub status: String,
    pub already_stopped: bool,
    pub method: String,
    pub supervisor_stopped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supervisor_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped_pids: Vec<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port_released: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services_stopped: Vec<ServiceStopReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services_uninstalled: Vec<ServiceUninstallReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailscale_off: Option<TailscaleOffReport>,
    pub preserved_paths: Vec<PathBuf>,
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
pub(super) async fn probe_supervisor_status(sock: &Path) -> Option<crate::supervise::SuperviseResponse> {
    if !sock.exists() {
        return None;
    }
    tokio::time::timeout(IPC_PROBE_TIMEOUT, send_supervise_request(sock, &SuperviseRequest::Status))
        .await
        .ok()
        .and_then(Result::ok)
        .filter(|r| r.ok)
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
pub(super) async fn probe_supervisor_ps(sock: &Path) -> Option<Vec<ManagedProcSnapshot>> {
    tokio::time::timeout(IPC_PROBE_TIMEOUT, send_supervise_request(sock, &SuperviseRequest::Ps))
        .await
        .ok()
        .and_then(Result::ok)
        .filter(|r| r.ok)
        .and_then(|r| r.processes)
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn is_ui_endpoint_closed(client: &reqwest::Client, ui_url: &str) -> bool {
    let probe = format!("{}/readyz", ui_url.trim_end_matches('/'));
    match client.get(&probe).send().await {
        Err(e) => e.is_connect(),
        Ok(_) => false,
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn wait_for_supervisor_exit(
    sock: &Path,
    pids: &[u32],
    ui_url: Option<&str>,
    timeout: Duration,
) -> Result<Option<bool>, String> {
    let client = ui_url.and_then(|_| {
        reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(150))
            .build()
            .ok()
    });
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let lingering: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|&p| impromptu_swarm::is_live_non_zombie_pid(p))
            .collect();
        let sock_gone = !sock.exists()
            || tokio::net::UnixStream::connect(sock).await.is_err();
        let port_closed = match (ui_url, client.as_ref()) {
            (Some(url), Some(c)) => Some(is_ui_endpoint_closed(c, url).await),
            _ => None,
        };
        if lingering.is_empty() && sock_gone && port_closed.unwrap_or(true) {
            return Ok(port_closed);
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "timed out after {}s waiting for Impromptu to stop (lingering_pids={lingering:?}, sock_gone={sock_gone}, port_released={port_closed:?})",
                timeout.as_secs()
            ));
        }
        tokio::time::sleep(DOWN_POLL_INTERVAL).await;
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn collect_tracked_pids(
    status: &crate::supervise::SuperviseResponse,
    ps_procs: Option<&[ManagedProcSnapshot]>,
) -> Vec<u32> {
    let mut pids = std::collections::BTreeSet::new();
    if let Some(pid) = status.supervisor_pid {
        if pid != std::process::id() {
            pids.insert(pid);
        }
    }
    let procs = ps_procs.or(status.processes.as_deref()).unwrap_or(&[]);
    for p in procs {
        if let Some(pid) = p.pid {
            if pid != std::process::id() {
                pids.insert(pid);
            }
        }
    }
    if let Some(pid) = status.lead.as_ref().and_then(|l| l.pid) {
        if pid != std::process::id() {
            pids.insert(pid);
        }
    }
    pids.into_iter().collect()
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
const SERVICE_STOP_GRACE_WAIT: Duration = Duration::from_secs(5);

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn parse_url_port(url: &str) -> Option<u16> {
    reqwest::Url::parse(url).ok().and_then(|u| u.port_or_known_default())
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn format_listen_addr(bind: &str, port: u16) -> String {
    if bind.contains(':') && !bind.starts_with('[') {
        format!("[{bind}]:{port}")
    } else {
        format!("{bind}:{port}")
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn live_status_may_own_port(
    status: Option<&crate::supervise::SuperviseResponse>,
    port: u16,
) -> bool {
    let Some(st) = status else {
        return false;
    };
    match st.ui_url.as_deref() {
        Some(url) => parse_url_port(url) == Some(port),
        // A supervisor still mid-startup may already have bound the UI port before publishing it.
        None => true,
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn triad_unit_may_own_port(
    env: Option<&SetupEnv>,
    state_dir: &Path,
    match_unit_state_dir: bool,
    port: u16,
) -> bool {
    let Some(env) = env else {
        return false;
    };
    let Ok((_, unit_path)) = resolve_service_unit_path_for_role(env, ServiceRole::Triad) else {
        return false;
    };
    if std::fs::symlink_metadata(&unit_path).is_err() {
        return false;
    }
    if match_unit_state_dir && !unit_matches_state_dir(env.platform, &unit_path, state_dir) {
        return false;
    }
    unit_configured_port(env.platform, &unit_path) == Some(port)
        && setup_service_stop_for_role(env, ServiceRole::Triad, true)
            .is_ok_and(|rep| rep.was_active)
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn ensure_ui_port_available(
    bind: &str,
    port: u16,
    allow_non_loopback: bool,
) -> Result<(), String> {
    if port == 0 {
        return Ok(());
    }
    let listen = format_listen_addr(bind, port);
    let addrs = crate::resolve_static_bind_addrs(&listen, allow_non_loopback).await?;
    match tokio::net::TcpListener::bind(addrs.as_slice()).await {
        Ok(listener) => {
            drop(listener);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => Err(format!(
            "UI port {listen} is already in use by another process (stop it or pass --port <PORT>)"
        )),
        Err(e) => Err(format!("failed to probe UI listen address '{listen}': {e}")),
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn print_restart_notice(msg: &str) {
    let t = style::Theme::stdout();
    if t.is_human() {
        println!("{}", t.step_line(msg));
    } else {
        println!("{msg}");
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn format_supervisor_restart_notice(pid: Option<u32>) -> String {
    match pid {
        Some(p) => format!("Restarting running Impromptu supervisor (pid={p})..."),
        None => "Restarting running Impromptu supervisor...".to_string(),
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
struct StopSpec<'a> {
    state_dir: &'a Path,
    supervise_sock: &'a Path,
    roles: &'a [ServiceRole],
    match_unit_state_dir: bool,
    uninstall_service: bool,
    dry_run: bool,
    show_spinner: bool,
    announce_restart: bool,
    cfg: Option<&'a Path>,
    store: Option<&'a Path>,
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
#[derive(Default)]
struct StopOutcome {
    services_stopped: Vec<ServiceStopReport>,
    services_uninstalled: Vec<ServiceUninstallReport>,
    supervisor_stopped: bool,
    supervisor_would_stop: bool,
    supervisor_pid: Option<u32>,
    stopped_pids: Vec<u32>,
    port_released: Option<bool>,
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
impl StopOutcome {
    fn any_stopped(&self) -> bool {
        self.supervisor_stopped || !self.services_stopped.is_empty()
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn snapshot_live_supervisor(
    sock: &Path,
) -> Result<Option<(crate::supervise::SuperviseResponse, Vec<u32>)>, String> {
    let Some(st) = probe_supervisor_status(sock).await else {
        return Ok(None);
    };
    if st.supervisor_pid == Some(std::process::id()) {
        return Err("refusing to stop the current supervisor process".to_string());
    }
    let ps = probe_supervisor_ps(sock).await;
    let pids = collect_tracked_pids(&st, ps.as_deref());
    Ok(Some((st, pids)))
}

/// Shared clean teardown used by both `imp down` and `imp up` restarts.
/// Stops matching OS user services first (so `systemd`/`launchd` will not respawn the
/// supervisor), waits for tracked PIDs, `supervise.sock`, and the UI port to release,
/// and sends `SuperviseRequest::Shutdown` over IPC to any remaining live supervisor
/// (which stops children in reverse order and marks `agent:lead` offline).
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn stop_running_instances(
    setup_env: Option<&SetupEnv>,
    spec: &StopSpec<'_>,
) -> Result<StopOutcome, String> {
    let mut out = StopOutcome::default();
    let mut triad_service_acted = false;
    let mut announced = false;

    let pre_snap = if spec.dry_run {
        None
    } else {
        snapshot_live_supervisor(spec.supervise_sock).await?
    };
    if spec.announce_restart {
        if let Some((ref st, _)) = pre_snap {
            print_restart_notice(&format_supervisor_restart_notice(st.supervisor_pid));
            announced = true;
        }
    }

    if let Some(env) = setup_env {
        let svc_opts = ServiceOpts {
            config: spec.cfg.map(Path::to_path_buf),
            store: spec.store.map(Path::to_path_buf),
            port: None,
            imp_bin: None,
            dry_run: spec.dry_run,
        };
        for &role in spec.roles {
            let Ok((_, unit_path)) = resolve_service_unit_path_for_role(env, role) else {
                continue;
            };
            if std::fs::symlink_metadata(&unit_path).is_err() {
                continue;
            }
            if spec.match_unit_state_dir
                && !unit_matches_state_dir(env.platform, &unit_path, spec.state_dir)
            {
                continue;
            }
            if spec.uninstall_service {
                let rep = setup_service_uninstall_for_role(env, role, &svc_opts)?;
                if role == ServiceRole::Triad && (rep.removed || (spec.dry_run && rep.unit_existed))
                {
                    triad_service_acted = true;
                }
                out.services_uninstalled.push(rep);
            } else {
                let rep = setup_service_stop_for_role(env, role, spec.dry_run)?;
                if rep.was_active {
                    if spec.announce_restart && !announced {
                        print_restart_notice(&format!(
                            "Restarting running Impromptu service {} ({})...",
                            rep.service_name, rep.manager
                        ));
                        announced = true;
                    }
                    if role == ServiceRole::Triad {
                        triad_service_acted = true;
                    }
                    out.services_stopped.push(rep);
                }
            }
        }
    }

    let mut pending_service_drain = None;
    if triad_service_acted && !spec.dry_run {
        let snap = match pre_snap {
            Some(s) => Some(s),
            None => snapshot_live_supervisor(spec.supervise_sock).await?,
        };
        if let Some((st, pids)) = snap {
            match wait_for_supervisor_exit(
                spec.supervise_sock,
                &pids,
                st.ui_url.as_deref(),
                SERVICE_STOP_GRACE_WAIT,
            )
            .await
            {
                Ok(pr) => {
                    out.supervisor_pid = st.supervisor_pid;
                    out.stopped_pids = pids;
                    out.port_released = pr;
                }
                Err(_) => {
                    pending_service_drain = Some((st, pids));
                }
            }
        }
    }

    if !(triad_service_acted && spec.dry_run) {
        if let Some((st, pids)) = snapshot_live_supervisor(spec.supervise_sock).await? {
            out.supervisor_pid = st.supervisor_pid;
            if spec.dry_run {
                out.supervisor_would_stop = true;
                out.stopped_pids = pids;
            } else {
                if spec.announce_restart && !announced {
                    print_restart_notice(&format_supervisor_restart_notice(st.supervisor_pid));
                }
                let spinner =
                    style::Spinner::start_if(spec.show_spinner, "Stopping Impromptu triad...");
                let send_res = tokio::time::timeout(
                    Duration::from_secs(5),
                    send_supervise_request(spec.supervise_sock, &SuperviseRequest::Shutdown),
                )
                .await
                .map_err(|_| "timed out sending shutdown to supervise.sock".to_string())
                .and_then(|r| r);
                match send_res {
                    Ok(resp) if !resp.ok => {
                        spinner.finish_clear();
                        return Err(resp
                            .error
                            .unwrap_or_else(|| "supervisor rejected shutdown request".into()));
                    }
                    Ok(_) => {
                        let wait_res = wait_for_supervisor_exit(
                            spec.supervise_sock,
                            &pids,
                            st.ui_url.as_deref(),
                            DOWN_WAIT_TIMEOUT,
                        )
                        .await;
                        spinner.finish_clear();
                        out.port_released = wait_res?;
                        out.supervisor_stopped = true;
                        out.stopped_pids = pids;
                    }
                    Err(err) if triad_service_acted => {
                        // The service manager may have finished stopping the supervisor right
                        // between our status probe and the Shutdown IPC send.
                        let wait_res = wait_for_supervisor_exit(
                            spec.supervise_sock,
                            &pids,
                            st.ui_url.as_deref(),
                            Duration::from_secs(2),
                        )
                        .await;
                        spinner.finish_clear();
                        out.port_released = wait_res.map_err(|_| err)?;
                        out.stopped_pids = pids;
                    }
                    Err(err) => {
                        spinner.finish_clear();
                        return Err(err);
                    }
                }
            }
        } else if let Some((st, pids)) = pending_service_drain {
            // The socket closed during service shutdown while child PIDs or the port are still
            // draining; wait out the remainder of DOWN_WAIT_TIMEOUT before declaring exit.
            let pr = wait_for_supervisor_exit(
                spec.supervise_sock,
                &pids,
                st.ui_url.as_deref(),
                DOWN_WAIT_TIMEOUT.saturating_sub(SERVICE_STOP_GRACE_WAIT),
            )
            .await?;
            out.supervisor_pid = st.supervisor_pid;
            out.stopped_pids = pids;
            out.port_released = pr;
        }
    }

    Ok(out)
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn precheck_ui_port_before_restart(layout: &SuperviseLayout) -> Result<(), String> {
    if layout.ui_port == 0 {
        return Ok(());
    }
    let setup_env = SetupEnv::from_process().ok();
    let live_status = probe_supervisor_status(&layout.supervise_sock).await;
    if !live_status_may_own_port(live_status.as_ref(), layout.ui_port)
        && !triad_unit_may_own_port(setup_env.as_ref(), &layout.state_dir, true, layout.ui_port)
    {
        let allow_non_loopback = crate::supervise::validate_supervised_ui_bind(layout)?;
        ensure_ui_port_available(&layout.ui_bind, layout.ui_port, allow_non_loopback).await?;
    }
    Ok(())
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn prepare_restart_for_layout(
    layout: &SuperviseLayout,
    cfg: Option<&Path>,
    store: Option<&Path>,
    fmt: OutputFormat,
) -> Result<bool, String> {
    precheck_ui_port_before_restart(layout).await?;
    let setup_env = SetupEnv::from_process().ok();
    let is_text = fmt == OutputFormat::Text;
    let outcome = stop_running_instances(
        setup_env.as_ref(),
        &StopSpec {
            state_dir: &layout.state_dir,
            supervise_sock: &layout.supervise_sock,
            roles: &[ServiceRole::Triad],
            match_unit_state_dir: true,
            uninstall_service: false,
            dry_run: false,
            show_spinner: is_text,
            announce_restart: is_text,
            cfg,
            store,
        },
    )
    .await?;
    let _ = remove_stale_supervise_socket(&layout.supervise_sock).await?;
    let allow_non_loopback = crate::supervise::validate_supervised_ui_bind(layout)?;
    ensure_ui_port_available(&layout.ui_bind, layout.ui_port, allow_non_loopback).await?;
    Ok(outcome.any_stopped())
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn prepare_restart_for_service(
    env: &SetupEnv,
    init: &super::setup::InitReport,
    cfg: Option<&Path>,
    store: Option<&Path>,
    port: Option<u16>,
    fmt: OutputFormat,
) -> Result<bool, String> {
    // Do not stop a live detached supervisor when systemctl/launchctl is unavailable;
    // let setup_service_restart emit its actionable missing-manager error instead.
    if !has_service_manager(env) {
        return Ok(false);
    }
    let svc_sock = init.state_dir.join("run").join("supervise.sock");
    let resolved_layout = SuperviseLayout::resolve(cfg, store, None, port).ok();
    let (ui_bind, allow_non_loopback) = match resolved_layout.as_ref() {
        Some(l) => (
            l.ui_bind.as_str(),
            crate::supervise::validate_supervised_ui_bind(l)?,
        ),
        None => ("127.0.0.1", false),
    };
    // When `--state` points outside `XDG_STATE_HOME`, a detached `imp up --state ...` keeps
    // its socket in the default state dir while the service unit uses `store.parent()`.
    let alt_layout = resolved_layout
        .as_ref()
        .filter(|l| l.supervise_sock != svc_sock);

    if init.port != 0 {
        let svc_live = probe_supervisor_status(&svc_sock).await;
        let alt_owns_port = match alt_layout {
            Some(alt) => probe_supervisor_status(&alt.supervise_sock)
                .await
                .as_ref()
                .and_then(|s| s.ui_url.as_deref())
                .and_then(parse_url_port)
                == Some(init.port),
            None => false,
        };
        if !live_status_may_own_port(svc_live.as_ref(), init.port)
            && !alt_owns_port
            && !triad_unit_may_own_port(Some(env), &init.state_dir, false, init.port)
        {
            ensure_ui_port_available(ui_bind, init.port, allow_non_loopback).await?;
        }
    }

    let is_text = fmt == OutputFormat::Text;
    let outcome = stop_running_instances(
        Some(env),
        &StopSpec {
            state_dir: &init.state_dir,
            supervise_sock: &svc_sock,
            roles: &[ServiceRole::Triad],
            match_unit_state_dir: false,
            uninstall_service: false,
            dry_run: false,
            show_spinner: is_text,
            announce_restart: is_text,
            cfg,
            store,
        },
    )
    .await?;
    let _ = remove_stale_supervise_socket(&svc_sock).await?;
    let mut restarted = outcome.any_stopped();

    if let Some(alt) = alt_layout {
        let alt_conflicts = probe_supervisor_status(&alt.supervise_sock)
            .await
            .as_ref()
            .and_then(|s| s.ui_url.as_deref())
            .and_then(parse_url_port)
            == Some(init.port);
        if alt_conflicts {
            let alt_out = stop_running_instances(
                None,
                &StopSpec {
                    state_dir: &alt.state_dir,
                    supervise_sock: &alt.supervise_sock,
                    roles: &[],
                    match_unit_state_dir: true,
                    uninstall_service: false,
                    dry_run: false,
                    show_spinner: is_text,
                    announce_restart: is_text && !restarted,
                    cfg,
                    store,
                },
            )
            .await?;
            let _ = remove_stale_supervise_socket(&alt.supervise_sock).await?;
            restarted |= alt_out.any_stopped();
        }
    }

    ensure_ui_port_available(ui_bind, init.port, allow_non_loopback).await?;
    Ok(restarted)
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
pub async fn run_down_command(
    args: &DownArgs,
    cfg: Option<&Path>,
    store: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    let as_json = fmt == OutputFormat::Json;
    let layout = SuperviseLayout::resolve(cfg, store, args.data_dir.as_deref(), None)?;
    let cfg_file = layout
        .config_path
        .clone()
        .unwrap_or_else(|| layout.config_dir.join("config.toml"));
    let mut preserved_paths = vec![cfg_file, layout.store_path.clone()];

    let setup_env = SetupEnv::from_process().ok();
    if let Some(ref env) = setup_env {
        if let Ok(dev_db) = resolve_devices_db_path(env, cfg) {
            preserved_paths.push(dev_db);
        }
    }

    let StopOutcome {
        services_stopped,
        services_uninstalled,
        supervisor_stopped,
        supervisor_would_stop,
        supervisor_pid,
        stopped_pids,
        port_released,
    } = stop_running_instances(
        setup_env.as_ref(),
        &StopSpec {
            state_dir: &layout.state_dir,
            supervise_sock: &layout.supervise_sock,
            roles: &ServiceRole::ALL,
            match_unit_state_dir: args.data_dir.is_some(),
            uninstall_service: args.uninstall_service,
            dry_run: args.dry_run,
            show_spinner: fmt == OutputFormat::Text,
            announce_restart: false,
            cfg,
            store,
        },
    )
    .await?;

    let tailscale_off = if args.tailscale_off {
        let env = match setup_env {
            Some(e) => e,
            None => SetupEnv::from_process()?,
        };
        Some(
            setup_tailscale_off_async(
                &env,
                &TailscaleOpts {
                    config: cfg.map(Path::to_path_buf),
                    store: store.map(Path::to_path_buf),
                    https_port: args.https_port.unwrap_or(DEFAULT_HTTPS_PORT),
                    off: true,
                    dry_run: args.dry_run,
                    ..Default::default()
                },
            )
            .await?,
        )
    } else {
        None
    };

    let any_svc_stop = !services_stopped.is_empty();
    let any_svc_uninstall = services_uninstalled
        .iter()
        .any(|r| r.removed || (args.dry_run && r.unit_existed));
    let any_ts = tailscale_off
        .as_ref()
        .is_some_and(|r| r.removed || (args.dry_run && !r.already_off));
    let any_sup = supervisor_stopped || supervisor_would_stop;
    let already_stopped = !any_svc_stop && !any_svc_uninstall && !any_sup && !any_ts;

    let method = if any_svc_stop || any_svc_uninstall {
        if any_sup { "service+supervise_socket" } else { "service" }
    } else if any_sup {
        "supervise_socket"
    } else if any_ts {
        "tailscale"
    } else {
        "none"
    }
    .to_string();

    let status = if already_stopped {
        "already_stopped"
    } else if args.dry_run {
        "would_stop"
    } else {
        "stopped"
    }
    .to_string();

    let report = DownReport {
        ok: true,
        dry_run: args.dry_run,
        status,
        already_stopped,
        method,
        supervisor_stopped,
        supervisor_pid,
        stopped_pids,
        port_released,
        services_stopped,
        services_uninstalled,
        tailscale_off,
        preserved_paths,
    };

    if as_json {
        return style::print_json(&report);
    }

    let t = style::Theme::stdout();
    let prefix = if report.dry_run { format!("{} ", t.warn("[dry-run]")) } else { String::new() };
    if report.already_stopped {
        println!("{}", t.ok_line(&format!("{prefix}Impromptu is already stopped.")));
        return Ok(());
    }
    for s in &report.services_stopped {
        let verb = if report.dry_run { "would stop" } else { "stopped" };
        println!(
            "{}",
            t.ok_line(&format!("{prefix}{verb} service {} ({})", t.code(&s.service_name), s.manager))
        );
    }
    for u in &report.services_uninstalled {
        let verb = if report.dry_run { "would uninstall" } else { "uninstalled" };
        println!(
            "{}",
            t.ok_line(&format!(
                "{prefix}{verb} service {} ({})",
                t.code(&u.service_name),
                u.unit_path.display()
            ))
        );
        let te = style::Theme::stderr();
        for w in &u.warnings {
            eprintln!("{}", te.scoped_warning("imp-down", w));
        }
    }
    if any_sup {
        let verb = if report.dry_run { "would stop" } else { "stopped" };
        let pid_s = report
            .supervisor_pid
            .map(|p| format!(" (pid={p})"))
            .unwrap_or_default();
        println!(
            "{}",
            t.ok_line(&format!("{prefix}{verb} Impromptu supervisor{pid_s}; user data preserved."))
        );
    }
    if let Some(ref ts) = report.tailscale_off {
        let msg = if report.dry_run {
            format!("would run: {}", ts.command)
        } else if ts.removed {
            format!("removed Tailscale Serve mapping on :{}{}", ts.https_port, ts.base_path)
        } else {
            format!("Tailscale Serve already off on :{}{}", ts.https_port, ts.base_path)
        };
        println!("{}", t.ok_line(&format!("{prefix}{msg}")));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// `imp status [--check] [--strict]`
// ---------------------------------------------------------------------------

/// CLI arguments for unified `imp status` (`EngineCommand::Status`).
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusArgs {
    /// Legacy positional installed package filter (kept for CL 1 `imp status <pkg>` parity).
    #[arg(hide = true)]
    pub target: Option<String>,
    /// Run full secret-store and package `[setup]` readiness checks.
    #[arg(long)]
    pub check: bool,
    /// Run readiness checks and exit non-zero on any unready enabled package.
    #[arg(long)]
    pub strict: bool,
    /// Filter installed packages (and `--check` readiness) to a single package name.
    #[arg(long = "pkg", value_name = "NAME")]
    pub pkg: Option<String>,
    /// Override supervisor state/data directory (defaults to `$XDG_STATE_HOME/impromptu`).
    #[arg(long = "data-dir", value_name = "PATH")]
    pub data_dir: Option<PathBuf>,
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn probe_readyz_bool(client: &reqwest::Client, base_url: Option<&str>) -> Option<bool> {
    let url = base_url?;
    let probe = format!("{}/readyz", url.trim_end_matches('/'));
    Some(client.get(&probe).send().await.is_ok_and(|r| r.status().is_success()))
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
fn collect_service_summary(
    env: &SetupEnv,
    cfg: Option<&Path>,
    store: Option<&Path>,
) -> (Value, String) {
    let opts = ServiceOpts {
        config: cfg.map(Path::to_path_buf),
        store: store.map(Path::to_path_buf),
        ..Default::default()
    };
    let (triad_name, triad_path) = match resolve_service_unit_path_for_role(env, ServiceRole::Triad)
    {
        Ok(v) => v,
        Err(_) => {
            return (
                json!({ "installed": false, "active": false, "active_state": "unavailable" }),
                "unavailable".to_string(),
            );
        }
    };
    let (installed, active, active_state, enabled) = if triad_path.is_file() {
        match setup_service_status_for_role(env, ServiceRole::Triad, &opts) {
            Ok(rep) => (rep.installed, rep.active, rep.active_state, rep.enabled),
            Err(_) => (true, false, "unknown".to_string(), None),
        }
    } else {
        (false, false, "not_installed".to_string(), None)
    };
    let mut role_services = Vec::new();
    for role in ServiceRole::STANDALONE {
        if let Ok((name, path)) = resolve_service_unit_path_for_role(env, role) {
            if path.is_file() {
                let (r_active, r_state) = match setup_service_status_for_role(env, role, &opts) {
                    Ok(rep) => (rep.active, rep.active_state),
                    Err(_) => (false, "unknown".to_string()),
                };
                role_services.push(json!({
                    "role": role.as_str(),
                    "service_name": name,
                    "unit_path": path,
                    "installed": true,
                    "active": r_active,
                    "active_state": r_state,
                }));
            }
        }
    }
    let label = if role_services.is_empty() {
        format!("{active_state} ({triad_name})")
    } else {
        format!("{active_state} ({triad_name}, +{} role unit(s))", role_services.len())
    };
    (
        json!({
            "manager": env.platform.service_manager(),
            "service_name": triad_name,
            "unit_path": triad_path,
            "installed": installed,
            "active": active,
            "active_state": active_state,
            "enabled": enabled,
            "role_services": role_services,
        }),
        label,
    )
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
async fn collect_tailscale_summary(
    env: &SetupEnv,
    cfg: Option<&Path>,
    store: Option<&Path>,
    live_port: Option<u16>,
) -> (Value, String) {
    if env.tailscale_candidates().is_empty() {
        return (
            json!({
                "installed": false,
                "state": "not_installed",
                "serve_active": false,
                "https_url": Value::Null,
            }),
            "not_installed".to_string(),
        );
    }
    let opts = TailscaleOpts {
        config: cfg.map(Path::to_path_buf),
        store: store.map(Path::to_path_buf),
        port: live_port,
        status: true,
        ..Default::default()
    };
    match tokio::time::timeout(TAILSCALE_STATUS_TIMEOUT, setup_tailscale_status(env, &opts)).await {
        Ok(Ok(rep)) => {
            let label = match rep.https_url.as_deref() {
                Some(u) if rep.serve_active => format!("{} ({u})", rep.state),
                _ => rep.state.clone(),
            };
            (
                json!({
                    "installed": rep.tailscale_installed,
                    "state": rep.state,
                    "serve_active": rep.serve_active,
                    "https_url": rep.https_url,
                    "public_url_drift": rep.public_url_drift,
                }),
                label,
            )
        }
        _ => (
            json!({
                "installed": true,
                "state": "unknown",
                "serve_active": false,
                "https_url": Value::Null,
            }),
            "unknown".to_string(),
        ),
    }
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
fn collect_paired_devices_summary(
    env: &SetupEnv,
    cfg: Option<&Path>,
    store: Option<&Path>,
    ui: Option<&dyn crate::UiBackend>,
) -> (usize, usize) {
    let Some(backend) = ui else {
        return (0, 0);
    };
    let Ok(dev_db) = resolve_devices_db_path(env, cfg) else {
        return (0, 0);
    };
    if !dev_db.is_file() {
        return (0, 0);
    }
    let store_paths: Vec<PathBuf> = store.into_iter().map(Path::to_path_buf).collect();
    match backend.pair_list(cfg, &store_paths) {
        Ok(devs) => {
            let active = devs.iter().filter(|d| d.revoked_at_ms.is_none()).count();
            (active, devs.len())
        }
        Err(_) => (0, 0),
    }
}

/// Executes unified `imp status [--check] [--strict] [--pkg <NAME>] [--data-dir <PATH>] [--json]`.
pub async fn run_unified_status_command(
    args: &StatusArgs,
    cfg: Option<&Path>,
    store: Option<&Path>,
    fmt: OutputFormat,
    ui: Option<&dyn crate::UiBackend>,
) -> Result<(), String> {
    if args.target.is_some()
        && !args.check
        && !args.strict
        && args.pkg.is_none()
        && args.data_dir.is_none()
    {
        return pkg::run_status_command(
            &pkg::PkgStatusArgs { target: args.target.clone() },
            cfg,
            fmt,
        );
    }

    let as_json = fmt == OutputFormat::Json;
    let run_check = args.check || args.strict;
    let pkg_filter = args.pkg.as_deref().or(args.target.as_deref());

    let paths = PkgPaths::resolve(cfg);
    let rep = list_packages(&paths).map_err(|e| e.to_string())?;
    let installed: Vec<_> = rep
        .packages
        .into_iter()
        .filter(|p| !p.builtin && pkg_filter.is_none_or(|t| t == p.name))
        .collect();

    let cli_version = crate::build_version();
    let repo_url = super::version::resolve_repo_url(Some(&paths.config_path));
    let cli_commit = super::version::build_commit_info(repo_url.as_deref());
    let mut running_commit: Option<super::version::CommitInfo> = None;
    let mut payload = json!({
        "config_path": paths.config_path,
        "packages_dir": paths.packages_dir,
        "lockfile_path": paths.lockfile_path,
        "installed_count": installed.len(),
        "packages": installed,
        "providers": rep.providers,
        "cli_version": cli_version,
    });

    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let (mut triad_running, triad_line, slots_line, slots_drifted, drift_note, mut proc_lines): (
        bool,
        String,
        String,
        bool,
        Option<String>,
        Vec<String>,
    );
    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let (lead_line, lead_ok): (String, Option<bool>);
    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    {
        triad_running = false;
        proc_lines = Vec::new();
    }
    #[cfg(not(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    )))]
    let (triad_running, triad_line, slots_line, slots_drifted, drift_note, proc_lines): (
        bool,
        String,
        String,
        bool,
        Option<String>,
        Vec<String>,
    ) = (false, "unavailable".to_string(), "none".to_string(), false, None, Vec::new());
    #[cfg(not(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    )))]
    let (lead_line, lead_ok): (String, Option<bool>) = ("unavailable".to_string(), None);
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
    let mut live_ui_port: Option<u16> = None;

    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    {
        let layout = SuperviseLayout::resolve(cfg, store, args.data_dir.as_deref(), None)?;
        let st = probe_supervisor_status(&layout.supervise_sock).await;
        let mut active_slot: Option<String> = None;
        let triad_val = if let Some(ref s) = st {
            triad_running = true;
            active_slot = s.active_slot.clone();
            running_commit = super::version::CommitInfo::from_raw(
                s.commit.as_deref(),
                false,
                repo_url.as_deref(),
            )
            .or_else(|| {
                let slot_commit = active_slot
                    .as_deref()
                    .and_then(|id| crate::supervise::validate_slot_id(id).ok())
                    .and_then(|id| {
                        crate::supervise::read_slot_manifest(&layout.slots_dir.join(id))
                            .ok()
                            .flatten()
                    })
                    .and_then(|m| m.git_sha);
                super::version::CommitInfo::from_raw(
                    slot_commit.as_deref(),
                    false,
                    repo_url.as_deref(),
                )
            });
            let procs = probe_supervisor_ps(&layout.supervise_sock)
                .await
                .or_else(|| s.processes.clone())
                .unwrap_or_default();
            let (ui_readyz, store_readyz) = match reqwest::Client::builder()
                .no_proxy()
                .timeout(IPC_PROBE_TIMEOUT)
                .build()
            {
                Ok(client) => (
                    probe_readyz_bool(&client, s.ui_url.as_deref()).await,
                    probe_readyz_bool(&client, s.store_url.as_deref()).await,
                ),
                Err(_) => (None, None),
            };
            live_ui_port = s
                .ui_url
                .as_deref()
                .and_then(|u| reqwest::Url::parse(u).ok())
                .and_then(|u| u.port());
            let phase = s.phase.as_deref().unwrap_or("running");
            let ui_s = s.ui_url.as_deref().unwrap_or("-");
            let ready_s = match (ui_readyz, store_readyz) {
                (Some(true), Some(true)) => "readyz=ok",
                _ => "readyz=degraded",
            };
            triad_line = format!(
                "{phase} pid={} ui={ui_s} {ready_s}",
                s.supervisor_pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into())
            );
            for p in &procs {
                proc_lines.push(format!(
                    "{} pid={} running={} ready={} restarts={}{}",
                    p.name,
                    p.pid.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
                    p.running,
                    p.ready,
                    p.restarts,
                    p.url.as_deref().map(|u| format!(" url={u}")).unwrap_or_default()
                ));
            }
            (lead_line, lead_ok) = match s.lead.as_ref() {
                Some(lead) => (
                    lead.format_summary(),
                    match lead.state {
                        LeadAgentState::Ready => Some(true),
                        LeadAgentState::WaitingForProvider | LeadAgentState::Degraded => {
                            Some(false)
                        }
                        LeadAgentState::Stopped => None,
                    },
                ),
                None => ("unknown (not reported by supervisor)".to_string(), Some(false)),
            };
            json!({
                "running": true,
                "phase": phase,
                "supervisor_pid": s.supervisor_pid,
                "uptime_ms": s.uptime_ms,
                "ui_url": s.ui_url,
                "store_url": s.store_url,
                "ui_readyz": ui_readyz,
                "store_readyz": store_readyz,
                "active_slot": s.active_slot,
                "commit": running_commit.as_ref().map(|c| c.sha.as_str()),
                "processes": procs,
                "lead": s.lead,
                "supervise_sock": layout.supervise_sock,
            })
        } else {
            triad_line = "stopped".to_string();
            lead_line = "stopped".to_string();
            lead_ok = None;
            json!({
                "running": false,
                "phase": "stopped",
                "supervisor_pid": Value::Null,
                "ui_url": Value::Null,
                "store_url": Value::Null,
                "ui_readyz": Value::Null,
                "store_readyz": Value::Null,
                "active_slot": Value::Null,
                "commit": Value::Null,
                "processes": [],
                "lead": Value::Null,
                "supervise_sock": layout.supervise_sock,
            })
        };

        let drift = inspect_cli_slot_drift(&layout, cfg);
        let triad_slot_drift = triad_running
            && drift.current_slot.is_some()
            && active_slot.as_deref() != drift.current_slot.as_deref();
        let quarantined = list_quarantined_slots(&layout);
        slots_drifted = drift.drifted || triad_slot_drift;
        drift_note = if let Some(ref r) = drift.drift_reason {
            Some(r.clone())
        } else if triad_slot_drift {
            Some(format!(
                "live supervisor active_slot={} differs from slots/current={}",
                active_slot.as_deref().unwrap_or("none"),
                drift.current_slot.as_deref().unwrap_or("none")
            ))
        } else {
            None
        };
        let drift_tag = if slots_drifted { " DRIFT" } else { "" };
        slots_line = format!(
            "current={} lkg={}{drift_tag}",
            drift.current_slot.as_deref().unwrap_or("none"),
            drift.lkg_slot.as_deref().unwrap_or("none"),
        );
        let mut slots_val = serde_json::to_value(&drift).map_err(|e| e.to_string())?;
        if let Some(obj) = slots_val.as_object_mut() {
            obj.insert("triad_slot_drift".into(), json!(triad_slot_drift));
            obj.insert("quarantined_slots".into(), json!(quarantined));
        }
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("triad".into(), triad_val);
            obj.insert("slots".into(), slots_val);
        }
    }

    #[cfg(not(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    )))]
    let _ = &mut running_commit;
    let commit_summary = super::version::StatusCommitSummary::resolve(cli_commit, running_commit);
    if let Some(obj) = payload.as_object_mut() {
        commit_summary.insert_into_status_json(obj);
    }

    let mut service_line = "unavailable".to_string();
    let mut tailscale_line = "unavailable".to_string();
    let mut devices_line = "0 active".to_string();

    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
    {
        if let Ok(mut env) = SetupEnv::from_process() {
            env.has_env_ui_token |= ui.is_some_and(crate::UiBackend::has_env_auth_token);
            let (svc_val, svc_s) = collect_service_summary(&env, cfg, store);
            let (ts_val, ts_s) = collect_tailscale_summary(&env, cfg, store, live_ui_port).await;
            let (active_devs, total_devs) = collect_paired_devices_summary(&env, cfg, store, ui);
            service_line = svc_s;
            tailscale_line = ts_s;
            devices_line = format!("{active_devs} active ({total_devs} total)");
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("service".into(), svc_val);
                obj.insert("tailscale".into(), ts_val);
                obj.insert(
                    "paired_devices".into(),
                    json!({ "active": active_devs, "total": total_devs }),
                );
            }
        }
    }
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http")))]
    {
        let _ = (
            store,
            ui,
            &mut payload,
            &mut service_line,
            &mut tailscale_line,
            &mut devices_line,
            Value::Null,
        );
    }

    #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
    let doctor_report = if run_check {
        let doc = super::secret::collect_doctor_report(pkg_filter, cfg, !as_json)?;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("doctor".into(), serde_json::to_value(&doc).map_err(|e| e.to_string())?);
        }
        Some(doc)
    } else {
        None
    };
    #[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
    if run_check {
        return Err(super::emit_missing_provider(
            "status --check",
            "contract:agent_runtime@1",
            "pkg-services, pkg-turn",
            fmt,
        ));
    }

    if as_json {
        style::print_json(&payload)?;
    } else {
        let t = style::Theme::stdout();
        if t.is_human() {
            let g = t.glyphs();
            let path_max = t.columns.saturating_sub(30).max(20);
            let cfg_str = paths.config_path.display().to_string();
            let cfg_state = if paths.config_path.is_file() {
                format!("{} {}", t.ok(g.ok), t.ok("exists"))
            } else {
                format!("{} {}", t.dim(g.dot), t.dim("not created"))
            };
            let pkg_str = paths.packages_dir.display().to_string();
            let lock_str = paths.lockfile_path.display().to_string();
            let lock_state = if paths.lockfile_path.is_file() {
                format!("{} {}", t.ok(g.ok), t.ok("present"))
            } else {
                format!("{} {}", t.dim(g.dot), t.dim("none"))
            };
            let triad_styled = if triad_running {
                format!("{} {}", t.ok(g.ok), t.ok(&triad_line))
            } else {
                format!("{} {}", t.dim(g.dot), t.dim(&triad_line))
            };
            let slots_styled = if slots_drifted {
                format!("{} {}", t.warn(g.warn), t.warn(&slots_line))
            } else {
                t.code(&slots_line)
            };
            let lead_styled = match lead_ok {
                Some(true) => format!("{} {}", t.ok(g.ok), t.ok(&lead_line)),
                Some(false) => format!("{} {}", t.warn(g.warn), t.warn(&lead_line)),
                None => format!("{} {}", t.dim(g.dot), t.dim(&lead_line)),
            };
            let badge = t.dim(&format!("v{cli_version}"));
            let rows = [
                ("Commit", commit_summary.format_card_row(t)),
                ("Triad", triad_styled),
                ("Lead", lead_styled),
                ("Service", t.dim(&service_line)),
                ("Tailscale", t.dim(&tailscale_line)),
                ("Slots", slots_styled),
                ("Devices", t.dim(&devices_line)),
                ("Config", format!("{}  {cfg_state}", t.accent(&t.fit_path(&cfg_str, path_max)))),
                (
                    "Packages",
                    format!(
                        "{}  {}",
                        t.accent(&t.fit_path(&pkg_str, path_max)),
                        t.bold(&format!("{} installed", installed.len()))
                    ),
                ),
                ("Lockfile", format!("{}  {lock_state}", t.dim(&t.fit_path(&lock_str, path_max)))),
            ];
            println!("{}", t.card("imp status", Some(&badge), &rows));
            for cl in commit_summary.format_human_link_lines(t) {
                println!("{cl}");
            }
            if let Some(ref note) = drift_note {
                println!("{}", t.warn_line(note));
            }
            for pl in &proc_lines {
                println!("  {} {}", t.ok(g.dot), t.dim(pl));
            }
            if installed.is_empty() {
                println!(
                    "  {} {}",
                    t.dim(g.dot),
                    t.dim("No external packages (try `imp pkg install <path>` or `imp pkg list --slots`).")
                );
            } else {
                for p in &installed {
                    let mark = if p.enabled { t.ok(g.ok) } else { t.dim(g.dot) };
                    let st = if p.enabled { t.ok("enabled") } else { t.dim("disabled") };
                    println!(
                        "  {mark} {} {} {} {} {} {st}",
                        t.bold(&format!("{:<18}", p.name)),
                        t.accent(&format!("v{}", p.version)),
                        t.dim(g.dot),
                        t.dim(p.ring.as_str()),
                        t.dim(g.dot),
                    );
                }
            }
        } else {
            println!("Config:    {}", paths.config_path.display());
            println!("Packages:  {} ({} installed)", paths.packages_dir.display(), installed.len());
            println!("Version:   {cli_version}");
            for cl in commit_summary.format_plain_lines() {
                println!("{cl}");
            }
            println!("Triad:     {triad_line}");
            for pl in &proc_lines {
                println!("  proc {pl}");
            }
            println!("Lead:      {lead_line}");
            println!("Service:   {service_line}");
            println!("Tailscale: {tailscale_line}");
            println!("Slots:     {slots_line}");
            if let Some(ref note) = drift_note {
                println!("  [drift] {note}");
            }
            println!("Devices:   {devices_line}");
            for p in &installed {
                println!(
                    "  {} v{} [{}] ({})",
                    p.name,
                    p.version,
                    p.ring.as_str(),
                    if p.enabled { "enabled" } else { "disabled" }
                );
            }
        }
        #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
        if let Some(ref doc) = doctor_report {
            super::secret::print_doctor_report(doc);
        }
    }

    #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
    if let Some(ref doc) = doctor_report {
        super::secret::evaluate_doctor_report(doc, args.strict)?;
    }
    Ok(())
}

#[cfg(all(
    test,
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
mod tests {
    use super::*;

    #[test]
    fn auto_setup_and_auto_tailscale_guards_fail_safe() {
        let base_args = UpArgs::default();
        let tty_env = AutoUpEnvFlags { is_tty: true, ..Default::default() };
        let non_tty_env = AutoUpEnvFlags::default();

        // Starter config bootstrap runs on fresh install (including non-TTY/detach/CI),
        // skipping existing config, --data-dir, --supervised, --dry-run, --no-setup, IMP_NO_SETUP.
        assert!(should_bootstrap_starter_config(&base_args, false, &tty_env));
        assert!(should_bootstrap_starter_config(
            &UpArgs { detach: true, ..Default::default() },
            false,
            &AutoUpEnvFlags { in_ci: true, ..Default::default() },
        ));
        assert!(!should_bootstrap_starter_config(&base_args, true, &tty_env));
        assert!(!should_bootstrap_starter_config(
            &UpArgs { data_dir: Some(PathBuf::from("/tmp/ephem")), ..Default::default() },
            false,
            &tty_env,
        ));
        assert!(!should_bootstrap_starter_config(
            &UpArgs { supervised: true, ..Default::default() },
            false,
            &tty_env,
        ));
        assert!(!should_bootstrap_starter_config(
            &UpArgs { dry_run: true, ..Default::default() },
            false,
            &tty_env,
        ));
        assert!(!should_bootstrap_starter_config(
            &UpArgs { no_setup: true, ..Default::default() },
            false,
            &tty_env,
        ));
        assert!(!should_bootstrap_starter_config(
            &base_args,
            false,
            &AutoUpEnvFlags { no_setup: true, is_tty: true, ..Default::default() },
        ));

        // Interactive provider walkthrough only runs on first-run interactive Text TTY.
        assert!(should_run_interactive_provider_setup(
            &base_args,
            OutputFormat::Text,
            true,
            &tty_env,
        ));
        assert!(!should_run_interactive_provider_setup(
            &base_args,
            OutputFormat::Text,
            false,
            &tty_env,
        ));
        assert!(!should_run_interactive_provider_setup(
            &base_args,
            OutputFormat::Text,
            true,
            &non_tty_env,
        ));
        assert!(!should_run_interactive_provider_setup(
            &base_args,
            OutputFormat::Json,
            true,
            &tty_env,
        ));
        assert!(!should_run_interactive_provider_setup(
            &base_args,
            OutputFormat::Text,
            true,
            &AutoUpEnvFlags { is_tty: true, in_ci: true, ..Default::default() },
        ));
        for args in [
            UpArgs { detach: true, ..Default::default() },
            UpArgs { service: true, ..Default::default() },
            UpArgs { supervised: true, ..Default::default() },
            UpArgs { pair: true, ..Default::default() },
            UpArgs { non_interactive: true, ..Default::default() },
            UpArgs { no_setup: true, ..Default::default() },
            UpArgs { dry_run: true, ..Default::default() },
            UpArgs { init_only: true, ..Default::default() },
            UpArgs { data_dir: Some(PathBuf::from("/tmp/ephem")), ..Default::default() },
        ] {
            assert!(
                !should_run_interactive_provider_setup(&args, OutputFormat::Text, true, &tty_env),
                "unexpected interactive prompt for {args:?}"
            );
        }

        // Auto-Tailscale runs by default on real non-zero port, never in CI/test/opt-out/ephemeral.
        assert!(should_auto_enable_tailscale(&base_args, 7700, &tty_env));
        assert!(should_auto_enable_tailscale(
            &UpArgs { detach: true, ..Default::default() },
            7700,
            &non_tty_env,
        ));
        assert!(!should_auto_enable_tailscale(&base_args, 0, &tty_env));
        for env in [
            AutoUpEnvFlags { no_tailscale: true, is_tty: true, ..Default::default() },
            AutoUpEnvFlags { in_ci: true, is_tty: true, ..Default::default() },
            AutoUpEnvFlags { in_test: true, is_tty: true, ..Default::default() },
        ] {
            assert!(!should_auto_enable_tailscale(&base_args, 7700, &env), "{env:?}");
        }
        for args in [
            UpArgs { tailscale: true, ..Default::default() },
            UpArgs { no_tailscale: true, ..Default::default() },
            UpArgs { dry_run: true, ..Default::default() },
            UpArgs { init_only: true, ..Default::default() },
            UpArgs { supervised: true, ..Default::default() },
            UpArgs { data_dir: Some(PathBuf::from("/tmp/ephem")), ..Default::default() },
        ] {
            assert!(!should_auto_enable_tailscale(&args, 7700, &tty_env), "{args:?}");
        }
    }

    #[test]
    fn restart_guards_and_port_ownership_helpers() {
        for args in [
            UpArgs::default(),
            UpArgs { detach: true, ..Default::default() },
            UpArgs { service: true, ..Default::default() },
            UpArgs { tailscale: true, ..Default::default() },
            UpArgs { no_tailscale: true, ..Default::default() },
            UpArgs { pair: true, ..Default::default() },
            UpArgs { port: Some(7799), ..Default::default() },
        ] {
            assert!(should_restart_existing(&args, false), "expected restart for {args:?}");
            assert!(!should_restart_existing(&args, true), "detached child must not restart {args:?}");
        }
        for args in [
            UpArgs { dry_run: true, ..Default::default() },
            UpArgs { dry_run: true, detach: true, ..Default::default() },
            UpArgs { dry_run: true, service: true, ..Default::default() },
            UpArgs { init_only: true, ..Default::default() },
            UpArgs { init_only: true, tailscale: true, ..Default::default() },
            UpArgs { supervised: true, ..Default::default() },
        ] {
            assert!(!should_restart_existing(&args, false), "must not restart for {args:?}");
        }

        assert!(!live_status_may_own_port(None, 7700));
        let booting = crate::supervise::SuperviseResponse {
            ok: true,
            ui_url: None,
            ..Default::default()
        };
        assert!(live_status_may_own_port(Some(&booting), 7700));
        let running = crate::supervise::SuperviseResponse {
            ok: true,
            ui_url: Some("http://127.0.0.1:7700".into()),
            ..Default::default()
        };
        assert!(live_status_may_own_port(Some(&running), 7700));
        assert!(!live_status_may_own_port(Some(&running), 7701));

        assert_eq!(format_listen_addr("127.0.0.1", 7700), "127.0.0.1:7700");
        assert_eq!(format_listen_addr("::1", 7700), "[::1]:7700");
        assert_eq!(format_listen_addr("[::1]", 7700), "[::1]:7700");
        assert_eq!(
            format_supervisor_restart_notice(Some(42)),
            "Restarting running Impromptu supervisor (pid=42)..."
        );
        assert_eq!(
            format_supervisor_restart_notice(None),
            "Restarting running Impromptu supervisor..."
        );
    }

    #[cfg(unix)]
    #[test]
    fn setup_service_restart_linux_and_macos_parity() {
        use super::super::setup::ServicePlatform;
        use std::ffi::OsString;
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let write_exec = |path: &Path, body: &str| {
            fs::write(path, body).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let mk_env = |root: &Path, platform: ServicePlatform, bin: &Path| -> SetupEnv {
            let home = root.join("home");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(bin).unwrap();
            SetupEnv {
                platform,
                home: Some(home),
                xdg_config_home: None,
                xdg_state_home: None,
                path: Some(OsString::from(bin.as_os_str())),
                cwd: root.to_path_buf(),
                euid: 501,
                user: Some("alice".into()),
                has_env_ui_token: false,
                macos_tailscale_app: root.join("no-tailscale.app"),
                tailscale_fallback_bin_dirs: Vec::new(),
                tailscale_install_url_override: None,
                tailscale_known_sockets: Vec::new(),
                tailscale_proc_dir: None,
                tailscale_start_timeout: Duration::from_millis(100),
                tailscale_start_retry_delay: Duration::from_millis(10),
                stdin_is_tty: false,
                https_probe_url_override: None,
                https_probe_timeout: Duration::from_millis(100),
                https_probe_retry_delay: Duration::from_millis(10),
            }
        };

        // Linux: avoids double-restart when already stopped (even on port change),
        // and forces restart when still active with an unchanged unit.
        let lin_tmp = tempfile::TempDir::new().unwrap();
        let lin_bin = lin_tmp.path().join("bin");
        let lin_env = mk_env(lin_tmp.path(), ServicePlatform::Linux, &lin_bin);
        let lin_imp = lin_bin.join("imp");
        write_exec(&lin_imp, "#!/bin/sh\nexit 0\n");
        let lin_log = lin_tmp.path().join("systemctl.log");
        let lin_active = lin_tmp.path().join("active");
        write_exec(
            &lin_bin.join("systemctl"),
            &format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{log}'\n\
                 case \"$2\" in\n\
                   is-active) [ -f '{m}' ] && {{ echo active; exit 0; }} || {{ echo inactive; exit 3; }} ;;\n\
                   enable|restart) : > '{m}'; exit 0 ;;\n\
                   stop) /bin/rm -f '{m}'; exit 0 ;;\n\
                   *) exit 0 ;;\n\
                 esac\n",
                log = lin_log.display(),
                m = lin_active.display(),
            ),
        );
        let opts = |port: u16, imp: &Path| ServiceOpts {
            port: Some(port),
            imp_bin: Some(imp.to_path_buf()),
            ..Default::default()
        };
        let r1 = setup_service_restart(&lin_env, &opts(7700, &lin_imp)).unwrap();
        assert_eq!(
            r1.commands,
            vec!["systemctl --user daemon-reload", "systemctl --user enable --now impromptu.service"]
        );
        // Still active + unchanged unit -> forces restart.
        let r2 = setup_service_restart(&lin_env, &opts(7700, &lin_imp)).unwrap();
        assert!(!r2.unit_changed);
        assert_eq!(
            r2.commands,
            vec![
                "systemctl --user daemon-reload",
                "systemctl --user enable --now impromptu.service",
                "systemctl --user restart impromptu.service",
            ]
        );
        // Stopped first + changed unit -> starts once without redundant restart.
        assert!(setup_service_stop_for_role(&lin_env, ServiceRole::Triad, false).unwrap().stopped);
        let r3 = setup_service_restart(&lin_env, &opts(7701, &lin_imp)).unwrap();
        assert!(r3.unit_changed);
        assert_eq!(
            r3.commands,
            vec!["systemctl --user daemon-reload", "systemctl --user enable --now impromptu.service"]
        );

        // macOS: bootstraps once after bootout, and re-bootstraps when still loaded
        // even with an unchanged plist.
        let mac_tmp = tempfile::TempDir::new().unwrap();
        let mac_bin = mac_tmp.path().join("bin");
        let mac_env = mk_env(mac_tmp.path(), ServicePlatform::MacOs, &mac_bin);
        let mac_imp = mac_bin.join("imp");
        write_exec(&mac_imp, "#!/bin/sh\nexit 0\n");
        let mac_loaded = mac_tmp.path().join("loaded");
        write_exec(
            &mac_bin.join("launchctl"),
            &format!(
                "#!/bin/sh\n\
                 case \"$1\" in\n\
                   print) [ -f '{m}' ] && exit 0 || exit 113 ;;\n\
                   bootstrap) : > '{m}'; exit 0 ;;\n\
                   bootout) /bin/rm -f '{m}'; exit 0 ;;\n\
                   *) exit 1 ;;\n\
                 esac\n",
                m = mac_loaded.display(),
            ),
        );
        let m1 = setup_service_restart(&mac_env, &opts(7755, &mac_imp)).unwrap();
        let plist = m1.unit_path.display().to_string();
        assert_eq!(m1.commands, vec![format!("launchctl bootstrap gui/501 {plist}")]);
        let m2 = setup_service_restart(&mac_env, &opts(7755, &mac_imp)).unwrap();
        assert!(!m2.unit_changed);
        assert_eq!(
            m2.commands,
            vec![
                format!("launchctl bootout gui/501 {plist}"),
                format!("launchctl bootstrap gui/501 {plist}"),
            ]
        );
        assert!(setup_service_stop_for_role(&mac_env, ServiceRole::Triad, false).unwrap().stopped);
        let m3 = setup_service_restart(&mac_env, &opts(7755, &mac_imp)).unwrap();
        assert!(!m3.unit_changed);
        assert_eq!(m3.commands, vec![format!("launchctl bootstrap gui/501 {plist}")]);
    }

    #[test]
    fn up_ready_banner_modes_urls_device_counts_and_rendering() {
        let base = UpArgs::default();
        assert_eq!(
            resolve_up_ready_pair_mode(&base, OutputFormat::Text, false, false),
            Some(UpReadyPairMode::AutoWhenUnpaired)
        );
        assert_eq!(
            resolve_up_ready_pair_mode(
                &UpArgs { detach: true, ..Default::default() },
                OutputFormat::Text,
                false,
                false,
            ),
            Some(UpReadyPairMode::AutoWhenUnpaired)
        );
        assert_eq!(
            resolve_up_ready_pair_mode(
                &UpArgs { pair: true, ..Default::default() },
                OutputFormat::Text,
                false,
                false,
            ),
            Some(UpReadyPairMode::LocalOnly)
        );
        assert_eq!(
            resolve_up_ready_pair_mode(
                &UpArgs { non_interactive: true, ..Default::default() },
                OutputFormat::Text,
                false,
                false,
            ),
            Some(UpReadyPairMode::CompactOnly)
        );
        for fmt in [OutputFormat::Json, OutputFormat::Jsonl] {
            assert_eq!(resolve_up_ready_pair_mode(&base, fmt, false, false), None);
        }
        assert_eq!(resolve_up_ready_pair_mode(&base, OutputFormat::Text, true, false), None);
        assert_eq!(resolve_up_ready_pair_mode(&base, OutputFormat::Text, false, true), None);
        for args in [
            UpArgs { dry_run: true, ..Default::default() },
            UpArgs { service: true, ..Default::default() },
            UpArgs { supervised: true, ..Default::default() },
            UpArgs { init_only: true, ..Default::default() },
        ] {
            assert_eq!(resolve_up_ready_pair_mode(&args, OutputFormat::Text, false, false), None);
        }

        let clean_env = AutoUpEnvFlags::default();
        assert!(should_probe_tailscale_for_ready_banner(&base, &clean_env, false));
        assert!(!should_probe_tailscale_for_ready_banner(&base, &clean_env, true));
        for args in [
            UpArgs { tailscale: true, ..Default::default() },
            UpArgs { no_tailscale: true, ..Default::default() },
            UpArgs { localhost_only: true, ..Default::default() },
        ] {
            assert!(!should_probe_tailscale_for_ready_banner(&args, &clean_env, false));
        }
        for env in [
            AutoUpEnvFlags { no_tailscale: true, ..Default::default() },
            AutoUpEnvFlags { in_ci: true, ..Default::default() },
            AutoUpEnvFlags { in_test: true, ..Default::default() },
        ] {
            assert!(!should_probe_tailscale_for_ready_banner(&base, &env, false));
        }

        assert_eq!(
            format_local_browser_url("http://127.0.0.1:7700"),
            ("http://localhost:7700".to_string(), true)
        );
        assert_eq!(
            format_local_browser_url("http://[::1]:7700/"),
            ("http://localhost:7700".to_string(), true)
        );
        assert_eq!(
            format_local_browser_url("http://0.0.0.0:7700"),
            ("http://localhost:7700".to_string(), true)
        );
        assert_eq!(
            format_local_browser_url("http://192.168.1.42:7700"),
            ("http://192.168.1.42:7700".to_string(), false)
        );

        let mk_dev = |id: &str, revoked_at_ms: Option<i64>, refresh_expires_at_ms: i64| {
            crate::widgets::PairedDeviceSummary {
                device_id: id.to_string(),
                label: id.to_string(),
                platform: Some("ios".to_string()),
                app_version: None,
                tailscale_login: None,
                principal: "human:owner".to_string(),
                scopes: vec![crate::widgets::PairScope::Owner],
                created_at_ms: 100,
                last_seen_ms: 100,
                refresh_expires_at_ms,
                revoked_at_ms,
                revoke_reason: None,
                current: false,
            }
        };
        assert_eq!(
            count_active_paired_devices(
                &[mk_dev("revoked", Some(500), 5_000), mk_dev("expired", None, 1_000)],
                1_000,
            ),
            0
        );
        assert_eq!(
            count_active_paired_devices(
                &[mk_dev("revoked", Some(500), 5_000), mk_dev("active", None, 1_001)],
                1_000,
            ),
            1
        );

        let qr = super::super::pair::QrDisplay::Rendered {
            text: "█▀█\n".to_string(),
            loopback_hints: None,
        };
        let plain = style::Theme::new(style::OutputMode::Plain, true, 100, false);
        let offer = render_up_ready_access_text(
            "http://localhost:7700",
            true,
            &UpReadyRemoteSection::Offer {
                pair_link: "https://mac.tail1234.ts.net/pair#code=secret",
                code: "K7M4-P9Q2",
                expires_in: 300,
                qr: &qr,
            },
            false,
            plain,
        );
        assert!(offer.contains("This computer (no pairing needed): http://localhost:7700\n"));
        assert!(offer.contains(
            "Phone / other device (scan QR or open link): https://mac.tail1234.ts.net/pair#code=secret\n"
        ));
        assert!(offer.contains("Short code: K7M4-P9Q2"));
        assert!(offer.contains("█▀█\n"));

        let paired = render_up_ready_access_text(
            "http://localhost:7700",
            false,
            &UpReadyRemoteSection::Paired { base_url: "http://192.168.1.42:7700" },
            false,
            plain,
        );
        assert_eq!(
            paired,
            "This computer: http://localhost:7700\nPhone / other device: http://192.168.1.42:7700\nRun imp pair to add another device\n"
        );

        let paired_repl = render_up_ready_access_text(
            "http://localhost:7700",
            true,
            &UpReadyRemoteSection::Paired { base_url: "https://mac.tail1234.ts.net" },
            true,
            plain,
        );
        assert_eq!(
            paired_repl,
            "This computer (no pairing needed): http://localhost:7700\nPhone / other device: https://mac.tail1234.ts.net — run 'pair' (or 'imp pair') to add a device\n"
        );
        let human = style::Theme::new(style::OutputMode::Human, true, 100, true);
        let paired_human = render_up_ready_access_text(
            "http://localhost:7700",
            true,
            &UpReadyRemoteSection::Paired { base_url: "https://mac.tail1234.ts.net" },
            true,
            human,
        );
        assert!(paired_human.starts_with("\n  "));
        assert!(paired_human.contains("run 'pair' (or 'imp pair') to add a device"));
    }

    #[test]
    fn up_repl_gating_requires_foreground_interactive_tty_and_excludes_automation() {
        let base = UpArgs::default();
        let tty_env = AutoUpEnvFlags { is_tty: true, ..Default::default() };
        assert!(should_run_up_repl(&base, OutputFormat::Text, false, false, &tty_env));
        assert!(should_run_up_repl(
            &UpArgs {
                port: Some(7799),
                data_dir: Some(PathBuf::from("/tmp/custom")),
                no_tailscale: true,
                localhost_only: true,
                ..Default::default()
            },
            OutputFormat::Text,
            false,
            false,
            &tty_env,
        ));

        for fmt in [OutputFormat::Json, OutputFormat::Jsonl] {
            assert!(!should_run_up_repl(&base, fmt, false, false, &tty_env), "fmt={fmt:?}");
        }
        assert!(!should_run_up_repl(&base, OutputFormat::Text, true, false, &tty_env), "--agent");
        assert!(
            !should_run_up_repl(&base, OutputFormat::Text, false, true, &tty_env),
            "detached child"
        );
        for args in [
            UpArgs { detach: true, ..Default::default() },
            UpArgs { service: true, ..Default::default() },
            UpArgs { supervised: true, ..Default::default() },
            UpArgs { init_only: true, ..Default::default() },
            UpArgs { dry_run: true, ..Default::default() },
            UpArgs { non_interactive: true, ..Default::default() },
            UpArgs { pair: true, ..Default::default() },
            UpArgs { setup: true, ..Default::default() },
        ] {
            assert!(
                !should_run_up_repl(&args, OutputFormat::Text, false, false, &tty_env),
                "args={args:?}"
            );
        }
        for env in [
            AutoUpEnvFlags { is_tty: false, ..Default::default() },
            AutoUpEnvFlags { is_tty: true, in_ci: true, ..Default::default() },
            AutoUpEnvFlags { is_tty: true, in_test: true, ..Default::default() },
        ] {
            assert!(
                !should_run_up_repl(&base, OutputFormat::Text, false, false, &env),
                "env={env:?}"
            );
        }
    }
}

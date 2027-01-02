//! Live-instance health and diagnostics for `imp doctor` (`EngineCommand::Doctor`).
//!
//! Strictly inspects the live runtime instance (config, Store, HTTP `/readyz`, auth, secrets,
//! OS sandbox, providers, and active leases/agents) and never runs repository verifier suites.

use super::{style, OutputFormat};
use crate::pkg::{list_packages, PkgPaths};
use crate::runtime;
use clap::Args;
use impromptu_core::plugin::inproc::{lookup_builtin_plugin, InprocLaunch};
use impromptu_core::plugin::PluginSpec;
use impromptu_core::redact::redact_secrets;
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::state::redact_uri_passwords_in_text;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::BufReader;

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
use super::setup::{read_existing_hints, resolve_devices_db_path, ExistingConfigHints, SetupEnv};
#[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
use impromptu_services::plugin_setup::DoctorSetupReport;
#[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
use impromptu_services::secrets::{SecretStore, SecretStoreHealth};
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
use crate::supervise::{
    connect_supervise_http_store, open_sqlite_store_at, LeadAgentState, ManagedProcSnapshot,
    SuperviseLayout, SuperviseResponse,
};
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
use impromptu_core::state::{redact_store_path, NodeQuery};
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
use impromptu_store::{LeaseGraphNode, Store, LEASE_NODE_KIND, STORE_ENV_URL};
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
use impromptu_swarm::{TAG_ACTOR, TAG_AGENT, TAG_OFFLINE, TAG_RETIRED};

const DOCTOR_SCHEMA: &str = "imp.doctor@v1";
const DEFAULT_TIMEOUT_MS: u64 = 2000;
const SANDBOX_DUPLEX_BYTES: usize = 64 * 1024;
const SANDBOX_RPC_METHOD: &str = "agents/sandbox_status";
const SANDBOX_SHUTDOWN_GRACE: Duration = Duration::from_millis(100);
#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
const STORE_SCAN_LIMIT: usize = 500;

/// CLI arguments for `imp doctor` (`EngineCommand::Doctor`).
#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct DoctorArgs {
    /// Override supervisor state/data directory (defaults to `$XDG_STATE_HOME/impromptu`).
    #[arg(long = "data-dir", value_name = "PATH")]
    pub data_dir: Option<PathBuf>,
    /// Explicit live State or UI HTTP base URL to probe via `/readyz`.
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Filter provider `[setup]` readiness checks to a single package name.
    #[arg(long = "pkg", value_name = "NAME")]
    pub pkg: Option<String>,
    /// Exit non-zero on warnings as well as failures (e.g. unready enabled providers).
    #[arg(long)]
    pub strict: bool,
    /// Per-probe HTTP and IPC timeout in milliseconds.
    #[arg(long = "timeout-ms", default_value_t = DEFAULT_TIMEOUT_MS, value_name = "MS")]
    pub timeout_ms: u64,
}

impl Default for DoctorArgs {
    fn default() -> Self {
        Self {
            data_dir: None,
            url: None,
            pkg: None,
            strict: false,
            timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }
}

/// Outcome severity for a single `imp doctor` check.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

impl CheckStatus {
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
        }
    }
}

/// Single live-instance diagnostic check result.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DoctorCheck {
    pub id: &'static str,
    pub label: &'static str,
    pub status: CheckStatus,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub details: Value,
}

impl DoctorCheck {
    fn new(
        id: &'static str,
        label: &'static str,
        status: CheckStatus,
        summary: impl Into<String>,
        hint: Option<String>,
        details: Value,
    ) -> Self {
        Self { id, label, status, summary: summary.into(), hint, details }
    }
}

/// Aggregate pass/warn/fail counts for [`DoctorReport`].
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct DoctorSummary {
    pub pass: usize,
    pub warn: usize,
    pub fail: usize,
    pub total: usize,
}

/// Full structured report emitted by `imp doctor --json`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DoctorReport {
    pub schema: &'static str,
    pub ok: bool,
    pub strict: bool,
    pub cli_version: String,
    pub summary: DoctorSummary,
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    fn from_checks(checks: Vec<DoctorCheck>, strict: bool) -> Self {
        let mut summary = DoctorSummary { total: checks.len(), ..DoctorSummary::default() };
        for check in &checks {
            match check.status {
                CheckStatus::Pass => summary.pass += 1,
                CheckStatus::Warn => summary.warn += 1,
                CheckStatus::Fail => summary.fail += 1,
            }
        }
        let ok = summary.fail == 0 && (!strict || summary.warn == 0);
        Self {
            schema: DOCTOR_SCHEMA,
            ok,
            strict,
            cli_version: crate::build_version().to_string(),
            summary,
            checks,
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct EndpointProbe {
    name: String,
    url: String,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    status_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SandboxRpcStatus {
    available: bool,
    backend: String,
    #[serde(default)]
    fallback: Option<String>,
    #[serde(default)]
    landlock_abi: Option<u32>,
    #[serde(default)]
    network_isolation: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

struct ConfigOutcome {
    check: DoctorCheck,
    valid_path: Option<PathBuf>,
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
    hints: Option<ExistingConfigHints>,
}

fn sanitize(text: &str) -> String {
    redact_secrets(&redact_uri_passwords_in_text(text))
}

fn is_http_url(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn build_http_client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .map_err(|e| format!("failed to construct HTTP client: {e}"))
}

async fn probe_readyz_endpoint(
    client: &reqwest::Client,
    name: &str,
    raw_url: &str,
) -> EndpointProbe {
    let redacted = redact_uri_passwords_in_text(raw_url.trim());
    let parsed = match reqwest::Url::parse(raw_url.trim()) {
        Ok(u) if matches!(u.scheme(), "http" | "https") => u,
        Ok(u) => {
            return EndpointProbe {
                name: name.to_string(),
                url: redacted,
                ok: false,
                status_code: None,
                error: Some(format!("unsupported URL scheme '{}://' (expected http/https)", u.scheme())),
            };
        }
        Err(e) => {
            return EndpointProbe {
                name: name.to_string(),
                url: redacted,
                ok: false,
                status_code: None,
                error: Some(format!("invalid URL: {}", sanitize(&e.to_string()))),
            };
        }
    };
    let probe_url = format!("{}/readyz", parsed.as_str().trim_end_matches('/'));
    match client.get(&probe_url).send().await {
        Ok(resp) => {
            let code = resp.status().as_u16();
            let ok = resp.status().is_success();
            EndpointProbe {
                name: name.to_string(),
                url: redacted,
                ok,
                status_code: Some(code),
                error: (!ok).then(|| format!("GET /readyz returned HTTP {code}")),
            }
        }
        Err(e) => EndpointProbe {
            name: name.to_string(),
            url: redacted,
            ok: false,
            status_code: None,
            error: Some(sanitize(&e.to_string())),
        },
    }
}

fn check_config(explicit_cfg: Option<&Path>) -> ConfigOutcome {
    let cfg_path = explicit_cfg
        .map(Path::to_path_buf)
        .unwrap_or_else(runtime::default_config_path);
    let path_str = cfg_path.display().to_string();
    let explicit = explicit_cfg.is_some();

    if !cfg_path.exists() {
        let (status, summary, hint) = if explicit {
            (
                CheckStatus::Fail,
                format!("config file not found: {path_str}"),
                "Create the config file, fix --config, or run `imp up` to bootstrap defaults."
                    .to_string(),
            )
        } else {
            (
                CheckStatus::Warn,
                format!("config not created yet ({path_str})"),
                "Run `imp up` to auto-configure a starter config.toml.".to_string(),
            )
        };
        return ConfigOutcome {
            check: DoctorCheck::new(
                "config",
                "Config",
                status,
                summary,
                Some(hint),
                json!({ "path": path_str, "exists": false, "explicit": explicit }),
            ),
            valid_path: None,
            #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
            hints: None,
        };
    }

    if !cfg_path.is_file() {
        return ConfigOutcome {
            check: DoctorCheck::new(
                "config",
                "Config",
                CheckStatus::Fail,
                format!("config path is not a regular file: {path_str}"),
                Some("Point --config at a TOML or JSON config file.".to_string()),
                json!({ "path": path_str, "exists": true, "is_file": false, "explicit": explicit }),
            ),
            valid_path: None,
            #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
            hints: None,
        };
    }

    let doc = match runtime::load_config_json(&cfg_path) {
        Ok(v) if v.is_object() => v,
        Ok(_) => {
            return ConfigOutcome {
                check: DoctorCheck::new(
                    "config",
                    "Config",
                    CheckStatus::Fail,
                    format!("config root must be a table/object ({path_str})"),
                    Some(format!("Fix the top-level structure of {path_str}.")),
                    json!({ "path": path_str, "exists": true, "valid": false }),
                ),
                valid_path: None,
                #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
                hints: None,
            };
        }
        Err(e) => {
            let msg = sanitize(&e);
            return ConfigOutcome {
                check: DoctorCheck::new(
                    "config",
                    "Config",
                    CheckStatus::Fail,
                    format!("invalid config: {msg}"),
                    Some(format!("Fix the syntax error in {path_str} and re-run `imp doctor`.")),
                    json!({ "path": path_str, "exists": true, "valid": false, "error": msg }),
                ),
                valid_path: None,
                #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
                hints: None,
            };
        }
    };

    #[cfg(feature = "pkg-store")]
    if let Err(e) = impromptu_store::StoreConfig::load_from_path(Some(&cfg_path)) {
        let msg = sanitize(&e);
        return ConfigOutcome {
            check: DoctorCheck::new(
                "config",
                "Config",
                CheckStatus::Fail,
                format!("invalid [store] config: {msg}"),
                Some(format!("Fix the [store] section in {path_str}.")),
                json!({ "path": path_str, "exists": true, "valid": false, "error": msg }),
            ),
            valid_path: None,
            #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
            hints: None,
        };
    }

    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
    let hints = if !impromptu_core::pkg::ConfigFormat::from_path(&cfg_path).is_json() {
        match read_existing_hints(&cfg_path) {
            Ok(h) => h,
            Err(e) => {
                let msg = sanitize(&e);
                return ConfigOutcome {
                    check: DoctorCheck::new(
                        "config",
                        "Config",
                        CheckStatus::Fail,
                        format!("invalid config fields: {msg}"),
                        Some(format!("Fix the reported field in {path_str}.")),
                        json!({ "path": path_str, "exists": true, "valid": false, "error": msg }),
                    ),
                    valid_path: None,
                    hints: None,
                };
            }
        }
    } else {
        None
    };

    let section_count = doc.as_object().map_or(0, serde_json::Map::len);
    ConfigOutcome {
        check: DoctorCheck::new(
            "config",
            "Config",
            CheckStatus::Pass,
            format!("valid ({section_count} top-level key(s)) at {path_str}"),
            None,
            json!({
                "path": path_str,
                "exists": true,
                "valid": true,
                "explicit": explicit,
                "top_level_keys": section_count,
            }),
        ),
        valid_path: Some(cfg_path),
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
        hints,
    }
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
struct OpenedStore {
    store: Store,
    is_local: bool,
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
struct StoreProbeCtx<'a> {
    layout: Option<&'a SuperviseLayout>,
    supervisor: Option<&'a SuperviseResponse>,
    explicit_store: Option<&'a Path>,
    client: Option<&'a reqwest::Client>,
    timeout: Duration,
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn try_open_local_readonly(path: &Path, timeout: Duration) -> Result<Store, String> {
    let store = tokio::time::timeout(timeout, open_sqlite_store_at(path, true))
        .await
        .map_err(|_| format!("timed out opening State store after {} ms", timeout.as_millis()))??;
    let probe_store = store.clone();
    tokio::time::timeout(
        timeout,
        tokio::task::spawn_blocking(move || {
            probe_store.node_query(NodeQuery { limit: Some(1), ..NodeQuery::default() })
        }),
    )
    .await
    .map_err(|_| format!("timed out querying State store after {} ms", timeout.as_millis()))?
    .map_err(|e| format!("State store probe task failed: {e}"))??;
    Ok(store)
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn check_store(ctx: &StoreProbeCtx<'_>) -> (DoctorCheck, Option<OpenedStore>) {
    let explicit_str = ctx.explicit_store.map(|p| p.to_string_lossy().into_owned());
    let http_target = explicit_str
        .as_deref()
        .filter(|s| is_http_url(s))
        .or_else(|| ctx.supervisor.and_then(|s| s.store_url.as_deref()));

    if let Some(url) = http_target {
        let redacted = redact_uri_passwords_in_text(url);
        let Some(client) = ctx.client else {
            return (
                DoctorCheck::new(
                    "store",
                    "Store",
                    CheckStatus::Fail,
                    format!("cannot probe HTTP State store {redacted}: HTTP client unavailable"),
                    Some("Check TLS/runtime environment and retry `imp doctor`.".into()),
                    json!({ "mode": "http", "url": redacted, "readyz": false }),
                ),
                None,
            );
        };
        let probe = probe_readyz_endpoint(client, "store", url).await;
        if !probe.ok {
            let reason = probe.error.clone().unwrap_or_else(|| "unreachable".into());
            return (
                DoctorCheck::new(
                    "store",
                    "Store",
                    CheckStatus::Fail,
                    format!("HTTP State store unreachable ({redacted}): {reason}"),
                    Some("Check State server logs or restart with `imp up`.".into()),
                    json!({ "mode": "http", "probe": probe }),
                ),
                None,
            );
        }
        let mut opened = None;
        if let Some(layout) = ctx.layout {
            if let Ok(Ok(s)) =
                tokio::time::timeout(ctx.timeout, connect_supervise_http_store(layout, url)).await
            {
                opened = Some(OpenedStore { store: s, is_local: false });
            } else if layout.store_path.is_file() {
                if let Ok(s) = try_open_local_readonly(&layout.store_path, ctx.timeout).await {
                    opened = Some(OpenedStore { store: s, is_local: true });
                }
            }
        }
        return (
            DoctorCheck::new(
                "store",
                "Store",
                CheckStatus::Pass,
                format!("HTTP State store ready ({redacted})"),
                None,
                json!({
                    "mode": "http",
                    "probe": probe,
                    "inspectable": opened.is_some(),
                }),
            ),
            opened,
        );
    }

    if let Some(ref raw) = explicit_str {
        if let Some((scheme, _)) = impromptu_core::state::parse_store_uri_scheme(raw) {
            let redacted = redact_uri_passwords_in_text(raw);
            return (
                DoctorCheck::new(
                    "store",
                    "Store",
                    CheckStatus::Warn,
                    format!("remote {scheme}:// State target configured ({redacted}); no live HTTP URL to probe"),
                    Some("Start the State server with `imp up` or pass `--url <URL>` to probe /readyz.".into()),
                    json!({ "mode": "remote_uri", "scheme": scheme, "target": redacted }),
                ),
                None,
            );
        }
    }

    #[cfg(unix)]
    if let Some(sock_raw) = std::env::var(impromptu_store::STORE_SOCKET_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        let sock = PathBuf::from(&sock_raw);
        match tokio::time::timeout(ctx.timeout, tokio::net::UnixStream::connect(&sock)).await {
            Ok(Ok(_)) => {
                let opened = match ctx
                    .explicit_store
                    .or_else(|| ctx.layout.map(|l| l.store_path.as_path()))
                {
                    Some(p) if p.is_file() => try_open_local_readonly(p, ctx.timeout)
                        .await
                        .ok()
                        .map(|store| OpenedStore { store, is_local: true }),
                    _ => None,
                };
                return (
                    DoctorCheck::new(
                        "store",
                        "Store",
                        CheckStatus::Pass,
                        format!("State daemon socket reachable ({sock_raw})"),
                        None,
                        json!({
                            "mode": "socket",
                            "socket": sock_raw,
                            "reachable": true,
                            "inspectable": opened.is_some(),
                        }),
                    ),
                    opened,
                );
            }
            Ok(Err(e)) => {
                return (
                    DoctorCheck::new(
                        "store",
                        "Store",
                        CheckStatus::Fail,
                        format!("State daemon socket unreachable ({sock_raw}): {e}"),
                        Some("Restart the State daemon with `imp state` or `imp up`.".into()),
                        json!({ "mode": "socket", "socket": sock_raw, "reachable": false }),
                    ),
                    None,
                );
            }
            Err(_) => {
                return (
                    DoctorCheck::new(
                        "store",
                        "Store",
                        CheckStatus::Fail,
                        format!(
                            "State daemon socket timed out after {} ms ({sock_raw})",
                            ctx.timeout.as_millis()
                        ),
                        Some("Restart the State daemon with `imp state` or `imp up`.".into()),
                        json!({ "mode": "socket", "socket": sock_raw, "reachable": false }),
                    ),
                    None,
                );
            }
        }
    }

    let Some(store_path) = ctx
        .explicit_store
        .map(Path::to_path_buf)
        .or_else(|| ctx.layout.map(|l| l.store_path.clone()))
    else {
        return (
            DoctorCheck::new(
                "store",
                "Store",
                CheckStatus::Fail,
                "unable to resolve State store path",
                Some("Pass `--state <PATH>` or run `imp up` to initialize a State store.".into()),
                json!({ "mode": "local", "exists": false }),
            ),
            None,
        );
    };
    let redacted = redact_store_path(&store_path);
    if !store_path.is_file() {
        return (
            DoctorCheck::new(
                "store",
                "Store",
                CheckStatus::Fail,
                format!("State store not found at {redacted}"),
                Some("Run `imp up` (or pass `--state <PATH>`) to initialize the State store.".into()),
                json!({ "mode": "local", "path": redacted, "exists": false, "readable": false }),
            ),
            None,
        );
    }
    match try_open_local_readonly(&store_path, ctx.timeout).await {
        Ok(store) => (
            DoctorCheck::new(
                "store",
                "Store",
                CheckStatus::Pass,
                format!("local State store readable ({redacted})"),
                None,
                json!({ "mode": "local", "path": redacted, "exists": true, "readable": true }),
            ),
            Some(OpenedStore { store, is_local: true }),
        ),
        Err(e) => {
            let msg = sanitize(&e);
            (
                DoctorCheck::new(
                    "store",
                    "Store",
                    CheckStatus::Fail,
                    format!("failed to read State store ({redacted}): {msg}"),
                    Some("Check file permissions or restore from a backup (`imp state backup`).".into()),
                    json!({
                        "mode": "local",
                        "path": redacted,
                        "exists": true,
                        "readable": false,
                        "error": msg,
                    }),
                ),
                None,
            )
        }
    }
}

#[cfg(not(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
)))]
fn check_store_minimal(explicit_store: Option<&Path>) -> DoctorCheck {
    let target = explicit_store.map(impromptu_core::state::redact_store_path);
    DoctorCheck::new(
        "store",
        "Store",
        CheckStatus::Warn,
        "State store provider is not compiled into this binary",
        Some("Rebuild with default features (pkg-store, pkg-store-http) to probe State.".into()),
        json!({ "compiled_in": false, "target": target }),
    )
}

struct HttpProbeCtx<'a> {
    client: Option<&'a reqwest::Client>,
    client_err: Option<&'a str>,
    explicit_url: Option<&'a str>,
    explicit_store: Option<&'a Path>,
    supervisor_running: bool,
    supervise_sock: Option<&'a Path>,
    supervisor_ui_url: Option<&'a str>,
    supervisor_store_url: Option<&'a str>,
    configured_ui_url: Option<String>,
    env_store_url: Option<String>,
}

fn push_unique_target(targets: &mut Vec<(&'static str, String)>, name: &'static str, raw: &str) {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && !targets.iter().any(|(_, u)| u == trimmed) {
        targets.push((name, trimmed.to_string()));
    }
}

async fn check_http(ctx: &HttpProbeCtx<'_>) -> DoctorCheck {
    let mut targets: Vec<(&'static str, String)> = Vec::new();

    if let Some(u) = ctx.explicit_url {
        push_unique_target(&mut targets, "url", u);
    }
    if let Some(u) = ctx.supervisor_ui_url {
        push_unique_target(&mut targets, "ui", u);
    }
    if let Some(u) = ctx.supervisor_store_url {
        push_unique_target(&mut targets, "store", u);
    }
    if targets.is_empty() {
        if let Some(p) = ctx.explicit_store {
            let s = p.to_string_lossy();
            if is_http_url(&s) {
                push_unique_target(&mut targets, "state", &s);
            }
        }
        if let Some(ref u) = ctx.env_store_url {
            push_unique_target(&mut targets, "state_env", u);
        }
        if let Some(ref u) = ctx.configured_ui_url {
            push_unique_target(&mut targets, "ui_config", u);
        }
    }

    let stale_sock = !ctx.supervisor_running && ctx.supervise_sock.is_some_and(Path::exists);
    let sock_str = ctx.supervise_sock.map(|p| p.display().to_string());

    if targets.is_empty() {
        if ctx.supervisor_running {
            return DoctorCheck::new(
                "http",
                "HTTP",
                CheckStatus::Warn,
                "supervisor is running but reported no HTTP endpoints",
                Some("Run `imp status` or pass `--url <URL>` to probe a specific endpoint.".into()),
                json!({
                    "supervisor_running": true,
                    "supervise_sock": sock_str,
                    "stale_socket": false,
                    "endpoints": [],
                }),
            );
        }
        let summary = if stale_sock {
            "supervisor socket exists but is not responding (no live HTTP endpoint)"
        } else {
            "no live supervisor or HTTP endpoint reachable"
        };
        return DoctorCheck::new(
            "http",
            "HTTP",
            CheckStatus::Fail,
            summary,
            Some("Start Impromptu with `imp up`, or pass `--url <URL>` to probe a running server.".into()),
            json!({
                "supervisor_running": false,
                "supervise_sock": sock_str,
                "stale_socket": stale_sock,
                "endpoints": [],
            }),
        );
    }

    let Some(client) = ctx.client else {
        let err = ctx.client_err.unwrap_or("HTTP client unavailable");
        return DoctorCheck::new(
            "http",
            "HTTP",
            CheckStatus::Fail,
            format!("cannot probe HTTP endpoints: {err}"),
            Some("Check TLS/runtime environment and retry `imp doctor`.".into()),
            json!({
                "supervisor_running": ctx.supervisor_running,
                "supervise_sock": sock_str,
                "stale_socket": stale_sock,
                "endpoints": [],
            }),
        );
    };

    let mut probes = Vec::with_capacity(targets.len());
    for (name, url) in &targets {
        probes.push(probe_readyz_endpoint(client, name, url).await);
    }
    let failed: Vec<&EndpointProbe> = probes.iter().filter(|p| !p.ok).collect();
    if !failed.is_empty() {
        let first = failed[0];
        let reason = first.error.as_deref().unwrap_or("unreachable");
        let hint = if reason.contains("invalid URL") || reason.contains("unsupported URL scheme") {
            "Pass a valid http:// or https:// base URL to `--url`."
        } else {
            "Start or restart the live instance with `imp up` and check `imp status`."
        };
        return DoctorCheck::new(
            "http",
            "HTTP",
            CheckStatus::Fail,
            format!(
                "{}/{} endpoint(s) unhealthy ({} {}: {reason})",
                failed.len(),
                probes.len(),
                first.name,
                first.url
            ),
            Some(hint.into()),
            json!({
                "supervisor_running": ctx.supervisor_running,
                "supervise_sock": sock_str,
                "stale_socket": stale_sock,
                "endpoints": probes,
            }),
        );
    }

    let summary = if stale_sock {
        format!(
            "{}/{} endpoint(s) ready (note: stale supervisor socket present)",
            probes.len(),
            probes.len()
        )
    } else {
        format!("{}/{} endpoint(s) returned /readyz 2xx", probes.len(), probes.len())
    };
    DoctorCheck::new(
        "http",
        "HTTP",
        if stale_sock { CheckStatus::Warn } else { CheckStatus::Pass },
        summary,
        stale_sock.then(|| "Restart the supervisor with `imp up` to replace the stale socket.".into()),
        json!({
            "supervisor_running": ctx.supervisor_running,
            "supervise_sock": sock_str,
            "stale_socket": stale_sock,
            "endpoints": probes,
        }),
    )
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
fn inspect_secret_file(label: &str, path: &Path) -> (bool, Option<String>) {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (false, None),
        Err(e) => return (true, Some(format!("{label} ({}) unreadable: {e}", path.display()))),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return (
            true,
            Some(format!("{label} ({}) must be a regular non-symlink file", path.display())),
        );
    }
    if meta.len() == 0 {
        return (true, Some(format!("{label} ({}) is empty", path.display())));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return (
                true,
                Some(format!(
                    "{label} ({}) has overly permissive mode {mode:04o} (expected 0600)",
                    path.display()
                )),
            );
        }
    }
    (true, None)
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
struct AuthProbeCtx<'a> {
    valid_cfg: Option<&'a Path>,
    store: Option<&'a Path>,
    hints: Option<&'a ExistingConfigHints>,
    ui: Option<&'a dyn crate::UiBackend>,
    secret_files: Vec<(&'static str, PathBuf)>,
}

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
fn check_auth(ctx: &AuthProbeCtx<'_>) -> DoctorCheck {
    let mut issues: Vec<String> = Vec::new();
    let mut present_secrets = 0usize;
    for (label, path) in &ctx.secret_files {
        let (exists, err) = inspect_secret_file(label, path);
        if exists {
            present_secrets += 1;
        }
        if let Some(msg) = err {
            issues.push(msg);
        }
    }

    let mut has_env_ui_token = ctx.ui.is_some_and(crate::UiBackend::has_env_auth_token);
    let mut active_devices = 0usize;
    let mut total_devices = 0usize;
    if let Ok(mut env) = SetupEnv::from_process() {
        env.has_env_ui_token |= has_env_ui_token;
        has_env_ui_token = env.has_env_ui_token;
        if let Some(backend) = ctx.ui {
            if let Ok(dev_db) = resolve_devices_db_path(&env, ctx.valid_cfg) {
                if dev_db.is_file() {
                    let store_paths: Vec<PathBuf> =
                        ctx.store.into_iter().map(Path::to_path_buf).collect();
                    match backend.pair_list(ctx.valid_cfg, &store_paths) {
                        Ok(devs) => {
                            active_devices =
                                devs.iter().filter(|d| d.revoked_at_ms.is_none()).count();
                            total_devices = devs.len();
                        }
                        Err(e) => issues.push(format!(
                            "paired device store unreadable ({}): {}",
                            dev_db.display(),
                            sanitize(&e)
                        )),
                    }
                }
            }
        }
    }

    let has_ambient_store_auth = impromptu_store::tools::has_ambient_store_auth();
    let ui_bind = ctx.hints.and_then(|h| h.ui_bind.as_deref());
    let ui_has_auth_token = ctx.hints.is_some_and(|h| h.ui_has_auth_token);
    let ui_device_auth = ctx.hints.and_then(|h| h.ui_device_auth);
    let ui_allow_unauth = ctx.hints.is_some_and(|h| h.ui_allow_unauthenticated);
    let non_loopback = ui_bind.is_some_and(|b| !impromptu_core::config::is_loopback_host(b));
    let has_ui_auth =
        ui_has_auth_token || has_env_ui_token || ui_device_auth == Some(true) || active_devices > 0;

    if non_loopback && !has_ui_auth && !ui_allow_unauth {
        issues.push(format!(
            "non-loopback [ui].bind '{}' has no UI auth configured",
            ui_bind.unwrap_or_default()
        ));
    }

    let details = json!({
        "local_secret_files": present_secrets,
        "has_env_ui_token": has_env_ui_token,
        "has_ambient_store_auth": has_ambient_store_auth,
        "ui_bind": ui_bind,
        "non_loopback": non_loopback,
        "ui_has_auth_token": ui_has_auth_token,
        "ui_device_auth": ui_device_auth,
        "ui_allow_unauthenticated": ui_allow_unauth,
        "paired_devices": { "active": active_devices, "total": total_devices },
        "issues": issues,
    });

    if !issues.is_empty() {
        return DoctorCheck::new(
            "auth",
            "Auth",
            CheckStatus::Fail,
            issues.join("; "),
            Some("Fix secret file permissions (`chmod 600`), bind to 127.0.0.1, or configure auth with `imp pair` / `imp up`.".into()),
            details,
        );
    }
    if non_loopback && ui_allow_unauth {
        return DoctorCheck::new(
            "auth",
            "Auth",
            CheckStatus::Warn,
            format!(
                "non-loopback [ui].bind '{}' has allow_unauthenticated = true",
                ui_bind.unwrap_or_default()
            ),
            Some("Disable [ui].allow_unauthenticated and pair devices with `imp pair` unless guarded by a trusted proxy.".into()),
            details,
        );
    }
    if present_secrets > 0 || has_ui_auth || has_ambient_store_auth {
        return DoctorCheck::new(
            "auth",
            "Auth",
            CheckStatus::Pass,
            format!(
                "configured ({present_secrets} local secret file(s), {active_devices} active paired device(s))"
            ),
            None,
            details,
        );
    }
    DoctorCheck::new(
        "auth",
        "Auth",
        CheckStatus::Warn,
        "no local auth secret, token, or paired device configured (loopback only)",
        Some("Run `imp up` to generate local auth secrets or `imp pair` to pair a device.".into()),
        details,
    )
}

#[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http")))]
fn check_auth_minimal() -> DoctorCheck {
    DoctorCheck::new(
        "auth",
        "Auth",
        CheckStatus::Warn,
        "auth/pairing provider is not compiled into this binary",
        Some("Rebuild with default features (pkg-store, pkg-store-http) to inspect auth.".into()),
        json!({ "compiled_in": false }),
    )
}

#[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
fn check_secrets_from_health(health: &SecretStoreHealth) -> DoctorCheck {
    let healthy = health.issues.is_empty() && health.vault_mode_ok && health.vault_decrypt_ok;
    let backend = super::secret::backend_label(health.default_backend);
    let issues: Vec<String> = health.issues.iter().map(|s| redact_secrets(s)).collect();
    let details = json!({
        "backend": backend,
        "keychain_available": health.keychain_available,
        "vault_path": health.vault_path,
        "vault_exists": health.vault_exists,
        "vault_mode_ok": health.vault_mode_ok,
        "vault_decrypt_ok": health.vault_decrypt_ok,
        "stored_count": health.stored_count,
        "issues": issues,
    });
    if healthy {
        DoctorCheck::new(
            "secrets",
            "Secrets",
            CheckStatus::Pass,
            format!("healthy (backend={backend}, {} stored)", health.stored_count),
            None,
            details,
        )
    } else {
        let reason = if !issues.is_empty() {
            issues.join("; ")
        } else if !health.vault_mode_ok {
            "vault file permissions are unsafe".to_string()
        } else {
            "vault decryption failed".to_string()
        };
        DoctorCheck::new(
            "secrets",
            "Secrets",
            CheckStatus::Fail,
            format!("unhealthy: {reason}"),
            Some("Fix vault permissions (`chmod 600`) or inspect with `imp secret list`.".into()),
            details,
        )
    }
}

#[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
fn check_secrets_minimal() -> DoctorCheck {
    DoctorCheck::new(
        "secrets",
        "Secrets",
        CheckStatus::Warn,
        "secret store provider is not compiled into this binary",
        Some("Rebuild with default features (pkg-services, pkg-turn) to inspect secrets.".into()),
        json!({ "compiled_in": false }),
    )
}

async fn probe_sandbox_via_rpc(timeout: Duration) -> Option<SandboxRpcStatus> {
    let has_ambient_sock = std::env::var("IMP_STORE_SOCKET")
        .ok()
        .is_some_and(|s| !s.trim().is_empty());
    if has_ambient_sock {
        // Avoid booting the in-process agents plugin against an ambient live or dead Store socket.
        return None;
    }
    let entry = lookup_builtin_plugin("agents")?;
    let mut spec = PluginSpec { name: "agents".to_string(), ..PluginSpec::default() };
    spec.env.insert("IMP_STORE_TARGET".to_string(), ":memory:".to_string());
    // Non-regular path ensures agents ignores any malformed ambient config during a sandbox probe.
    spec.env.insert("IMP_CONFIG_PATH".to_string(), "/dev/null".to_string());

    let (host_io, plugin_io) = tokio::io::duplex(SANDBOX_DUPLEX_BYTES);
    let (hr, hw) = tokio::io::split(host_io);
    let (pr, pw) = tokio::io::split(plugin_io);
    let factory = entry.factory;
    let launch = InprocLaunch { spec, agent_id: "imp-doctor".to_string() };
    let mut task = tokio::spawn(async move {
        let _ = factory(launch, pr, pw).await;
    });
    let peer = RpcPeer::spawn(BufReader::new(hr), hw, RpcRegistry::default());
    let res = peer.call(SANDBOX_RPC_METHOD, json!({}), Some(timeout), None).await;
    peer.close();
    drop(peer);
    if tokio::time::timeout(SANDBOX_SHUTDOWN_GRACE, &mut task).await.is_err() {
        task.abort();
    }
    let val = res.ok()?;
    serde_json::from_value::<SandboxRpcStatus>(val).ok()
}

fn probe_sandbox_host_fallback() -> SandboxRpcStatus {
    #[cfg(target_os = "linux")]
    {
        let landlock = fs::read_to_string("/sys/kernel/security/lsm")
            .ok()
            .is_some_and(|s| s.trim().split(',').any(|m| m.trim() == "landlock"));
        let bwrap = [
            "/usr/bin/bwrap",
            "/bin/bwrap",
            "/usr/local/bin/bwrap",
            "/run/current-system/sw/bin/bwrap",
        ]
        .iter()
        .any(|p| super::verify::is_executable(Path::new(p)));
        if landlock {
            return SandboxRpcStatus {
                available: true,
                backend: "landlock".into(),
                fallback: bwrap.then(|| "bwrap".into()),
                landlock_abi: None,
                network_isolation: Some(if bwrap { "full" } else { "unknown" }.into()),
                reason: None,
            };
        }
        if bwrap {
            return SandboxRpcStatus {
                available: true,
                backend: "bwrap".into(),
                fallback: None,
                landlock_abi: None,
                network_isolation: Some("full".into()),
                reason: None,
            };
        }
        SandboxRpcStatus {
            available: false,
            backend: "none".into(),
            fallback: None,
            landlock_abi: None,
            network_isolation: Some("none".into()),
            reason: Some("neither Landlock LSM nor bwrap detected".into()),
        }
    }
    #[cfg(target_os = "macos")]
    {
        let seatbelt = super::verify::is_executable(Path::new("/usr/bin/sandbox-exec"));
        SandboxRpcStatus {
            available: seatbelt,
            backend: if seatbelt { "seatbelt" } else { "none" }.into(),
            fallback: None,
            landlock_abi: None,
            network_isolation: Some(if seatbelt { "full" } else { "none" }.into()),
            reason: (!seatbelt).then(|| "/usr/bin/sandbox-exec not found".into()),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        SandboxRpcStatus {
            available: false,
            backend: "none".into(),
            fallback: None,
            landlock_abi: None,
            network_isolation: Some("none".into()),
            reason: Some("unsupported host OS for kernel shell sandbox".into()),
        }
    }
}

async fn check_sandbox(timeout: Duration) -> DoctorCheck {
    let (status, source) = match probe_sandbox_via_rpc(timeout).await {
        Some(s) => (s, SANDBOX_RPC_METHOD),
        None => (probe_sandbox_host_fallback(), "host_probe"),
    };
    let net = status.network_isolation.as_deref().unwrap_or("unknown");
    let details = json!({
        "source": source,
        "available": status.available,
        "backend": status.backend,
        "fallback": status.fallback,
        "landlock_abi": status.landlock_abi,
        "network_isolation": net,
        "reason": status.reason,
    });
    if !status.available {
        let reason = status.reason.as_deref().unwrap_or("unavailable");
        return DoctorCheck::new(
            "sandbox",
            "Sandbox",
            CheckStatus::Warn,
            format!("no OS shell sandbox available ({reason})"),
            Some("Enable Linux Landlock or install bubblewrap (bwrap) for kernel-enforced shell isolation.".into()),
            details,
        );
    }
    let abi_part = status.landlock_abi.map_or_else(String::new, |v| format!(" ABI {v}"));
    let fb_part = status
        .fallback
        .as_deref()
        .map_or_else(String::new, |fb| format!(" + {fb}"));
    if net == "none" {
        return DoctorCheck::new(
            "sandbox",
            "Sandbox",
            CheckStatus::Warn,
            format!("{}{abi_part}{fb_part} available (network_isolation=none)", status.backend),
            Some("Install bubblewrap (bwrap) or use a kernel with Landlock ABI >= 4 for network isolation.".into()),
            details,
        );
    }
    DoctorCheck::new(
        "sandbox",
        "Sandbox",
        CheckStatus::Pass,
        format!("{}{abi_part}{fb_part} (network_isolation={net})", status.backend),
        None,
        details,
    )
}

#[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
fn check_providers(
    valid_cfg: Option<&Path>,
    setup_res: Result<&DoctorSetupReport, &str>,
) -> DoctorCheck {
    let paths = PkgPaths::resolve(valid_cfg);
    let pkg_rep = match list_packages(&paths) {
        Ok(r) => r,
        Err(e) => {
            let msg = sanitize(&e.to_string());
            return DoctorCheck::new(
                "providers",
                "Providers",
                CheckStatus::Fail,
                format!("failed to read package/provider registry: {msg}"),
                Some("Inspect installed packages and lockfile with `imp pkg list`.".into()),
                json!({ "error": msg }),
            );
        }
    };
    let report = match setup_res {
        Ok(r) => r,
        Err(e) => {
            let msg = sanitize(e);
            return DoctorCheck::new(
                "providers",
                "Providers",
                CheckStatus::Fail,
                format!("provider readiness check failed: {msg}"),
                Some("Check `--pkg` or config.toml and inspect packages with `imp pkg list`.".into()),
                json!({
                    "contract_providers": pkg_rep.providers,
                    "error": msg,
                }),
            );
        }
    };
    let ready_count = report.plugins.iter().filter(|p| p.state.is_ready()).count();
    let plugins_json: Vec<Value> = report
        .plugins
        .iter()
        .map(|p| {
            json!({
                "plugin": p.plugin,
                "enabled": p.enabled,
                "state": p.state.as_str(),
                "ready": p.state.is_ready(),
                "summary": redact_secrets(&p.summary),
            })
        })
        .collect();
    let details = json!({
        "contract_providers": pkg_rep.providers,
        "checked": report.plugins.len(),
        "ready": ready_count,
        "unready_enabled": report.unready_enabled,
        "plugins": plugins_json,
    });
    if !report.unready_enabled.is_empty() {
        let first = &report.unready_enabled[0];
        return DoctorCheck::new(
            "providers",
            "Providers",
            CheckStatus::Warn,
            format!(
                "{} enabled package(s) not ready: {}",
                report.unready_enabled.len(),
                report.unready_enabled.join(", ")
            ),
            Some(format!("Run `imp pkg setup {first}` to configure missing credentials or prerequisites.")),
            details,
        );
    }
    if !pkg_rep.providers.is_empty() || ready_count > 0 {
        return DoctorCheck::new(
            "providers",
            "Providers",
            CheckStatus::Pass,
            format!(
                "{} contract provider(s), {ready_count}/{} setup-checked package(s) ready",
                pkg_rep.providers.len(),
                report.plugins.len()
            ),
            None,
            details,
        );
    }
    DoctorCheck::new(
        "providers",
        "Providers",
        CheckStatus::Warn,
        "no providers or [setup] packages configured",
        Some("Configure a model provider or inspect available packages with `imp pkg list`.".into()),
        details,
    )
}

#[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
fn check_providers_minimal(valid_cfg: Option<&Path>) -> DoctorCheck {
    let paths = PkgPaths::resolve(valid_cfg);
    match list_packages(&paths) {
        Ok(rep) => DoctorCheck::new(
            "providers",
            "Providers",
            CheckStatus::Warn,
            format!(
                "{} contract provider(s); [setup] probe not compiled in",
                rep.providers.len()
            ),
            Some("Rebuild with default features (pkg-services, pkg-turn) for provider setup probes.".into()),
            json!({ "compiled_in": false, "contract_providers": rep.providers }),
        ),
        Err(e) => {
            let msg = sanitize(&e.to_string());
            DoctorCheck::new(
                "providers",
                "Providers",
                CheckStatus::Fail,
                format!("failed to read package/provider registry: {msg}"),
                Some("Inspect installed packages and lockfile with `imp pkg list`.".into()),
                json!({ "compiled_in": false, "error": msg }),
            )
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
#[derive(Debug, Default)]
struct StoreLeaseAgentScan {
    active_leases: usize,
    expired_leases: usize,
    corrupt_leases: usize,
    active_agents: usize,
    offline_agents: usize,
    stale_pid_agents: usize,
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
fn scan_store_leases_and_agents(store: &Store, is_local: bool) -> Result<StoreLeaseAgentScan, String> {
    let now_ms = store.now_ms();
    let mut out = StoreLeaseAgentScan::default();
    let lease_nodes = store.node_query(NodeQuery {
        tags: vec![LEASE_NODE_KIND.to_string()],
        limit: Some(STORE_SCAN_LIMIT),
        ..NodeQuery::default()
    })?;
    for node in lease_nodes {
        if node.deleted {
            continue;
        }
        match serde_json::from_value::<LeaseGraphNode>(node.body) {
            Ok(rec) => {
                if rec.completed_at_ms.is_some() || rec.holder_boot_id.is_empty() {
                    continue;
                }
                if now_ms < rec.expires_at_ms {
                    out.active_leases += 1;
                } else {
                    out.expired_leases += 1;
                }
            }
            Err(_) => out.corrupt_leases += 1,
        }
    }

    let agent_nodes = store.node_query(NodeQuery {
        tags: vec![TAG_ACTOR.to_string(), TAG_AGENT.to_string()],
        limit: Some(STORE_SCAN_LIMIT),
        ..NodeQuery::default()
    })?;
    for node in agent_nodes {
        if node.deleted || node.has_tag(TAG_RETIRED) {
            continue;
        }
        if node.has_tag(TAG_OFFLINE) {
            out.offline_agents += 1;
        } else {
            out.active_agents += 1;
            #[cfg(unix)]
            if is_local {
                if let Some(pid) = node.body.pointer("/meta/pid").and_then(Value::as_u64) {
                    if pid > 0 && !i32::try_from(pid).is_ok_and(impromptu_core::child::is_pid_alive)
                    {
                        out.stale_pid_agents += 1;
                    }
                }
            }
            #[cfg(not(unix))]
            let _ = is_local;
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
async fn check_leases_and_agents(
    supervisor: Option<&SuperviseResponse>,
    procs: &[ManagedProcSnapshot],
    opened: Option<OpenedStore>,
    timeout: Duration,
) -> DoctorCheck {
    let lead = supervisor.and_then(|s| s.lead.as_ref());
    let unhealthy_procs: Vec<String> = procs
        .iter()
        .filter(|p| !p.running || !p.ready)
        .map(|p| p.name.clone())
        .collect();

    let scan_res = match opened {
        Some(OpenedStore { store, is_local }) => Some(
            match tokio::time::timeout(
                timeout,
                tokio::task::spawn_blocking(move || scan_store_leases_and_agents(&store, is_local)),
            )
            .await
            {
                Ok(Ok(res)) => res,
                Ok(Err(e)) => Err(format!("lease/agent scan task failed: {e}")),
                Err(_) => Err(format!("lease/agent scan timed out after {} ms", timeout.as_millis())),
            },
        ),
        None => None,
    };

    let (scan, scan_err) = match scan_res {
        Some(Ok(s)) => (Some(s), None),
        Some(Err(e)) => (None, Some(sanitize(&e))),
        None => (None, None),
    };

    let details = json!({
        "supervisor_running": supervisor.is_some(),
        "lead": lead,
        "managed_processes": procs.len(),
        "unhealthy_processes": unhealthy_procs,
        "store_inspected": scan.is_some(),
        "scan_error": scan_err,
        "leases": scan.as_ref().map(|s| json!({
            "active": s.active_leases,
            "expired": s.expired_leases,
            "corrupt": s.corrupt_leases,
        })),
        "agents": scan.as_ref().map(|s| json!({
            "active": s.active_agents,
            "offline": s.offline_agents,
            "stale_pid": s.stale_pid_agents,
        })),
    });

    if let Some(ref err) = scan_err {
        return DoctorCheck::new(
            "agents",
            "Leases & Agents",
            CheckStatus::Fail,
            format!("failed to inspect Store leases/agents: {err}"),
            Some("Verify State store health and retry `imp doctor`.".into()),
            details,
        );
    }
    if !unhealthy_procs.is_empty() {
        return DoctorCheck::new(
            "agents",
            "Leases & Agents",
            CheckStatus::Fail,
            format!("unhealthy managed process(es): {}", unhealthy_procs.join(", ")),
            Some("Inspect `imp status` and restart the triad with `imp up`.".into()),
            details,
        );
    }
    if let Some(l) = lead.filter(|l| l.state == LeadAgentState::Degraded) {
        return DoctorCheck::new(
            "agents",
            "Leases & Agents",
            CheckStatus::Fail,
            format!("lead agent {}", l.format_summary()),
            Some("Check provider credentials and restart with `imp up`.".into()),
            details,
        );
    }
    if let Some(ref s) = scan {
        if s.corrupt_leases > 0 {
            return DoctorCheck::new(
                "agents",
                "Leases & Agents",
                CheckStatus::Fail,
                format!("{} corrupt lease node(s) found in State store", s.corrupt_leases),
                Some("Inspect or clear invalid `lease:*` nodes before restarting agents.".into()),
                details,
            );
        }
    }

    if supervisor.is_none() && scan.is_none() {
        return DoctorCheck::new(
            "agents",
            "Leases & Agents",
            CheckStatus::Warn,
            "unable to inspect leases or agents (Store and supervisor offline)",
            Some("Start Impromptu with `imp up` or pass `--state <PATH>`.".into()),
            details,
        );
    }

    let mut summary_parts = Vec::new();
    if let Some(l) = lead {
        summary_parts.push(format!("lead={}", l.state.as_str()));
    }
    if !procs.is_empty() {
        summary_parts.push(format!("{} proc(s) ready", procs.len()));
    }
    if let Some(ref s) = scan {
        summary_parts.push(format!(
            "{} active agent(s), {} offline, {} active lease(s)",
            s.active_agents, s.offline_agents, s.active_leases
        ));
        if s.expired_leases > 0 {
            summary_parts.push(format!("{} expired lease(s)", s.expired_leases));
        }
        if s.stale_pid_agents > 0 {
            summary_parts.push(format!("{} stale-PID agent(s)", s.stale_pid_agents));
        }
    }
    let summary = if summary_parts.is_empty() {
        "supervisor running (no Store lease/agent snapshot)".to_string()
    } else {
        summary_parts.join(", ")
    };

    if lead.is_some_and(|l| l.state == LeadAgentState::WaitingForProvider) {
        return DoctorCheck::new(
            "agents",
            "Leases & Agents",
            CheckStatus::Warn,
            summary,
            Some("Configure a model provider with `imp pkg setup <provider>` so the lead agent can start.".into()),
            details,
        );
    }
    if let Some(ref s) = scan {
        if s.expired_leases > 0 || s.stale_pid_agents > 0 {
            return DoctorCheck::new(
                "agents",
                "Leases & Agents",
                CheckStatus::Warn,
                summary,
                Some("Run `imp up` or let the supervisor reap stale agent PIDs and expired leases.".into()),
                details,
            );
        }
    }
    DoctorCheck::new("agents", "Leases & Agents", CheckStatus::Pass, summary, None, details)
}

#[cfg(not(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
)))]
fn check_leases_and_agents_minimal() -> DoctorCheck {
    DoctorCheck::new(
        "agents",
        "Leases & Agents",
        CheckStatus::Warn,
        "supervisor and swarm providers are not compiled into this binary",
        Some("Rebuild with default features to inspect active leases and agents.".into()),
        json!({ "compiled_in": false }),
    )
}

/// Collects all 8 live-instance checks without aborting on the first failure.
pub async fn collect_live_doctor_report(
    args: &DoctorArgs,
    cfg: Option<&Path>,
    store: Option<&Path>,
    ui: Option<&dyn crate::UiBackend>,
) -> DoctorReport {
    let timeout = Duration::from_millis(args.timeout_ms.max(1));
    let cfg_out = check_config(cfg);
    let valid_cfg = cfg_out.valid_path.as_deref();
    let client_res = build_http_client(timeout);
    let client = client_res.as_ref().ok();
    let client_err = client_res.as_ref().err().map(String::as_str);

    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let layout = SuperviseLayout::resolve(valid_cfg, store, args.data_dir.as_deref(), None)
        .or_else(|_| SuperviseLayout::resolve(None, store, args.data_dir.as_deref(), None))
        .ok();

    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let supervisor = match layout.as_ref() {
        Some(l) => super::lifecycle::probe_supervisor_status(&l.supervise_sock).await,
        None => None,
    };

    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let procs = match (layout.as_ref(), supervisor.as_ref()) {
        (Some(l), Some(s)) => super::lifecycle::probe_supervisor_ps(&l.supervise_sock)
            .await
            .or_else(|| s.processes.clone())
            .unwrap_or_default(),
        _ => Vec::new(),
    };

    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let (store_check, opened_store) = check_store(&StoreProbeCtx {
        layout: layout.as_ref(),
        supervisor: supervisor.as_ref(),
        explicit_store: store,
        client,
        timeout,
    })
    .await;
    #[cfg(not(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    )))]
    let store_check = check_store_minimal(store);

    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
    let configured_ui_url = cfg_out.hints.as_ref().and_then(|h| {
        let port = h.ui_port?;
        let bind = h.ui_bind.as_deref().unwrap_or("127.0.0.1");
        let host = match bind {
            "0.0.0.0" => "127.0.0.1",
            "::" => "[::1]",
            b if b.contains(':') && !b.starts_with('[') => return Some(format!("http://[{b}]:{port}")),
            b => b,
        };
        Some(format!("http://{host}:{port}"))
    });
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http")))]
    let configured_ui_url: Option<String> = None;

    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let http_check = check_http(&HttpProbeCtx {
        client,
        client_err,
        explicit_url: args.url.as_deref(),
        explicit_store: store,
        supervisor_running: supervisor.is_some(),
        supervise_sock: layout.as_ref().map(|l| l.supervise_sock.as_path()),
        supervisor_ui_url: supervisor.as_ref().and_then(|s| s.ui_url.as_deref()),
        supervisor_store_url: supervisor.as_ref().and_then(|s| s.store_url.as_deref()),
        configured_ui_url,
        env_store_url: std::env::var(STORE_ENV_URL)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    })
    .await;
    #[cfg(not(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    )))]
    let http_check = check_http(&HttpProbeCtx {
        client,
        client_err,
        explicit_url: args.url.as_deref(),
        explicit_store: store,
        supervisor_running: false,
        supervise_sock: None,
        supervisor_ui_url: None,
        supervisor_store_url: None,
        configured_ui_url,
        env_store_url: None,
    })
    .await;

    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
    let auth_check = {
        #[cfg(all(feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
        let secret_files = layout.as_ref().map_or_else(Vec::new, |l| {
            vec![
                ("local_auth_secret", l.local_auth_secret_path.clone()),
                ("agent_auth_secret", l.agent_auth_secret_path.clone()),
            ]
        });
        #[cfg(not(all(
            feature = "pkg-postgres-store",
            feature = "pkg-services",
            feature = "pkg-swarm",
        )))]
        let secret_files = Vec::new();
        check_auth(&AuthProbeCtx {
            valid_cfg,
            store,
            hints: cfg_out.hints.as_ref(),
            ui,
            secret_files,
        })
    };
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http")))]
    let auth_check = {
        let _ = ui;
        check_auth_minimal()
    };

    #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
    let (secrets_check, providers_check) = {
        let setup_cfg = if cfg_out.check.status == CheckStatus::Fail { cfg } else { valid_cfg };
        let setup_res = super::secret::collect_doctor_report(args.pkg.as_deref(), setup_cfg, false);
        let secrets = match &setup_res {
            Ok(rep) => check_secrets_from_health(&rep.secret_store),
            Err(_) => check_secrets_from_health(&SecretStore::default_host().check_health()),
        };
        let providers = check_providers(valid_cfg, setup_res.as_ref().map_err(String::as_str));
        (secrets, providers)
    };
    #[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
    let (secrets_check, providers_check) =
        (check_secrets_minimal(), check_providers_minimal(valid_cfg));

    let sandbox_check = check_sandbox(timeout).await;

    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    ))]
    let agents_check =
        check_leases_and_agents(supervisor.as_ref(), &procs, opened_store, timeout).await;
    #[cfg(not(all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    )))]
    let agents_check = check_leases_and_agents_minimal();

    DoctorReport::from_checks(
        vec![
            cfg_out.check,
            store_check,
            http_check,
            auth_check,
            secrets_check,
            sandbox_check,
            providers_check,
            agents_check,
        ],
        args.strict,
    )
}

fn print_live_doctor_report(report: &DoctorReport) {
    let t = style::Theme::stdout();
    let s = report.summary;
    if t.is_human() {
        let g = t.glyphs();
        let subtitle = format!("v{} {} {} pass, {} warn, {} fail", report.cli_version, g.dot, s.pass, s.warn, s.fail);
        println!("{}", t.header("imp doctor", Some(&subtitle)));
        for c in &report.checks {
            let mark = match c.status {
                CheckStatus::Pass => t.ok(g.ok),
                CheckStatus::Warn => t.warn(g.warn),
                CheckStatus::Fail => t.err(g.err),
            };
            println!("  {mark} {} {}", t.bold(&format!("{:<16}", c.label)), c.summary);
            if let Some(ref hint) = c.hint {
                println!("    {} {}", t.dim(g.step), t.dim(hint));
            }
        }
    } else {
        println!("imp doctor (v{})", report.cli_version);
        for c in &report.checks {
            println!("  [{}] {:<16} {}", c.status.tag(), c.label, c.summary);
            if let Some(ref hint) = c.hint {
                println!("         hint: {hint}");
            }
        }
        println!(
            "Summary: {} pass, {} warn, {} fail ({})",
            s.pass,
            s.warn,
            s.fail,
            if report.ok { "ok" } else { "unhealthy" }
        );
    }
}

/// Executes `imp doctor`, printing human or JSON output and returning `0` (ok) or `1` (unhealthy).
pub async fn run_doctor_command_exit(
    args: &DoctorArgs,
    cfg: Option<&Path>,
    store: Option<&Path>,
    fmt: OutputFormat,
    ui: Option<&dyn crate::UiBackend>,
) -> u8 {
    if args.timeout_ms == 0 {
        style::emit_error("--timeout-ms must be a positive integer", super::verify::EXIT_USAGE);
        return super::verify::EXIT_USAGE;
    }
    let report = collect_live_doctor_report(args, cfg, store, ui).await;
    if matches!(fmt, OutputFormat::Json | OutputFormat::Jsonl) {
        if let Err(e) = style::print_json(&report) {
            style::emit_error(&e, 1);
            return 1;
        }
    } else {
        print_live_doctor_report(&report);
    }
    if report.ok { 0 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_doctor_report_summary_and_strict_exit_semantics() {
        let checks = vec![
            DoctorCheck::new("config", "Config", CheckStatus::Pass, "ok", None, json!({})),
            DoctorCheck::new(
                "auth",
                "Auth",
                CheckStatus::Warn,
                "loopback",
                Some("run imp up".into()),
                json!({}),
            ),
        ];
        let lenient = DoctorReport::from_checks(checks.clone(), false);
        assert!(lenient.ok);
        assert_eq!(lenient.summary, DoctorSummary { pass: 1, warn: 1, fail: 0, total: 2 });

        let strict = DoctorReport::from_checks(checks.clone(), true);
        assert!(!strict.ok);

        let mut with_fail = checks;
        with_fail.push(DoctorCheck::new(
            "http",
            "HTTP",
            CheckStatus::Fail,
            "down",
            Some("run imp up".into()),
            json!({}),
        ));
        let failed = DoctorReport::from_checks(with_fail, false);
        assert!(!failed.ok);
        assert_eq!(failed.summary, DoctorSummary { pass: 1, warn: 1, fail: 1, total: 3 });
    }
}

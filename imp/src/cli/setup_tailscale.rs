//! Tailscale Serve HTTPS preflight, zero-clobber `[ui]` convergence, cert-readiness gate,
//! `--status`, `--off`, and optional `--pair` orchestration (`specs/tailscale.md` M1).

use crate::cli::pair::{create_render_and_maybe_wait_pairing, PairArgs, PairRenderOpts};
use crate::cli::setup::{
    ensure_private_dir, read_existing_hints, render_starter_config, resolve_config_file,
    resolve_effective_port, resolve_store_file, summarize_output, ExistingConfigHints,
    ServicePlatform, SetupEnv, LAUNCHD_LABEL, LOOPBACK_BIND, SYSTEMD_UNIT_NAME,
};
use crate::widgets::UiBackend;
use chrono::{DateTime, Datelike};
use crate::runtime::{
    run_command_pgid, scrub_std_child_env, write_file_atomic_mode, CommandRunOutcome,
};
use impromptu_core::pkg::runtime::{is_loopback_host, strip_brackets};
use impromptu_store_http::{
    discover_tailscale_sockets, is_tailscale_daemon_unreachable, is_tailscale_permission_error,
    is_tailscale_socket_retryable, tailscale_operator_hint, TailscaleSocketDiscovery,
};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::error::Error as StdError;
use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Read};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, BufReader};

pub const DEFAULT_HTTPS_PORT: u16 = 443;
pub const DEFAULT_CERT_READY_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_CERT_READY_RETRY_DELAY: Duration = Duration::from_millis(500);
pub const DEFAULT_TAILSCALE_START_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_TAILSCALE_START_RETRY_DELAY: Duration = Duration::from_millis(250);
pub const DEFAULT_TAILSCALE_INSTALL_URL: &str = "https://tailscale.com/install.sh";
const MAX_BASE_PATH_BYTES: usize = 128;
const LOCAL_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(2);
const CERT_PROBE_REQ_TIMEOUT: Duration = Duration::from_secs(5);
const TAILSCALE_QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const TAILSCALE_MUTATE_TIMEOUT: Duration = Duration::from_secs(15);
const TAILSCALE_PS_TIMEOUT: Duration = Duration::from_secs(1);
const TAILSCALE_INTERACTIVE_LOGIN_TIMEOUT: Duration = Duration::from_secs(120);
const TAILSCALE_INTERACTIVE_SUDO_TIMEOUT: Duration = Duration::from_secs(60);
const TAILSCALE_INSTALL_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const TAILSCALE_INSTALL_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_INSTALL_SCRIPT_BYTES: usize = 1024 * 1024;
const MAX_INSTALL_REDIRECTS: usize = 5;
const TAILSCALE_BROWSER_OPEN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_STREAMED_UP_OUTPUT_BYTES: usize = 64 * 1024;
const MACOS_TAILSCALED_LAUNCHD_PLIST: &str =
    "/Library/LaunchDaemons/com.tailscale.tailscaled.plist";
const MACOS_TAILSCALED_LAUNCHD_TARGET: &str = "system/com.tailscale.tailscaled";
const STATUS_RANK_UNREACHABLE: u8 = 0;
const STATUS_RANK_PERMISSION_DENIED: u8 = 1;
const STATUS_RANK_REACHABLE: u8 = 2;
const STATUS_RANK_RUNNING: u8 = 3;
const MAX_WELL_KNOWN_BYTES: usize = 64 * 1024;
const PLACEHOLDER_TS_HOST: &str = "<host>.<tailnet>.ts.net";
const LOOPBACK_TRUSTED_PROXIES: [&str; 2] = ["127.0.0.1/32", "::1/128"];
const AUTH_TOKEN_BYTES: usize = 32;

/// Response header emitted only on direct, unforwarded loopback requests that
/// received supervised loopback-only `auto_bearer` while a loopback trusted
/// reverse proxy CIDR is loaded (so forwarded/Tailscale traffic stays gated).
pub const COLOCATED_LOOPBACK_AUTO_AUTH_HEADER: &str = "x-imp-loopback-auto-auth";
/// Value of [`COLOCATED_LOOPBACK_AUTO_AUTH_HEADER`] indicating forwarded traffic
/// is strictly withheld from `auto_bearer` and must be verified with a forwarded probe.
pub const COLOCATED_LOOPBACK_AUTO_AUTH_PROXY_GATED: &str = "proxy-gated";

#[derive(Debug, Clone)]
pub struct TailscaleOpts {
    pub config: Option<PathBuf>,
    pub store: Option<PathBuf>,
    pub port: Option<u16>,
    pub https_port: u16,
    pub pair: bool,
    pub force: bool,
    pub status: bool,
    pub off: bool,
    pub dry_run: bool,
}

impl Default for TailscaleOpts {
    fn default() -> Self {
        Self {
            config: None,
            store: None,
            port: None,
            https_port: DEFAULT_HTTPS_PORT,
            pair: false,
            force: false,
            status: false,
            off: false,
            dry_run: false,
        }
    }
}

/// Summary of `imp up --tailscale`. Never contains raw secret values; `updated_keys` lists
/// dotted TOML key names only (e.g. `"ui.auth_token"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TailscaleReport {
    pub dry_run: bool,
    pub target_url: String,
    pub https_url: String,
    pub https_port: u16,
    pub base_path: String,
    pub command: String,
    pub config_path: PathBuf,
    pub config_updated: bool,
    pub updated_keys: Vec<String>,
    pub auth_token_generated: bool,
    pub already_configured: bool,
    pub local_ui_running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailnet_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cert_ready: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ct_notice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pair_withheld_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Read-only audit summary returned by `imp status [--json]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TailscaleStatusReport {
    pub state: String,
    pub tailscale_installed: bool,
    pub macos_app_present: bool,
    pub backend_state: Option<String>,
    pub dns_name: Option<String>,
    pub tailnet_name: Option<String>,
    pub key_expired: bool,
    pub tailnet_lock_unsigned: bool,
    pub magic_dns_enabled: Option<bool>,
    pub cert_domains_enabled: Option<bool>,
    pub serve_active: bool,
    pub serve_conflict: Option<String>,
    pub funnel_active: bool,
    pub funnel_ports: Vec<u16>,
    pub https_port: u16,
    pub https_url: Option<String>,
    pub target_url: String,
    pub base_path: String,
    pub config_path: PathBuf,
    pub public_url: Option<String>,
    pub public_url_drift: bool,
    pub device_auth: bool,
    pub auth_configured: bool,
    pub trusted_proxies_configured: bool,
    pub allow_funnel: bool,
    pub local_ui_running: bool,
    pub foreign_port_conflict: bool,
    pub hints: Vec<String>,
}

/// Teardown summary returned by `imp down --tailscale-off [--https-port <PORT>] [--json]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TailscaleOffReport {
    pub dry_run: bool,
    pub https_port: u16,
    pub base_path: String,
    pub command: String,
    pub removed: bool,
    pub already_off: bool,
    pub config_path: PathBuf,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Distinguishes an omitted `CertDomains` field (`None`, preserving M0/Headscale payloads)
/// from an explicit JSON `null` (`Some(vec![])`, which fails closed as HTTPS certs disabled).
fn deserialize_present_nullable_vec<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Some(
        Option::<Vec<String>>::deserialize(deserializer)?.unwrap_or_default(),
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TailscaleStatus {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    backend_state: String,
    #[serde(rename = "AuthURL", default, deserialize_with = "deserialize_null_default")]
    auth_url: String,
    #[serde(rename = "Self", default)]
    self_node: Option<TailscaleSelfNode>,
    #[serde(default)]
    current_tailnet: Option<TailscaleTailnet>,
    #[serde(default, deserialize_with = "deserialize_present_nullable_vec")]
    cert_domains: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    health: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TailscaleSelfNode {
    #[serde(rename = "DNSName", default, deserialize_with = "deserialize_null_default")]
    dns_name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    host_name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    public_key: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    key_expiry: String,
    #[serde(default)]
    node_key_signed: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TailscaleTailnet {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    name: String,
    #[serde(rename = "MagicDNSSuffix", default, deserialize_with = "deserialize_null_default")]
    magic_dns_suffix: String,
    #[serde(rename = "MagicDNSEnabled")]
    magic_dns_enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TailscaleLockStatus {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    enabled: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    node_key: String,
    #[serde(default)]
    node_key_signed: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct TsServeJson {
    #[serde(rename = "TCP", default, deserialize_with = "deserialize_null_default")]
    tcp: BTreeMap<String, TsServeTcp>,
    #[serde(rename = "Web", default, deserialize_with = "deserialize_null_default")]
    web: BTreeMap<String, TsServeWeb>,
    #[serde(rename = "AllowFunnel", default, deserialize_with = "deserialize_null_default")]
    allow_funnel: BTreeMap<String, bool>,
    #[serde(rename = "Foreground", default, deserialize_with = "deserialize_null_default")]
    foreground: BTreeMap<String, TsServeJson>,
}

#[derive(Debug, Default, Deserialize)]
struct TsServeTcp {
    #[serde(rename = "HTTPS")]
    https: Option<bool>,
    #[serde(rename = "TCPForward")]
    tcp_forward: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct TsServeWeb {
    #[serde(rename = "Handlers", default, deserialize_with = "deserialize_null_default")]
    handlers: BTreeMap<String, TsServeHandler>,
}

#[derive(Debug, Default, Deserialize)]
struct TsServeHandler {
    #[serde(rename = "Proxy")]
    proxy: Option<String>,
    #[serde(rename = "Path")]
    path: Option<String>,
    #[serde(rename = "Text")]
    text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ServeInspection {
    /// True if any background or foreground Serve entry maps `https_port`/`base_path` to our local target.
    same_target_mapped: bool,
    /// True only when a persistent background Serve entry matches `expected_dns_name` on `https_port`/`base_path`.
    bg_same_target_for_host: bool,
    mapped_host: Option<String>,
    /// True when the background Serve config has `TCP[<https_port>].HTTPS == true`.
    bg_tcp_https: bool,
    conflict_target: Option<String>,
    funnel_ports: Vec<u16>,
}

#[derive(Debug, Clone)]
pub(crate) struct LocalUiProbe {
    pub(crate) running: bool,
    pub(crate) foreign: bool,
    pub(crate) foreign_detail: Option<String>,
    pub(crate) instance_id: Option<String>,
    pub(crate) auth_modes: Vec<String>,
}

#[derive(Debug, Clone)]
struct VerifiedTailscaleInfo {
    dns_name: String,
    tailnet_name: Option<String>,
    https_url: String,
    self_public_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TailscaleBackendState<'a> {
    Running,
    NeedsLogin,
    NoState,
    NeedsMachineAuth,
    Stopped,
    Starting,
    Other(&'a str),
}

impl<'a> TailscaleBackendState<'a> {
    fn parse(raw: &'a str) -> Self {
        match raw.trim() {
            "Running" => Self::Running,
            "NeedsLogin" => Self::NeedsLogin,
            "NoState" => Self::NoState,
            "NeedsMachineAuth" => Self::NeedsMachineAuth,
            "Stopped" => Self::Stopped,
            "Starting" => Self::Starting,
            other => Self::Other(other),
        }
    }
}

pub(crate) fn is_valid_https_probe_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    match url.scheme() {
        "https" => true,
        "http" => is_loopback_host(strip_brackets(host)),
        _ => false,
    }
}

pub(crate) fn validate_https_port(port: u16) -> Result<u16, String> {
    if port == 0 {
        return Err("--https-port must be between 1 and 65535".into());
    }
    Ok(port)
}

pub(crate) fn normalize_ui_base_path(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("ui.base_path must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return Ok(String::new());
    }
    if !trimmed.starts_with('/') {
        return Err(format!("ui.base_path '{trimmed}' must start with '/'"));
    }
    if trimmed.contains('?') || trimmed.contains('#') || trimmed.contains("//") {
        return Err(format!(
            "ui.base_path '{trimmed}' must not contain '//', query strings, or fragments"
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~'))
    {
        return Err(format!(
            "ui.base_path '{trimmed}' contains unsupported characters"
        ));
    }
    let stripped = trimmed.strip_suffix('/').unwrap_or(trimmed);
    if stripped.len() > MAX_BASE_PATH_BYTES {
        return Err(format!(
            "ui.base_path exceeds {MAX_BASE_PATH_BYTES} bytes"
        ));
    }
    for (idx, seg) in stripped[1..].split('/').enumerate() {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!(
                "ui.base_path '{trimmed}' must not contain empty, '.', or '..' segments"
            ));
        }
        if idx == 0 && seg.eq_ignore_ascii_case(".well-known") {
            return Err("ui.base_path must not start with '/.well-known'".into());
        }
    }
    Ok(stripped.to_string())
}

fn validate_loopback_bind(hints: Option<&ExistingConfigHints>) -> Result<String, String> {
    let Some(raw) = hints.and_then(|h| h.ui_bind.as_deref()).map(str::trim).filter(|s| !s.is_empty())
    else {
        return Ok(LOOPBACK_BIND.to_string());
    };
    let unbracketed = strip_brackets(raw);
    if !is_loopback_host(unbracketed) {
        // Wildcard binds (`0.0.0.0` / `::`) also listen on loopback and are safe alongside
        // Tailscale Serve when `[ui].device_auth = true` explicitly gates non-loopback peers.
        if hints.and_then(|h| h.ui_device_auth) == Some(true) {
            if unbracketed.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_unspecified()) {
                return Ok(LOOPBACK_BIND.to_string());
            }
            if unbracketed.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_unspecified()) {
                return Ok("[::1]".to_string());
            }
        }
        return Err(format!(
            "[ui].bind is set to non-loopback address '{raw}'. Tailscale Serve requires loopback binding (set [ui].bind = \"127.0.0.1\" or \"::1\", or omit bind / set [ui].device_auth = true with a wildcard bind) so imp ui is never exposed unauthenticated on LAN."
        ));
    }
    if unbracketed.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback()) {
        Ok("[::1]".to_string())
    } else if let Ok(v4) = unbracketed.parse::<Ipv4Addr>() {
        Ok(v4.to_string())
    } else {
        Ok(LOOPBACK_BIND.to_string())
    }
}

fn build_target_url(bind_host: &str, port: u16, base_path: &str) -> String {
    format!("http://{bind_host}:{port}{base_path}")
}

fn build_https_url(dns_name: &str, https_port: u16, base_path: &str) -> String {
    if https_port == DEFAULT_HTTPS_PORT {
        format!("https://{dns_name}{base_path}")
    } else {
        format!("https://{dns_name}:{https_port}{base_path}")
    }
}

fn build_serve_args(https_port: u16, base_path: &str, target_url: &str) -> Vec<String> {
    let mut args = vec![
        "serve".to_string(),
        "--bg".to_string(),
        format!("--https={https_port}"),
    ];
    if !base_path.is_empty() {
        args.push(format!("--set-path={base_path}"));
    }
    args.push(target_url.to_string());
    args
}

fn build_serve_off_args(https_port: u16, base_path: &str) -> Vec<String> {
    let mut args = vec!["serve".to_string(), format!("--https={https_port}")];
    if !base_path.is_empty() {
        args.push(format!("--set-path={base_path}"));
    }
    args.push("off".to_string());
    args
}

fn shell_quote_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'.' | b'-'))
    {
        s.into_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn format_tailscale_cmd(socket: Option<&Path>, args: &[String]) -> String {
    match socket {
        Some(sock) => format!("tailscale --socket {} {}", shell_quote_path(sock), args.join(" ")),
        None => format!("tailscale {}", args.join(" ")),
    }
}

fn is_valid_dns_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || !host.contains('.') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn extract_tailscale_dns_name(status: &TailscaleStatus) -> Option<String> {
    let self_node = status.self_node.as_ref()?;
    let primary = self_node.dns_name.trim().trim_end_matches('.').to_ascii_lowercase();
    if is_valid_dns_hostname(&primary) {
        return Some(primary);
    }
    let host = self_node.host_name.trim().trim_matches('.');
    let suffix = status
        .current_tailnet
        .as_ref()
        .map(|t| t.magic_dns_suffix.trim().trim_matches('.'))
        .unwrap_or("");
    if !host.is_empty() && !suffix.is_empty() {
        let joined = format!("{host}.{suffix}").to_ascii_lowercase();
        if is_valid_dns_hostname(&joined) {
            return Some(joined);
        }
    }
    None
}

fn clean_tailnet_name(status: &TailscaleStatus) -> Option<String> {
    let raw = status.current_tailnet.as_ref()?.name.trim();
    (!raw.is_empty() && raw.len() <= 128 && !raw.chars().any(char::is_control))
        .then(|| raw.to_string())
}

fn clean_auth_url(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > 2048 || t.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let parsed = reqwest::Url::parse(t).ok()?;
    (parsed.scheme() == "https" && parsed.host_str().is_some()).then(|| t.to_string())
}

/// Parses an RFC 3339 timestamp into Unix epoch seconds (returns `None` for Go zero `0001-01-01`).
pub(crate) fn parse_rfc3339_epoch_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let dt = DateTime::parse_from_rfc3339(s).ok()?;
    (dt.year() > 1).then(|| dt.timestamp())
}

fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn is_key_expired_now(status: &TailscaleStatus) -> bool {
    let Some(raw) = status.self_node.as_ref().map(|s| s.key_expiry.as_str()) else {
        return false;
    };
    parse_rfc3339_epoch_secs(raw).is_some_and(|exp| exp <= now_epoch_secs())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TailscaleTarget {
    bin: PathBuf,
    socket: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy)]
struct TailscaleExecPolicy {
    rollback_on_unopened: bool,
    auto_install: bool,
    auto_start: bool,
    show_progress: bool,
    allow_interactive: bool,
}

fn emit_progress(policy: TailscaleExecPolicy, msg: &str) {
    if policy.show_progress {
        eprintln!("[imp-setup] {msg}");
    }
}

struct TsCmdResult {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn build_scrubbed_cmd(env: &SetupEnv, program: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    scrub_std_child_env(&mut cmd, &[]);
    if let Some(ref home) = env.home {
        cmd.env("HOME", home);
    }
    if let Some(ref xdg) = env.xdg_config_home {
        cmd.env("XDG_CONFIG_HOME", xdg);
    }
    if let Some(ref xdg) = env.xdg_state_home {
        cmd.env("XDG_STATE_HOME", xdg);
    }
    if let Some(ref path) = env.path {
        cmd.env("PATH", path);
    } else {
        cmd.env_remove("PATH");
    }
    cmd
}

/// Executes a helper subprocess in its own process group with scrubbed secret env vars and a
/// bounded wall-clock timeout so a wedged daemon cannot hang setup or `install.sh --yes`.
async fn run_env_cmd(
    env: &SetupEnv,
    program: &Path,
    args: &[&OsStr],
    label: &str,
    timeout: Duration,
) -> Result<TsCmdResult, String> {
    let mut cmd = build_scrubbed_cmd(env, program);
    cmd.args(args);
    match run_command_pgid(cmd, None, timeout, None).await {
        Ok(CommandRunOutcome::Exited { code, stdout, stderr }) => {
            Ok(TsCmdResult { code, stdout, stderr })
        }
        Ok(CommandRunOutcome::TimedOut) => Err(format!(
            "timed out after {}s waiting for '{label}'",
            timeout.as_secs().max(1),
        )),
        Ok(CommandRunOutcome::Cancelled) => Err(format!("cancelled '{label}'")),
        Err(e) => Err(format!("failed to run '{label}': {e}")),
    }
}

async fn run_tailscale_cmd(
    env: &SetupEnv,
    target: &TailscaleTarget,
    args: &[&str],
    timeout: Duration,
) -> Result<TsCmdResult, String> {
    let mut full_args: Vec<&OsStr> = Vec::with_capacity(args.len() + 2);
    if let Some(ref sock) = target.socket {
        full_args.push(OsStr::new("--socket"));
        full_args.push(sock.as_os_str());
    }
    for arg in args {
        full_args.push(OsStr::new(arg));
    }
    let label = format!("tailscale {}", args.join(" "));
    run_env_cmd(env, &target.bin, &full_args, &label, timeout).await
}

async fn run_interactive_cmd(
    env: &SetupEnv,
    program: &Path,
    args: &[&OsStr],
    label: &str,
    timeout: Duration,
) -> Result<i32, String> {
    let mut std_cmd = build_scrubbed_cmd(env, program);
    std_cmd
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let mut cmd = tokio::process::Command::from(std_cmd);
    cmd.kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to run '{label}': {e}"))?;
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => Ok(status.code().unwrap_or(1)),
        Ok(Err(e)) => Err(format!("failed waiting for '{label}': {e}")),
        Err(_) => {
            let _ = child.kill().await;
            Err(format!(
                "timed out after {}s waiting for '{label}'",
                timeout.as_secs().max(1),
            ))
        }
    }
}

fn check_status_tailnet_lock_unsigned(status: &TailscaleStatus) -> Option<String> {
    let self_key = status
        .self_node
        .as_ref()
        .map(|s| s.public_key.trim())
        .filter(|s| !s.is_empty());
    let explicit_unsigned = status
        .self_node
        .as_ref()
        .and_then(|s| s.node_key_signed)
        == Some(false);
    let health_unsigned = status.health.iter().any(|h| {
        let lc = h.to_ascii_lowercase();
        lc.contains("tailnet lock")
            && (lc.contains("not signed") || lc.contains("unsigned") || lc.contains("locked"))
    });
    (explicit_unsigned || health_unsigned)
        .then(|| self_key.unwrap_or("<nodekey>").to_string())
}

async fn check_cli_tailnet_lock_unsigned(
    env: &SetupEnv,
    target: &TailscaleTarget,
    fallback_key: Option<&str>,
) -> Option<String> {
    let out = run_tailscale_cmd(
        env,
        target,
        &["lock", "status", "--json"],
        TAILSCALE_QUERY_TIMEOUT,
    )
    .await
    .ok()?;
    if out.code != 0 {
        return None;
    }
    let lock_st = serde_json::from_slice::<TailscaleLockStatus>(&out.stdout).ok()?;
    if lock_st.enabled && lock_st.node_key_signed == Some(false) {
        let key = if !lock_st.node_key.trim().is_empty() {
            lock_st.node_key.trim().to_string()
        } else {
            fallback_key.unwrap_or("<nodekey>").to_string()
        };
        return Some(key);
    }
    None
}

async fn check_tailnet_lock_unsigned(
    env: &SetupEnv,
    target: &TailscaleTarget,
    status: &TailscaleStatus,
) -> Option<String> {
    if let Some(key) = check_status_tailnet_lock_unsigned(status) {
        return Some(key);
    }
    let self_key = status
        .self_node
        .as_ref()
        .map(|s| s.public_key.trim())
        .filter(|s| !s.is_empty());
    check_cli_tailnet_lock_unsigned(env, target, self_key).await
}

fn macos_tailscale_app_present(env: &SetupEnv) -> bool {
    env.platform == ServicePlatform::MacOs && env.macos_tailscale_app.is_dir()
}

fn tailscale_missing_error(env: &SetupEnv, port: u16) -> String {
    tailscale_missing_error_for(
        env.platform,
        macos_tailscale_app_present(env),
        &env.macos_tailscale_app,
        port,
    )
}

fn tailscale_missing_error_for(
    platform: ServicePlatform,
    macos_app_present: bool,
    macos_app_path: &Path,
    port: u16,
) -> String {
    match platform {
        ServicePlatform::MacOs => {
            if macos_app_present {
                let app = macos_app_path.display();
                format!(
                    "tailscale CLI was not found in PATH, but {app} is installed. \
                     Enable CLI integration in Tailscale.app settings (or symlink {app}/Contents/MacOS/Tailscale into /usr/local/bin/tailscale), \
                     authenticate with 'tailscale up', then re-run 'imp up --tailscale --port {port}'."
                )
            } else {
                format!(
                    "tailscale CLI was not found in PATH. Install Tailscale with 'brew install tailscale' \
                     (or from https://tailscale.com/download/mac), \
                     authenticate with 'tailscale up', then re-run 'imp up --tailscale --port {port}'."
                )
            }
        }
        ServicePlatform::Linux => format!(
            "tailscale CLI was not found in PATH. Install Tailscale with \
             'curl -fsSL {DEFAULT_TAILSCALE_INSTALL_URL} | sh' (or from https://tailscale.com/download/linux \
             using your distribution's package repository), start and authenticate with \
             'sudo systemctl enable --now tailscaled && sudo tailscale up', \
             then re-run 'imp up --tailscale --port {port}'."
        ),
    }
}

fn tailscale_up_cmd(platform: ServicePlatform) -> &'static str {
    match platform {
        ServicePlatform::MacOs => "tailscale up",
        ServicePlatform::Linux => "sudo tailscale up",
    }
}

fn is_connection_refused(err: &reqwest::Error) -> bool {
    let mut cur: Option<&(dyn StdError + 'static)> = Some(err);
    while let Some(e) = cur {
        if let Some(io_err) = e.downcast_ref::<std::io::Error>() {
            if io_err.kind() == ErrorKind::ConnectionRefused {
                return true;
            }
        }
        cur = e.source();
    }
    false
}

async fn read_bounded_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
    cap_label: &str,
) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("read response: {}", e.without_url()))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("response exceeded {cap_label} cap"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn read_bounded_json(resp: reqwest::Response) -> Result<Value, String> {
    let buf = read_bounded_bytes(resp, MAX_WELL_KNOWN_BYTES, "64 KiB").await?;
    serde_json::from_slice(&buf).map_err(|e| format!("invalid JSON: {e}"))
}

fn parse_auth_modes(body: &Value) -> Vec<String> {
    body.get("auth_modes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

const MAX_PROXIED_STORE_PROBES: usize = 16;

struct ResolvedHandshake {
    instance_id: Option<String>,
    auth_modes: Vec<String>,
}

fn parse_instance_id(body: &Value) -> Option<String> {
    body.get("instance_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn is_valid_proxied_store_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=32).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

/// Extracts strictly confined same-origin relative proxied store mounts (`<ui_base>/stores/<id>`)
/// from a `StaticUiHost` (`role: "ui"`) discovery document. Never accepts external URLs or `//`.
fn extract_confined_proxied_stores(
    body: &Value,
    ui_base: &str,
) -> Result<Vec<(String, String)>, String> {
    let Some(stores) = body.get("stores").and_then(Value::as_array) else {
        return Err("UI host discovery response is missing 'stores' array".into());
    };
    let mut out = Vec::new();
    for entry in stores {
        if entry.get("proxied").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            return Err("UI host proxied store entry is missing 'id'".into());
        };
        if !is_valid_proxied_store_id(id) {
            return Err(format!("UI host proxied store has invalid id '{id}'"));
        }
        let Some(raw_url) = entry.get("url").and_then(Value::as_str) else {
            return Err(format!("UI host proxied store '{id}' is missing 'url'"));
        };
        if !raw_url.starts_with('/')
            || raw_url.starts_with("//")
            || raw_url.contains(['?', '#', '\\'])
            || raw_url.chars().any(char::is_control)
        {
            return Err(format!(
                "UI host proxied store '{id}' must use a same-origin relative path"
            ));
        }
        let clean = raw_url.trim_end_matches('/');
        let expected = format!("{ui_base}/stores/{id}");
        if clean != expected {
            return Err(format!(
                "UI host proxied store '{id}' path '{clean}' is outside '{expected}'"
            ));
        }
        if !out.iter().any(|(existing, _)| existing == id) {
            out.push((id.to_string(), expected));
        }
    }
    if out.is_empty() {
        return Err("UI host advertises no same-origin proxied stores".into());
    }
    if out.len() > MAX_PROXIED_STORE_PROBES {
        return Err(format!(
            "UI host advertises {} proxied stores (max {MAX_PROXIED_STORE_PROBES})",
            out.len()
        ));
    }
    Ok(out)
}

fn origin_of_url(raw: &str) -> Result<String, String> {
    let parsed = reqwest::Url::parse(raw).map_err(|e| format!("invalid probe URL '{raw}': {e}"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| format!("probe URL '{raw}' is missing host"))?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(format!("unsupported probe URL scheme '{scheme}'"));
    }
    Ok(match parsed.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

/// Resolves `(instance_id, auth_modes)` from an Impromptu `/.well-known/impromptu` payload.
/// For `StaticUiHost` (`role: "ui"`), performs a single confined same-origin hop to each proxied
/// `<base_path>/stores/<id>/.well-known/impromptu` and verifies `GET <mount>/api/auth/status`
/// without credentials returns `401`/`403` (so unhardened colocated loopback `auto_bearer`
/// injection, which returns `200` while advertising `["bearer_token"]`, is treated as
/// unauthenticated). When `allow_loopback_proxy_gated` is `true` (direct local loopback probe
/// only, never the HTTPS cert-readiness probe), a supervised `imp up` response carrying
/// `x-imp-loopback-auto-auth: proxy-gated` with `device_pair` enabled is accepted only if a
/// second forwarded probe (`X-Forwarded-For` + `X-Forwarded-Proto: https`) returns `401`/`403`.
async fn resolve_impromptu_handshake(
    client: &reqwest::Client,
    probe_url: &str,
    body: &Value,
    allow_loopback_proxy_gated: bool,
) -> Result<ResolvedHandshake, String> {
    if body.get("role").and_then(Value::as_str) != Some("ui") {
        return Ok(ResolvedHandshake {
            instance_id: parse_instance_id(body),
            auth_modes: parse_auth_modes(body),
        });
    }
    let origin = origin_of_url(probe_url)?;
    let raw_bp = body.get("base_path").and_then(Value::as_str).unwrap_or("");
    let ui_base = normalize_ui_base_path(raw_bp)?;
    if let Ok(parsed) = reqwest::Url::parse(probe_url) {
        if let Some(prefix) = parsed.path().strip_suffix("/.well-known/impromptu") {
            let clean_prefix = prefix.trim_end_matches('/');
            if !clean_prefix.is_empty() && clean_prefix != ui_base {
                return Err(format!(
                    "UI host base_path '{ui_base}' does not match probed prefix '{clean_prefix}'"
                ));
            }
        }
    }
    let proxied = extract_confined_proxied_stores(body, &ui_base)?;

    let mut primary_id = proxied[0].0.clone();
    if proxied.len() > 1 {
        let cfg_url = format!("{origin}{ui_base}/config.json");
        if let Ok(resp) = client.get(&cfg_url).send().await {
            if resp.status().is_success() {
                if let Ok(cfg_body) = read_bounded_json(resp).await {
                    if let Some(def) = cfg_body.get("default_store").and_then(Value::as_str) {
                        if proxied.iter().any(|(id, _)| id == def) {
                            primary_id = def.to_string();
                        }
                    }
                }
            }
        }
    }

    let mut primary_instance_id = None;
    let mut primary_auth_modes = Vec::new();
    let mut all_auth_enforced = true;
    for (id, mount) in &proxied {
        let hello_url = format!("{origin}{mount}/.well-known/impromptu");
        let resp = client
            .get(&hello_url)
            .send()
            .await
            .map_err(|e| format!("{hello_url} failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("{hello_url} returned HTTP {}", resp.status().as_u16()));
        }
        let store_body = read_bounded_json(resp)
            .await
            .map_err(|e| format!("{hello_url}: {e}"))?;
        if store_body.get("service").and_then(Value::as_str) != Some("impromptu") {
            return Err(format!("{hello_url} did not return service=\"impromptu\""));
        }
        if store_body.get("role").and_then(Value::as_str) == Some("ui") {
            return Err(format!("{hello_url} returned nested role=\"ui\" discovery"));
        }
        let modes = parse_auth_modes(&store_body);
        let status_url = format!("{origin}{mount}/api/auth/status");
        let is_auth_rejected = |st: reqwest::StatusCode| {
            matches!(st, reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN)
        };
        let enforced = match client.get(&status_url).send().await {
            Ok(sr) if is_auth_rejected(sr.status()) => true,
            Ok(sr)
                if allow_loopback_proxy_gated
                    && sr.status() == reqwest::StatusCode::OK
                    && has_device_pair_auth_mode(&modes)
                    && sr
                        .headers()
                        .get(COLOCATED_LOOPBACK_AUTO_AUTH_HEADER)
                        .and_then(|v| v.to_str().ok())
                        == Some(COLOCATED_LOOPBACK_AUTO_AUTH_PROXY_GATED) =>
            {
                client
                    .get(&status_url)
                    .header("x-forwarded-for", "100.64.0.1")
                    .header("x-forwarded-proto", "https")
                    .send()
                    .await
                    .is_ok_and(|fr| is_auth_rejected(fr.status()))
            }
            _ => false,
        };
        if !enforced || !has_device_or_token_auth_mode(&modes) {
            all_auth_enforced = false;
        }
        if *id == primary_id {
            primary_instance_id = parse_instance_id(&store_body);
            primary_auth_modes = modes;
        }
    }

    Ok(ResolvedHandshake {
        instance_id: primary_instance_id,
        auth_modes: if all_auth_enforced { primary_auth_modes } else { Vec::new() },
    })
}

pub(crate) async fn probe_local_ui_port(
    bind_host: &str,
    port: u16,
    base_path: &str,
) -> LocalUiProbe {
    let url = format!("http://{bind_host}:{port}{base_path}/.well-known/impromptu");
    let client = match reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(LOCAL_PREFLIGHT_TIMEOUT)
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return LocalUiProbe {
                running: false,
                foreign: true,
                foreign_detail: Some(format!("failed to build loopback preflight HTTP client: {e}")),
                instance_id: None,
                auth_modes: Vec::new(),
            };
        }
    };

    match client.get(&url).send().await {
        Err(e) if is_connection_refused(&e) => LocalUiProbe {
            running: false,
            foreign: false,
            foreign_detail: None,
            instance_id: None,
            auth_modes: Vec::new(),
        },
        Err(e) => LocalUiProbe {
            running: false,
            foreign: true,
            foreign_detail: Some(format!("non-HTTP or unresponsive service on {bind_host}:{port} ({e})")),
            instance_id: None,
            auth_modes: Vec::new(),
        },
        Ok(resp) => {
            let status = resp.status();
            if !status.is_success() {
                return LocalUiProbe {
                    running: false,
                    foreign: true,
                    foreign_detail: Some(format!(
                        "{url} returned HTTP {} (expected 200 with service=\"impromptu\")",
                        status.as_u16()
                    )),
                    instance_id: None,
                    auth_modes: Vec::new(),
                };
            }
            match read_bounded_json(resp).await {
                Ok(body) if body.get("service").and_then(Value::as_str) == Some("impromptu") => {
                    let (instance_id, auth_modes) = match resolve_impromptu_handshake(
                        &client,
                        &url,
                        &body,
                        is_loopback_host(bind_host),
                    )
                    .await
                    {
                        Ok(hs) => (hs.instance_id, hs.auth_modes),
                        Err(_) => (None, Vec::new()),
                    };
                    LocalUiProbe {
                        running: true,
                        foreign: false,
                        foreign_detail: None,
                        instance_id,
                        auth_modes,
                    }
                }
                Ok(body) => {
                    let svc = body
                        .get("service")
                        .and_then(Value::as_str)
                        .unwrap_or("<missing>");
                    LocalUiProbe {
                        running: false,
                        foreign: true,
                        foreign_detail: Some(format!(
                            "{url} reported service={svc:?} instead of \"impromptu\""
                        )),
                        instance_id: None,
                        auth_modes: Vec::new(),
                    }
                }
                Err(e) => LocalUiProbe {
                    running: false,
                    foreign: true,
                    foreign_detail: Some(format!("{url} returned non-Impromptu body ({e})")),
                    instance_id: None,
                    auth_modes: Vec::new(),
                },
            }
        }
    }
}

pub(crate) fn has_device_or_token_auth_mode(modes: &[String]) -> bool {
    modes.iter().any(|m| {
        matches!(
            m.as_str(),
            "device_pair" | "device" | "bearer_token" | "token"
        )
    })
}

pub(crate) fn has_device_pair_auth_mode(modes: &[String]) -> bool {
    modes
        .iter()
        .any(|m| matches!(m.as_str(), "device_pair" | "device"))
}

async fn wait_for_https_cert_ready(
    env: &SetupEnv,
    https_url: &str,
    expected_instance_id: Option<&str>,
    allow_unauthenticated: bool,
) -> Result<(), String> {
    let probe_url = match env.https_probe_url_override.as_deref() {
        Some(raw) => {
            if !is_valid_https_probe_url(raw) {
                return Err(format!(
                    "invalid https_probe_url_override '{raw}': expected https:// or loopback http:// URL"
                ));
            }
            raw.to_string()
        }
        None => format!("{}/.well-known/impromptu", https_url.trim_end_matches('/')),
    };
    let clamped_timeout = env
        .https_probe_timeout
        .clamp(Duration::from_millis(10), Duration::from_secs(300));
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(CERT_PROBE_REQ_TIMEOUT.min(clamped_timeout.max(Duration::from_millis(100))))
        .build()
        .map_err(|e| format!("failed to build HTTPS probe client: {e}"))?;

    let now = tokio::time::Instant::now();
    let deadline = now
        .checked_add(clamped_timeout)
        .unwrap_or(now + DEFAULT_CERT_READY_TIMEOUT);
    let mut last_err: Option<String> = None;
    loop {
        let attempt = tokio::time::timeout_at(deadline, async {
            match client.get(&probe_url).send().await {
                Ok(resp) if resp.status().is_success() => match read_bounded_json(resp).await {
                    Ok(body) => {
                        if body.get("service").and_then(Value::as_str) != Some("impromptu") {
                            Err(format!("{probe_url} did not return service=\"impromptu\""))
                        } else {
                            match resolve_impromptu_handshake(&client, &probe_url, &body, false)
                                .await
                            {
                                Err(e) => Err(format!("{probe_url}: {e}")),
                                Ok(hs) => {
                                    let got_id = hs.instance_id.as_deref().unwrap_or("");
                                    if let Some(want_id) =
                                        expected_instance_id.filter(|want| got_id != *want)
                                    {
                                        Err(format!(
                                            "{probe_url} returned instance_id '{got_id}' (expected '{want_id}')"
                                        ))
                                    } else if allow_unauthenticated
                                        || has_device_or_token_auth_mode(&hs.auth_modes)
                                    {
                                        Ok(())
                                    } else {
                                        Err(format!(
                                            "{probe_url} has no device/token auth enabled yet (auth_modes={:?}); restart imp ui to apply [ui] auth settings",
                                            hs.auth_modes
                                        ))
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => Err(format!("{probe_url}: {e}")),
                },
                Ok(resp) => Err(format!("{probe_url} returned HTTP {}", resp.status().as_u16())),
                Err(e) => Err(format!("{probe_url} failed: {e}")),
            }
        })
        .await;

        match attempt {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(err)) => last_err = Some(err),
            Err(_) => {
                if last_err.is_none() {
                    last_err = Some(format!("{probe_url} timed out"));
                }
                break;
            }
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let sleep_for = env.https_probe_retry_delay.min(deadline - now);
        if sleep_for.is_zero() {
            break;
        }
        tokio::time::sleep(sleep_for).await;
    }
    Err(last_err.unwrap_or_else(|| format!("{probe_url} timed out")))
}

fn proxy_matches_local(raw: &str, local_port: u16, base_path: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    if url.scheme() != "http" {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    if !is_loopback_host(strip_brackets(host)) {
        return false;
    }
    if url.port_or_known_default() != Some(local_port) {
        return false;
    }
    let norm_path = url.path().trim_end_matches('/');
    norm_path == base_path
}

fn parse_serve_host_port(key: &str) -> Option<(String, u16)> {
    let (host_raw, port_raw) = key.rsplit_once(':')?;
    let host = host_raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if !is_valid_dns_hostname(&host) {
        return None;
    }
    let port = port_raw.parse::<u16>().ok().filter(|&p| p >= 1)?;
    Some((host, port))
}

fn describe_serve_handler(h: &TsServeHandler) -> String {
    if let Some(ref p) = h.proxy {
        return p.clone();
    }
    if let Some(ref p) = h.path {
        return format!("file:{p}");
    }
    if h.text.is_some() {
        return "static-text".into();
    }
    "unknown-handler".into()
}

fn inspect_serve_config(
    cfg: &TsServeJson,
    https_port: u16,
    local_port: u16,
    base_path: &str,
    expected_dns_name: Option<&str>,
) -> ServeInspection {
    let mut same_target_mapped = false;
    let mut bg_same_target_for_host = false;
    let mut mapped_host = None;
    let mut bg_tcp_https = false;
    let mut conflict_target = None;
    let mut funnel_ports = Vec::new();
    let want_mount = if base_path.is_empty() { "/" } else { base_path };
    let port_key = https_port.to_string();

    for (is_bg, entry) in std::iter::once((true, cfg))
        .chain(cfg.foreground.values().map(|fg| (false, fg)))
    {
        for (hp, &enabled) in &entry.allow_funnel {
            if enabled {
                let p = hp
                    .rsplit_once(':')
                    .and_then(|(_, raw)| raw.parse::<u16>().ok())
                    .unwrap_or(DEFAULT_HTTPS_PORT);
                if !funnel_ports.contains(&p) {
                    funnel_ports.push(p);
                }
            }
        }
        if let Some(tcp) = entry.tcp.get(&port_key) {
            if is_bg && tcp.https == Some(true) {
                bg_tcp_https = true;
            }
            if let Some(ref fwd) = tcp.tcp_forward {
                if !fwd.trim().is_empty() && conflict_target.is_none() {
                    conflict_target = Some(format!("tcp:{fwd}"));
                }
            }
        }
        for (hp, web) in &entry.web {
            let Some((host, port)) = parse_serve_host_port(hp) else {
                continue;
            };
            if port != https_port {
                continue;
            }
            for (mount, handler) in &web.handlers {
                let norm_mount = if mount.len() > 1 {
                    mount.trim_end_matches('/')
                } else {
                    mount.as_str()
                };
                if norm_mount != want_mount {
                    continue;
                }
                if handler
                    .proxy
                    .as_deref()
                    .is_some_and(|p| proxy_matches_local(p, local_port, base_path))
                {
                    same_target_mapped = true;
                    let host_matches = expected_dns_name
                        .is_some_and(|want| host.eq_ignore_ascii_case(want));
                    if is_bg && host_matches {
                        bg_same_target_for_host = true;
                        mapped_host = Some(host.clone());
                    } else if mapped_host.is_none() {
                        mapped_host = Some(host.clone());
                    }
                } else if conflict_target.is_none() {
                    conflict_target = Some(describe_serve_handler(handler));
                }
            }
        }
    }
    funnel_ports.sort_unstable();
    ServeInspection {
        same_target_mapped,
        bg_same_target_for_host,
        mapped_host,
        bg_tcp_https,
        conflict_target,
        funnel_ports,
    }
}

async fn query_tailscale_serve_status(
    env: &SetupEnv,
    target: &TailscaleTarget,
) -> Result<TsServeJson, String> {
    let out = run_tailscale_cmd(
        env,
        target,
        &["serve", "status", "--json"],
        TAILSCALE_QUERY_TIMEOUT,
    )
    .await?;
    if out.code != 0 {
        let detail = summarize_output(&out.stdout, &out.stderr);
        if is_tailscale_permission_error(&detail) {
            return Err(format!(
                "'tailscale serve status --json' failed ({detail}). {}",
                tailscale_operator_hint(target.socket.as_deref())
            ));
        }
        let suffix = if detail.is_empty() {
            format!("exit code {}", out.code)
        } else {
            detail
        };
        return Err(format!("'tailscale serve status --json' failed ({suffix})."));
    }
    let trimmed = std::str::from_utf8(&out.stdout)
        .map_err(|e| format!("invalid UTF-8 from 'tailscale serve status --json': {e}"))?
        .trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(TsServeJson::default());
    }
    serde_json::from_str(trimmed)
        .map_err(|e| format!("failed to parse 'tailscale serve status --json': {e}"))
}

fn parsed_status_ok(res: &Result<TsCmdResult, String>) -> Option<TailscaleStatus> {
    let out = res.as_ref().ok()?;
    if out.code != 0 {
        return None;
    }
    serde_json::from_slice::<TailscaleStatus>(&out.stdout).ok()
}

fn tailscale_status_rank(res: &Result<TsCmdResult, String>) -> u8 {
    let Ok(out) = res else {
        return STATUS_RANK_UNREACHABLE;
    };
    if out.code != 0 {
        let detail = summarize_output(&out.stdout, &out.stderr);
        return if is_tailscale_permission_error(&detail) {
            STATUS_RANK_PERMISSION_DENIED
        } else {
            STATUS_RANK_UNREACHABLE
        };
    }
    let Ok(status) = serde_json::from_slice::<TailscaleStatus>(&out.stdout) else {
        return STATUS_RANK_UNREACHABLE;
    };
    if matches!(
        TailscaleBackendState::parse(&status.backend_state),
        TailscaleBackendState::Running
    ) {
        STATUS_RANK_RUNNING
    } else {
        STATUS_RANK_REACHABLE
    }
}

fn is_status_daemon_unreachable(res: &Result<TsCmdResult, String>) -> bool {
    let Ok(out) = res else {
        return false;
    };
    if out.code == 0 {
        return false;
    }
    let detail = summarize_output(&out.stdout, &out.stderr);
    !is_tailscale_permission_error(&detail) && is_tailscale_daemon_unreachable(&detail)
}

fn is_status_socket_retryable(res: &Result<TsCmdResult, String>) -> bool {
    let Ok(out) = res else {
        return false;
    };
    out.code != 0 && is_tailscale_socket_retryable(&summarize_output(&out.stdout, &out.stderr))
}

fn is_status_transient_starting(res: &Result<TsCmdResult, String>, include_no_state: bool) -> bool {
    parsed_status_ok(res).is_some_and(|st| match TailscaleBackendState::parse(&st.backend_state) {
        TailscaleBackendState::Starting => true,
        TailscaleBackendState::NoState => include_no_state,
        _ => false,
    })
}

fn is_daemon_settled(res: &Result<TsCmdResult, String>, include_no_state: bool) -> bool {
    let rank = tailscale_status_rank(res);
    rank == STATUS_RANK_RUNNING
        || rank == STATUS_RANK_PERMISSION_DENIED
        || (rank == STATUS_RANK_REACHABLE && !is_status_transient_starting(res, include_no_state))
}

/// Probes `env.tailscale_candidates()` (PATH `tailscale`, then macOS `Tailscale.app` CLI)
/// on their default sockets first, then discovers custom/known `tailscaled` Unix sockets
/// when a candidate reports a connection or permission error. Returns the target reporting
/// `BackendState == "Running"`, else the highest-ranked reachable/permission-denied target,
/// else the primary candidate's result.
async fn resolve_tailscale_target_with_status(
    env: &SetupEnv,
    timeout: Duration,
) -> Option<(TailscaleTarget, Result<TsCmdResult, String>)> {
    let candidates = env.tailscale_candidates();
    let primary_bin = candidates.first()?.clone();
    let total = candidates.len();
    let deadline = tokio::time::Instant::now() + timeout;
    let mut best: Option<(u8, TailscaleTarget, Result<TsCmdResult, String>)> = None;
    let mut saw_socket_retryable = false;
    for (idx, cand) in candidates.into_iter().enumerate() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let per_probe = if idx + 1 < total && remaining > Duration::from_millis(2) {
            remaining / 2
        } else {
            remaining
        };
        let target = TailscaleTarget { bin: cand, socket: None };
        let res = run_tailscale_cmd(env, &target, &["status", "--json"], per_probe).await;
        let rank = tailscale_status_rank(&res);
        if rank == STATUS_RANK_RUNNING {
            return Some((target, res));
        }
        if is_status_socket_retryable(&res) {
            saw_socket_retryable = true;
        }
        if best.as_ref().is_none_or(|(best_rank, _, _)| rank > *best_rank) {
            best = Some((rank, target, res));
        }
    }

    if saw_socket_retryable {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if !remaining.is_zero() {
            let ps_budget = (remaining / 2)
                .max(Duration::from_millis(1))
                .min(remaining)
                .min(TAILSCALE_PS_TIMEOUT);
            let discovery = TailscaleSocketDiscovery {
                ps_bin: env.find_executable("ps"),
                path: env.path.clone(),
                proc_dir: env.tailscale_proc_dir.clone(),
                known_sockets: env.tailscale_known_sockets.clone(),
                euid: env.euid,
            };
            let discovered = discover_tailscale_sockets(&discovery, ps_budget, None).await;
            let sock_total = discovered.sockets.len();
            for (idx, sock) in discovered.sockets.into_iter().enumerate() {
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                if rem.is_zero() {
                    break;
                }
                let per_probe = if idx + 1 < sock_total && rem > Duration::from_millis(2) {
                    rem / 2
                } else {
                    rem
                };
                let target = TailscaleTarget {
                    bin: primary_bin.clone(),
                    socket: Some(sock),
                };
                let res = run_tailscale_cmd(env, &target, &["status", "--json"], per_probe).await;
                let rank = tailscale_status_rank(&res);
                if rank == STATUS_RANK_RUNNING {
                    return Some((target, res));
                }
                if best.as_ref().is_none_or(|(best_rank, _, _)| rank > *best_rank) {
                    best = Some((rank, target, res));
                }
            }
            if let Some(denied) = discovered.permission_denied {
                if best
                    .as_ref()
                    .is_none_or(|(best_rank, _, _)| *best_rank < STATUS_RANK_PERMISSION_DENIED)
                {
                    let msg = format!("permission denied accessing {}", denied.display());
                    best = Some((
                        STATUS_RANK_PERMISSION_DENIED,
                        TailscaleTarget { bin: primary_bin, socket: Some(denied) },
                        Ok(TsCmdResult { code: 1, stdout: Vec::new(), stderr: msg.into_bytes() }),
                    ));
                }
            }
        }
    }

    best.map(|(_, target, res)| (target, res))
}

async fn poll_tailscale_ready(
    env: &SetupEnv,
    include_no_state: bool,
) -> Option<(TailscaleTarget, Result<TsCmdResult, String>)> {
    let deadline = tokio::time::Instant::now() + env.tailscale_start_timeout;
    let mut last = None;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let probe_budget = remaining.min(TAILSCALE_QUERY_TIMEOUT);
        if let Some((target, res)) = resolve_tailscale_target_with_status(env, probe_budget).await {
            if is_daemon_settled(&res, include_no_state) {
                return Some((target, res));
            }
            last = Some((target, res));
        }
        let after = deadline.saturating_duration_since(tokio::time::Instant::now());
        if after.is_zero() {
            break;
        }
        tokio::time::sleep(env.tailscale_start_retry_delay.min(after)).await;
    }
    last
}

/// Privilege mode used to execute the official Tailscale installer script on Linux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxInstallPrivilege {
    /// Already running as effective UID 0; invoke `sh` directly.
    Root,
    /// Non-root with verified `sudo -n true`; invoke `sudo -n sh` without prompting.
    SudoPasswordless { sudo_bin: PathBuf },
    /// Non-root on an interactive TTY; invoke `sudo sh` with inherited stdio.
    SudoInteractive { sudo_bin: PathBuf },
}

/// Platform-native strategy selected to install Tailscale when no CLI binary is found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailscaleInstallPlan {
    /// macOS Homebrew formula (`brew install tailscale`), installing `tailscale` and `tailscaled`
    /// without GUI approval prompts so daemon auto-start can follow with `brew services start`.
    MacOsHomebrew { brew_bin: PathBuf },
    /// Linux official Tailscale installer script fetched to a private temp file and run via `sh`.
    LinuxOfficialScript {
        sh_bin: PathBuf,
        install_url: String,
        privilege: LinuxInstallPrivilege,
    },
}

impl TailscaleInstallPlan {
    fn label(&self) -> String {
        match self {
            Self::MacOsHomebrew { .. } => "brew install tailscale".to_string(),
            Self::LinuxOfficialScript { install_url, privilege, .. } => {
                let prefix = match privilege {
                    LinuxInstallPrivilege::Root => "sh",
                    LinuxInstallPrivilege::SudoPasswordless { .. } => "sudo -n sh",
                    LinuxInstallPrivilege::SudoInteractive { .. } => "sudo sh",
                };
                format!("{prefix} {}", sanitize_url_for_log(install_url))
            }
        }
    }
}

struct TailscaleInstallProbe<'a> {
    os: &'a str,
    euid: u32,
    allow_interactive: bool,
    macos_app_present: bool,
    macos_app_path: &'a Path,
    brew_bin: Option<PathBuf>,
    sh_bin: Option<PathBuf>,
    sudo_bin: Option<PathBuf>,
    sudo_passwordless: bool,
    install_url: &'a str,
    port: u16,
}

fn sanitize_url_for_log(raw: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(raw.trim()) else {
        return "<invalid-url>".to_string();
    };
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.set_query(None);
    parsed.set_fragment(None);
    parsed.to_string()
}

fn is_allowed_install_redirect(require_https: bool, next: &reqwest::Url) -> bool {
    if require_https {
        next.scheme() == "https" && next.host_str().is_some()
    } else {
        is_valid_https_probe_url(next.as_str())
    }
}

fn validate_install_script_bytes(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("downloaded Tailscale installer script was empty".to_string());
    }
    if !bytes.starts_with(b"#!") {
        return Err(
            "downloaded Tailscale installer did not start with a '#!' shell header".to_string(),
        );
    }
    if bytes.contains(&0) {
        return Err("downloaded Tailscale installer contained unexpected NUL bytes".to_string());
    }
    Ok(())
}

fn select_tailscale_install_plan(
    probe: &TailscaleInstallProbe<'_>,
) -> Result<TailscaleInstallPlan, String> {
    let platform = ServicePlatform::from_os(probe.os).map_err(|err| {
        format!(
            "{err}. Install Tailscale from https://tailscale.com/download, \
             authenticate with 'tailscale up', then re-run 'imp up --tailscale --port {}'.",
            probe.port
        )
    })?;
    let missing = tailscale_missing_error_for(
        platform,
        probe.macos_app_present,
        probe.macos_app_path,
        probe.port,
    );
    match platform {
        ServicePlatform::MacOs => {
            if probe.macos_app_present {
                return Err(missing);
            }
            if probe.euid == 0 {
                return Err(format!(
                    "cannot auto-install Tailscale with Homebrew while running as root; \
                     re-run as a non-root user. {missing}"
                ));
            }
            match probe.brew_bin.clone() {
                Some(brew_bin) => Ok(TailscaleInstallPlan::MacOsHomebrew { brew_bin }),
                None => Err(format!(
                    "Homebrew ('brew') was not found, so Tailscale could not be installed automatically. {missing}"
                )),
            }
        }
        ServicePlatform::Linux => {
            if !is_valid_https_probe_url(probe.install_url) {
                return Err(format!(
                    "invalid Tailscale installer URL: expected https:// or loopback http:// URL. {missing}"
                ));
            }
            let privilege = if probe.euid == 0 {
                LinuxInstallPrivilege::Root
            } else {
                match probe.sudo_bin.clone() {
                    Some(sudo_bin) if probe.sudo_passwordless => {
                        LinuxInstallPrivilege::SudoPasswordless { sudo_bin }
                    }
                    Some(sudo_bin) if probe.allow_interactive => {
                        LinuxInstallPrivilege::SudoInteractive { sudo_bin }
                    }
                    Some(_) => {
                        return Err(format!(
                            "cannot auto-install Tailscale non-interactively without root or passwordless sudo. {missing}"
                        ));
                    }
                    None => {
                        return Err(format!(
                            "cannot auto-install Tailscale without root privileges or 'sudo' in PATH. {missing}"
                        ));
                    }
                }
            };
            let Some(sh_bin) = probe.sh_bin.clone() else {
                return Err(format!(
                    "cannot auto-install Tailscale because 'sh' was not found in PATH. {missing}"
                ));
            };
            Ok(TailscaleInstallPlan::LinuxOfficialScript {
                sh_bin,
                install_url: probe.install_url.trim().to_string(),
                privilege,
            })
        }
    }
}

async fn download_tailscale_install_script(install_url: &str) -> Result<Vec<u8>, String> {
    let display_url = sanitize_url_for_log(install_url);
    let parsed = reqwest::Url::parse(install_url)
        .map_err(|e| format!("invalid Tailscale installer URL ({display_url}): {e}"))?;
    let is_loopback_http = parsed.scheme() == "http"
        && parsed
            .host_str()
            .is_some_and(|h| is_loopback_host(strip_brackets(h)));
    let require_https = !is_loopback_http;
    let redirect_policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= MAX_INSTALL_REDIRECTS {
            return attempt.error("too many redirects");
        }
        if is_allowed_install_redirect(require_https, attempt.url()) {
            attempt.follow()
        } else {
            attempt.error("refusing redirect to disallowed installer URL scheme or host")
        }
    });
    let mut builder = reqwest::Client::builder()
        .redirect(redirect_policy)
        .timeout(TAILSCALE_INSTALL_DOWNLOAD_TIMEOUT);
    if is_loopback_http {
        builder = builder.no_proxy();
    }
    let client = builder
        .build()
        .map_err(|e| format!("failed to build Tailscale installer HTTP client: {e}"))?;
    let resp = client.get(parsed).send().await.map_err(|e| {
        let e = e.without_url();
        let detail = match e.source() {
            Some(src) => format!("{e} ({src})"),
            None => e.to_string(),
        };
        format!("failed to download Tailscale installer from {display_url}: {detail}")
    })?;
    if !resp.status().is_success() {
        return Err(format!(
            "failed to download Tailscale installer from {display_url}: HTTP {}",
            resp.status().as_u16()
        ));
    }
    let bytes = read_bounded_bytes(resp, MAX_INSTALL_SCRIPT_BYTES, "1 MiB")
        .await
        .map_err(|e| format!("failed to download Tailscale installer from {display_url}: {e}"))?;
    validate_install_script_bytes(&bytes)?;
    Ok(bytes)
}

async fn run_install_cmd(
    env: &SetupEnv,
    program: &Path,
    args: &[&OsStr],
    label: &str,
    interactive: bool,
) -> Result<(), String> {
    if interactive {
        let code = run_interactive_cmd(env, program, args, label, TAILSCALE_INSTALL_TIMEOUT).await?;
        if code != 0 {
            return Err(format!("failed to install Tailscale via '{label}' (exit {code})"));
        }
        return Ok(());
    }
    let out = run_env_cmd(env, program, args, label, TAILSCALE_INSTALL_TIMEOUT).await?;
    if out.code != 0 {
        let detail = summarize_output(&out.stdout, &out.stderr);
        if detail.is_empty() {
            return Err(format!(
                "failed to install Tailscale via '{label}' (exit {})",
                out.code
            ));
        }
        return Err(format!(
            "failed to install Tailscale via '{label}' (exit {}: {detail})",
            out.code
        ));
    }
    Ok(())
}

async fn try_install_tailscale(
    env: &SetupEnv,
    policy: TailscaleExecPolicy,
    port: u16,
) -> Result<String, String> {
    let install_url = env
        .tailscale_install_url_override
        .as_deref()
        .unwrap_or(DEFAULT_TAILSCALE_INSTALL_URL);
    let brew_bin = (env.platform == ServicePlatform::MacOs)
        .then(|| env.find_executable_with_fallback("brew"))
        .flatten();
    let sh_bin = (env.platform == ServicePlatform::Linux)
        .then(|| env.find_executable("sh"))
        .flatten();
    let sudo_bin = (env.platform == ServicePlatform::Linux && env.euid != 0)
        .then(|| env.find_executable("sudo"))
        .flatten();
    let sudo_passwordless = match sudo_bin.as_deref() {
        Some(sudo) if is_valid_https_probe_url(install_url) => run_env_cmd(
            env,
            sudo,
            &[OsStr::new("-n"), OsStr::new("true")],
            "sudo -n true",
            TAILSCALE_QUERY_TIMEOUT,
        )
        .await
        .is_ok_and(|out| out.code == 0),
        _ => false,
    };
    let plan = select_tailscale_install_plan(&TailscaleInstallProbe {
        os: env.platform.as_os_str(),
        euid: env.euid,
        allow_interactive: policy.allow_interactive,
        macos_app_present: macos_tailscale_app_present(env),
        macos_app_path: &env.macos_tailscale_app,
        brew_bin,
        sh_bin,
        sudo_bin,
        sudo_passwordless,
        install_url,
        port,
    })?;
    let label = plan.label();
    emit_progress(
        policy,
        &format!("tailscale not found — installing Tailscale ({label})..."),
    );
    let missing = || tailscale_missing_error(env, port);
    match plan {
        TailscaleInstallPlan::MacOsHomebrew { brew_bin } => {
            run_install_cmd(
                env,
                &brew_bin,
                &[OsStr::new("install"), OsStr::new("tailscale")],
                &label,
                false,
            )
            .await
            .map_err(|e| format!("{e}. {}", missing()))?;
        }
        TailscaleInstallPlan::LinuxOfficialScript {
            sh_bin,
            install_url,
            privilege,
        } => {
            let script_bytes = download_tailscale_install_script(&install_url)
                .await
                .map_err(|e| format!("{e}. {}", missing()))?;
            let tmp_dir = tempfile::tempdir().map_err(|e| {
                format!(
                    "failed to create temporary directory for Tailscale installer: {e}. {}",
                    missing()
                )
            })?;
            let script_path = tmp_dir.path().join("tailscale-install.sh");
            write_file_atomic_mode(&script_path, &script_bytes, true).map_err(|e| {
                format!("failed to write Tailscale installer script: {e}. {}", missing())
            })?;
            let exec_res = match privilege {
                LinuxInstallPrivilege::Root => {
                    run_install_cmd(env, &sh_bin, &[script_path.as_os_str()], &label, false).await
                }
                LinuxInstallPrivilege::SudoPasswordless { sudo_bin } => {
                    run_install_cmd(
                        env,
                        &sudo_bin,
                        &[OsStr::new("-n"), sh_bin.as_os_str(), script_path.as_os_str()],
                        &label,
                        false,
                    )
                    .await
                }
                LinuxInstallPrivilege::SudoInteractive { sudo_bin } => {
                    run_install_cmd(
                        env,
                        &sudo_bin,
                        &[sh_bin.as_os_str(), script_path.as_os_str()],
                        &label,
                        true,
                    )
                    .await
                }
            };
            drop(tmp_dir);
            exec_res.map_err(|e| format!("{e}. {}", missing()))?;
        }
    }
    Ok(label)
}

struct DaemonStartOutcome {
    resolved: Option<(TailscaleTarget, Result<TsCmdResult, String>)>,
    hint_override: Option<String>,
}

async fn run_start_and_poll(
    env: &SetupEnv,
    policy: TailscaleExecPolicy,
    program: &Path,
    args: &[&OsStr],
    label: &str,
    interactive: bool,
) -> (bool, Option<(TailscaleTarget, Result<TsCmdResult, String>)>) {
    emit_progress(policy, &format!("Starting Tailscale daemon ({label})..."));
    let started = if interactive {
        run_interactive_cmd(env, program, args, label, TAILSCALE_INTERACTIVE_SUDO_TIMEOUT)
            .await
            .is_ok_and(|code| code == 0)
    } else {
        run_env_cmd(env, program, args, label, TAILSCALE_MUTATE_TIMEOUT)
            .await
            .is_ok_and(|out| out.code == 0)
    };
    if !started {
        return (false, None);
    }
    (true, poll_tailscale_ready(env, true).await)
}

fn outcome_is_settled(
    resolved: &Option<(TailscaleTarget, Result<TsCmdResult, String>)>,
) -> bool {
    resolved
        .as_ref()
        .is_some_and(|(_, res)| tailscale_status_rank(res) >= STATUS_RANK_PERMISSION_DENIED)
}

async fn try_start_with_sudo_fallback(
    env: &SetupEnv,
    policy: TailscaleExecPolicy,
    sudo_args: &[&OsStr],
    label: &str,
    last: &mut Option<(TailscaleTarget, Result<TsCmdResult, String>)>,
) -> bool {
    if env.euid == 0 {
        return false;
    }
    let Some(sudo_bin) = env.find_executable("sudo") else {
        return false;
    };
    let mut non_interactive_args = Vec::with_capacity(sudo_args.len() + 1);
    non_interactive_args.push(OsStr::new("-n"));
    non_interactive_args.extend_from_slice(sudo_args);
    let (sudo_n_ok, res) = run_start_and_poll(
        env,
        policy,
        &sudo_bin,
        &non_interactive_args,
        &format!("sudo -n {label}"),
        false,
    )
    .await;
    if res.is_some() {
        *last = res;
    }
    if outcome_is_settled(last) {
        return true;
    }
    if !sudo_n_ok && policy.allow_interactive {
        let (_, res) = run_start_and_poll(
            env,
            policy,
            &sudo_bin,
            sudo_args,
            &format!("sudo {label}"),
            true,
        )
        .await;
        if res.is_some() {
            *last = res;
        }
        return outcome_is_settled(last);
    }
    false
}

async fn try_start_tailscale_daemon(
    env: &SetupEnv,
    policy: TailscaleExecPolicy,
) -> DaemonStartOutcome {
    let mut last = None;
    let mut hint_override = None;
    match env.platform {
        ServicePlatform::MacOs => {
            if macos_tailscale_app_present(env) {
                if let Some(open_bin) = env.find_executable("open") {
                    let app_display = env.macos_tailscale_app.display();
                    let label = format!("open -ga {app_display}");
                    let (_, res) = run_start_and_poll(
                        env,
                        policy,
                        &open_bin,
                        &[OsStr::new("-ga"), env.macos_tailscale_app.as_os_str()],
                        &label,
                        false,
                    )
                    .await;
                    last = res;
                }
                if !outcome_is_settled(&last) {
                    hint_override = Some(format!(
                        "Start Tailscale with 'open -ga {}' and authenticate with 'tailscale up'",
                        env.macos_tailscale_app.display()
                    ));
                }
            } else if let (Some(brew_bin), Some(_)) = (
                env.find_executable_with_fallback("brew"),
                env.find_executable_with_fallback("tailscaled"),
            ) {
                let brew_args = [
                    OsStr::new("services"),
                    OsStr::new("start"),
                    OsStr::new("tailscale"),
                ];
                let (_, res) = run_start_and_poll(
                    env,
                    policy,
                    &brew_bin,
                    &brew_args,
                    "brew services start tailscale",
                    false,
                )
                .await;
                if res.is_some() {
                    last = res;
                }
                if !outcome_is_settled(&last) {
                    let sudo_args = [
                        brew_bin.as_os_str(),
                        OsStr::new("services"),
                        OsStr::new("start"),
                        OsStr::new("tailscale"),
                    ];
                    if !try_start_with_sudo_fallback(
                        env,
                        policy,
                        &sudo_args,
                        "brew services start tailscale",
                        &mut last,
                    )
                    .await
                        && env.euid != 0
                    {
                        hint_override = Some(
                            "tailscaled requires administrator privileges on macOS; run 'sudo brew services start tailscale'"
                                .to_string(),
                        );
                    }
                }
            } else if env.find_executable_with_fallback("tailscaled").is_some() {
                if Path::new(MACOS_TAILSCALED_LAUNCHD_PLIST).is_file() {
                    if let Some(launchctl_bin) = env.find_executable("launchctl") {
                        let args = [
                            OsStr::new("kickstart"),
                            OsStr::new("-k"),
                            OsStr::new(MACOS_TAILSCALED_LAUNCHD_TARGET),
                        ];
                        if env.euid == 0 {
                            let (_, res) = run_start_and_poll(
                                env,
                                policy,
                                &launchctl_bin,
                                &args,
                                "launchctl kickstart -k system/com.tailscale.tailscaled",
                                false,
                            )
                            .await;
                            last = res;
                        } else {
                            let sudo_args = [
                                launchctl_bin.as_os_str(),
                                OsStr::new("kickstart"),
                                OsStr::new("-k"),
                                OsStr::new(MACOS_TAILSCALED_LAUNCHD_TARGET),
                            ];
                            let _ = try_start_with_sudo_fallback(
                                env,
                                policy,
                                &sudo_args,
                                "launchctl kickstart -k system/com.tailscale.tailscaled",
                                &mut last,
                            )
                            .await;
                        }
                    }
                }
                if !outcome_is_settled(&last) && env.euid != 0 {
                    hint_override = Some(
                        "tailscaled requires administrator privileges on macOS; run 'sudo tailscaled install-system-daemon'"
                            .to_string(),
                    );
                }
            }
        }
        ServicePlatform::Linux => {
            if let Some(systemctl_bin) = env.find_executable("systemctl") {
                let args = [OsStr::new("start"), OsStr::new("tailscaled")];
                let (_, res) = run_start_and_poll(
                    env,
                    policy,
                    &systemctl_bin,
                    &args,
                    "systemctl start tailscaled",
                    false,
                )
                .await;
                if res.is_some() {
                    last = res;
                }
                if !outcome_is_settled(&last) {
                    let sudo_args = [
                        OsStr::new("systemctl"),
                        OsStr::new("start"),
                        OsStr::new("tailscaled"),
                    ];
                    let _ = try_start_with_sudo_fallback(
                        env,
                        policy,
                        &sudo_args,
                        "systemctl start tailscaled",
                        &mut last,
                    )
                    .await;
                }
            }
        }
    }
    DaemonStartOutcome { resolved: last, hint_override }
}

fn extract_first_https_url(text: &str) -> Option<String> {
    text.split_whitespace().find_map(clean_auth_url)
}

async fn try_open_browser(env: &SetupEnv, url: &str) {
    let opener = match env.platform {
        ServicePlatform::MacOs => "open",
        ServicePlatform::Linux => "xdg-open",
    };
    let Some(bin) = env.find_executable(opener) else {
        return;
    };
    let _ = run_env_cmd(
        env,
        &bin,
        &[OsStr::new(url)],
        opener,
        TAILSCALE_BROWSER_OPEN_TIMEOUT,
    )
    .await;
}

fn append_bounded_line(buf: &mut Vec<u8>, line: &str) {
    let remaining = MAX_STREAMED_UP_OUTPUT_BYTES.saturating_sub(buf.len());
    if remaining == 0 {
        return;
    }
    let bytes = line.as_bytes();
    let take = bytes.len().min(remaining);
    buf.extend_from_slice(&bytes[..take]);
    if buf.len() < MAX_STREAMED_UP_OUTPUT_BYTES {
        buf.push(b'\n');
    }
}

async fn run_tailscale_up_streaming(
    env: &SetupEnv,
    target: &TailscaleTarget,
    timeout: Duration,
    policy: TailscaleExecPolicy,
    opened_browser: &mut bool,
) -> Result<TsCmdResult, String> {
    let mut std_cmd = build_scrubbed_cmd(env, &target.bin);
    if let Some(ref sock) = target.socket {
        std_cmd.arg("--socket").arg(sock);
    }
    std_cmd
        .arg("up")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut cmd = tokio::process::Command::from(std_cmd);
    cmd.kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to run 'tailscale up': {e}"))?;
    let mut out_lines = child.stdout.take().map(|s| BufReader::new(s).lines());
    let mut err_lines = child.stderr.take().map(|s| BufReader::new(s).lines());
    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout;

    while out_lines.is_some() || err_lines.is_some() {
        let next = tokio::select! {
            _ = tokio::time::sleep_until(deadline) => {
                let _ = child.kill().await;
                return Err(format!(
                    "timed out after {}s waiting for 'tailscale up'",
                    timeout.as_secs().max(1)
                ));
            }
            res = async {
                match out_lines.as_mut() {
                    Some(lines) => lines.next_line().await,
                    None => std::future::pending().await,
                }
            } => (false, res),
            res = async {
                match err_lines.as_mut() {
                    Some(lines) => lines.next_line().await,
                    None => std::future::pending().await,
                }
            } => (true, res),
        };
        match next {
            (is_err, Ok(Some(line))) => {
                if policy.show_progress {
                    eprintln!("{line}");
                }
                append_bounded_line(if is_err { &mut stderr_buf } else { &mut stdout_buf }, &line);
                if !*opened_browser {
                    if let Some(url) = extract_first_https_url(&line) {
                        *opened_browser = true;
                        try_open_browser(env, &url).await;
                    }
                }
            }
            (true, _) => err_lines = None,
            (false, _) => out_lines = None,
        }
    }

    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    match tokio::time::timeout(remaining, child.wait()).await {
        Ok(Ok(status)) => Ok(TsCmdResult {
            code: status.code().unwrap_or(1),
            stdout: stdout_buf,
            stderr: stderr_buf,
        }),
        Ok(Err(e)) => Err(format!("failed waiting for 'tailscale up': {e}")),
        Err(_) => {
            let _ = child.kill().await;
            Err(format!(
                "timed out after {}s waiting for 'tailscale up'",
                timeout.as_secs().max(1)
            ))
        }
    }
}

async fn try_bring_tailscale_up(
    env: &SetupEnv,
    policy: TailscaleExecPolicy,
    target: &mut TailscaleTarget,
    status: &TailscaleStatus,
    is_needs_login: bool,
) -> (Result<TsCmdResult, String>, Option<String>) {
    let mut opened_browser = false;
    if let Some(url) = clean_auth_url(&status.auth_url) {
        emit_progress(policy, &format!("Authenticate Tailscale at: {url}"));
        if is_needs_login && policy.allow_interactive {
            opened_browser = true;
            try_open_browser(env, &url).await;
        }
    }
    let up_label = format_tailscale_cmd(target.socket.as_deref(), &["up".to_string()]);
    emit_progress(policy, &format!("Running '{up_label}'..."));
    let timeout = if is_needs_login
        && policy.allow_interactive
        && env.tailscale_start_timeout == DEFAULT_TAILSCALE_START_TIMEOUT
    {
        TAILSCALE_INTERACTIVE_LOGIN_TIMEOUT
    } else {
        env.tailscale_start_timeout
    };

    let mut up_res = if policy.allow_interactive {
        run_tailscale_up_streaming(env, target, timeout, policy, &mut opened_browser).await
    } else {
        run_tailscale_cmd(env, target, &["up"], timeout).await
    };

    if env.euid != 0 {
        let perm_denied = up_res.as_ref().is_ok_and(|out| {
            out.code != 0 && is_tailscale_permission_error(&summarize_output(&out.stdout, &out.stderr))
        });
        if perm_denied {
            if let Some(sudo_bin) = env.find_executable("sudo") {
                let mut base_args: Vec<&OsStr> = vec![target.bin.as_os_str()];
                if let Some(ref sock) = target.socket {
                    base_args.push(OsStr::new("--socket"));
                    base_args.push(sock.as_os_str());
                }
                base_args.push(OsStr::new("up"));
                if policy.allow_interactive {
                    emit_progress(policy, &format!("Running 'sudo {up_label}'..."));
                    if let Ok(0) =
                        run_interactive_cmd(env, &sudo_bin, &base_args, "sudo tailscale up", timeout)
                            .await
                    {
                        up_res = Ok(TsCmdResult {
                            code: 0,
                            stdout: Vec::new(),
                            stderr: Vec::new(),
                        });
                    }
                } else {
                    let mut sudo_n_args = Vec::with_capacity(base_args.len() + 1);
                    sudo_n_args.push(OsStr::new("-n"));
                    sudo_n_args.extend_from_slice(&base_args);
                    let sudo_n_res = run_env_cmd(
                        env,
                        &sudo_bin,
                        &sudo_n_args,
                        "sudo -n tailscale up",
                        timeout,
                    )
                    .await;
                    if sudo_n_res.as_ref().is_ok_and(|o| o.code == 0) {
                        up_res = sudo_n_res;
                    }
                }
            }
        }
    }

    let up_note = match &up_res {
        Ok(out) if out.code != 0 => {
            let detail = summarize_output(&out.stdout, &out.stderr);
            if is_tailscale_permission_error(&detail) {
                Some(tailscale_operator_hint(target.socket.as_deref()))
            } else if !detail.is_empty() {
                Some(format!("(automatic 'tailscale up' failed: {detail})"))
            } else {
                None
            }
        }
        Err(err) => Some(format!("(automatic 'tailscale up': {err})")),
        Ok(_) => None,
    };

    let mut fresh = run_tailscale_cmd(env, target, &["status", "--json"], TAILSCALE_QUERY_TIMEOUT).await;
    if is_status_transient_starting(&fresh, false) {
        if let Some((polled_target, polled)) = poll_tailscale_ready(env, false).await {
            *target = polled_target;
            fresh = polled;
        }
    }
    (fresh, up_note)
}

/// Bounded read-only check returning `true` when any candidate Tailscale CLI reports
/// `BackendState == "Running"` (used for non-fatal `imp up` auto-discovery).
#[cfg(all(
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
pub(crate) async fn probe_tailscale_running(env: &SetupEnv, timeout: Duration) -> bool {
    if env.tailscale_candidates().is_empty() {
        return false;
    }
    match tokio::time::timeout(timeout, resolve_tailscale_target_with_status(env, timeout)).await {
        Ok(Some((_, res))) => tailscale_status_rank(&res) == STATUS_RANK_RUNNING,
        _ => false,
    }
}

fn parse_tailscale_status_output(
    env: &SetupEnv,
    socket: Option<&Path>,
    out: Result<TsCmdResult, String>,
    port: u16,
    https_port: u16,
    base_path: &str,
    daemon_hint_override: Option<&str>,
) -> Result<VerifiedTailscaleInfo, String> {
    let up_cmd = tailscale_up_cmd(env.platform);
    let out = out?;
    if out.code != 0 {
        let detail = summarize_output(&out.stdout, &out.stderr);
        let suffix = if detail.is_empty() {
            format!("exit code {}", out.code)
        } else {
            detail.clone()
        };
        if is_tailscale_permission_error(&detail) {
            return Err(format!(
                "Tailscale socket permission denied ({suffix}). {} Then re-run 'imp up --tailscale --port {port}'.",
                tailscale_operator_hint(socket)
            ));
        }
        let daemon_hint = daemon_hint_override.unwrap_or(match env.platform {
            ServicePlatform::MacOs => {
                "Open Tailscale.app (or start tailscaled) and authenticate with 'tailscale up'"
            }
            ServicePlatform::Linux => {
                "Check 'systemctl status tailscaled', start tailscaled with 'sudo systemctl enable --now tailscaled', and authenticate with 'sudo tailscale up'"
            }
        });
        return Err(format!(
            "Tailscale is unavailable or daemon stopped ({suffix}). {daemon_hint}, \
             then re-run 'imp up --tailscale --port {port}'."
        ));
    }

    let status: TailscaleStatus = serde_json::from_slice(&out.stdout).map_err(|e| {
        format!(
            "failed to parse 'tailscale status --json' output ({e}). \
             Check 'tailscale status', run '{up_cmd}' if needed, and retry."
        )
    })?;
    let auth_suffix = clean_auth_url(&status.auth_url)
        .map(|u| format!(" (AuthURL: {u})"))
        .unwrap_or_default();

    match TailscaleBackendState::parse(&status.backend_state) {
        TailscaleBackendState::Running => {}
        TailscaleBackendState::NeedsLogin | TailscaleBackendState::NoState => {
            return Err(format!(
                "Tailscale is installed but not logged in (state: {}). \
                 Run '{up_cmd}' to authenticate{auth_suffix}, then re-run 'imp up --tailscale --port {port}'.",
                status.backend_state.trim()
            ));
        }
        TailscaleBackendState::Stopped => {
            return Err(format!(
                "Tailscale is currently stopped. Run '{up_cmd}' to connect{auth_suffix}, \
                 then re-run 'imp up --tailscale --port {port}'."
            ));
        }
        TailscaleBackendState::NeedsMachineAuth => {
            return Err(format!(
                "Tailscale device requires admin approval (state: NeedsMachineAuth). \
                 Approve this machine at https://login.tailscale.com/admin/machines, \
                 then re-run 'imp up --tailscale --port {port}'."
            ));
        }
        TailscaleBackendState::Starting => {
            return Err(format!(
                "Tailscale daemon is still starting. Wait a moment, check 'tailscale status', \
                 and re-run 'imp up --tailscale --port {port}'."
            ));
        }
        TailscaleBackendState::Other(state) => {
            let label = if state.is_empty() { "unknown" } else { state };
            return Err(format!(
                "Tailscale is not ready (state: {label}). Run '{up_cmd}' and check 'tailscale status'{auth_suffix}, \
                 then re-run 'imp up --tailscale --port {port}'."
            ));
        }
    }

    if is_key_expired_now(&status) {
        return Err(format!(
            "Tailscale node key has expired. Run '{up_cmd}' to re-authenticate{auth_suffix}, \
             then re-run 'imp up --tailscale --port {port}'."
        ));
    }

    if let Some(node_key) = check_status_tailnet_lock_unsigned(&status) {
        return Err(format!(
            "Tailnet Lock is enabled and this host's node key is unsigned ({node_key}). \
             On a signing device, run 'tailscale lock sign {node_key}', \
             then re-run 'imp up --tailscale --port {port}'."
        ));
    }

    if status
        .current_tailnet
        .as_ref()
        .and_then(|t| t.magic_dns_enabled)
        == Some(false)
    {
        return Err(format!(
            "MagicDNS is disabled on this tailnet. Enable MagicDNS and HTTPS Certificates at \
             https://login.tailscale.com/admin/dns, then re-run 'imp up --tailscale --port {port}'."
        ));
    }

    let dns_name = extract_tailscale_dns_name(&status).ok_or_else(|| {
        format!(
            "Tailscale is connected, but no MagicDNS hostname (Self.DNSName) was reported. \
             Enable MagicDNS and HTTPS Certificates at https://login.tailscale.com/admin/dns, \
             then re-run 'imp up --tailscale --port {port}'."
        )
    })?;

    if let Some(ref domains) = status.cert_domains {
        let matched = domains
            .iter()
            .any(|d| d.trim().trim_end_matches('.').eq_ignore_ascii_case(&dns_name));
        if !matched {
            return Err(format!(
                "Tailscale HTTPS Certificates are disabled on this tailnet (CertDomains does not include '{dns_name}'). \
                 Enable HTTPS Certificates at https://login.tailscale.com/admin/dns, \
                 then re-run 'imp up --tailscale --port {port}'."
            ));
        }
    }

    let https_url = build_https_url(&dns_name, https_port, base_path);
    let self_public_key = status
        .self_node
        .as_ref()
        .map(|s| s.public_key.trim())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    Ok(VerifiedTailscaleInfo {
        dns_name,
        tailnet_name: clean_tailnet_name(&status),
        https_url,
        self_public_key,
    })
}

fn generate_auth_token_hex() -> Result<String, String> {
    let mut buf = [0u8; AUTH_TOKEN_BYTES];
    let mut rng = fs::File::open("/dev/urandom")
        .map_err(|e| format!("failed to open /dev/urandom to generate [ui].auth_token: {e}"))?;
    rng.read_exact(&mut buf)
        .map_err(|e| format!("failed to read OS CSPRNG bytes for [ui].auth_token: {e}"))?;
    if buf.iter().all(|&b| b == 0) {
        return Err("OS CSPRNG returned all-zero bytes for [ui].auth_token".into());
    }
    Ok(hex::encode(buf))
}

/// Atomically writes `path` via a sibling `0600` temp file + rename so secrets in `config.toml`
/// are never readable by group/other, even when hardening an existing file with looser mode.
pub(crate) fn write_private_file_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to overwrite symlinked config file: {}",
                path.display()
            ));
        }
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("config path has no parent directory: {}", path.display()))?;
    ensure_private_dir(parent)?;
    write_file_atomic_mode(path, content, true)
}

pub(crate) struct UiConfigOutcome {
    pub(crate) config_updated: bool,
    pub(crate) updated_keys: Vec<String>,
    pub(crate) auth_token_generated: bool,
    pub(crate) allow_unauthenticated: bool,
    pub(crate) note: Option<String>,
}

pub(crate) struct UiConfigConvergeOpts<'a> {
    pub(crate) config_path: &'a Path,
    pub(crate) explicit_store: Option<&'a Path>,
    pub(crate) hints: Option<&'a ExistingConfigHints>,
    pub(crate) port: u16,
    pub(crate) public_url: Option<&'a str>,
    pub(crate) add_loopback_trusted_proxies: bool,
    /// When set (explicit LAN opt-in only), writes `ui.bind = <ip>` and `ui.allow_remote = true`.
    pub(crate) lan_bind: Option<&'a str>,
    /// When true, sets `ui.device_auth = true` even if an `auth_token` already exists
    /// (still skipped when `ui.allow_unauthenticated = true`).
    pub(crate) force_device_auth: bool,
    pub(crate) dry_run: bool,
}

/// Ensures `config.toml` exists (`0600`) and converges `[ui]` Tailscale HTTPS + auth keys
/// (`trusted_proxies`, `public_url` incl. MagicDNS rename, `device_auth`, `auth_token`) without
/// altering unrelated user keys, custom proxy CIDRs, formatting, or comments.
fn ensure_tailscale_ui_config(
    env: &SetupEnv,
    config_path: &Path,
    explicit_store: Option<&Path>,
    hints: Option<&ExistingConfigHints>,
    port: u16,
    concrete_https_url: Option<&str>,
    dry_run: bool,
) -> Result<UiConfigOutcome, String> {
    converge_ui_pairing_config(
        env,
        UiConfigConvergeOpts {
            config_path,
            explicit_store,
            hints,
            port,
            public_url: concrete_https_url,
            add_loopback_trusted_proxies: true,
            lan_bind: None,
            force_device_auth: false,
            dry_run,
        },
    )
}

/// Ensures `config.toml` exists (`0600`) and converges `[ui]` pairing/auth keys without altering
/// unrelated user keys, custom proxy CIDRs, formatting, or comments.
pub(crate) fn converge_ui_pairing_config(
    env: &SetupEnv,
    opts: UiConfigConvergeOpts<'_>,
) -> Result<UiConfigOutcome, String> {
    let UiConfigConvergeOpts {
        config_path,
        explicit_store,
        hints,
        port,
        public_url: concrete_https_url,
        add_loopback_trusted_proxies,
        lan_bind,
        force_device_auth,
        dry_run,
    } = opts;
    let mut created = false;
    let mut new_state_dir: Option<PathBuf> = None;
    let raw = match fs::read_to_string(config_path) {
        Ok(existing) => existing,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            created = true;
            let store_path = match resolve_store_file(env, explicit_store, hints) {
                Ok(p) => p,
                Err(_) if explicit_store.is_none() => config_path
                    .parent()
                    .ok_or_else(|| format!("invalid config path: {}", config_path.display()))?
                    .join("store.db"),
                Err(e) => return Err(e),
            };
            new_state_dir = store_path.parent().map(Path::to_path_buf);
            render_starter_config(&store_path, port)?
        }
        Err(e) => return Err(format!("failed to read config {}: {e}", config_path.display())),
    };

    let mut doc = raw
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("failed to parse config {}: {e}", config_path.display()))?;
    if !doc.contains_key("ui") {
        doc.insert("ui", toml_edit::table());
    }
    let ui = doc
        .get_mut("ui")
        .and_then(toml_edit::Item::as_table_like_mut)
        .ok_or_else(|| format!("invalid [ui] in {}: expected table", config_path.display()))?;

    let mut updated_keys = Vec::new();
    let mut auth_token_generated = false;
    let mut note = None;

    // 1. Converge `ui.trusted_proxies` when requested: preserve existing operator CIDRs and append missing loopback CIDRs.
    if add_loopback_trusted_proxies {
        match ui.get_mut("trusted_proxies") {
            None => {
                let mut proxies = toml_edit::Array::new();
                for cidr in LOOPBACK_TRUSTED_PROXIES {
                    proxies.push(cidr);
                }
                ui.insert("trusted_proxies", toml_edit::value(proxies));
                updated_keys.push("ui.trusted_proxies".to_string());
            }
            Some(item) => {
                let arr = item.as_array_mut().ok_or_else(|| {
                    format!(
                        "invalid [ui].trusted_proxies in {}: expected array of CIDR strings",
                        config_path.display()
                    )
                })?;
                let existing: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                    .collect();
                let mut appended = false;
                for cidr in LOOPBACK_TRUSTED_PROXIES {
                    let bare = cidr.split('/').next().unwrap_or(cidr);
                    if !existing.iter().any(|e| e == cidr || e == bare) {
                        arr.push(cidr);
                        appended = true;
                    }
                }
                if appended {
                    updated_keys.push("ui.trusted_proxies".to_string());
                }
            }
        }
    }

    // 1b. Explicit LAN opt-in: bind the chosen LAN interface/port and enable `allow_remote`.
    if let Some(bind_ip) = lan_bind {
        if ui.get("bind").and_then(toml_edit::Item::as_str) != Some(bind_ip) {
            ui.insert("bind", toml_edit::value(bind_ip));
            updated_keys.push("ui.bind".to_string());
        }
        if ui.get("port").and_then(toml_edit::Item::as_integer) != Some(i64::from(port)) {
            ui.insert("port", toml_edit::value(i64::from(port)));
            updated_keys.push("ui.port".to_string());
        }
        if ui.get("allow_remote").and_then(toml_edit::Item::as_bool) != Some(true) {
            ui.insert("allow_remote", toml_edit::value(true));
            updated_keys.push("ui.allow_remote".to_string());
        }
    }

    // 2. Converge `ui.public_url` (including MagicDNS rename / --https-port / base_path drift).
    if let Some(url) = concrete_https_url {
        let cur = ui.get("public_url").and_then(toml_edit::Item::as_str);
        if cur != Some(url) {
            ui.insert("public_url", toml_edit::value(url));
            updated_keys.push("ui.public_url".to_string());
        }
    }

    let allow_unauthenticated = match ui.get("allow_unauthenticated") {
        None => false,
        Some(item) => item.as_bool().ok_or_else(|| {
            format!(
                "invalid [ui].allow_unauthenticated in {}: expected boolean",
                config_path.display()
            )
        })?,
    };

    if allow_unauthenticated {
        note = Some(
            "[ui].allow_unauthenticated is true; skipped device_auth and auth_token (any peer on your tailnet can access this server without signing in)."
                .to_string(),
        );
    } else {
        let has_config_token = match ui.get("auth_token") {
            Some(item) => {
                if item.as_str().is_none_or(|s| s.trim().is_empty()) {
                    return Err(format!(
                        "invalid [ui].auth_token in {}: expected non-empty string",
                        config_path.display()
                    ));
                }
                true
            }
            None => false,
        };
        let has_any_token = has_config_token || env.has_env_ui_token;
        match ui.get("device_auth") {
            None => {
                ui.insert("device_auth", toml_edit::value(true));
                updated_keys.push("ui.device_auth".to_string());
            }
            Some(item) => {
                let enabled = item.as_bool().ok_or_else(|| {
                    format!(
                        "invalid [ui].device_auth in {}: expected boolean",
                        config_path.display()
                    )
                })?;
                if !enabled && (force_device_auth || !has_any_token) {
                    ui.insert("device_auth", toml_edit::value(true));
                    updated_keys.push("ui.device_auth".to_string());
                } else if created && enabled {
                    updated_keys.push("ui.device_auth".to_string());
                }
            }
        }
        if !has_config_token {
            if env.has_env_ui_token {
                note = Some(
                    "IMP_UI_TOKEN/IMP_UI_AUTH_TOKEN is set in the environment; left [ui].auth_token unset on disk (ensure any background service also receives that variable or set [ui].auth_token in config.toml)."
                        .to_string(),
                );
            } else {
                if !dry_run {
                    let token = generate_auth_token_hex()?;
                    ui.insert("auth_token", toml_edit::value(token));
                }
                auth_token_generated = true;
                updated_keys.push("ui.auth_token".to_string());
            }
        }
    }

    let config_updated = created || !updated_keys.is_empty();
    if !dry_run {
        if config_updated {
            if let Some(ref state_dir) = new_state_dir {
                ensure_private_dir(state_dir)?;
            }
            write_private_file_atomic(config_path, doc.to_string().as_bytes())?;
        } else if let Ok(meta) = fs::symlink_metadata(config_path) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to chmod symlinked config file: {}",
                    config_path.display()
                ));
            }
            #[cfg(unix)]
            if meta.is_file() {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(config_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
                    format!("failed to set 0600 mode on {}: {e}", config_path.display())
                })?;
            }
        }
    }

    Ok(UiConfigOutcome {
        config_updated,
        updated_keys,
        auth_token_generated,
        allow_unauthenticated,
        note,
    })
}

fn merge_warnings(primary: Option<String>, secondary: Option<String>) -> Option<String> {
    match (primary, secondary) {
        (Some(a), Some(b)) => Some(format!("{a} {b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub async fn setup_tailscale_status(
    env: &SetupEnv,
    opts: &TailscaleOpts,
) -> Result<TailscaleStatusReport, String> {
    let https_port = validate_https_port(opts.https_port)?;
    let config_path = resolve_config_file(env, opts.config.as_deref())?;
    let hints_cfg = read_existing_hints(&config_path)?;
    let port = resolve_effective_port(opts.port, hints_cfg.as_ref())?;
    let base_path = normalize_ui_base_path(
        hints_cfg
            .as_ref()
            .map(|h| h.ui_base_path.as_str())
            .unwrap_or(""),
    )?;
    let bind_host = validate_loopback_bind(hints_cfg.as_ref())
        .unwrap_or_else(|_| LOOPBACK_BIND.to_string());
    let target_url = build_target_url(&bind_host, port, &base_path);
    let public_url = hints_cfg.as_ref().and_then(|h| h.ui_public_url.clone());
    let allow_unauthenticated = hints_cfg.as_ref().is_some_and(|h| h.ui_allow_unauthenticated);
    let device_auth = hints_cfg
        .as_ref()
        .and_then(|h| h.ui_device_auth)
        .unwrap_or(!allow_unauthenticated);
    let has_token = hints_cfg.as_ref().is_some_and(|h| h.ui_has_auth_token) || env.has_env_ui_token;
    let auth_configured = device_auth || has_token;
    let allow_funnel = hints_cfg.as_ref().is_some_and(|h| h.ui_allow_funnel);
    let trusted_proxies_configured = hints_cfg.as_ref().is_some_and(|h| {
        h.ui_trusted_proxies
            .iter()
            .any(|p| p == "127.0.0.1/32" || p == "127.0.0.1" || p == "::1/128" || p == "::1")
    });
    let local_probe = probe_local_ui_port(&bind_host, port, &base_path).await;
    let app_present = macos_tailscale_app_present(env);

    let mut report = TailscaleStatusReport {
        state: "off".into(),
        tailscale_installed: false,
        macos_app_present: app_present,
        backend_state: None,
        dns_name: None,
        tailnet_name: None,
        key_expired: false,
        tailnet_lock_unsigned: false,
        magic_dns_enabled: None,
        cert_domains_enabled: None,
        serve_active: false,
        serve_conflict: None,
        funnel_active: false,
        funnel_ports: Vec::new(),
        https_port,
        https_url: None,
        target_url,
        base_path: base_path.clone(),
        config_path,
        public_url: public_url.clone(),
        public_url_drift: false,
        device_auth,
        auth_configured,
        trusted_proxies_configured,
        allow_funnel,
        local_ui_running: local_probe.running,
        foreign_port_conflict: local_probe.foreign,
        hints: Vec::new(),
    };

    if let Err(bind_err) = validate_loopback_bind(hints_cfg.as_ref()) {
        report.hints.push(bind_err);
    }
    if local_probe.foreign {
        report.hints.push(format!(
            "Foreign non-Impromptu service detected on {bind_host}:{port} ({}). Choose a free --port.",
            local_probe.foreign_detail.as_deref().unwrap_or("unexpected response")
        ));
    }

    let Some((tailscale_bin, status_res)) =
        resolve_tailscale_target_with_status(env, TAILSCALE_QUERY_TIMEOUT).await
    else {
        report.state = "not_installed".into();
        report.hints.push(tailscale_missing_error(env, port));
        return Ok(report);
    };
    report.tailscale_installed = true;

    let out = match status_res {
        Ok(o) if o.code == 0 => o,
        Ok(o) => {
            report.state = "daemon_stopped".into();
            let detail = summarize_output(&o.stdout, &o.stderr);
            if is_tailscale_permission_error(&detail) {
                report.hints.push(format!(
                    "Tailscale socket permission denied ({detail}). {}",
                    tailscale_operator_hint(tailscale_bin.socket.as_deref())
                ));
            } else {
                report.hints.push(format!(
                    "Tailscale daemon unavailable ({detail}). {}",
                    match env.platform {
                        ServicePlatform::MacOs => "Open Tailscale.app and run 'tailscale up'.",
                        ServicePlatform::Linux => "Run 'sudo systemctl enable --now tailscaled' and 'sudo tailscale up'.",
                    }
                ));
            }
            return Ok(report);
        }
        Err(e) => {
            report.state = "daemon_stopped".into();
            report.hints.push(e);
            return Ok(report);
        }
    };

    let Ok(ts_status) = serde_json::from_slice::<TailscaleStatus>(&out.stdout) else {
        report.state = "daemon_stopped".into();
        report.hints.push("Could not parse 'tailscale status --json'.".into());
        return Ok(report);
    };
    report.backend_state = Some(ts_status.backend_state.trim().to_string());
    report.dns_name = extract_tailscale_dns_name(&ts_status);
    report.tailnet_name = clean_tailnet_name(&ts_status);
    report.magic_dns_enabled = ts_status.current_tailnet.as_ref().and_then(|t| t.magic_dns_enabled);
    report.key_expired = is_key_expired_now(&ts_status);

    match TailscaleBackendState::parse(&ts_status.backend_state) {
        TailscaleBackendState::Running => {}
        TailscaleBackendState::NeedsMachineAuth => {
            report.state = "needs_machine_auth".into();
            report.hints.push("Approve this machine at https://login.tailscale.com/admin/machines.".into());
            return Ok(report);
        }
        TailscaleBackendState::Starting => {
            report.state = "daemon_stopped".into();
            report.hints.push("Tailscale daemon is still starting; retry shortly.".into());
            return Ok(report);
        }
        _ => {
            report.state = "needs_login".into();
            let auth_suffix = clean_auth_url(&ts_status.auth_url)
                .map(|u| format!(" (AuthURL: {u})"))
                .unwrap_or_default();
            report.hints.push(format!(
                "Run '{}' to sign in{auth_suffix}.",
                tailscale_up_cmd(env.platform)
            ));
            return Ok(report);
        }
    }

    if report.key_expired {
        report.state = "needs_login".into();
        report.hints.push(format!(
            "Tailscale node key expired; run '{}' to re-authenticate.",
            tailscale_up_cmd(env.platform)
        ));
        return Ok(report);
    }

    if let Some(node_key) = check_tailnet_lock_unsigned(env, &tailscale_bin, &ts_status).await {
        report.tailnet_lock_unsigned = true;
        report.state = "tailnet_lock_unsigned".into();
        report.hints.push(format!(
            "Sign this host's node key from a signing device: tailscale lock sign {node_key}"
        ));
        return Ok(report);
    }

    if report.magic_dns_enabled == Some(false) || report.dns_name.is_none() {
        report.state = "magic_dns_disabled".into();
        report.hints.push("Enable MagicDNS and HTTPS Certificates at https://login.tailscale.com/admin/dns.".into());
        return Ok(report);
    }

    let dns_name = report.dns_name.clone().unwrap_or_default();
    if let Some(ref domains) = ts_status.cert_domains {
        let ok = domains
            .iter()
            .any(|d| d.trim().trim_end_matches('.').eq_ignore_ascii_case(&dns_name));
        report.cert_domains_enabled = Some(ok);
    }
    let expected_https_url = build_https_url(&dns_name, https_port, &base_path);
    report.public_url_drift = public_url
        .as_deref()
        .is_some_and(|cfg_url| cfg_url != expected_https_url);
    if report.public_url_drift {
        report.hints.push(format!(
            "[ui].public_url differs from '{expected_https_url}'; re-run 'imp up --tailscale' to converge."
        ));
    }

    let serve_cfg = match query_tailscale_serve_status(env, &tailscale_bin).await {
        Ok(s) => s,
        Err(e) => {
            report.state = "daemon_stopped".into();
            report.hints.push(e);
            return Ok(report);
        }
    };
    let insp = inspect_serve_config(&serve_cfg, https_port, port, &base_path, Some(&dns_name));
    report.funnel_ports = insp.funnel_ports.clone();
    report.funnel_active = !insp.funnel_ports.is_empty();
    report.serve_active = insp.same_target_mapped;
    report.serve_conflict = insp.conflict_target.clone();
    if insp.same_target_mapped {
        let live_host = insp.mapped_host.as_deref().unwrap_or(&dns_name);
        report.https_url = Some(build_https_url(live_host, https_port, &base_path));
    }

    if insp.funnel_ports.contains(&https_port) || report.funnel_active {
        let fp = insp.funnel_ports.first().copied().unwrap_or(https_port);
        report.state = "funnel_warning".into();
        report.hints.push(format!(
            "Tailscale Funnel is enabled; disable public exposure with 'tailscale funnel --https={fp} off'."
        ));
    } else if let Some(ref conflict) = insp.conflict_target {
        report.state = "conflict".into();
        report.hints.push(format!(
            "Port {https_port} is already mapped to {conflict}; run 'imp up --tailscale --https-port 8443' or '--force'."
        ));
    } else if report.cert_domains_enabled == Some(false) {
        report.state = "certs_disabled".into();
        report.hints.push("Enable HTTPS Certificates at https://login.tailscale.com/admin/dns.".into());
    } else if insp.same_target_mapped {
        report.state = "active".into();
        if !auth_configured {
            report.hints.push("Enable [ui].device_auth = true (or run 'imp up --tailscale') before sharing on a tailnet.".into());
        }
        if !trusted_proxies_configured {
            report.hints.push("Add 127.0.0.1/32 and ::1/128 to [ui].trusted_proxies (or re-run 'imp up --tailscale').".into());
        }
        if !local_probe.running {
            report.hints.push("imp ui is not listening on loopback; start it with 'imp up --service' or 'imp up'.".into());
        }
    } else {
        report.state = "off".into();
        report.hints.push(format!(
            "Run 'imp up --tailscale --port {port}' to publish over private Tailscale HTTPS."
        ));
    }
    Ok(report)
}

pub async fn setup_tailscale_off_async(
    env: &SetupEnv,
    opts: &TailscaleOpts,
) -> Result<TailscaleOffReport, String> {
    let https_port = validate_https_port(opts.https_port)?;
    let config_path = resolve_config_file(env, opts.config.as_deref())?;
    let hints = read_existing_hints(&config_path)?;
    let port = resolve_effective_port(opts.port, hints.as_ref())?;
    let base_path = normalize_ui_base_path(
        hints
            .as_ref()
            .map(|h| h.ui_base_path.as_str())
            .unwrap_or(""),
    )?;
    let args = build_serve_off_args(https_port, &base_path);
    let mut command = format_tailscale_cmd(None, &args);

    if opts.dry_run {
        return Ok(TailscaleOffReport {
            dry_run: true,
            https_port,
            base_path,
            command,
            removed: false,
            already_off: false,
            config_path,
        });
    }

    let (tailscale_bin, _) = resolve_tailscale_target_with_status(env, TAILSCALE_QUERY_TIMEOUT)
        .await
        .ok_or_else(|| tailscale_missing_error(env, port))?;
    command = format_tailscale_cmd(tailscale_bin.socket.as_deref(), &args);
    let serve_cfg = query_tailscale_serve_status(env, &tailscale_bin).await?;
    let insp = inspect_serve_config(&serve_cfg, https_port, port, &base_path, None);

    if !insp.same_target_mapped {
        if let Some(ref conflict) = insp.conflict_target {
            if !opts.force {
                let mount = if base_path.is_empty() { "/" } else { &base_path };
                return Err(format!(
                    "Tailscale Serve https:{https_port}{mount} is mapped to a different upstream ({conflict}), not Impromptu; refusing to remove another service's handler."
                ));
            }
        } else {
            return Ok(TailscaleOffReport {
                dry_run: false,
                https_port,
                base_path,
                command,
                removed: false,
                already_off: true,
                config_path,
            });
        }
    }

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run_tailscale_cmd(env, &tailscale_bin, &arg_refs, TAILSCALE_MUTATE_TIMEOUT).await?;
    if out.code != 0 {
        let detail = summarize_output(&out.stdout, &out.stderr);
        let extra = if is_tailscale_permission_error(&detail) {
            format!(" {}", tailscale_operator_hint(tailscale_bin.socket.as_deref()))
        } else {
            String::new()
        };
        let suffix = if detail.is_empty() {
            format!("exit code {}", out.code)
        } else {
            detail
        };
        return Err(format!("'{command}' failed ({suffix}).{extra}"));
    }

    Ok(TailscaleOffReport {
        dry_run: false,
        https_port,
        base_path,
        command,
        removed: true,
        already_off: false,
        config_path,
    })
}

pub fn setup_tailscale_off(
    env: &SetupEnv,
    opts: &TailscaleOpts,
) -> Result<TailscaleOffReport, String> {
    block_on_setup_future(setup_tailscale_off_async(env, opts))
}

pub(crate) fn service_restart_hint(env: &SetupEnv) -> String {
    match env.platform {
        ServicePlatform::Linux => format!("systemctl --user restart {SYSTEMD_UNIT_NAME}"),
        ServicePlatform::MacOs => {
            format!("launchctl kickstart -k gui/{}/{LAUNCHD_LABEL}", env.euid)
        }
    }
}

pub(crate) const LIVE_UNAUTH_GATE_MARKER: &str = "without device or token authentication";

fn restore_config_snapshot(path: &Path, snapshot: Option<&[u8]>) -> Result<(), String> {
    match snapshot {
        Some(bytes) => write_private_file_atomic(path, bytes),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("failed to remove {}: {e}", path.display())),
        },
    }
}

pub async fn setup_tailscale_async(
    env: &SetupEnv,
    opts: &TailscaleOpts,
) -> Result<TailscaleReport, String> {
    let mut config_changed = false;
    setup_tailscale_inner(
        env,
        opts,
        TailscaleExecPolicy {
            rollback_on_unopened: false,
            auto_install: true,
            auto_start: true,
            show_progress: false,
            allow_interactive: env.stdin_is_tty,
        },
        &mut config_changed,
    )
    .await
}

/// Runs explicit CLI `imp up --tailscale` / `imp setup tailscale` with progress output
/// gated on text mode and interactive `sudo`/browser launch disabled in `--json` or
/// `--non-interactive` runs.
pub(crate) async fn setup_tailscale_cli_async(
    env: &SetupEnv,
    opts: &TailscaleOpts,
    show_progress: bool,
    allow_interactive: bool,
) -> Result<TailscaleReport, String> {
    let mut config_changed = false;
    setup_tailscale_inner(
        env,
        opts,
        TailscaleExecPolicy {
            rollback_on_unopened: false,
            auto_install: true,
            auto_start: true,
            show_progress,
            allow_interactive: allow_interactive && env.stdin_is_tty,
        },
        &mut config_changed,
    )
    .await
}

/// Runs [`setup_tailscale_async`] for unrequested auto-Tailscale discovery, rolling back
/// `config.toml` when no Serve route was opened (step-4b live-auth gate or non-zero
/// `tailscale serve --bg` exit). Never installs Tailscale, starts daemons, or runs
/// `tailscale up`. On timeout/cancellation where `serve --bg` may have already applied, keeps
/// the hardened config fail-closed and sets `config_changed = true`.
#[cfg(any(
    test,
    all(
        feature = "pkg-store",
        feature = "pkg-store-http",
        feature = "pkg-postgres-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
    )
))]
pub(crate) async fn setup_tailscale_auto_async(
    env: &SetupEnv,
    opts: &TailscaleOpts,
    config_changed: &mut bool,
) -> Result<TailscaleReport, String> {
    setup_tailscale_inner(
        env,
        opts,
        TailscaleExecPolicy {
            rollback_on_unopened: true,
            auto_install: false,
            auto_start: false,
            show_progress: false,
            allow_interactive: false,
        },
        config_changed,
    )
    .await
}

async fn setup_tailscale_inner(
    env: &SetupEnv,
    opts: &TailscaleOpts,
    policy: TailscaleExecPolicy,
    config_changed_out: &mut bool,
) -> Result<TailscaleReport, String> {
    let rollback_on_unopened = policy.rollback_on_unopened;
    let https_port = validate_https_port(opts.https_port)?;
    let config_path = resolve_config_file(env, opts.config.as_deref())?;
    let hints = read_existing_hints(&config_path)?;
    let port = resolve_effective_port(opts.port, hints.as_ref())?;
    let base_path = normalize_ui_base_path(
        hints
            .as_ref()
            .map(|h| h.ui_base_path.as_str())
            .unwrap_or(""),
    )?;
    let bind_host = validate_loopback_bind(hints.as_ref())?;
    let target_url = build_target_url(&bind_host, port, &base_path);
    let serve_args = build_serve_args(https_port, &base_path, &target_url);
    let mut command = format_tailscale_cmd(None, &serve_args);

    if opts.dry_run {
        let placeholder_url = build_https_url(PLACEHOLDER_TS_HOST, https_port, &base_path);
        let (https_url, concrete_url, tailnet_name) =
            match resolve_tailscale_target_with_status(env, TAILSCALE_QUERY_TIMEOUT).await {
                Some((target, status_res)) => {
                    command = format_tailscale_cmd(target.socket.as_deref(), &serve_args);
                    match parse_tailscale_status_output(
                        env,
                        target.socket.as_deref(),
                        status_res,
                        port,
                        https_port,
                        &base_path,
                        None,
                    ) {
                        Ok(info) => {
                            (info.https_url.clone(), Some(info.https_url), info.tailnet_name)
                        }
                        Err(_) => (placeholder_url, None, None),
                    }
                }
                None => (placeholder_url, None, None),
            };
        let cfg_out = ensure_tailscale_ui_config(
            env,
            &config_path,
            opts.store.as_deref(),
            hints.as_ref(),
            port,
            concrete_url.as_deref(),
            true,
        )?;
        return Ok(TailscaleReport {
            dry_run: true,
            target_url,
            https_url,
            https_port,
            base_path,
            command,
            config_path,
            config_updated: cfg_out.config_updated,
            updated_keys: cfg_out.updated_keys,
            auth_token_generated: cfg_out.auth_token_generated,
            already_configured: false,
            local_ui_running: false,
            tailnet_name,
            cert_ready: None,
            ct_notice: None,
            pair_withheld_reason: None,
            warning: cfg_out.note,
        });
    }

    // 1. Foreign-port preflight: NEVER expose a non-Impromptu local service over Tailscale Serve.
    let local_probe = probe_local_ui_port(&bind_host, port, &base_path).await;
    if local_probe.foreign {
        return Err(format!(
            "refusing to run 'tailscale serve': a non-Impromptu service is listening on {bind_host}:{port} ({}). Stop that service or pass '--port <free>' to use a different loopback port.",
            local_probe.foreign_detail.as_deref().unwrap_or("unexpected response")
        ));
    }

    // 2. Tailscale binary/socket discovery, auto-install, daemon auto-start, auth, MagicDNS & HTTPS preflight.
    let mut just_installed = false;
    let (mut tailscale_bin, mut status_res) =
        match resolve_tailscale_target_with_status(env, TAILSCALE_QUERY_TIMEOUT).await {
            Some(found) => found,
            None if policy.auto_install => {
                let label = try_install_tailscale(env, policy, port).await?;
                just_installed = true;
                resolve_tailscale_target_with_status(env, TAILSCALE_QUERY_TIMEOUT)
                    .await
                    .ok_or_else(|| {
                        format!(
                            "Tailscale installer ('{label}') finished, but no executable 'tailscale' binary was found in PATH or standard install locations. {}",
                            tailscale_missing_error(env, port)
                        )
                    })?
            }
            None => return Err(tailscale_missing_error(env, port)),
        };
    let mut daemon_hint_override = None;
    let mut up_note = None;
    if policy.auto_start {
        if is_status_daemon_unreachable(&status_res) {
            let started = try_start_tailscale_daemon(env, policy).await;
            daemon_hint_override = started.hint_override;
            if let Some((new_target, new_res)) = started.resolved {
                tailscale_bin = new_target;
                status_res = new_res;
            }
        } else if is_status_transient_starting(&status_res, just_installed) {
            emit_progress(policy, "Waiting for Tailscale daemon to finish starting...");
            if let Some((new_target, new_res)) = poll_tailscale_ready(env, just_installed).await {
                tailscale_bin = new_target;
                status_res = new_res;
            }
        }
        if let Some(parsed) = parsed_status_ok(&status_res) {
            match TailscaleBackendState::parse(&parsed.backend_state) {
                TailscaleBackendState::NeedsLogin => {
                    let (fresh, note) =
                        try_bring_tailscale_up(env, policy, &mut tailscale_bin, &parsed, true)
                            .await;
                    status_res = fresh;
                    up_note = note;
                }
                TailscaleBackendState::Stopped => {
                    let (fresh, note) =
                        try_bring_tailscale_up(env, policy, &mut tailscale_bin, &parsed, false)
                            .await;
                    status_res = fresh;
                    up_note = note;
                }
                _ => {}
            }
        }
    }
    command = format_tailscale_cmd(tailscale_bin.socket.as_deref(), &serve_args);
    let info = parse_tailscale_status_output(
        env,
        tailscale_bin.socket.as_deref(),
        status_res,
        port,
        https_port,
        &base_path,
        daemon_hint_override.as_deref(),
    )
    .map_err(|err| match up_note {
        Some(note) => format!("{err} {note}"),
        None => err,
    })?;

    // 3. Tailscale Serve / Funnel & Tailnet Lock fail-closed preflight.
    let serve_cfg = query_tailscale_serve_status(env, &tailscale_bin).await?;
    if let Some(node_key) =
        check_cli_tailnet_lock_unsigned(env, &tailscale_bin, info.self_public_key.as_deref()).await
    {
        return Err(format!(
            "Tailnet Lock is enabled and this host's node key is unsigned ({node_key}). \
             On a signing device, run 'tailscale lock sign {node_key}', \
             then re-run 'imp up --tailscale --port {port}'."
        ));
    }
    let insp = inspect_serve_config(
        &serve_cfg,
        https_port,
        port,
        &base_path,
        Some(&info.dns_name),
    );
    let allow_funnel_cfg = hints.as_ref().is_some_and(|h| h.ui_allow_funnel);
    if insp.funnel_ports.contains(&https_port) && !allow_funnel_cfg {
        return Err(format!(
            "Tailscale Funnel is active on HTTPS port {https_port} (public internet exposure). \
             Disable it first with 'tailscale funnel --https={https_port} off' (or explicitly opt in via [ui].allow_funnel = true), \
             then re-run 'imp up --tailscale'."
        ));
    }
    if let Some(ref conflict) = insp.conflict_target {
        if !opts.force {
            let mount = if base_path.is_empty() { "/" } else { &base_path };
            return Err(format!(
                "Tailscale Serve https:{https_port}{mount} is already mapped to '{conflict}'. \
                 Refusing to overwrite an existing service: use 'imp up --tailscale --https-port 8443' \
                 (or configure a distinct [ui].base_path, or pass --force to replace it)."
            ));
        }
    }

    // 4. Harden `[ui]` auth + trusted_proxies + public_url (0600) BEFORE opening `tailscale serve`.
    let cfg_snapshot = if rollback_on_unopened {
        match fs::read(&config_path) {
            Ok(bytes) => Some(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
            Err(e) => {
                return Err(format!(
                    "failed to snapshot config {} before Tailscale setup: {e}",
                    config_path.display()
                ));
            }
        }
    } else {
        None
    };
    let cfg_out = ensure_tailscale_ui_config(
        env,
        &config_path,
        opts.store.as_deref(),
        hints.as_ref(),
        port,
        Some(&info.https_url),
        false,
    )?;
    if cfg_out.config_updated {
        *config_changed_out = true;
    }

    // 4b. Fail-closed auth gate (`specs/tailscale.md` §3.2.3): never open `tailscale serve --bg`
    //     against an already-running unauthenticated `imp ui` (`ui.device_auth` and `ui.auth_token`
    //     are restart-required keys, so the live process will not enforce them until restarted).
    if local_probe.running
        && !cfg_out.allow_unauthenticated
        && !has_device_or_token_auth_mode(&local_probe.auth_modes)
    {
        let mut rolled_back = false;
        let mut rollback_warn = String::new();
        if let Some(ref snap) = cfg_snapshot {
            if cfg_out.config_updated && !insp.bg_same_target_for_host {
                match restore_config_snapshot(&config_path, snap.as_deref()) {
                    Ok(()) => {
                        *config_changed_out = false;
                        rolled_back = true;
                    }
                    Err(re) => {
                        rollback_warn =
                            format!(" (warning: failed to restore {}: {re})", config_path.display());
                    }
                }
            }
        }
        let updated_note = if rolled_back {
            format!(
                "Left config {} unchanged because no Tailscale Serve route was opened.",
                config_path.display()
            )
        } else if cfg_out.updated_keys.is_empty() {
            format!(
                "Config {} is hardened (0600), but the running imp ui process has not loaded it yet.",
                config_path.display()
            )
        } else {
            format!(
                "Updated {} (0600): {}.",
                config_path.display(),
                cfg_out.updated_keys.join(", ")
            )
        };
        let restart_cmd = service_restart_hint(env);
        return Err(format!(
            "refusing to run 'tailscale serve': imp ui on {bind_host}:{port} is currently running {LIVE_UNAUTH_GATE_MARKER} (auth_modes={:?}). \
             {updated_note} Restart imp ui (e.g. '{restart_cmd}') to apply [ui] authentication, then re-run 'imp up --tailscale --port {port}' (or explicitly set [ui].allow_unauthenticated = true).{rollback_warn}",
            local_probe.auth_modes
        ));
    }

    // 5. Configure `tailscale serve` (skipping redundant mutation only when a persistent
    //    background entry already maps our current MagicDNS hostname on this port/path).
    let already_configured = insp.bg_same_target_for_host && insp.bg_tcp_https && !opts.force;
    if !already_configured {
        let arg_refs: Vec<&str> = serve_args.iter().map(String::as_str).collect();
        let out = match run_tailscale_cmd(env, &tailscale_bin, &arg_refs, TAILSCALE_MUTATE_TIMEOUT)
            .await
        {
            Ok(out) => out,
            Err(err) => {
                // Stay fail-closed on timeout/cancellation: `serve --bg` may have already applied.
                if rollback_on_unopened && cfg_out.config_updated {
                    return Err(format!(
                        "{err} (kept hardened {} in case the route was applied)",
                        config_path.display()
                    ));
                }
                return Err(err);
            }
        };
        if out.code != 0 {
            let mut rollback_warn = String::new();
            if let Some(ref snap) = cfg_snapshot {
                if cfg_out.config_updated && !insp.bg_same_target_for_host {
                    match restore_config_snapshot(&config_path, snap.as_deref()) {
                        Ok(()) => *config_changed_out = false,
                        Err(re) => {
                            rollback_warn = format!(
                                " (warning: failed to restore {}: {re})",
                                config_path.display()
                            );
                        }
                    }
                }
            }
            let detail = summarize_output(&out.stdout, &out.stderr);
            let lower = detail.to_ascii_lowercase();
            let extra = if is_tailscale_permission_error(&detail) {
                format!(" {}", tailscale_operator_hint(tailscale_bin.socket.as_deref()))
            } else if lower.contains("https")
                || lower.contains("serve is not enabled")
                || lower.contains("login.tailscale.com")
            {
                " Enable MagicDNS and HTTPS Certificates in https://login.tailscale.com/admin/dns (or visit the Tailscale approval URL above) and retry.".to_string()
            } else {
                String::new()
            };
            let suffix = if detail.is_empty() {
                format!("exit code {}", out.code)
            } else {
                detail
            };
            return Err(format!("'{command}' failed ({suffix}).{extra}{rollback_warn}"));
        }
    }

    // 6. Bounded HTTPS `/.well-known/impromptu` cert-readiness gate when `imp ui` is running.
    let mut cert_ready = None;
    let mut pair_withheld_reason = None;
    let mut extra_warning = None;
    if local_probe.running {
        match wait_for_https_cert_ready(
            env,
            &info.https_url,
            local_probe.instance_id.as_deref(),
            cfg_out.allow_unauthenticated,
        )
        .await
        {
            Ok(()) => {
                cert_ready = Some(true);
            }
            Err(err) => {
                cert_ready = Some(false);
                let msg = format!(
                    "Tailscale HTTPS certificate / handshake check did not succeed within {}s ({err}). Check 'tailscale cert {}' and verify imp ui is running with [ui].device_auth = true, then retry.",
                    env.https_probe_timeout.as_secs().max(1),
                    info.dns_name
                );
                if opts.pair {
                    return Err(format!(
                        "{msg} Pairing QR withheld until HTTPS is ready."
                    ));
                }
                extra_warning = Some(msg);
            }
        }
    } else if opts.pair {
        pair_withheld_reason = Some(format!(
            "imp ui is not listening on {bind_host}:{port}; pairing QR withheld until HTTPS is reachable. Start the server with 'imp up --service --port {port}' or 'imp up --port {port}', then run 'imp pair'."
        ));
    }

    let ct_notice = (!already_configured).then(|| {
        format!(
            "Note: Let's Encrypt publishes issued TLS hostnames ({}) in public Certificate Transparency logs; your traffic and endpoints remain reachable only inside your tailnet.",
            info.dns_name
        )
    });

    Ok(TailscaleReport {
        dry_run: false,
        target_url,
        https_url: info.https_url,
        https_port,
        base_path,
        command,
        config_path,
        config_updated: cfg_out.config_updated,
        updated_keys: cfg_out.updated_keys,
        auth_token_generated: cfg_out.auth_token_generated,
        already_configured,
        local_ui_running: local_probe.running,
        tailnet_name: info.tailnet_name,
        cert_ready,
        ct_notice,
        pair_withheld_reason,
        warning: merge_warnings(cfg_out.note, extra_warning),
    })
}

fn block_on_setup_future<F, T>(fut: F) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>> + Send,
    T: Send,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| handle.block_on(fut))
        }
        Ok(_) => std::thread::scope(|scope| {
            scope
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| format!("failed to create tokio runtime: {e}"))?;
                    rt.block_on(fut)
                })
                .join()
                .unwrap_or_else(|_| Err("setup worker thread panicked".into()))
        }),
        Err(_) => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("failed to create tokio runtime: {e}"))?;
            rt.block_on(fut)
        }
    }
}

/// Synchronous wrapper preserving the M0 library API for unit tests and sync callers.
pub fn setup_tailscale(env: &SetupEnv, opts: &TailscaleOpts) -> Result<TailscaleReport, String> {
    block_on_setup_future(setup_tailscale_async(env, opts))
}

pub(crate) async fn run_tailscale_subcommand(
    env: &SetupEnv,
    opts: &TailscaleOpts,
    cfg: Option<&Path>,
    store: Option<&Path>,
    principal: Option<&str>,
    as_json: bool,
    ui: Option<&dyn UiBackend>,
) -> Result<(), String> {
    if opts.status {
        let rep = setup_tailscale_status(env, opts).await?;
        if as_json {
            return crate::cli::setup::print_json(&rep);
        }
        println!("[imp-setup] Tailscale status: {}", rep.state);
        if let Some(ref url) = rep.https_url {
            println!("[imp-setup] Active HTTPS URL: {} -> {}", url, rep.target_url);
        } else {
            println!("[imp-setup] Target loopback URL: {}", rep.target_url);
        }
        println!(
            "[imp-setup] Auth: device_auth={} auth_configured={} trusted_proxies={} funnel_active={}",
            rep.device_auth, rep.auth_configured, rep.trusted_proxies_configured, rep.funnel_active
        );
        for hint in &rep.hints {
            println!("[imp-setup] Hint: {hint}");
        }
        return Ok(());
    }

    if opts.off {
        let rep = setup_tailscale_off_async(env, opts).await?;
        if as_json {
            return crate::cli::setup::print_json(&rep);
        }
        if rep.dry_run {
            println!("[imp-setup] [dry-run] Would run: {}", rep.command);
        } else if rep.already_off {
            println!(
                "[imp-setup] Tailscale Serve mapping on https:{}{} is already off.",
                rep.https_port,
                if rep.base_path.is_empty() { "" } else { &rep.base_path }
            );
        } else {
            println!(
                "[imp-setup] Disabled Tailscale Serve mapping ({}). Tailscale sign-in, config.toml, store.db, and devices.db were preserved.",
                rep.command
            );
        }
        return Ok(());
    }

    let report = setup_tailscale_cli_async(env, opts, !as_json, !as_json).await?;
    if as_json {
        if opts.pair && report.cert_ready == Some(true) {
            let ui_backend = ui.ok_or_else(|| {
                "UI backend is not attached; --pair requires a UiBackend".to_string()
            })?;
            let store_paths = crate::cli::pair::collect_store_paths(cfg, store);
            let effective_principal = principal
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| impromptu_store::human_caller().principal);
            let pair_out = ui_backend.pair_create(crate::widgets::PairCreateRequest {
                config_path: crate::runtime::resolve_config_path(cfg),
                store_paths,
                principal: effective_principal,
                scope: crate::widgets::PairScope::Owner,
                ttl_secs: crate::cli::pair::DEFAULT_PAIR_TTL_SECS,
                label: None,
                base_url_override: Some(report.https_url.clone()),
            })?;
            let mut merged = serde_json::to_value(&report).map_err(|e| e.to_string())?;
            if let Some(obj) = merged.as_object_mut() {
                obj.insert(
                    "pairing".into(),
                    serde_json::to_value(&pair_out).map_err(|e| e.to_string())?,
                );
            }
            return crate::cli::setup::print_json(&merged);
        }
        return crate::cli::setup::print_json(&report);
    }

    if let Some(ref warn) = report.warning {
        eprintln!("[imp-setup] warning: {warn}");
    }
    if report.dry_run {
        if !report.updated_keys.is_empty() {
            println!(
                "[imp-setup] [dry-run] Would configure {} (0600): {}",
                report.config_path.display(),
                report.updated_keys.join(", ")
            );
        } else {
            println!(
                "[imp-setup] [dry-run] Config already configured: {}",
                report.config_path.display()
            );
        }
        println!("[imp-setup] [dry-run] Would run: {}", report.command);
        println!(
            "[imp-setup] [dry-run] Tailscale HTTPS URL: {} -> {}",
            report.https_url, report.target_url
        );
        return Ok(());
    }

    println!(
        "[imp-setup] Tailscale HTTPS enabled: {} -> {}",
        report.https_url, report.target_url
    );
    if !report.updated_keys.is_empty() {
        println!(
            "[imp-setup] Updated {} (0600): {}",
            report.config_path.display(),
            report.updated_keys.join(", ")
        );
    }
    if report.auth_token_generated {
        println!(
            "[imp-setup] Generated [ui].auth_token in {} (0600) — use it to sign in and pair mobile/PWA devices.",
            report.config_path.display()
        );
    }
    if let Some(ref notice) = report.ct_notice {
        println!("[imp-setup] {notice}");
    }
    if report.config_updated {
        let restart_hint = service_restart_hint(env);
        println!(
            "[imp-setup] If imp ui is already running, restart it to apply [ui] changes (e.g. '{restart_hint}')."
        );
    }
    let off_flag = if report.https_port == DEFAULT_HTTPS_PORT {
        String::new()
    } else {
        format!(" --https-port {}", report.https_port)
    };
    println!("[imp-setup] Disable anytime with: imp down --tailscale-off{off_flag}");

    if opts.pair {
        if let Some(ref reason) = report.pair_withheld_reason {
            println!("[imp-setup] {reason}");
        } else if report.cert_ready == Some(true) {
            let ui_backend = ui.ok_or_else(|| {
                "UI backend is not attached; --pair requires a UiBackend".to_string()
            })?;
            println!();
            create_render_and_maybe_wait_pairing(
                ui_backend,
                PairRenderOpts {
                    cfg,
                    store,
                    principal,
                    args: &PairArgs::default(),
                    base_url_override: Some(report.https_url.clone()),
                    tailnet_name: report.tailnet_name.as_deref(),
                    as_json: false,
                },
            )
            .await?;
        }
    } else {
        println!("[imp-setup] Pair a phone or browser anytime with: imp pair");
    }
    Ok(())
}

#[cfg(test)]
mod rollback_tests {
    use super::*;

    #[test]
    fn restore_config_snapshot_restores_bytes_0600_and_removes_newly_created() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config.toml");
        let original = b"# keep\n[ui]\ndevice_auth = true\n";
        fs::write(&cfg, b"[ui]\npublic_url = \"https://dead.ts.net\"\n").unwrap();
        restore_config_snapshot(&cfg, Some(original)).unwrap();
        assert_eq!(fs::read(&cfg).unwrap(), original);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&cfg).unwrap().permissions().mode() & 0o777, 0o600);
        }

        restore_config_snapshot(&cfg, None).unwrap();
        assert!(!cfg.exists());
        // Removing an already-absent file is idempotent.
        restore_config_snapshot(&cfg, None).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn setup_tailscale_auto_removes_new_config_on_serve_failure() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let xdg_cfg = tmp.path().join("cfg");
        let xdg_state = tmp.path().join("state");
        let bin = tmp.path().join("bin");
        for d in [&home, &xdg_cfg, &xdg_state, &bin] {
            fs::create_dir_all(d).unwrap();
        }
        let ts = bin.join("tailscale");
        fs::write(
            &ts,
            "#!/bin/sh\n\
             case \"$1\" in\n\
               status) printf '%s\\n' '{\"BackendState\":\"Running\",\"Self\":{\"DNSName\":\"rb.tail1.ts.net.\"},\"CurrentTailnet\":{\"Name\":\"tail1.ts.net\",\"MagicDNSEnabled\":true},\"CertDomains\":[\"rb.tail1.ts.net\"]}' ;;\n\
               lock) printf '%s\\n' '{\"Enabled\":false}' ;;\n\
               serve)\n\
                 if [ \"$2\" = \"status\" ]; then printf '%s\\n' '{}'; else printf 'access denied\\n' >&2; exit 1; fi\n\
                 ;;\n\
             esac\n",
        )
        .unwrap();
        fs::set_permissions(&ts, fs::Permissions::from_mode(0o755)).unwrap();
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let env = SetupEnv {
            platform: ServicePlatform::Linux,
            home: Some(home),
            xdg_config_home: Some(xdg_cfg.clone()),
            xdg_state_home: Some(xdg_state),
            path: Some(bin.into_os_string()),
            cwd: tmp.path().to_path_buf(),
            euid: 1000,
            user: Some("tester".to_string()),
            has_env_ui_token: false,
            macos_tailscale_app: tmp.path().join("no-tailscale.app"),
            tailscale_fallback_bin_dirs: Vec::new(),
            tailscale_install_url_override: None,
            tailscale_known_sockets: Vec::new(),
            tailscale_proc_dir: None,
            tailscale_start_timeout: Duration::from_millis(200),
            tailscale_start_retry_delay: Duration::from_millis(20),
            stdin_is_tty: false,
            https_probe_url_override: None,
            https_probe_timeout: Duration::from_millis(200),
            https_probe_retry_delay: Duration::from_millis(20),
        };
        let cfg_path = xdg_cfg.join("impromptu/config.toml");
        assert!(!cfg_path.exists());
        let mut changed = false;
        let err = setup_tailscale_auto_async(
            &env,
            &TailscaleOpts { port: Some(port), ..Default::default() },
            &mut changed,
        )
        .await
        .expect_err("serve failure must return Err");
        assert!(err.contains("access denied"), "{err}");
        assert!(!changed, "config_changed must reset to false after rollback");
        assert!(!cfg_path.exists(), "newly created config.toml must be removed on rollback");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn setup_tailscale_auto_never_starts_daemon_or_runs_up() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let bin = tmp.path().join("bin");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let started = tmp.path().join("started");
        let up_called = tmp.path().join("up_called");
        let mode = tmp.path().join("mode");
        fs::write(&mode, "down\n").unwrap();
        let write_exe = |p: &Path, body: &str| {
            fs::write(p, body).unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        };
        write_exe(
            &bin.join("systemctl"),
            &format!("#!/bin/sh\n: > '{}'\nexit 0\n", started.display()),
        );
        write_exe(
            &bin.join("tailscale"),
            &format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"up\" ]; then : > '{up}'; exit 0; fi\n\
                 read -r m < '{mode}'\n\
                 if [ \"$m\" = \"down\" ]; then\n\
                   printf 'failed to connect to local Tailscale service; is Tailscale running?\\n' >&2\n\
                   exit 1\n\
                 fi\n\
                 printf '%s\\n' '{{\"BackendState\":\"Stopped\"}}'\n",
                up = up_called.display(),
                mode = mode.display(),
            ),
        );
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let env = SetupEnv {
            platform: ServicePlatform::Linux,
            home: Some(home),
            xdg_config_home: None,
            xdg_state_home: None,
            path: Some(bin.into_os_string()),
            cwd: tmp.path().to_path_buf(),
            euid: 1000,
            user: Some("tester".to_string()),
            has_env_ui_token: false,
            macos_tailscale_app: tmp.path().join("no-tailscale.app"),
            tailscale_fallback_bin_dirs: Vec::new(),
            tailscale_install_url_override: None,
            tailscale_known_sockets: Vec::new(),
            tailscale_proc_dir: None,
            tailscale_start_timeout: Duration::from_millis(200),
            tailscale_start_retry_delay: Duration::from_millis(20),
            stdin_is_tty: false,
            https_probe_url_override: None,
            https_probe_timeout: Duration::from_millis(200),
            https_probe_retry_delay: Duration::from_millis(20),
        };
        let mut changed = false;
        let opts = TailscaleOpts { port: Some(port), ..Default::default() };
        assert!(setup_tailscale_auto_async(&env, &opts, &mut changed).await.is_err());
        assert!(!started.exists(), "auto discovery must never start tailscaled");
        fs::write(&mode, "stopped\n").unwrap();
        assert!(setup_tailscale_auto_async(&env, &opts, &mut changed).await.is_err());
        assert!(!up_called.exists(), "auto discovery must never invoke tailscale up");
        assert!(!changed);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn setup_tailscale_auto_never_installs() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let bin = tmp.path().join("bin");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let marker = tmp.path().join("installer_called");
        for tool in ["brew", "sudo", "sh"] {
            let p = bin.join(tool);
            fs::write(
                &p,
                format!("#!/bin/sh\nprintf '%s\\n' '{tool}' >> '{}'\nexit 0\n", marker.display()),
            )
            .unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        for platform in [ServicePlatform::MacOs, ServicePlatform::Linux] {
            let env = SetupEnv {
                platform,
                home: Some(home.clone()),
                xdg_config_home: None,
                xdg_state_home: None,
                path: Some(bin.clone().into_os_string()),
                cwd: tmp.path().to_path_buf(),
                euid: 1000,
                user: Some("tester".to_string()),
                has_env_ui_token: false,
                macos_tailscale_app: tmp.path().join("no-tailscale.app"),
                tailscale_fallback_bin_dirs: Vec::new(),
                tailscale_install_url_override: Some("http://127.0.0.1:1/install.sh".to_string()),
                tailscale_known_sockets: Vec::new(),
                tailscale_proc_dir: None,
                tailscale_start_timeout: Duration::from_millis(200),
                tailscale_start_retry_delay: Duration::from_millis(20),
                stdin_is_tty: true,
                https_probe_url_override: None,
                https_probe_timeout: Duration::from_millis(200),
                https_probe_retry_delay: Duration::from_millis(20),
            };
            let mut changed = false;
            let opts = TailscaleOpts { port: Some(port), ..Default::default() };
            assert!(setup_tailscale_auto_async(&env, &opts, &mut changed).await.is_err());
            assert!(!changed);
        }
        assert!(!marker.exists(), "auto discovery must never invoke brew, sudo, or sh");
    }

    fn base_install_probe<'a>(os: &'a str, app_path: &'a Path) -> TailscaleInstallProbe<'a> {
        TailscaleInstallProbe {
            os,
            euid: 1000,
            allow_interactive: false,
            macos_app_present: false,
            macos_app_path: app_path,
            brew_bin: None,
            sh_bin: Some(PathBuf::from("/bin/sh")),
            sudo_bin: None,
            sudo_passwordless: false,
            install_url: DEFAULT_TAILSCALE_INSTALL_URL,
            port: 7700,
        }
    }

    #[test]
    fn select_tailscale_install_plan_covers_platforms_and_privileges() {
        let app = Path::new("/Applications/Tailscale.app");
        let brew = PathBuf::from("/opt/homebrew/bin/brew");
        let sh = PathBuf::from("/bin/sh");
        let sudo = PathBuf::from("/usr/bin/sudo");

        // macOS: with brew -> Homebrew formula; without brew, with app, or as root -> fail closed.
        let mut mac = base_install_probe("macos", app);
        mac.brew_bin = Some(brew.clone());
        let plan = select_tailscale_install_plan(&mac).expect("macos brew plan");
        assert_eq!(plan, TailscaleInstallPlan::MacOsHomebrew { brew_bin: brew.clone() });
        assert_eq!(plan.label(), "brew install tailscale");

        mac.brew_bin = None;
        let err = select_tailscale_install_plan(&mac).expect_err("macos without brew");
        assert!(err.contains("brew install tailscale"), "got: {err}");
        assert!(err.contains("https://tailscale.com/download/mac"), "got: {err}");
        assert!(err.contains("tailscale up"), "got: {err}");

        mac.brew_bin = Some(brew.clone());
        mac.macos_app_present = true;
        let err = select_tailscale_install_plan(&mac).expect_err("macos existing app");
        assert!(err.contains("Tailscale.app") && err.contains("Enable CLI integration"), "{err}");

        mac.macos_app_present = false;
        mac.euid = 0;
        let err = select_tailscale_install_plan(&mac).expect_err("macos root brew");
        assert!(err.contains("root") && err.contains("brew install tailscale"), "{err}");
        assert!(err.contains("https://tailscale.com/download/mac"), "{err}");

        // Linux: root, passwordless sudo -n, interactive TTY sudo.
        let mut lin = base_install_probe("linux", app);
        lin.euid = 0;
        assert_eq!(
            select_tailscale_install_plan(&lin).expect("linux root"),
            TailscaleInstallPlan::LinuxOfficialScript {
                sh_bin: sh.clone(),
                install_url: DEFAULT_TAILSCALE_INSTALL_URL.to_string(),
                privilege: LinuxInstallPrivilege::Root,
            }
        );

        for interactive in [false, true] {
            let mut p = base_install_probe("linux", app);
            p.allow_interactive = interactive;
            p.sudo_bin = Some(sudo.clone());
            p.sudo_passwordless = true;
            assert_eq!(
                select_tailscale_install_plan(&p).expect("linux sudo -n"),
                TailscaleInstallPlan::LinuxOfficialScript {
                    sh_bin: sh.clone(),
                    install_url: DEFAULT_TAILSCALE_INSTALL_URL.to_string(),
                    privilege: LinuxInstallPrivilege::SudoPasswordless { sudo_bin: sudo.clone() },
                }
            );
        }

        let mut lin_tty = base_install_probe("linux", app);
        lin_tty.allow_interactive = true;
        lin_tty.sudo_bin = Some(sudo.clone());
        assert_eq!(
            select_tailscale_install_plan(&lin_tty).expect("linux tty sudo"),
            TailscaleInstallPlan::LinuxOfficialScript {
                sh_bin: sh.clone(),
                install_url: DEFAULT_TAILSCALE_INSTALL_URL.to_string(),
                privilege: LinuxInstallPrivilege::SudoInteractive { sudo_bin: sudo.clone() },
            }
        );

        // Linux: non-TTY with password-required sudo, and missing sudo -> fail closed with command.
        let mut lin_no_tty = base_install_probe("linux", app);
        lin_no_tty.sudo_bin = Some(sudo);
        let err = select_tailscale_install_plan(&lin_no_tty).expect_err("linux non-tty sudo");
        assert!(err.contains("passwordless sudo"), "got: {err}");
        assert!(err.contains("curl -fsSL https://tailscale.com/install.sh | sh"), "got: {err}");
        assert!(err.contains("https://tailscale.com/download/linux"), "got: {err}");
        assert!(err.contains("sudo tailscale up"), "got: {err}");

        for interactive in [false, true] {
            let mut p = base_install_probe("linux", app);
            p.allow_interactive = interactive;
            let err = select_tailscale_install_plan(&p).expect_err("linux missing sudo");
            assert!(err.contains("'sudo' in PATH"), "got: {err}");
            assert!(err.contains("curl -fsSL https://tailscale.com/install.sh | sh"), "got: {err}");
            assert!(err.contains("https://tailscale.com/download/linux"), "got: {err}");
        }

        // Linux: missing sh and invalid installer URLs fail closed; loopback http allowed.
        let mut lin_no_sh = base_install_probe("linux", app);
        lin_no_sh.euid = 0;
        lin_no_sh.sh_bin = None;
        let err = select_tailscale_install_plan(&lin_no_sh).expect_err("linux missing sh");
        assert!(err.contains("'sh' was not found"), "got: {err}");

        for bad_url in [
            "",
            "http://example.com/install.sh",
            "file:///tmp/install.sh",
            "ftp://tailscale.com/install.sh",
            "https://tailscale.com/install\n.sh",
        ] {
            let mut p = base_install_probe("linux", app);
            p.euid = 0;
            p.install_url = bad_url;
            let err = select_tailscale_install_plan(&p).expect_err("invalid install url");
            assert!(err.contains("invalid Tailscale installer URL"), "{bad_url:?}: {err}");
        }

        let mut lin_loopback = base_install_probe("linux", app);
        lin_loopback.euid = 0;
        lin_loopback.install_url = "  http://127.0.0.1:18080/install.sh  ";
        assert_eq!(
            select_tailscale_install_plan(&lin_loopback).expect("loopback http"),
            TailscaleInstallPlan::LinuxOfficialScript {
                sh_bin: sh,
                install_url: "http://127.0.0.1:18080/install.sh".to_string(),
                privilege: LinuxInstallPrivilege::Root,
            }
        );

        // Unsupported OS fails closed.
        for os in ["windows", "freebsd", ""] {
            let p = base_install_probe(os, app);
            let err = select_tailscale_install_plan(&p).expect_err("unsupported os");
            assert!(err.contains("unsupported operating system"), "{os:?}: {err}");
            assert!(err.contains("https://tailscale.com/download"), "{os:?}: {err}");
        }
    }

    #[test]
    fn install_url_redirect_script_and_sanitization_guards() {
        let u = |s: &str| reqwest::Url::parse(s).unwrap();
        assert!(is_allowed_install_redirect(true, &u("https://pkgs.tailscale.com/install.sh")));
        assert!(!is_allowed_install_redirect(true, &u("http://pkgs.tailscale.com/install.sh")));
        assert!(!is_allowed_install_redirect(true, &u("http://127.0.0.1:8080/install.sh")));
        assert!(!is_allowed_install_redirect(true, &u("file:///tmp/install.sh")));
        assert!(is_allowed_install_redirect(false, &u("http://127.0.0.1:8080/next.sh")));
        assert!(is_allowed_install_redirect(false, &u("https://tailscale.com/install.sh")));
        assert!(!is_allowed_install_redirect(false, &u("http://example.invalid/evil.sh")));

        assert!(validate_install_script_bytes(b"#!/bin/sh\nset -eu\n").is_ok());
        assert!(validate_install_script_bytes(b"").unwrap_err().contains("empty"));
        assert!(validate_install_script_bytes(b"<html>404</html>").unwrap_err().contains("#!"));
        assert!(validate_install_script_bytes(b"#!/bin/sh\n\0bad").unwrap_err().contains("NUL"));

        let plan = TailscaleInstallPlan::LinuxOfficialScript {
            sh_bin: PathBuf::from("/bin/sh"),
            install_url: format!(
                "https://{}:{}@example.com/install.sh?token=abc#frag",
                "alice", "redacted"
            ),
            privilege: LinuxInstallPrivilege::SudoPasswordless {
                sudo_bin: PathBuf::from("/usr/bin/sudo"),
            },
        };
        assert_eq!(plan.label(), "sudo -n sh https://example.com/install.sh");
        assert_eq!(sanitize_url_for_log("not a url"), "<invalid-url>");
    }

    #[cfg(unix)]
    #[test]
    fn tailscale_candidates_uses_fallback_dirs_only_when_primary_missing() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let path_bin = tmp.path().join("path_bin");
        let fb1 = tmp.path().join("fb1");
        let fb2 = tmp.path().join("fb2");
        for d in [&path_bin, &fb1, &fb2] {
            fs::create_dir_all(d).unwrap();
        }
        let fb1_ts = fb1.join("tailscale");
        fs::write(&fb1_ts, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&fb1_ts, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&fb1_ts, fb2.join("tailscale")).unwrap();

        let env = SetupEnv {
            platform: ServicePlatform::MacOs,
            home: None,
            xdg_config_home: None,
            xdg_state_home: None,
            path: Some(path_bin.clone().into_os_string()),
            cwd: tmp.path().to_path_buf(),
            euid: 501,
            user: None,
            has_env_ui_token: false,
            macos_tailscale_app: tmp.path().join("no-tailscale.app"),
            tailscale_fallback_bin_dirs: vec![fb1, fb2],
            tailscale_install_url_override: None,
            tailscale_known_sockets: Vec::new(),
            tailscale_proc_dir: None,
            tailscale_start_timeout: Duration::from_millis(100),
            tailscale_start_retry_delay: Duration::from_millis(10),
            stdin_is_tty: false,
            https_probe_url_override: None,
            https_probe_timeout: Duration::from_millis(100),
            https_probe_retry_delay: Duration::from_millis(10),
        };
        assert_eq!(env.tailscale_candidates(), vec![fb1_ts]);

        let primary_ts = path_bin.join("tailscale");
        fs::write(&primary_ts, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&primary_ts, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(env.tailscale_candidates(), vec![primary_ts]);
    }
}

//! `imp pair` CLI (mint QR/code, `--list`, `--revoke`, `--revoke-all`) delegating offline device
//! auth and ISO/IEC 18004 QR rendering to [`crate::UiBackend`] so `impromptu` lib stays decoupled
//! from `impromptu_ui`.

use crate::cli::setup::{ServicePlatform, DEFAULT_LOCAL_PORT};
use crate::cli::setup_tailscale::normalize_ui_base_path;
use crate::cli::OutputFormat;
use crate::runtime::{default_config_path, default_state_dir, resolve_config_path, resolve_path};
use crate::widgets::{
    PairCreateOutput, PairCreateRequest, PairScope, PairState, PairedDeviceSummary, UiBackend,
};
use clap::Args;
use impromptu_core::pkg::runtime::strip_brackets;
use impromptu_store::{human_caller, is_memory_target, is_remote_store_target};
use impromptu_store_http::{
    clamp_cloud_bootstrap_ttl_secs, probe_remote_access, validate_http_base_url,
    CloudBootstrapInput, CloudBootstrapOutput, DeviceAuthError, DeviceAuthStore,
    RemoteAccessProbeOptions, RemoteAccessState, CLOUD_BOOTSTRAP_PAIR_TTL_SECS,
    MAX_REMOTE_ACCESS_PROBE_TIMEOUT,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{IsTerminal, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub const DEFAULT_PAIR_TTL_SECS: u64 = 300;
/// Default poll interval for live TTY pairing-redemption confirmation.
pub const DEFAULT_PAIR_POLL_INTERVAL: Duration = Duration::from_millis(500);
const TAILSCALE_DNS_SUFFIXES: [&str; 2] = [".ts.net", ".beta.tailscale.net"];
const VIRTUAL_IFACE_PREFIXES: [&str; 11] = [
    "docker", "veth", "br-", "virbr", "cni", "flannel", "podman", "bridge", "utun", "awdl", "llw",
];
/// Exit code returned by `imp pair --cloud-bootstrap [--regenerate]` when an
/// active owner device is already paired and `--add-device` was not supplied.
pub const EXIT_OWNER_ALREADY_PAIRED: i32 = 4;

/// Structured, secret-free error returned by [`run_pair_command_typed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairCliError {
    pub exit_code: i32,
    pub code: &'static str,
    pub message: String,
    pub as_json: bool,
    pub body: Value,
}

impl PairCliError {
    fn new(exit_code: i32, code: &'static str, message: impl Into<String>, as_json: bool) -> Self {
        let message = message.into();
        let body = json!({
            "ok": false,
            "code": code,
            "error": message,
        });
        Self {
            exit_code,
            code,
            message,
            as_json,
            body,
        }
    }

    fn plain(message: impl Into<String>) -> Self {
        Self::new(1, "E_PAIR_FAILED", message, false)
    }

    fn from_device_auth(err: DeviceAuthError, as_json: bool) -> Self {
        match err {
            DeviceAuthError::OwnerAlreadyPaired => Self::new(
                EXIT_OWNER_ALREADY_PAIRED,
                "E_OWNER_ALREADY_PAIRED",
                err.to_string(),
                as_json,
            ),
            DeviceAuthError::TlsRequired(m) => Self::new(1, "E_TLS_REQUIRED", m, as_json),
            DeviceAuthError::BadRequest(m) => Self::new(1, "E_VALIDATION", m, as_json),
            DeviceAuthError::PairLockedOut => {
                Self::new(1, "E_PAIR_LOCKED_OUT", err.to_string(), as_json)
            }
            DeviceAuthError::PairCodeExpired => {
                Self::new(1, "E_PAIR_CODE_EXPIRED", err.to_string(), as_json)
            }
            DeviceAuthError::PairCodeUsed => {
                Self::new(1, "E_PAIR_CODE_USED", err.to_string(), as_json)
            }
            other => Self::new(1, "E_PAIR_FAILED", other.to_string(), as_json),
        }
    }
}

#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct PairArgs {
    /// List paired devices (active and revoked).
    #[arg(
        long,
        conflicts_with_all = [
            "revoke",
            "revoke_all",
            "read_only",
            "cloud_bootstrap",
            "regenerate",
            "add_device",
        ]
    )]
    pub list: bool,
    /// Revoke one paired device by ID (e.g. `dev_...`).
    #[arg(
        long,
        value_name = "ID",
        conflicts_with_all = [
            "list",
            "revoke_all",
            "read_only",
            "cloud_bootstrap",
            "regenerate",
            "add_device",
        ]
    )]
    pub revoke: Option<String>,
    /// Revoke every currently active paired device.
    #[arg(
        long = "revoke-all",
        conflicts_with_all = [
            "list",
            "revoke",
            "read_only",
            "cloud_bootstrap",
            "regenerate",
            "add_device",
        ]
    )]
    pub revoke_all: bool,
    /// Grant read-only access instead of owner access.
    #[arg(long = "read-only", conflicts_with = "cloud_bootstrap")]
    pub read_only: bool,
    /// Pairing code validity in seconds (1..=3600; default 300, or 900 for cloud bootstrap).
    #[arg(long, value_name = "SECS", value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub ttl: Option<u64>,
    /// Optional friendly label for the paired device (e.g. "iPhone").
    #[arg(long, value_name = "NAME")]
    pub label: Option<String>,
    /// Override the phone-reachable server base URL (e.g. `https://host.tail.ts.net` or `http://192.168.1.20:7700`).
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Encode a native `impromptu://pair?v=1&...` URI in the QR code instead of the unified `/pair#code=` web URL.
    #[arg(long = "native-qr")]
    pub native_qr: bool,
    /// Render the terminal QR code (default in text mode; also waits for redemption on loopback TTYs).
    #[arg(long, conflicts_with = "no_qr")]
    pub qr: bool,
    /// Suppress rendering the terminal QR code (prints the server URL, pair page, and short code only).
    #[arg(long = "no-qr", conflicts_with = "qr")]
    pub no_qr: bool,
    /// Return immediately after printing the pairing QR/code instead of waiting for redemption on a TTY.
    #[arg(long = "no-wait")]
    pub no_wait: bool,
    /// Open the local loopback `/pair` page in a desktop browser (never passes secrets in argv or query strings).
    #[arg(long)]
    pub open: bool,
    /// Mint a 256-bit, single-use Mode B cloud bootstrap pairing URL (TTL clamped to 60..=900s).
    #[arg(long = "cloud-bootstrap", hide = true)]
    pub cloud_bootstrap: bool,
    /// Atomically burn any prior Mode B cloud bootstrap offer and mint a fresh URL.
    #[arg(long, hide = true, requires = "cloud_bootstrap")]
    pub regenerate: bool,
    /// Permit minting a cloud bootstrap offer when an active owner device already exists.
    #[arg(long = "add-device", hide = true, requires = "cloud_bootstrap")]
    pub add_device: bool,
}

/// Resolves all candidate on-disk SQLite store paths so `auth_dir` containment stays fail-closed.
pub(crate) fn collect_store_paths(cfg: Option<&Path>, explicit_store: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let push_if_local = |out: &mut Vec<PathBuf>, p: PathBuf| {
        let s = p.to_string_lossy();
        if !s.trim().is_empty() && !is_memory_target(&s) && !is_remote_store_target(&s) && !out.contains(&p) {
            out.push(p);
        }
    };
    if let Some(s) = explicit_store {
        push_if_local(&mut paths, s.to_path_buf());
    }
    if let Some(cfg_path) = resolve_config_path(cfg).filter(|p| p.is_file()) {
        if let Ok(raw) = std::fs::read_to_string(&cfg_path) {
            if let Ok(doc) = toml::from_str::<toml::Value>(&raw) {
                if let Some(sp) = doc
                    .get("store")
                    .and_then(|s| s.get("path"))
                    .and_then(toml::Value::as_str)
                {
                    if let Some(resolved) = resolve_path(sp) {
                        push_if_local(&mut paths, resolved);
                    }
                }
                if let Some(stores_tbl) = doc.get("stores").and_then(toml::Value::as_table) {
                    for entry in stores_tbl.values() {
                        if let Some(sp) = entry.get("path").and_then(toml::Value::as_str) {
                            if let Some(resolved) = resolve_path(sp) {
                                push_if_local(&mut paths, resolved);
                            }
                        }
                    }
                }
            }
        }
    }
    push_if_local(&mut paths, default_state_dir().join("store.db"));
    paths
}

pub(crate) fn format_ttl_human(secs: u64) -> String {
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(name))
        .find(|cand| crate::cli::setup::is_executable_file(cand))
}

/// Why no desktop browser opener could be resolved for the current host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowserOpenerError {
    NoDisplay,
    NotFound(&'static str),
}

/// Resolves the platform default browser opener (`open` on macOS, `xdg-open` on
/// Linux with an active `DISPLAY` or `WAYLAND_DISPLAY`) from `PATH`.
pub(crate) fn resolve_browser_opener() -> Result<(&'static str, PathBuf), BrowserOpenerError> {
    let (opener_name, need_gui_env) = if cfg!(target_os = "macos") {
        ("open", false)
    } else {
        ("xdg-open", true)
    };
    if need_gui_env {
        let has_gui = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        if !has_gui {
            return Err(BrowserOpenerError::NoDisplay);
        }
    }
    let opener = find_in_path(opener_name).ok_or(BrowserOpenerError::NotFound(opener_name))?;
    Ok((opener_name, opener))
}

fn open_local_pair_page(local_base_url: &str) -> Result<String, String> {
    let clean_base = local_base_url.trim_end_matches('/');
    let pair_page = format!("{clean_base}/pair");
    debug_assert!(!pair_page.contains("#code=") && !pair_page.contains("?code="));

    let (opener_name, opener) = match resolve_browser_opener() {
        Ok(pair) => pair,
        Err(BrowserOpenerError::NoDisplay) => {
            return Err(format!(
                "no desktop display (DISPLAY/WAYLAND_DISPLAY) available for --open; open {pair_page} manually and enter the 8-character code"
            ));
        }
        Err(BrowserOpenerError::NotFound(name)) => {
            return Err(format!(
                "browser opener '{name}' was not found in PATH; open {pair_page} manually and enter the 8-character code"
            ));
        }
    };
    let status = Command::new(&opener)
        .arg(&pair_page)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| {
            format!("failed to launch '{opener_name}' for {pair_page}: {e}; open {pair_page} manually")
        })?;
    if !status.success() {
        return Err(format!(
            "'{opener_name}' exited with status {status}; open {pair_page} manually and enter the 8-character code"
        ));
    }
    Ok(pair_page)
}

/// Host reachability class matching `clients/mobile/ios/Sources/ImpromptuIOSCore/ServerURL.swift`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PairHostKind {
    Loopback,
    Tailscale,
    Lan,
    Public,
}

fn classify_ipv4(ip: Ipv4Addr) -> PairHostKind {
    let [a, b, _, _] = ip.octets();
    if a == 127 {
        PairHostKind::Loopback
    } else if a == 100 && (64..=127).contains(&b) {
        PairHostKind::Tailscale
    } else if a == 10
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 169 && b == 254)
    {
        PairHostKind::Lan
    } else {
        PairHostKind::Public
    }
}

fn classify_ipv6(ip: Ipv6Addr) -> PairHostKind {
    if ip.is_loopback() {
        return PairHostKind::Loopback;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return classify_ipv4(v4);
    }
    let g = ip.segments();
    if g[0] == 0xfd7a && g[1] == 0x115c && g[2] == 0xa1e0 {
        PairHostKind::Tailscale
    } else if (g[0] & 0xfe00) == 0xfc00 || (g[0] & 0xffc0) == 0xfe80 {
        PairHostKind::Lan
    } else {
        PairHostKind::Public
    }
}

/// Classifies an IP address using the same rules as iOS `ServerURL.swift`.
pub fn classify_pair_ip(ip: std::net::IpAddr) -> PairHostKind {
    match ip {
        std::net::IpAddr::V4(v4) => classify_ipv4(v4),
        std::net::IpAddr::V6(v6) => classify_ipv6(v6),
    }
}

fn has_valid_subdomain_suffix(host: &str, suffix: &str) -> bool {
    host.strip_suffix(suffix)
        .is_some_and(|prefix| !prefix.is_empty() && prefix.split('.').all(|l| !l.is_empty()))
}

/// Classifies a server hostname or IP literal using the same rules as iOS `ServerURL.swift`.
pub fn classify_pair_host(raw_host: &str) -> PairHostKind {
    let h = raw_host.trim().to_ascii_lowercase();
    if h.is_empty() {
        return PairHostKind::Public;
    }
    if h.starts_with('[') || h.ends_with(']') || h.contains(':') {
        return match strip_brackets(&h).parse::<Ipv6Addr>() {
            Ok(v6) => classify_ipv6(v6),
            Err(_) => PairHostKind::Public,
        };
    }
    let dns = h.strip_suffix('.').unwrap_or(&h);
    if dns.is_empty() || dns.starts_with('.') || dns.ends_with('.') || dns.contains("..") {
        return PairHostKind::Public;
    }
    if let Ok(v4) = dns.parse::<Ipv4Addr>() {
        return classify_ipv4(v4);
    }
    if dns == "localhost" || has_valid_subdomain_suffix(dns, ".localhost") {
        PairHostKind::Loopback
    } else if TAILSCALE_DNS_SUFFIXES
        .iter()
        .any(|s| has_valid_subdomain_suffix(dns, s))
    {
        PairHostKind::Tailscale
    } else if has_valid_subdomain_suffix(dns, ".local") || !dns.contains('.') {
        PairHostKind::Lan
    } else {
        PairHostKind::Public
    }
}

/// Returns `(is_https, PairHostKind)` for a parsed `http://` or `https://` URL.
pub fn classify_pair_url(raw: &str) -> Option<(bool, PairHostKind)> {
    let parsed = reqwest::Url::parse(raw.trim()).ok()?;
    let is_https = match parsed.scheme() {
        "https" => true,
        "http" => false,
        _ => return None,
    };
    let host = parsed.host_str()?;
    Some((is_https, classify_pair_host(host)))
}

fn is_unspecified_host(raw_host: &str) -> bool {
    let bare = strip_brackets(raw_host.trim());
    bare.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_unspecified())
        || bare.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_unspecified())
}

/// Validates and normalizes a pairing base URL, rejecting unspecified hosts (`0.0.0.0`/`::`) and
/// cleartext `http://` on Tailscale or public hosts (matching iOS `ServerURL.swift`).
pub fn validate_pairing_base_url(raw: &str) -> Result<(String, PairHostKind), String> {
    let norm = validate_http_base_url(raw).map_err(|_| {
        "invalid pairing URL (expected http:// or https:// host without credentials, query, or fragment)"
            .to_string()
    })?;
    let parsed = reqwest::Url::parse(&norm).map_err(|_| "invalid pairing URL".to_string())?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "pairing URL must include a host".to_string())?;
    if is_unspecified_host(host) {
        return Err(
            "pairing URL cannot use an unspecified bind address (0.0.0.0 or ::); choose a concrete LAN IP, Tailscale HTTPS URL, or public https:// URL"
                .to_string(),
        );
    }
    let is_https = parsed.scheme() == "https";
    let kind = classify_pair_host(host);
    if !is_https {
        match kind {
            PairHostKind::Tailscale => {
                return Err(
                    "HTTPS is required for Tailscale hosts (100.64.0.0/10, fd7a:115c:a1e0::/48, *.ts.net, *.beta.tailscale.net); run 'imp up --tailscale' or pass an https:// URL"
                        .to_string(),
                );
            }
            PairHostKind::Public => {
                return Err(
                    "HTTPS is required for public server hosts (cleartext http:// is allowed only on local LAN or loopback); pass an https:// URL or run 'imp up --tailscale'"
                        .to_string(),
                );
            }
            PairHostKind::Loopback | PairHostKind::Lan => {}
        }
    }
    Ok((norm, kind))
}

/// Non-loopback IPv4 addresses discovered from local host interfaces (RFC 1918 LAN vs Tailscale CGNAT).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DiscoveredHostIps {
    pub lan: Vec<Ipv4Addr>,
    pub tailscale: Vec<Ipv4Addr>,
}

fn is_virtual_bridge_iface(iface: &str) -> bool {
    VIRTUAL_IFACE_PREFIXES.iter().any(|p| iface.starts_with(p))
}

fn record_discovered_ipv4(out: &mut DiscoveredHostIps, iface: &str, ip: Ipv4Addr) {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() {
        return;
    }
    match classify_ipv4(ip) {
        PairHostKind::Tailscale => {
            if !out.tailscale.contains(&ip) {
                out.tailscale.push(ip);
            }
        }
        PairHostKind::Lan if !is_virtual_bridge_iface(iface) && !out.lan.contains(&ip) => {
            out.lan.push(ip);
        }
        _ => {}
    }
}

/// Parses `ip -4 -o addr show scope global` output into LAN and Tailscale IPv4 addresses.
pub(crate) fn parse_ip_addr_ipv4(stdout: &str) -> DiscoveredHostIps {
    let mut out = DiscoveredHostIps::default();
    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        let Some(_idx) = parts.next() else { continue };
        let Some(iface) = parts.next() else { continue };
        while let Some(tok) = parts.next() {
            if tok == "inet" {
                if let Some(cidr) = parts.next() {
                    let addr = cidr.split('/').next().unwrap_or(cidr);
                    if let Ok(ip) = addr.parse::<Ipv4Addr>() {
                        record_discovered_ipv4(&mut out, iface, ip);
                    }
                }
                break;
            }
        }
    }
    out
}

/// Parses `ifconfig` output (macOS/BSD/Linux) into LAN and Tailscale IPv4 addresses.
pub(crate) fn parse_ifconfig_ipv4(stdout: &str) -> DiscoveredHostIps {
    let mut out = DiscoveredHostIps::default();
    let mut cur_iface = "";
    for line in stdout.lines() {
        if let Some(first) = line.chars().next() {
            if !first.is_whitespace() {
                cur_iface = line
                    .split(|c: char| c == ':' || c.is_whitespace())
                    .next()
                    .unwrap_or("");
                continue;
            }
        }
        let mut parts = line.split_whitespace();
        if parts.next() == Some("inet") {
            if let Some(raw) = parts.next() {
                let addr = raw.strip_prefix("addr:").unwrap_or(raw);
                if let Ok(ip) = addr.parse::<Ipv4Addr>() {
                    record_discovered_ipv4(&mut out, cur_iface, ip);
                }
            }
        }
    }
    out
}

fn find_exec_in(path_var: Option<&OsStr>, name: &str) -> Option<PathBuf> {
    let path_var = path_var?;
    std::env::split_paths(path_var)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(name))
        .find(|cand| crate::cli::setup::is_executable_file(cand))
}

fn find_net_exec(path_var: Option<&OsStr>, name: &str) -> Option<PathBuf> {
    if let Some(found) = find_exec_in(path_var, name) {
        return Some(found);
    }
    // macOS LaunchAgents and minimal systemd units often include `/usr/bin` or `/bin`
    // without `/sbin` or `/usr/sbin` (where `ifconfig` / `ip` live). Only check those
    // fallback dirs when `PATH` already includes a standard bin dir so hermetic
    // empty/stub `PATH`s stay isolated.
    let has_std_bin = path_var.is_some_and(|p| {
        std::env::split_paths(p).any(|d| d == Path::new("/usr/bin") || d == Path::new("/bin"))
    });
    if has_std_bin {
        for dir in ["/usr/sbin", "/sbin"] {
            let cand = Path::new(dir).join(name);
            if crate::cli::setup::is_executable_file(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

/// Discovers local RFC 1918 LAN and Tailscale CGNAT IPv4 addresses using `ip` (Linux) or
/// `ifconfig` (macOS) from `path_var` (zero `unsafe`, zero network packets).
pub(crate) fn discover_host_ipv4s(
    path_var: Option<&OsStr>,
    platform: ServicePlatform,
) -> DiscoveredHostIps {
    let run = |bin: &Path, args: &[&str]| -> Option<String> {
        let out = Command::new(bin)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    if platform == ServicePlatform::Linux {
        if let Some(ip_bin) = find_net_exec(path_var, "ip") {
            if let Some(text) = run(&ip_bin, &["-4", "-o", "addr", "show", "scope", "global"]) {
                return parse_ip_addr_ipv4(&text);
            }
        }
    }
    if let Some(ifconfig_bin) = find_net_exec(path_var, "ifconfig") {
        if let Some(text) = run(&ifconfig_bin, &[]) {
            return parse_ifconfig_ipv4(&text);
        }
    }
    DiscoveredHostIps::default()
}

fn discover_current_host_ipv4s() -> DiscoveredHostIps {
    ServicePlatform::detect()
        .map(|p| discover_host_ipv4s(std::env::var_os("PATH").as_deref(), p))
        .unwrap_or_default()
}

fn build_loopback_hints(base_url: &str, ips: &DiscoveredHostIps) -> Vec<String> {
    let mut hints = Vec::new();
    let (port, base_path) = reqwest::Url::parse(base_url)
        .ok()
        .map(|u| {
            let p = u.port_or_known_default().unwrap_or(7700);
            let bp = u.path().trim_end_matches('/').to_string();
            (p, bp)
        })
        .unwrap_or((7700, String::new()));
    if let Some(ts_ip) = ips.tailscale.first() {
        hints.push(format!(
            "Tailscale detected ({ts_ip}; HTTPS required): run 'imp up --tailscale --pair'"
        ));
    } else {
        hints.push("Private HTTPS (recommended): run 'imp up --tailscale --pair'".to_string());
    }
    for ip in ips.lan.iter().take(3) {
        hints.push(format!(
            "Local LAN: run 'imp up --setup --url http://{ip}:{port}{base_path}' (or 'imp pair --url http://{ip}:{port}{base_path}' once bound)"
        ));
    }
    hints.push("Custom public HTTPS URL: run 'imp pair --url https://<host>'".to_string());
    hints
}

/// Terminal capabilities controlling QR rendering, ASCII fallback, ANSI contrast, and width gating.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalCaps {
    pub is_tty: bool,
    pub utf8: bool,
    pub dumb: bool,
    pub no_color: bool,
    pub columns: Option<usize>,
}

#[cfg(test)]
use super::style::detect_utf8_locale;
use super::style::parse_columns;

fn detect_tty_columns_via_stty() -> Option<usize> {
    let stty = find_in_path("stty")?;
    let out = Command::new(stty)
        .arg("size")
        .stdin(Stdio::inherit())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let cols_tok = text.split_whitespace().nth(1)?;
    parse_columns(cols_tok)
}

impl TerminalCaps {
    pub fn detect() -> Self {
        let is_tty = std::io::stdout().is_terminal();
        let dumb = super::style::env_is_dumb_term();
        let no_color = super::style::env_no_color() || super::style::is_agent();
        let utf8 = super::style::env_is_utf8();
        let columns = std::env::var("COLUMNS")
            .ok()
            .and_then(|s| parse_columns(&s))
            .or_else(|| {
                if is_tty && std::io::stdin().is_terminal() {
                    detect_tty_columns_via_stty()
                } else {
                    None
                }
            });
        Self { is_tty, utf8, dumb, no_color, columns }
    }
}

/// Wraps each rendered QR line in bright-white-on-black ANSI SGR (`\x1b[97;40m...\x1b[0m`)
/// without spanning `\n`, preventing background bleed past the 4-module right quiet zone and
/// keeping dark-on-light QR polarity scannable on light-themed terminals.
pub(crate) fn wrap_qr_ansi_per_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + raw.lines().count() * 12);
    for line in raw.lines() {
        out.push_str("\x1b[97;40m");
        out.push_str(line);
        out.push_str("\x1b[0m\n");
    }
    out
}

/// Outcome of deciding how (or whether) to render a terminal QR code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum QrDisplay {
    Rendered { text: String, loopback_hints: Option<Vec<String>> },
    SuppressedNarrow { cols: usize, needed: usize, is_ascii: bool },
    Unavailable,
}

pub(crate) fn select_and_render_qr(
    ui: &dyn UiBackend,
    payload: Option<&str>,
    is_loopback: bool,
    caps: TerminalCaps,
    loopback_hints: impl FnOnce() -> Vec<String>,
) -> Result<QrDisplay, String> {
    let Some(payload) = payload else {
        return Ok(QrDisplay::Unavailable);
    };
    let use_ascii = caps.dumb || !caps.utf8;
    let raw = if use_ascii {
        ui.render_qr_ascii(payload)?
    } else {
        ui.render_qr_terminal(payload)?
    };
    let needed = raw.lines().map(|l| l.chars().count()).max().unwrap_or(0);
    if let Some(cols) = caps.columns {
        if cols < needed {
            return Ok(QrDisplay::SuppressedNarrow { cols, needed, is_ascii: use_ascii });
        }
    }
    let text = if caps.is_tty && caps.utf8 && !caps.no_color && !caps.dumb {
        wrap_qr_ansi_per_line(&raw)
    } else {
        raw
    };
    Ok(QrDisplay::Rendered { text, loopback_hints: is_loopback.then(loopback_hints) })
}

/// Renders the human-readable pairing card (with optional UTF-8 half-block or ASCII QR).
pub(crate) fn render_pair_card_text(
    out: &PairCreateOutput,
    qr: &QrDisplay,
    tailnet_name: Option<&str>,
    opened_url: Option<&str>,
) -> String {
    let mut buf = String::new();
    let (is_https, host_kind) =
        classify_pair_url(&out.base_url).unwrap_or((out.base_url.starts_with("https://"), PairHostKind::Public));
    if tailnet_name.is_some() || host_kind == PairHostKind::Tailscale {
        let tailnet_label = tailnet_name.unwrap_or("your tailnet");
        buf.push_str(&format!(
            "1. On your phone, install Tailscale and sign in to {tailnet_label}.\n"
        ));
    } else if is_https && host_kind != PairHostKind::Loopback {
        buf.push_str(&format!(
            "1. Make sure your phone can reach {} over HTTPS.\n",
            out.base_url
        ));
    } else if host_kind == PairHostKind::Lan {
        buf.push_str(
            "1. Connect your phone to the same local network (Wi-Fi) as this host.\n",
        );
    } else {
        buf.push_str(&format!(
            "1. Warning: {} is loopback-only — a phone cannot reach it directly.\n",
            out.base_url
        ));
    }
    match qr {
        QrDisplay::Rendered { text, loopback_hints } => {
            if loopback_hints.is_some() {
                buf.push_str(
                    "2. Scan this QR code for local/simulator use only (for a phone, run 'imp up --tailscale --pair' or bind LAN):\n\n",
                );
            } else {
                buf.push_str(
                    "2. Scan this QR code with your phone camera or the Impromptu app:\n\n",
                );
            }
            buf.push_str(text);
            if !text.ends_with('\n') {
                buf.push('\n');
            }
            buf.push('\n');
            if let Some(hints) = loopback_hints {
                for hint in hints {
                    buf.push_str(&format!("   - {hint}\n"));
                }
            }
        }
        QrDisplay::SuppressedNarrow { cols, needed, is_ascii } => {
            let kind = if *is_ascii { "ASCII" } else { "UTF-8" };
            buf.push_str(&format!(
                "2. Terminal QR suppressed (terminal is {cols} cols wide; {kind} QR needs {needed} cols — widen the terminal or use the URL and short code below).\n"
            ));
        }
        QrDisplay::Unavailable => {}
    }
    let scope_list: Vec<&str> = out.scopes.iter().map(|s| s.as_str()).collect();
    buf.push_str(&format!("Server URL: {}\n", out.base_url));
    buf.push_str(&format!("Pair page:  {}/pair\n", out.base_url.trim_end_matches('/')));
    buf.push_str(&format!("Short code: {}\n", out.code));
    buf.push_str(&format!(
        "Scope:      {} (expires in {}; single use)\n",
        scope_list.join(", "),
        format_ttl_human(out.expires_in)
    ));
    if let Some(ref lbl) = out.label {
        buf.push_str(&format!("Label:      {lbl}\n"));
    }
    if let Some(url) = opened_url {
        buf.push_str(&format!(
            "Opened local browser at {url} — enter short code {} to sign in.\n",
            out.code
        ));
    }
    buf
}

pub(crate) fn select_qr_payload(out: &PairCreateOutput, native_qr: bool) -> (Option<&str>, &'static str) {
    if native_qr {
        (out.qr_uri.as_deref(), "native")
    } else if let Some(ref web) = out.web_pair_url {
        (Some(web.as_str()), "web")
    } else {
        (out.qr_uri.as_deref(), "native")
    }
}

/// Options passed to [`create_and_render_pairing`].
pub(crate) struct PairRenderOpts<'a> {
    pub cfg: Option<&'a Path>,
    pub store: Option<&'a Path>,
    pub principal: Option<&'a str>,
    pub args: &'a PairArgs,
    pub base_url_override: Option<String>,
    pub tailnet_name: Option<&'a str>,
    pub as_json: bool,
}

fn sanitize_terminal_text(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Mints a pairing offer via `ui` and prints the formatted pairing card or JSON payload.
pub(crate) fn create_and_render_pairing(
    ui: &dyn UiBackend,
    opts: PairRenderOpts<'_>,
) -> Result<PairCreateOutput, String> {
    create_and_render_pairing_with_caps(ui, opts, TerminalCaps::detect()).map(|(out, _)| out)
}

fn create_and_render_pairing_with_caps(
    ui: &dyn UiBackend,
    opts: PairRenderOpts<'_>,
    caps: TerminalCaps,
) -> Result<(PairCreateOutput, bool), String> {
    let PairRenderOpts {
        cfg,
        store,
        principal,
        args,
        base_url_override,
        tailnet_name,
        as_json,
    } = opts;
    let cfg_path = resolve_config_path(cfg);
    let validated_override = match base_url_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(validate_pairing_base_url(raw)?.0),
        None => match read_pair_endpoint_hints(cfg_path.as_deref())?.public_url {
            Some(raw) => Some(validate_pairing_base_url(&raw)?.0),
            None => None,
        },
    };
    let store_paths = collect_store_paths(cfg, store);
    let effective_principal = principal
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| human_caller().principal);
    let out = ui.pair_create(PairCreateRequest {
        config_path: cfg_path,
        store_paths,
        principal: effective_principal,
        scope: if args.read_only { PairScope::ReadOnly } else { PairScope::Owner },
        ttl_secs: args.ttl.unwrap_or(DEFAULT_PAIR_TTL_SECS),
        label: args.label.clone(),
        base_url_override: validated_override,
    })?;

    let is_loopback =
        classify_pair_url(&out.base_url).is_some_and(|(_, k)| k == PairHostKind::Loopback);
    let (qr_payload, qr_kind) = select_qr_payload(&out, args.native_qr);
    let qr_display = if as_json || args.no_qr || (super::style::is_agent() && !args.qr) {
        QrDisplay::Unavailable
    } else {
        select_and_render_qr(ui, qr_payload, is_loopback, caps, || {
            build_loopback_hints(&out.base_url, &discover_current_host_ipv4s())
        })?
    };

    let mut opened_url: Option<String> = None;
    let mut open_err: Option<String> = None;
    if args.open {
        match open_local_pair_page(&out.local_base_url) {
            Ok(url) => opened_url = Some(url),
            Err(e) => open_err = Some(e),
        }
    }

    if as_json {
        let payload = json!({
            "ok": open_err.is_none(),
            "pairing_id": out.pairing_id,
            "code": out.code,
            "qr_code": out.qr_code,
            "qr_uri": out.qr_uri,
            "web_pair_url": out.web_pair_url,
            "qr_payload_kind": qr_kind,
            "base_url": out.base_url,
            "loopback_only": is_loopback,
            "local_pair_url": format!("{}/pair", out.local_base_url.trim_end_matches('/')),
            "instance_id": out.instance_id,
            "principal": out.principal,
            "scopes": out.scopes,
            "label": out.label,
            "expires_in": out.expires_in,
            "expires_at_ms": out.expires_at_ms,
            "device_auth_enabled": out.device_auth_enabled,
            "opened_url": opened_url,
            "error": open_err,
        });
        super::style::print_json(&payload)?;
    } else {
        if !out.device_auth_enabled {
            let te = super::style::Theme::stderr();
            if te.is_human() {
                eprintln!(
                    "{}",
                    te.warn_line("[ui].device_auth is not enabled in config.toml; enable device_auth = true (or run 'imp up --setup' / 'imp up --tailscale') so imp accepts paired devices.")
                );
            } else {
                eprintln!(
                    "[imp-pair] note: [ui].device_auth is not enabled in config.toml; enable device_auth = true (or run 'imp up --setup' / 'imp up --tailscale') so imp accepts paired devices."
                );
            }
        }
        let t = super::style::Theme::stdout();
        if t.is_human() {
            println!("{}", t.header("Pair device", Some("single-use code")));
        }
        let card = render_pair_card_text(&out, &qr_display, tailnet_name, opened_url.as_deref());
        print!("{card}");
        let _ = std::io::stdout().flush();
    }

    if let Some(err) = open_err {
        return Err(err);
    }
    Ok((out, is_loopback))
}

/// Terminal outcome of [`wait_for_pairing_redemption`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairWaitOutcome {
    Paired(Option<Box<PairedDeviceSummary>>),
    Expired,
    Burned,
    NotFound,
    Cancelled,
}

/// Options passed to [`wait_for_pairing_redemption`].
pub struct PairWaitOpts<'a> {
    pub config_path: Option<&'a Path>,
    pub store_paths: &'a [PathBuf],
    pub pairing_id: &'a str,
    pub principal: &'a str,
    pub prior_device_ids: &'a BTreeSet<String>,
    pub poll_interval: Duration,
    pub cancel: &'a CancellationToken,
}

fn match_redeemed_device(
    devices: Vec<PairedDeviceSummary>,
    prior_ids: &BTreeSet<String>,
    principal: &str,
    consumed_at_ms: Option<i64>,
) -> Option<PairedDeviceSummary> {
    let candidates: Vec<PairedDeviceSummary> = devices
        .into_iter()
        .filter(|d| {
            !prior_ids.contains(&d.device_id)
                && d.revoked_at_ms.is_none()
                && d.principal == principal
        })
        .collect();
    if let Some(ts) = consumed_at_ms {
        if let Some(exact) = candidates.iter().find(|d| d.created_at_ms == ts) {
            return Some(exact.clone());
        }
    }
    candidates.into_iter().max_by_key(|d| d.created_at_ms)
}

/// Polls [`UiBackend::pair_status`] until `pairing_id` is consumed, expired, burned, missing,
/// or `cancel` fires. On `Consumed`, reloads [`UiBackend::pair_list`] to identify the new device.
pub async fn wait_for_pairing_redemption(
    ui: &dyn UiBackend,
    opts: PairWaitOpts<'_>,
) -> Result<PairWaitOutcome, String> {
    let interval = opts.poll_interval.max(Duration::from_millis(10));
    loop {
        if opts.cancel.is_cancelled() {
            return Ok(PairWaitOutcome::Cancelled);
        }
        let status = ui.pair_status(opts.config_path, opts.store_paths, opts.pairing_id)?;
        match status.state {
            PairState::Pending => {}
            PairState::Consumed => {
                let devices = ui.pair_list(opts.config_path, opts.store_paths)?;
                let matched = match_redeemed_device(
                    devices,
                    opts.prior_device_ids,
                    opts.principal,
                    status.consumed_at_ms,
                );
                return Ok(PairWaitOutcome::Paired(matched.map(Box::new)));
            }
            PairState::Expired => return Ok(PairWaitOutcome::Expired),
            PairState::Burned => return Ok(PairWaitOutcome::Burned),
            PairState::NotFound => return Ok(PairWaitOutcome::NotFound),
        }
        tokio::select! {
            _ = opts.cancel.cancelled() => return Ok(PairWaitOutcome::Cancelled),
            _ = tokio::time::sleep(interval) => {}
        }
    }
}

pub(crate) fn format_pair_wait_outcome(pairing_id: &str, outcome: &PairWaitOutcome) -> String {
    match outcome {
        PairWaitOutcome::Paired(Some(dev)) => {
            let label = sanitize_terminal_text(&dev.label);
            let platform = sanitize_terminal_text(dev.platform.as_deref().unwrap_or("device"));
            let id = sanitize_terminal_text(&dev.device_id);
            format!("Paired! {label} ({platform}, {id})")
        }
        PairWaitOutcome::Paired(None) => {
            format!("Paired! Pairing offer {} was redeemed.", sanitize_terminal_text(pairing_id))
        }
        PairWaitOutcome::Expired => {
            "Pairing code expired. Run 'imp pair' for a fresh code.".to_string()
        }
        PairWaitOutcome::Burned => {
            "Pairing code was burned or revoked. Run 'imp pair' for a fresh code.".to_string()
        }
        PairWaitOutcome::NotFound => {
            "Pairing offer is no longer present. Run 'imp pair' for a fresh code.".to_string()
        }
        PairWaitOutcome::Cancelled => {
            "\nStopped waiting. The pairing code remains valid until it expires (run 'imp pair --list' to check)."
                .to_string()
        }
    }
}

struct PairConfigEndpointHints {
    public_url: Option<String>,
    ui_bind: Option<String>,
    ui_port: u16,
    ui_base_path: String,
    ui_device_auth: bool,
    store_http_bind_host: Option<String>,
    store_http_target: Option<(u16, String)>,
}

/// Bound listener metadata for a live `imp ui` server (used by both the
/// colocated/supervised UI proxy and `imp pair` when `supervise.sock` is live).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LiveUiEndpoint {
    pub bind_host: String,
    pub port: u16,
    pub base_path: String,
}

fn parse_bind_host_port(raw: &str) -> Option<(String, u16)> {
    raw.parse::<std::net::SocketAddr>()
        .ok()
        .map(|a| (a.ip().to_string(), a.port()))
        .or_else(|| {
            let (host, port) = raw.rsplit_once(':')?;
            if host.contains(':') && !(host.starts_with('[') && host.ends_with(']')) {
                return None;
            }
            Some((host.trim().to_string(), port.parse::<u16>().ok()?))
        })
        .filter(|(_, p)| *p > 0)
}

fn format_lan_base_url(host: &str, port: u16, base_path: &str) -> Option<String> {
    let bare = strip_brackets(host.trim());
    if bare.is_empty() || is_unspecified_host(bare) {
        return None;
    }
    let authority_host = if bare.contains(':') { format!("[{bare}]") } else { bare.to_string() };
    let candidate = format!("http://{authority_host}:{port}{base_path}");
    match validate_pairing_base_url(&candidate) {
        Ok((norm, PairHostKind::Lan)) => Some(norm),
        _ => None,
    }
}

/// Resolves a LAN `http://` pairing URL when a configured bind address listens on a concrete LAN
/// host or an unspecified interface (`0.0.0.0`/`::`). Loopback, Tailscale, and public binds return
/// `None` so `imp pair` never emits an unreachable LAN URL or cleartext non-LAN URL.
fn resolve_bound_lan_url(
    hints: &PairConfigEndpointHints,
    discover_ips: impl FnOnce() -> DiscoveredHostIps,
) -> Option<String> {
    let mut candidates = Vec::with_capacity(2);
    if let Some(ref bind) = hints.ui_bind {
        candidates.push((bind.as_str(), hints.ui_port, hints.ui_base_path.as_str()));
    }
    if let (Some(ref host), Some((port, ref bp))) =
        (&hints.store_http_bind_host, &hints.store_http_target)
    {
        candidates.push((host.as_str(), *port, bp.as_str()));
    }
    let mut discover = Some(discover_ips);
    let mut discovered: Option<DiscoveredHostIps> = None;
    for (bind_host, port, base_path) in candidates {
        if is_unspecified_host(bind_host) {
            if let Some(f) = discover.take() {
                discovered = Some(f());
            }
            if let Some(ip) = discovered.as_ref().and_then(|d| d.lan.first()) {
                if let Some(url) = format_lan_base_url(&ip.to_string(), port, base_path) {
                    return Some(url);
                }
            }
        } else if let Some(url) = format_lan_base_url(bind_host, port, base_path) {
            return Some(url);
        }
    }
    None
}

fn read_pair_endpoint_hints(cfg_path: Option<&Path>) -> Result<PairConfigEndpointHints, String> {
    let mut hints = PairConfigEndpointHints {
        public_url: None,
        ui_bind: None,
        ui_port: DEFAULT_LOCAL_PORT,
        ui_base_path: String::new(),
        ui_device_auth: true,
        store_http_bind_host: None,
        store_http_target: None,
    };
    let Some(path) = cfg_path.filter(|p| p.is_file()) else {
        return Ok(hints);
    };
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed reading config {}: {e}", path.display()))?;
    // Omit the raw TOML error snippet so parse failures never echo secrets on adjacent lines.
    let doc = toml::from_str::<toml::Value>(&raw)
        .map_err(|e| format!("invalid TOML in {}: {}", path.display(), e.message()))?;
    let ui_tbl = doc.get("ui").and_then(toml::Value::as_table);
    let sh_tbl = doc
        .get("store")
        .and_then(|s| s.get("http"))
        .and_then(toml::Value::as_table);
    let opt_str = |tbl: Option<&toml::map::Map<String, toml::Value>>, key, section| {
        tbl.map(|t| read_opt_string_field(t, key, section, path, false).map_err(|e| e.message))
            .transpose()
            .map(Option::flatten)
    };
    let sh_url = opt_str(sh_tbl, "public_url", "store.http")?;
    let ui_url = opt_str(ui_tbl, "public_url", "ui")?;
    let mut loopback_url = None;
    for candidate in [sh_url, ui_url].into_iter().flatten() {
        let (norm, kind) = validate_pairing_base_url(&candidate)?;
        if kind != PairHostKind::Loopback {
            hints.public_url = Some(norm);
            break;
        }
        if loopback_url.is_none() {
            loopback_url = Some(norm);
        }
    }
    if hints.public_url.is_none() {
        hints.public_url = loopback_url;
    }
    if let Some(val) = ui_tbl.and_then(|t| t.get("port")) {
        let port = val
            .as_integer()
            .and_then(|n| u16::try_from(n).ok())
            .ok_or_else(|| format!("invalid [ui].port in {}: expected 0..=65535", path.display()))?;
        if port > 0 {
            hints.ui_port = port;
        }
    }
    hints.ui_bind = opt_str(ui_tbl, "bind", "ui")?;
    let opt_bool = |key: &str| -> Result<Option<bool>, String> {
        match ui_tbl.and_then(|t| t.get(key)) {
            None => Ok(None),
            Some(v) => v
                .as_bool()
                .map(Some)
                .ok_or_else(|| format!("invalid [ui].{key} in {}: expected boolean", path.display())),
        }
    };
    let allow_unauth = opt_bool("allow_unauthenticated")?.unwrap_or(false);
    hints.ui_device_auth = opt_bool("device_auth")?.unwrap_or(!allow_unauth);
    if let Some(bp) = opt_str(ui_tbl, "base_path", "ui")? {
        hints.ui_base_path = normalize_ui_base_path(&bp)?;
    }
    if let Some(bind) = opt_str(sh_tbl, "bind", "store.http")? {
        if let Some((host, port)) = parse_bind_host_port(&bind) {
            let bp = match opt_str(sh_tbl, "base_path", "store.http")? {
                Some(raw_bp) => normalize_ui_base_path(&raw_bp)?,
                None => String::new(),
            };
            hints.store_http_bind_host = Some(host);
            hints.store_http_target = Some((port, bp));
        }
    }
    Ok(hints)
}

/// Reads the highest-priority validated `public_url` (`[store.http].public_url` >
/// `[ui].public_url`, preferring non-loopback over loopback).
pub(crate) fn read_configured_pair_public_url(
    cfg_path: Option<&Path>,
) -> Result<Option<String>, String> {
    read_pair_endpoint_hints(cfg_path).map(|h| h.public_url)
}

#[cfg(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
async fn probe_live_supervisor_ui_endpoint(
    cfg: Option<&Path>,
    store: Option<&Path>,
) -> Option<LiveUiEndpoint> {
    let layout = crate::supervise::SuperviseLayout::resolve(cfg, store, None, None).ok()?;
    if !layout.supervise_sock.exists() {
        return None;
    }
    let resp = tokio::time::timeout(
        Duration::from_millis(500),
        crate::supervise::send_supervise_request(
            &layout.supervise_sock,
            &crate::supervise::SuperviseRequest::Status,
        ),
    )
    .await
    .ok()?
    .ok()?;
    if !resp.ok {
        return None;
    }
    let ui_url = resp.ui_url.as_deref()?;
    let parsed = reqwest::Url::parse(ui_url).ok()?;
    let port = parsed.port_or_known_default().filter(|&p| p > 0)?;
    let bind_host = resp
        .ui_bind
        .filter(|b| !b.trim().is_empty())
        .or_else(|| parsed.host_str().map(str::to_string))?;
    Some(LiveUiEndpoint {
        bind_host,
        port,
        base_path: String::new(),
    })
}

#[cfg(not(all(
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
)))]
async fn probe_live_supervisor_ui_endpoint(
    _cfg: Option<&Path>,
    _store: Option<&Path>,
) -> Option<LiveUiEndpoint> {
    None
}

/// Resolves the pairing base URL when `--url` is omitted:
/// non-loopback `[store.http].public_url` > non-loopback `[ui].public_url` > active read-only
/// `tailscale serve` HTTPS URL (`RemoteAccessState::Active` only, `<= 2 s` total budget,
/// including macOS `Tailscale.app` fallback) > validated non-loopback `request_origin` >
/// LAN URL from a LAN- or wildcard-bound UI listener (defaulting omitted `[ui].bind` to
/// `0.0.0.0` when `device_auth` is enabled and no live supervisor overrides it) >
/// configured loopback `public_url` (or `None` for local loopback fallback).
pub(crate) async fn resolve_auto_pair_endpoint_for_ui(
    cfg_path: Option<&Path>,
    live_ui: Option<&LiveUiEndpoint>,
    request_origin: Option<&str>,
) -> Result<(Option<String>, Option<String>), String> {
    resolve_auto_pair_endpoint_for_ui_with_probe(cfg_path, live_ui, request_origin, true).await
}

/// Same as [`resolve_auto_pair_endpoint_for_ui`], optionally skipping the live
/// `tailscale` subprocess probe (e.g. when `imp up` was given `--no-tailscale`,
/// `IMP_NO_TAILSCALE=1`, or already ran Tailscale discovery).
pub(crate) async fn resolve_auto_pair_endpoint_for_ui_with_probe(
    cfg_path: Option<&Path>,
    live_ui: Option<&LiveUiEndpoint>,
    request_origin: Option<&str>,
    allow_tailscale_probe: bool,
) -> Result<(Option<String>, Option<String>), String> {
    let mut hints = read_pair_endpoint_hints(cfg_path)?;
    if let Some(live) = live_ui {
        hints.ui_bind = Some(live.bind_host.clone());
        if live.port > 0 {
            hints.ui_port = live.port;
        }
        hints.ui_base_path = live.base_path.clone();
        hints.store_http_bind_host = None;
        hints.store_http_target = None;
    } else if hints.ui_bind.is_none() && hints.ui_device_auth {
        hints.ui_bind = Some(crate::default_config::DEFAULT_UI_LAN_BIND.to_string());
    }
    let mut loopback_configured = None;
    if let Some(ref configured) = hints.public_url {
        let (norm, kind) = validate_pairing_base_url(configured)?;
        if kind != PairHostKind::Loopback {
            return Ok((Some(norm), None));
        }
        loopback_configured = Some(norm);
    }

    let targets = if allow_tailscale_probe {
        let mut t = vec![(hints.ui_port, hints.ui_base_path.clone())];
        if let Some(ref store_target) = hints.store_http_target {
            if *store_target != t[0] {
                t.push(store_target.clone());
            }
        }
        t
    } else {
        Vec::new()
    };
    let deadline = tokio::time::Instant::now() + MAX_REMOTE_ACCESS_PROBE_TIMEOUT;
    for (listen_port, base_path) in targets {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let status = probe_remote_access(
            &RemoteAccessProbeOptions {
                tailscale_bin: None,
                listen_port,
                base_path,
                public_url: None,
                device_auth: false,
                auth_configured: false,
                trusted_proxies_configured: false,
                allow_funnel: false,
                funnel_allow_paths: Vec::new(),
                timeout: remaining,
            },
            None,
        )
        .await;
        match status.state {
            RemoteAccessState::Active => {
                if let Some(url) = status.https_url.as_deref() {
                    if let Ok((norm, PairHostKind::Tailscale | PairHostKind::Public)) =
                        validate_pairing_base_url(url)
                    {
                        let tailnet = status
                            .tailnet_name
                            .as_deref()
                            .map(sanitize_terminal_text)
                            .filter(|s| !s.trim().is_empty());
                        return Ok((Some(norm), tailnet));
                    }
                }
            }
            RemoteAccessState::NotInstalled
            | RemoteAccessState::DaemonStopped
            | RemoteAccessState::NeedsLogin
            | RemoteAccessState::NeedsMachineAuth
            | RemoteAccessState::FunnelWarning => break,
            RemoteAccessState::Off | RemoteAccessState::CertPending => {}
        }
    }
    if let Some(origin) = request_origin.map(str::trim).filter(|s| !s.is_empty()) {
        let cand = format!("{}{}", origin.trim_end_matches('/'), hints.ui_base_path);
        if let Ok((norm, kind)) = validate_pairing_base_url(&cand) {
            if kind != PairHostKind::Loopback {
                return Ok((Some(norm), None));
            }
        }
    }
    let needs_discovery = hints.ui_bind.as_deref().is_some_and(is_unspecified_host)
        || hints
            .store_http_bind_host
            .as_deref()
            .is_some_and(is_unspecified_host);
    let pre_discovered = if needs_discovery {
        tokio::task::spawn_blocking(discover_current_host_ipv4s)
            .await
            .unwrap_or_default()
    } else {
        DiscoveredHostIps::default()
    };
    if let Some(lan_url) = resolve_bound_lan_url(&hints, move || pre_discovered) {
        return Ok((Some(lan_url), None));
    }
    Ok((loopback_configured, None))
}

/// Mints and prints a pairing offer, then on an interactive TTY (unless `--no-wait`, `--json`,
/// `--agent`, loopback-only without `--qr`/`--open`, or `device_auth` disabled) waits live for the
/// phone to redeem it.
pub(crate) async fn create_render_and_maybe_wait_pairing(
    ui: &dyn UiBackend,
    opts: PairRenderOpts<'_>,
) -> Result<PairCreateOutput, String> {
    let caps = TerminalCaps::detect();
    let cfg_path = resolve_config_path(opts.cfg);
    let store_paths = collect_store_paths(opts.cfg, opts.store);
    let as_json = opts.as_json;
    let no_wait = opts.args.no_wait;
    let force_qr = opts.args.qr;
    let opened = opts.args.open;
    let (resolved_override, auto_tailnet) = match opts
        .base_url_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => (Some(validate_pairing_base_url(raw)?.0), None),
        None => {
            let live_ui = probe_live_supervisor_ui_endpoint(opts.cfg, opts.store).await;
            let (resolved, tailnet) =
                resolve_auto_pair_endpoint_for_ui(cfg_path.as_deref(), live_ui.as_ref(), None)
                    .await?;
            let resolved = resolved.or_else(|| {
                live_ui.as_ref().map(|l| {
                    let host = if l.bind_host.contains(':') { "[::1]" } else { "127.0.0.1" };
                    format!("http://{host}:{}{}", l.port, l.base_path)
                })
            });
            (resolved, tailnet)
        }
    };
    let prior_ids: BTreeSet<String> = if caps.is_tty && !as_json && !no_wait {
        ui.pair_list(cfg_path.as_deref(), &store_paths)
            .map(|list| list.into_iter().map(|d| d.device_id).collect())
            .unwrap_or_default()
    } else {
        BTreeSet::new()
    };
    let render_opts = PairRenderOpts {
        base_url_override: resolved_override,
        tailnet_name: opts.tailnet_name.or(auto_tailnet.as_deref()),
        ..opts
    };
    let (out, is_loopback) = create_and_render_pairing_with_caps(ui, render_opts, caps)?;
    let should_wait = caps.is_tty
        && !as_json
        && !super::style::is_agent()
        && !no_wait
        && out.device_auth_enabled
        && (!is_loopback || force_qr || opened);
    if !should_wait {
        return Ok(out);
    }
    let wait_msg = format!(
        "Waiting for phone to scan and pair (press Ctrl-C to stop waiting; code expires in {})...",
        format_ttl_human(out.expires_in)
    );
    let spinner = super::style::Spinner::start(&wait_msg);
    if !spinner.is_active() {
        println!("\n{wait_msg}");
        let _ = std::io::stdout().flush();
    }
    let cancel = CancellationToken::new();
    let sig_cancel = cancel.clone();
    let sig_task = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            sig_cancel.cancel();
        }
    });
    let outcome = wait_for_pairing_redemption(
        ui,
        PairWaitOpts {
            config_path: cfg_path.as_deref(),
            store_paths: &store_paths,
            pairing_id: &out.pairing_id,
            principal: &out.principal,
            prior_device_ids: &prior_ids,
            poll_interval: DEFAULT_PAIR_POLL_INTERVAL,
            cancel: &cancel,
        },
    )
    .await;
    sig_task.abort();
    let _ = sig_task.await;
    spinner.finish_clear();
    let outcome = outcome?;
    let t = super::style::Theme::stdout();
    let outcome_text = format_pair_wait_outcome(&out.pairing_id, &outcome);
    if matches!(outcome, PairWaitOutcome::Paired(_)) {
        println!("{}", t.ok_line(&outcome_text));
    } else {
        println!("{}", t.warn_line(&outcome_text));
    }
    let _ = std::io::stdout().flush();
    Ok(out)
}

struct CloudBootstrapResolvedConfig {
    auth_dir: PathBuf,
    public_url: String,
}

fn default_offline_auth_dir() -> PathBuf {
    default_config_path()
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join("auth"))
        .unwrap_or_else(|| PathBuf::from(".config/impromptu/auth"))
}

fn read_opt_string_field(
    tbl: &toml::map::Map<String, toml::Value>,
    key: &str,
    section: &str,
    cfg_path: &Path,
    as_json: bool,
) -> Result<Option<String>, PairCliError> {
    let Some(val) = tbl.get(key) else {
        return Ok(None);
    };
    let Some(raw) = val.as_str() else {
        return Err(PairCliError::new(
            1,
            "E_VALIDATION",
            format!("invalid [{section}].{key} in {}: expected string", cfg_path.display()),
            as_json,
        ));
    };
    if raw.chars().any(char::is_control) {
        return Err(PairCliError::new(
            1,
            "E_VALIDATION",
            format!(
                "invalid [{section}].{key} in {}: must not contain control characters",
                cfg_path.display()
            ),
            as_json,
        ));
    }
    let trimmed = raw.trim();
    Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
}

fn resolve_cloud_bootstrap_config(
    cfg_path: Option<&Path>,
    url_override: Option<&str>,
    as_json: bool,
) -> Result<CloudBootstrapResolvedConfig, PairCliError> {
    let mut cfg_auth_dir: Option<PathBuf> = None;
    let mut cfg_public_url: Option<String> = None;

    if let Some(path) = cfg_path.filter(|p| p.is_file()) {
        let raw = std::fs::read_to_string(path).map_err(|e| {
            PairCliError::new(
                1,
                "E_PAIR_FAILED",
                format!("failed reading config {}: {e}", path.display()),
                as_json,
            )
        })?;
        let doc = toml::from_str::<toml::Value>(&raw).map_err(|e| {
            PairCliError::new(
                1,
                "E_VALIDATION",
                format!("invalid TOML in {}: {e}", path.display()),
                as_json,
            )
        })?;
        let ui_tbl = doc.get("ui").and_then(toml::Value::as_table);
        let sh_tbl = doc
            .get("store")
            .and_then(|s| s.get("http"))
            .and_then(toml::Value::as_table);

        let raw_dir = match ui_tbl {
            Some(t) => read_opt_string_field(t, "auth_dir", "ui", path, as_json)?,
            None => None,
        }
        .or(match sh_tbl {
            Some(t) => read_opt_string_field(t, "auth_dir", "store.http", path, as_json)?,
            None => None,
        });
        if let Some(raw_d) = raw_dir {
            let expanded = resolve_path(&raw_d).unwrap_or_else(|| PathBuf::from(&raw_d));
            let resolved = if expanded.is_absolute() {
                expanded
            } else if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                parent.join(expanded)
            } else {
                expanded
            };
            cfg_auth_dir = Some(resolved);
        }

        let sh_url = match sh_tbl {
            Some(t) => read_opt_string_field(t, "public_url", "store.http", path, as_json)?,
            None => None,
        };
        let ui_url = match ui_tbl {
            Some(t) => read_opt_string_field(t, "public_url", "ui", path, as_json)?,
            None => None,
        };
        cfg_public_url = sh_url.or(ui_url);
    }

    let raw_url = url_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or(cfg_public_url)
        .ok_or_else(|| {
            PairCliError::new(
                1,
                "E_TLS_REQUIRED",
                "cloud bootstrap pairing requires an https:// public_url in config.toml ([store.http].public_url or [ui].public_url) or --url https://<host>",
                as_json,
            )
        })?;
    let norm_url = validate_http_base_url(&raw_url).map_err(|_| {
        PairCliError::new(
            1,
            "E_VALIDATION",
            "invalid cloud bootstrap public URL (expected https://<host> without query or fragment)",
            as_json,
        )
    })?;
    if !norm_url.starts_with("https://") {
        return Err(PairCliError::new(
            1,
            "E_TLS_REQUIRED",
            "cloud bootstrap pairing requires an https:// URL (refusing plain HTTP)",
            as_json,
        ));
    }

    Ok(CloudBootstrapResolvedConfig {
        auth_dir: cfg_auth_dir.unwrap_or_else(default_offline_auth_dir),
        public_url: norm_url,
    })
}

pub(crate) struct CloudBootstrapCliOpts<'a> {
    pub(crate) cfg_path: Option<&'a Path>,
    pub(crate) store_paths: &'a [PathBuf],
    pub(crate) principal: Option<&'a str>,
    pub(crate) label: Option<String>,
    pub(crate) ttl_secs: u64,
    pub(crate) allow_add_device: bool,
    pub(crate) url_override: Option<&'a str>,
    pub(crate) regenerate: bool,
    pub(crate) as_json: bool,
}

/// Mints or regenerates a single-use `256-bit` Mode B cloud bootstrap pairing
/// offer in `0600` `<auth_dir>/devices.db` without logging a single token byte.
pub(crate) fn issue_cloud_bootstrap_offer(
    opts: CloudBootstrapCliOpts<'_>,
) -> Result<(CloudBootstrapOutput, String), PairCliError> {
    let clamped_ttl = clamp_cloud_bootstrap_ttl_secs(opts.ttl_secs)
        .map_err(|e| PairCliError::from_device_auth(e, opts.as_json))?;
    let resolved =
        resolve_cloud_bootstrap_config(opts.cfg_path, opts.url_override, opts.as_json)?;
    let store_refs: Vec<&Path> = opts.store_paths.iter().map(PathBuf::as_path).collect();
    let dev_store = DeviceAuthStore::open_outside_stores(&resolved.auth_dir, &store_refs)
        .map_err(|msg| PairCliError::new(1, "E_PAIR_FAILED", msg, opts.as_json))?;
    let effective_principal = opts
        .principal
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| human_caller().principal);
    let input = CloudBootstrapInput {
        principal: effective_principal,
        ttl_secs: clamped_ttl,
        label: opts.label,
        base_url: Some(resolved.public_url.clone()),
        instance_id: dev_store.instance_id().to_string(),
        allow_add_device: opts.allow_add_device,
    };
    let out = if opts.regenerate {
        dev_store.regenerate_cloud_bootstrap(input)
    } else {
        dev_store.start_cloud_bootstrap(input)
    }
    .map_err(|e| PairCliError::from_device_auth(e, opts.as_json))?;
    Ok((out, resolved.public_url))
}

fn print_cloud_bootstrap_output(
    out: CloudBootstrapOutput,
    base_url: &str,
    as_json: bool,
) -> Result<(), PairCliError> {
    let pair_url = Zeroizing::new(out.pair_url.ok_or_else(|| {
        PairCliError::new(1, "E_TLS_REQUIRED", "missing https:// pairing URL", as_json)
    })?);
    let token = Zeroizing::new(out.token);
    if as_json {
        let payload = json!({
            "ok": true,
            "mode": "cloud_bootstrap",
            "pairing_id": out.pairing_id,
            "code": &*token,
            "pair_url": &*pair_url,
            "base_url": base_url,
            "instance_id": out.instance_id,
            "principal": out.principal,
            "scopes": out.scopes,
            "label": out.label,
            "expires_in": out.expires_in,
            "expires_at_ms": out.expires_at_ms,
        });
        let rendered = Zeroizing::new(
            super::style::format_json(&payload)
                .map_err(|e| PairCliError::new(1, "E_PAIR_FAILED", e, true))?,
        );
        println!("{}", *rendered);
    } else {
        // Strict single-URL stdout emission (`specs/cloud.md` `INV-CLOUD-05`): zero stderr bytes.
        println!("{}", *pair_url);
    }
    Ok(())
}

/// Async entrypoint for `imp pair` that additionally runs the live TTY redemption wait loop
/// for standard `imp pair` offers (unless `--no-wait` or `--json`).
pub async fn run_pair_command_typed_async(
    args: &PairArgs,
    cfg: Option<&Path>,
    store: Option<&Path>,
    principal: Option<&str>,
    fmt: OutputFormat,
    ui: Option<&dyn UiBackend>,
) -> Result<(), PairCliError> {
    if !args.list
        && args.revoke.is_none()
        && !args.revoke_all
        && !args.cloud_bootstrap
        && !args.regenerate
    {
        let Some(ui_backend) = ui else {
            return Err(PairCliError::plain(
                "UI backend is not attached; device pairing requires a UiBackend (run via the `imp` binary)",
            ));
        };
        let as_json = matches!(fmt, OutputFormat::Json | OutputFormat::Jsonl);
        create_render_and_maybe_wait_pairing(
            ui_backend,
            PairRenderOpts {
                cfg,
                store,
                principal,
                args,
                base_url_override: args.url.clone(),
                tailnet_name: None,
                as_json,
            },
        )
        .await
        .map_err(PairCliError::plain)?;
        return Ok(());
    }
    run_pair_command_typed(args, cfg, store, principal, fmt, ui)
}

pub fn run_pair_command(
    args: &PairArgs,
    cfg: Option<&Path>,
    store: Option<&Path>,
    principal: Option<&str>,
    fmt: OutputFormat,
    ui: Option<&dyn UiBackend>,
) -> Result<(), String> {
    run_pair_command_typed(args, cfg, store, principal, fmt, ui).map_err(|e| e.message)
}

pub fn run_pair_command_typed(
    args: &PairArgs,
    cfg: Option<&Path>,
    store: Option<&Path>,
    principal: Option<&str>,
    fmt: OutputFormat,
    ui: Option<&dyn UiBackend>,
) -> Result<(), PairCliError> {
    let cfg_path = resolve_config_path(cfg);
    let store_paths = collect_store_paths(cfg, store);
    let as_json = matches!(fmt, OutputFormat::Json | OutputFormat::Jsonl);

    if args.regenerate && !args.cloud_bootstrap {
        return Err(PairCliError::new(
            1,
            "E_VALIDATION",
            "'imp pair --regenerate' requires --cloud-bootstrap",
            as_json,
        ));
    }
    if args.cloud_bootstrap {
        if args.read_only {
            return Err(PairCliError::new(
                1,
                "E_VALIDATION",
                "--cloud-bootstrap always pairs an owner device; omit --read-only",
                as_json,
            ));
        }
        let ttl_secs = args.ttl.unwrap_or(CLOUD_BOOTSTRAP_PAIR_TTL_SECS);
        let (out, base_url) = issue_cloud_bootstrap_offer(CloudBootstrapCliOpts {
            cfg_path: cfg_path.as_deref(),
            store_paths: &store_paths,
            principal,
            label: args.label.clone(),
            ttl_secs,
            allow_add_device: args.add_device,
            url_override: args.url.as_deref(),
            regenerate: args.regenerate,
            as_json,
        })?;
        return print_cloud_bootstrap_output(out, &base_url, as_json);
    }

    let Some(ui_backend) = ui else {
        return Err(PairCliError::plain(
            "UI backend is not attached; device pairing requires a UiBackend (run via the `imp` binary)",
        ));
    };

    if args.list {
        let devices = ui_backend
            .pair_list(cfg_path.as_deref(), &store_paths)
            .map_err(PairCliError::plain)?;
        if as_json {
            let payload = json!({ "ok": true, "devices": devices });
            super::style::print_json(&payload).map_err(PairCliError::plain)?;
            return Ok(());
        }
        let t = super::style::Theme::stdout();
        if devices.is_empty() {
            println!("{}", t.dim("No paired devices found."));
            return Ok(());
        }
        if t.is_human() {
            println!("{}", t.header("Paired devices", Some(&format!("{}", devices.len()))));
        }
        for dev in &devices {
            let revoked = dev.revoked_at_ms.is_some();
            let status = if revoked { "revoked" } else { "active" };
            let scopes: Vec<&str> = dev.scopes.iter().map(|s| s.as_str()).collect();
            let platform = dev.platform.as_deref().unwrap_or("-");
            let ts_login = dev
                .tailscale_login
                .as_deref()
                .map(|l| format!(" ts={l}"))
                .unwrap_or_default();
            if t.is_human() {
                let g = t.glyphs();
                let mark = if revoked { t.dim(g.dot) } else { t.ok(g.ok) };
                let st_pad = format!("{status:<7}");
                let st = if revoked { t.dim(&st_pad) } else { t.ok(&st_pad) };
                println!(
                    "  {mark} {}  {st}  {}  {}  {}{}",
                    t.code(&dev.device_id),
                    t.accent(&format!("{:<9}", scopes.join(","))),
                    t.dim(&format!("{platform:<12}")),
                    t.bold(&dev.label),
                    t.dim(&ts_login)
                );
            } else {
                println!(
                    "{}  {:<7}  {:<9}  {:<12}  {}{}",
                    dev.device_id,
                    status,
                    scopes.join(","),
                    platform,
                    dev.label,
                    ts_login
                );
            }
        }
        return Ok(());
    }

    if args.revoke.is_some() || args.revoke_all {
        let res = ui_backend
            .pair_revoke(
                cfg_path.as_deref(),
                &store_paths,
                args.revoke.as_deref(),
                args.revoke_all,
            )
            .map_err(PairCliError::plain)?;
        if as_json {
            let payload = json!({
                "ok": true,
                "device_id": res.device_id,
                "all": res.all,
                "already_revoked": res.already_revoked,
                "revoked_count": res.revoked_count,
            });
            super::style::print_json(&payload).map_err(PairCliError::plain)?;
            return Ok(());
        }
        let t = super::style::Theme::stdout();
        if res.all {
            if res.revoked_count == 0 {
                println!("{}", t.dim("No active paired devices to revoke."));
            } else {
                println!(
                    "{}",
                    t.ok_line(&format!("Revoked {} active paired device(s).", res.revoked_count))
                );
            }
        } else if let Some(ref id) = res.device_id {
            if res.already_revoked {
                println!("{}", t.dim(&format!("Device {id} was already revoked.")));
            } else {
                println!("{}", t.ok_line(&format!("Revoked device {}.", t.code(id))));
            }
        }
        return Ok(());
    }

    create_and_render_pairing(
        ui_backend,
        PairRenderOpts {
            cfg,
            store,
            principal,
            args,
            base_url_override: args.url.clone(),
            tailnet_name: None,
            as_json,
        },
    )
    .map_err(PairCliError::plain)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{AgentCli, EngineCommand};
    use clap::Parser;
    use impromptu_store_http::{
        digest_cloud_bootstrap_token, CloudBootstrapState, DeviceScope,
        CLOUD_BOOTSTRAP_TOKEN_B64_LEN, DEVICES_DB_FILENAME,
    };
    use std::fs;

    #[test]
    fn cloud_bootstrap_cli_flags_and_regeneration_contract() {
        // Clap parses both `imp pair --cloud-bootstrap` and
        // `imp pair --cloud-bootstrap --regenerate`, and rejects bare `--regenerate`
        // as well as removed `pair {create,regenerate}` subcommands.
        let create_cli =
            AgentCli::try_parse_from(["imp", "pair", "--cloud-bootstrap", "--ttl", "900"])
                .expect("parse imp pair --cloud-bootstrap");
        assert_eq!(
            create_cli.command,
            Some(EngineCommand::Pair(PairArgs {
                cloud_bootstrap: true,
                ttl: Some(900),
                ..PairArgs::default()
            }))
        );
        assert!(!create_cli.opts.json);

        let regen_cli = AgentCli::try_parse_from([
            "imp",
            "pair",
            "--cloud-bootstrap",
            "--regenerate",
            "--ttl",
            "1800",
            "--add-device",
            "--url",
            "https://imp.example.com",
            "--json",
        ])
        .expect("parse imp pair --cloud-bootstrap --regenerate");
        assert_eq!(
            regen_cli.command,
            Some(EngineCommand::Pair(PairArgs {
                cloud_bootstrap: true,
                regenerate: true,
                ttl: Some(1800),
                add_device: true,
                url: Some("https://imp.example.com".into()),
                ..PairArgs::default()
            }))
        );
        assert!(regen_cli.opts.json);
        assert!(AgentCli::try_parse_from(["imp", "pair", "--regenerate"]).is_err());
        assert!(AgentCli::try_parse_from(["imp", "pair", "create"]).is_err());
        assert!(AgentCli::try_parse_from(["imp", "pair", "regenerate"]).is_err());

        // End-to-end offline mint + TTL clamp + zero-raw-token storage + exit-4 owner guard.
        let tmp = tempfile::tempdir().expect("tempdir");
        let auth_dir = tmp.path().join("auth");
        let store_dir = tmp.path().join("data");
        fs::create_dir_all(&store_dir).expect("mkdir data");
        let store_path = store_dir.join("store.db");
        let cfg_path = tmp.path().join("config.toml");
        fs::write(
            &cfg_path,
            format!(
                "[store]\npath = '{}'\n\n[ui]\nauth_dir = '{}'\npublic_url = 'https://imp.example.com'\ndevice_auth = true\n",
                store_path.display(),
                auth_dir.display(),
            ),
        )
        .expect("write config.toml");

        let store_paths = vec![store_path.clone()];
        let issue = |cfg: &Path, ttl_secs, allow_add_device, url_override, regenerate| {
            issue_cloud_bootstrap_offer(CloudBootstrapCliOpts {
                cfg_path: Some(cfg),
                store_paths: &store_paths,
                principal: None,
                label: None,
                ttl_secs,
                allow_add_device,
                url_override,
                regenerate,
                as_json: false,
            })
        };
        let (first, base) =
            issue(&cfg_path, 3600, false, None, false).expect("initial cloud bootstrap mint");
        assert_eq!(base, "https://imp.example.com");
        assert_eq!(first.expires_in, 900);
        assert_eq!(first.token.len(), CLOUD_BOOTSTRAP_TOKEN_B64_LEN);
        assert_eq!(
            first.pair_url.as_deref(),
            Some(format!("https://imp.example.com/?pair={}", first.token).as_str())
        );
        // Redacted Debug never leaks raw token or pair_url.
        let dbg = format!("{first:?}");
        assert!(!dbg.contains(&first.token));

        // Raw `devices.db` is 0600, holds domain-separated SHA-256 digest only, 0 raw token bytes.
        let db_path = auth_dir.join(DEVICES_DB_FILENAME);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&db_path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let raw_db = fs::read_to_string(&db_path).expect("read devices.db");
        assert!(!raw_db.contains(&first.token), "raw token leaked into devices.db");
        let expected_hash = digest_cloud_bootstrap_token(&first.token).expect("digest");
        assert!(raw_db.contains(&expected_hash));

        // Low TTL clamps to 60s; regenerate atomically burns the first offer.
        let (second, _) =
            issue(&cfg_path, 10, false, None, true).expect("regenerate cloud bootstrap");
        assert_eq!(second.expires_in, 60);
        assert_ne!(second.token, first.token);
        let raw_db2 = fs::read_to_string(&db_path).expect("read devices.db");
        assert!(!raw_db2.contains(&first.token));
        assert!(!raw_db2.contains(&second.token));
        assert!(!raw_db2.contains(&expected_hash), "prior digest must be burned");

        // Plain HTTP URL override rejected fail-closed with E_TLS_REQUIRED.
        let tls_err = issue(&cfg_path, 900, false, Some("http://imp.example.com"), true)
            .expect_err("plain http must fail");
        assert_eq!(tls_err.code, "E_TLS_REQUIRED");

        // Zero TTL rejected fail-closed.
        let zero_err = issue(&cfg_path, 0, false, None, true).expect_err("ttl=0 must fail");
        assert_eq!(zero_err.code, "E_VALIDATION");

        // Once an active Owner device exists, `regenerate --cloud-bootstrap` without
        // `--add-device` refuses with E_OWNER_ALREADY_PAIRED (exit 4), while
        // `--add-device` succeeds cleanly.
        let dev_store = DeviceAuthStore::open(&auth_dir).expect("open store");
        assert_eq!(
            dev_store.cloud_bootstrap_status().expect("status").map(|s| s.state),
            Some(CloudBootstrapState::Active)
        );
        dev_store
            .issue_direct_device_tokens(
                "human:owner",
                DeviceScope::Owner,
                Some("Owner Laptop"),
                Some("web"),
                None,
                dev_store.instance_id(),
            )
            .expect("pair owner device");

        let regen_args = PairArgs {
            cloud_bootstrap: true,
            regenerate: true,
            ttl: Some(900),
            ..PairArgs::default()
        };
        let paired_err = run_pair_command_typed(
            &regen_args,
            Some(&cfg_path),
            Some(&store_path),
            None,
            OutputFormat::Json,
            None,
        )
        .expect_err("must refuse owner takeover");
        assert_eq!(paired_err.exit_code, EXIT_OWNER_ALREADY_PAIRED);
        assert_eq!(paired_err.code, "E_OWNER_ALREADY_PAIRED");
        assert_eq!(paired_err.body["code"], "E_OWNER_ALREADY_PAIRED");

        let (third, _) =
            issue(&cfg_path, 900, true, None, true).expect("regenerate with --add-device");
        assert_eq!(third.expires_in, 900);
        assert_ne!(third.token, second.token);

        // `auth_dir` inside the Store parent tree is rejected fail-closed.
        let bad_cfg = tmp.path().join("bad_config.toml");
        fs::write(
            &bad_cfg,
            format!(
                "[store]\npath = '{}'\n\n[ui]\nauth_dir = '{}'\npublic_url = 'https://imp.example.com'\n",
                store_path.display(),
                store_dir.join("auth").display(),
            ),
        )
        .expect("write bad config");
        assert!(issue(&bad_cfg, 900, false, None, true).is_err());
    }

    #[test]
    fn host_classification_url_validation_and_iface_parsers_match_ios_contract() {
        assert_eq!(classify_pair_host("127.0.0.1"), PairHostKind::Loopback);
        assert_eq!(classify_pair_host("[::1]"), PairHostKind::Loopback);
        assert_eq!(classify_pair_host("[::ffff:127.0.0.1]"), PairHostKind::Loopback);
        assert_eq!(classify_pair_host("localhost"), PairHostKind::Loopback);
        assert_eq!(classify_pair_host("app.localhost."), PairHostKind::Loopback);
        assert_eq!(classify_pair_host("100.64.0.1"), PairHostKind::Tailscale);
        assert_eq!(classify_pair_host("100.127.255.254"), PairHostKind::Tailscale);
        assert_eq!(classify_pair_host("100.128.0.1"), PairHostKind::Public);
        assert_eq!(classify_pair_host("[fd7a:115c:a1e0::1]"), PairHostKind::Tailscale);
        assert_eq!(classify_pair_host("[::ffff:100.64.1.2]"), PairHostKind::Tailscale);
        assert_eq!(classify_pair_host("box.tail123.ts.net"), PairHostKind::Tailscale);
        assert_eq!(classify_pair_host("box.beta.tailscale.net"), PairHostKind::Tailscale);
        assert_eq!(classify_pair_host("192.168.1.42"), PairHostKind::Lan);
        assert_eq!(classify_pair_host("10.0.0.5"), PairHostKind::Lan);
        assert_eq!(classify_pair_host("172.16.0.1"), PairHostKind::Lan);
        assert_eq!(classify_pair_host("169.254.1.2"), PairHostKind::Lan);
        assert_eq!(classify_pair_host("[fe80::1]"), PairHostKind::Lan);
        assert_eq!(classify_pair_host("[fd00::1]"), PairHostKind::Lan);
        assert_eq!(classify_pair_host("mac-mini.local"), PairHostKind::Lan);
        assert_eq!(classify_pair_host("imp.example.com"), PairHostKind::Public);

        assert_eq!(
            validate_pairing_base_url("https://box.tail1.ts.net/imp/").unwrap(),
            ("https://box.tail1.ts.net/imp".into(), PairHostKind::Tailscale)
        );
        assert_eq!(
            validate_pairing_base_url("http://192.168.1.42:7700").unwrap(),
            ("http://192.168.1.42:7700".into(), PairHostKind::Lan)
        );
        assert_eq!(
            validate_pairing_base_url("http://127.0.0.1:7700").unwrap(),
            ("http://127.0.0.1:7700".into(), PairHostKind::Loopback)
        );
        for bad in [
            "http://100.64.0.5:7700",
            "http://box.tail1.ts.net:7700",
            "http://[fd7a:115c:a1e0::1]:7700",
            "http://imp.example.com",
            "http://0.0.0.0:7700",
            "http://[::]:7700",
            "https://user:pass@imp.example.com",
            "https://imp.example.com?code=abc",
            "https://imp.example.com#code=abc",
        ] {
            assert!(validate_pairing_base_url(bad).is_err(), "must reject {bad}");
        }

        let linux_out = "\
2: wlan0    inet 192.168.1.42/24 brd 192.168.1.255 scope global wlan0\n\
3: docker0  inet 172.17.0.1/16 scope global docker0\n\
4: veth123  inet 10.99.0.2/24 scope global veth123\n\
5: tailscale0 inet 100.64.1.9/32 scope global tailscale0\n\
6: eth0     inet 169.254.2.3/16 scope link eth0\n\
7: eth1     inet 192.168.1.42/24 scope global eth1\n";
        let parsed_linux = parse_ip_addr_ipv4(linux_out);
        assert_eq!(parsed_linux.lan, vec![Ipv4Addr::new(192, 168, 1, 42)]);
        assert_eq!(parsed_linux.tailscale, vec![Ipv4Addr::new(100, 64, 1, 9)]);

        let mac_out = "\
lo0: flags=8049<UP,LOOPBACK>\n\
\tinet 127.0.0.1 netmask 0xff000000\n\
en0: flags=8863<UP,BROADCAST>\n\
\tinet 10.0.1.15 netmask 0xffffff00 broadcast 10.0.1.255\n\
utun4: flags=8051<UP,POINTOPOINT>\n\
\tinet 100.101.2.3 --> 100.101.2.3 netmask 0xffffffff\n";
        let parsed_mac = parse_ifconfig_ipv4(mac_out);
        assert_eq!(parsed_mac.lan, vec![Ipv4Addr::new(10, 0, 1, 15)]);
        assert_eq!(parsed_mac.tailscale, vec![Ipv4Addr::new(100, 101, 2, 3)]);
    }

    struct FakePairUi {
        qr_size: usize,
        states: std::sync::Mutex<std::collections::VecDeque<crate::widgets::PairStatusOutput>>,
        devices: std::sync::Mutex<Vec<PairedDeviceSummary>>,
    }

    #[async_trait::async_trait]
    impl UiBackend for FakePairUi {
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn render_qr_terminal(&self, _payload: &str) -> Result<String, String> {
            let w = self.qr_size + 8;
            Ok(format!("{}\n{}\n", "█".repeat(w), "▀".repeat(w)))
        }
        fn render_qr_ascii(&self, _payload: &str) -> Result<String, String> {
            let w = 2 * (self.qr_size + 8);
            Ok(format!("{}\n{}\n", "#".repeat(w), "#".repeat(w)))
        }
        fn pair_status(
            &self,
            _cfg: Option<&Path>,
            _stores: &[PathBuf],
            pairing_id: &str,
        ) -> Result<crate::widgets::PairStatusOutput, String> {
            let mut q = self.states.lock().unwrap();
            Ok(q.pop_front().unwrap_or(crate::widgets::PairStatusOutput {
                pairing_id: pairing_id.to_string(),
                state: PairState::Pending,
                expires_at_ms: Some(10_000),
                consumed_at_ms: None,
            }))
        }
        fn pair_list(
            &self,
            _cfg: Option<&Path>,
            _stores: &[PathBuf],
        ) -> Result<Vec<PairedDeviceSummary>, String> {
            Ok(self.devices.lock().unwrap().clone())
        }
        async fn run_subcommand(
            &self,
            _: Option<&Path>,
            _: Option<&Path>,
            _: bool,
            _: crate::UiCliArgs,
        ) -> Result<(), String> {
            Err("unused".into())
        }
        async fn wire(
            &self,
            _: crate::UiWireOpts<'_>,
            _: Option<&Path>,
            _: bool,
            _: &mut impromptu_core::Context,
        ) -> Result<(bool, Option<Box<dyn crate::UiHandle>>), String> {
            Err("unused".into())
        }
    }

    fn fake_dev(id: &str, label: &str, principal: &str, created_at_ms: i64, revoked: bool) -> PairedDeviceSummary {
        PairedDeviceSummary {
            device_id: id.into(),
            label: label.into(),
            platform: Some("ios".into()),
            app_version: None,
            tailscale_login: None,
            principal: principal.into(),
            scopes: vec![PairScope::Owner],
            created_at_ms,
            last_seen_ms: created_at_ms,
            refresh_expires_at_ms: created_at_ms + 100_000,
            revoked_at_ms: revoked.then_some(created_at_ms + 1),
            revoke_reason: None,
            current: false,
        }
    }

    #[test]
    fn qr_display_handles_loopback_ansi_no_color_ascii_and_narrow_widths() {
        assert!(detect_utf8_locale(None, None, None));
        assert!(detect_utf8_locale(Some("en_US.UTF-8"), Some("C"), Some("C")));
        assert!(!detect_utf8_locale(Some("C"), Some("en_US.UTF-8"), None));
        assert!(!detect_utf8_locale(None, None, Some("POSIX")));

        let ui = FakePairUi {
            qr_size: 21, // UTF-8 width = 29, ASCII width = 58
            states: Default::default(),
            devices: Default::default(),
        };
        let payload = Some("https://imp.example.com/pair#code=K7M4P9Q2abcdefghijklmn");
        let color_tty = TerminalCaps {
            is_tty: true,
            utf8: true,
            dumb: false,
            no_color: false,
            columns: Some(80),
        };

        // Loopback renders QR by default with loopback hints and per-line ANSI on color TTY.
        let QrDisplay::Rendered { text: lo_text, loopback_hints } =
            select_and_render_qr(&ui, payload, true, color_tty, || vec!["hint".into()]).unwrap()
        else {
            panic!("expected rendered loopback QR");
        };
        assert_eq!(loopback_hints, Some(vec!["hint".to_string()]));
        for line in lo_text.lines() {
            assert!(line.starts_with("\x1b[97;40m") && line.ends_with("\x1b[0m"));
            assert_eq!(line.matches("\x1b[97;40m").count(), 1);
        }

        // Color UTF-8 TTY wraps strictly per line without spanning '\n'.
        let QrDisplay::Rendered { text, loopback_hints } =
            select_and_render_qr(&ui, payload, false, color_tty, Vec::new).unwrap()
        else {
            panic!("expected rendered QR");
        };
        assert_eq!(loopback_hints, None);
        for line in text.lines() {
            assert!(line.starts_with("\x1b[97;40m") && line.ends_with("\x1b[0m"));
            assert_eq!(line.matches("\x1b[97;40m").count(), 1);
        }

        // NO_COLOR and non-TTY render QR by default and stay strictly ANSI-free.
        for caps in [
            TerminalCaps { no_color: true, ..color_tty },
            TerminalCaps { is_tty: false, ..color_tty },
        ] {
            let QrDisplay::Rendered { text, .. } =
                select_and_render_qr(&ui, payload, false, caps, Vec::new).unwrap()
            else {
                panic!("expected rendered QR");
            };
            assert!(!text.contains('\x1b'));
            assert!(text.contains('█'));
        }

        // Narrow width checks: 29 for UTF-8, 58 for ASCII.
        assert_eq!(
            select_and_render_qr(
                &ui,
                payload,
                false,
                TerminalCaps { columns: Some(28), ..color_tty },
                Vec::new,
            )
            .unwrap(),
            QrDisplay::SuppressedNarrow { cols: 28, needed: 29, is_ascii: false }
        );
        assert_eq!(
            select_and_render_qr(
                &ui,
                payload,
                false,
                TerminalCaps { dumb: true, columns: Some(57), ..color_tty },
                Vec::new,
            )
            .unwrap(),
            QrDisplay::SuppressedNarrow { cols: 57, needed: 58, is_ascii: true }
        );
        let QrDisplay::Rendered { text: ascii, .. } = select_and_render_qr(
            &ui,
            payload,
            false,
            TerminalCaps { utf8: false, columns: Some(58), ..color_tty },
            Vec::new,
        )
        .unwrap()
        else {
            panic!("expected ASCII QR");
        };
        assert!(ascii.is_ascii() && !ascii.contains('\x1b') && ascii.contains("##"));

        // Step-1 card copy distinguishes generic HTTPS, LAN, Tailscale, and loopback.
        let mk_out = |base: &str| PairCreateOutput {
            pairing_id: "pair_1".into(),
            code: "K7M4-P9Q2".into(),
            qr_code: "secret".into(),
            qr_uri: None,
            web_pair_url: None,
            base_url: base.into(),
            local_base_url: "http://127.0.0.1:7700".into(),
            instance_id: "inst_1".into(),
            principal: "human:owner".into(),
            scopes: vec![PairScope::Owner],
            label: None,
            expires_in: 300,
            expires_at_ms: 1000,
            auth_dir: PathBuf::from("/tmp/auth"),
            device_auth_enabled: true,
            public_url: None,
        };
        assert!(!render_pair_card_text(&mk_out("https://imp.example.com"), &QrDisplay::Unavailable, None, None).contains("Tailscale"));
        assert!(render_pair_card_text(&mk_out("https://box.tail1.ts.net"), &QrDisplay::Unavailable, None, None).contains("Tailscale"));
        assert!(render_pair_card_text(&mk_out("http://192.168.1.42:7700"), &QrDisplay::Unavailable, None, None).contains("local network"));
        let lo_card = render_pair_card_text(
            &mk_out("http://127.0.0.1:7700"),
            &QrDisplay::Rendered { text: "████\n".into(), loopback_hints: Some(vec!["bind hint".into()]) },
            None,
            None,
        );
        assert!(lo_card.contains("loopback-only") && lo_card.contains("local/simulator"));
        assert!(lo_card.contains("████") && lo_card.contains("   - bind hint"));

        // Bound LAN resolution selects concrete LAN or wildcard binds, never loopback/Tailscale/public.
        let mk_hints = |ui_bind: Option<&str>, sh_bind: Option<(&str, u16, &str)>| {
            PairConfigEndpointHints {
                public_url: None,
                ui_bind: ui_bind.map(str::to_string),
                ui_port: 7742,
                ui_base_path: "/imp".into(),
                ui_device_auth: true,
                store_http_bind_host: sh_bind.map(|(h, _, _)| h.to_string()),
                store_http_target: sh_bind.map(|(_, p, bp)| (p, bp.to_string())),
            }
        };
        let lan_ips = || DiscoveredHostIps {
            lan: vec![Ipv4Addr::new(192, 168, 1, 42)],
            tailscale: vec![Ipv4Addr::new(100, 64, 1, 9)],
        };
        assert_eq!(
            resolve_bound_lan_url(&mk_hints(Some("192.168.1.20"), None), DiscoveredHostIps::default).as_deref(),
            Some("http://192.168.1.20:7742/imp")
        );
        assert_eq!(
            resolve_bound_lan_url(&mk_hints(Some("fd00::1"), None), DiscoveredHostIps::default).as_deref(),
            Some("http://[fd00::1]:7742/imp")
        );
        for wildcard in ["0.0.0.0", "::", "[::]"] {
            assert_eq!(
                resolve_bound_lan_url(&mk_hints(Some(wildcard), None), lan_ips).as_deref(),
                Some("http://192.168.1.42:7742/imp")
            );
            assert_eq!(
                resolve_bound_lan_url(&mk_hints(Some(wildcard), None), DiscoveredHostIps::default),
                None
            );
        }
        for rejected in [None, Some("127.0.0.1"), Some("::1"), Some("100.64.1.9"), Some("203.0.113.5")] {
            assert_eq!(resolve_bound_lan_url(&mk_hints(rejected, None), lan_ips), None);
        }
        assert_eq!(
            resolve_bound_lan_url(&mk_hints(Some("127.0.0.1"), Some(("0.0.0.0", 7799, "/s"))), lan_ips).as_deref(),
            Some("http://192.168.1.42:7799/s")
        );
    }

    #[tokio::test]
    async fn wait_for_pairing_redemption_matches_device_and_handles_terminal_states() {
        let mk_status = |state, consumed_at_ms| crate::widgets::PairStatusOutput {
            pairing_id: "pair_1".into(),
            state,
            expires_at_ms: Some(10_000),
            consumed_at_ms,
        };
        let ui = FakePairUi {
            qr_size: 21,
            states: std::sync::Mutex::new(
                [mk_status(PairState::Pending, None), mk_status(PairState::Consumed, Some(5_000))]
                    .into(),
            ),
            devices: std::sync::Mutex::new(vec![
                fake_dev("dev_old", "Old", "human:owner", 1_000, false),
                fake_dev("dev_other", "Other", "human:alice", 5_000, false),
                fake_dev("dev_rev", "Revoked", "human:owner", 5_000, true),
                fake_dev("dev_new", "iPhone\x1b[31m", "human:owner", 5_000, false),
                fake_dev("dev_later", "Later", "human:owner", 6_000, false),
            ]),
        };
        let prior: BTreeSet<String> = ["dev_old".to_string()].into();
        let cancel = CancellationToken::new();
        let outcome = wait_for_pairing_redemption(
            &ui,
            PairWaitOpts {
                config_path: None,
                store_paths: &[],
                pairing_id: "pair_1",
                principal: "human:owner",
                prior_device_ids: &prior,
                poll_interval: Duration::from_millis(10),
                cancel: &cancel,
            },
        )
        .await
        .unwrap();
        match &outcome {
            PairWaitOutcome::Paired(Some(d)) => assert_eq!(d.device_id, "dev_new"),
            other => panic!("expected Paired(dev_new), got {other:?}"),
        }
        let msg = format_pair_wait_outcome("pair_1", &outcome);
        assert!(msg.starts_with("Paired! iPhone") && !msg.contains('\x1b'));

        for (st, want) in [
            (PairState::Expired, PairWaitOutcome::Expired),
            (PairState::Burned, PairWaitOutcome::Burned),
            (PairState::NotFound, PairWaitOutcome::NotFound),
        ] {
            ui.states.lock().unwrap().push_back(mk_status(st, None));
            let got = wait_for_pairing_redemption(
                &ui,
                PairWaitOpts {
                    config_path: None,
                    store_paths: &[],
                    pairing_id: "pair_1",
                    principal: "human:owner",
                    prior_device_ids: &prior,
                    poll_interval: Duration::from_millis(10),
                    cancel: &cancel,
                },
            )
            .await
            .unwrap();
            assert_eq!(got, want);
        }

        let cancel2 = CancellationToken::new();
        let c_trig = cancel2.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            c_trig.cancel();
        });
        let cancelled = wait_for_pairing_redemption(
            &ui,
            PairWaitOpts {
                config_path: None,
                store_paths: &[],
                pairing_id: "pair_1",
                principal: "human:owner",
                prior_device_ids: &prior,
                poll_interval: Duration::from_secs(5),
                cancel: &cancel2,
            },
        )
        .await
        .unwrap();
        assert_eq!(cancelled, PairWaitOutcome::Cancelled);
    }

    #[test]
    fn no_qr_suppresses_rendering_on_color_tty_and_endpoint_hints_prefer_non_loopback() {
        struct NoQrUi;
        #[async_trait::async_trait]
        impl UiBackend for NoQrUi {
            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
            fn pair_create(&self, req: PairCreateRequest) -> Result<PairCreateOutput, String> {
                let base = req.base_url_override.unwrap_or_else(|| "http://127.0.0.1:7700".into());
                Ok(PairCreateOutput {
                    pairing_id: "pair_noqr".into(),
                    code: "K7M4-P9Q2".into(),
                    qr_code: "K7M4P9Q2abcdefghijklmn".into(),
                    qr_uri: Some(format!(
                        "impromptu://pair?v=1&url={base}&code=K7M4P9Q2abcdefghijklmn"
                    )),
                    web_pair_url: Some(format!("{base}/pair#code=K7M4P9Q2abcdefghijklmn")),
                    base_url: base,
                    local_base_url: "http://127.0.0.1:7700".into(),
                    instance_id: "inst_test".into(),
                    principal: req.principal,
                    scopes: vec![req.scope],
                    label: req.label,
                    expires_in: req.ttl_secs,
                    expires_at_ms: 1_700_000_300_000,
                    auth_dir: PathBuf::from("/tmp/auth"),
                    device_auth_enabled: true,
                    public_url: None,
                })
            }
            fn render_qr_terminal(&self, _payload: &str) -> Result<String, String> {
                Err("render_qr_terminal must not be called with --no-qr".into())
            }
            fn render_qr_ascii(&self, _payload: &str) -> Result<String, String> {
                Err("render_qr_ascii must not be called with --no-qr".into())
            }
            async fn run_subcommand(
                &self,
                _: Option<&Path>,
                _: Option<&Path>,
                _: bool,
                _: crate::UiCliArgs,
            ) -> Result<(), String> {
                Err("unused".into())
            }
            async fn wire(
                &self,
                _: crate::UiWireOpts<'_>,
                _: Option<&Path>,
                _: bool,
                _: &mut impromptu_core::Context,
            ) -> Result<(bool, Option<Box<dyn crate::UiHandle>>), String> {
                Err("unused".into())
            }
        }

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let cfg = tmp.path().join("config.toml");
        std::fs::write(
            &cfg,
            "[store.http]\npublic_url = \"http://127.0.0.1:7799\"\nbind = \"[::1]:7799\"\nbase_path = \"/stores/default\"\n\n[ui]\npublic_url = \"https://ui.tail.ts.net\"\nport = 7742\n",
        )
        .unwrap();
        let hints = read_pair_endpoint_hints(Some(&cfg)).expect("hints");
        assert_eq!(hints.public_url.as_deref(), Some("https://ui.tail.ts.net"));
        assert_eq!(hints.ui_port, 7742);
        assert_eq!(hints.store_http_target, Some((7799, "/stores/default".into())));

        let color_tty = TerminalCaps {
            is_tty: true,
            utf8: true,
            dumb: false,
            no_color: false,
            columns: Some(120),
        };
        let args = PairArgs { no_qr: true, ..PairArgs::default() };
        let (out, is_loopback) = create_and_render_pairing_with_caps(
            &NoQrUi,
            PairRenderOpts {
                cfg: Some(&cfg),
                store: None,
                principal: Some("human:owner"),
                args: &args,
                base_url_override: None,
                tailnet_name: None,
                as_json: false,
            },
            color_tty,
        )
        .expect("--no-qr must skip QR rendering on TTY");
        assert!(!is_loopback);
        assert_eq!(out.base_url, "https://ui.tail.ts.net");
    }
}

//! Tailscale funnel path validation, read-only remote-access status probe, zero-dependency
//! ISO/IEC 18004 byte-mode ECC-M QR encoder + terminal renderer, and offline
//! [`DeviceAuthStore`] helpers.

use crate::auth::{authority_host, ensure_auth_dir_and_instance_id};
use crate::config::host_io::{
    resolve_config_path, resolve_path, run_command_pgid, scrub_std_child_env,
    try_load_config_section, CommandRunOutcome,
};
use crate::device_auth::{
    DeviceAuthError, DeviceAuthStore, DeviceScope, DeviceSummary, PairStartInput, PairStartOutput,
    PairingStatus, RevokeOutcome,
};
use crate::settings::{default_auth_dir, strip_base_path, validate_auth_dir_path, UiConfig};
use axum::http::Uri;
use chrono::{DateTime, Datelike};
use impromptu_core::pkg::runtime::{is_loopback_host, strip_brackets};
use impromptu_core::state::epoch_now_ms;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::io::ErrorKind;
use std::net::Ipv6Addr;

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_strict(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_val(*bytes.get(i + 1)?)?;
            let lo = hex_val(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const MAX_FUNNEL_ALLOW_PATH_BYTES: usize = 256;
/// Hard ceiling on total `tailscale {status,serve status} --json` probe runtime.
pub const MAX_REMOTE_ACCESS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Maximum UTF-8 payload bytes accepted by [`encode_qr`] (ISO/IEC 18004 v16, byte mode, ECC-M).
pub const QR_MAX_BYTES: usize = 450;
/// Quiet-zone border (in modules) rendered around [`render_qr_terminal`] output.
pub const QR_QUIET_ZONE: usize = 4;

const MAX_PROBE_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_PERCENT_DECODE_ROUNDS: usize = 4;
const DEFAULT_UI_PORT: u16 = 7700;

// ── Funnel path validation, matching & Tailscale header hygiene ─────────────


fn is_forbidden_funnel_auth_path(path: &str) -> bool {
    let lc = path.to_ascii_lowercase();
    lc == "/api/auth" || lc.starts_with("/api/auth/")
}


/// Validates and normalizes one `[ui].funnel_allow_paths` prefix (`"/mcp"`, `"/.well-known/"`).
///
/// Rejects empty values, root `"/"`, missing leading `'/'`, `"//"`, `.`/`..` segments,
/// query/fragment, wildcards, backslashes, percent-encoding, control characters, whitespace, and
/// `/api/auth` or `/api/auth/*`. Strips a single trailing `'/'`.
pub fn validate_funnel_allow_path(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("ui.funnel_allow_paths entry must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("ui.funnel_allow_paths entry must not be empty".into());
    }
    if trimmed == "/" {
        return Err("ui.funnel_allow_paths must not allow root '/'".into());
    }
    if !trimmed.starts_with('/') {
        return Err(format!("ui.funnel_allow_paths entry '{trimmed}' must start with '/'"));
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(format!(
            "ui.funnel_allow_paths entry '{trimmed}' must not contain a query string or fragment"
        ));
    }
    if trimmed.contains("//") {
        return Err(format!("ui.funnel_allow_paths entry '{trimmed}' must not contain '//'"));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~'))
    {
        return Err(format!(
            "ui.funnel_allow_paths entry '{trimmed}' contains unsupported characters (allowed: ASCII letters, digits, '/', '-', '_', '.', '~')"
        ));
    }
    let stripped = trimmed.strip_suffix('/').unwrap_or(trimmed);
    if stripped.len() > MAX_FUNNEL_ALLOW_PATH_BYTES {
        return Err(format!(
            "ui.funnel_allow_paths entry exceeds {MAX_FUNNEL_ALLOW_PATH_BYTES} bytes"
        ));
    }
    for seg in stripped[1..].split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!(
                "ui.funnel_allow_paths entry '{trimmed}' must not contain empty, '.', or '..' segments"
            ));
        }
    }
    if is_forbidden_funnel_auth_path(stripped) {
        return Err("ui.funnel_allow_paths must not allow /api/auth or /api/auth/*".into());
    }
    Ok(stripped.to_string())
}

pub(crate) fn normalize_funnel_allow_paths(
    paths: &[String],
    base_path: &str,
) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(paths.len());
    for (idx, raw) in paths.iter().enumerate() {
        let norm = validate_funnel_allow_path(raw)
            .map_err(|e| format!("ui.funnel_allow_paths[{idx}]: {e}"))?;
        if !base_path.is_empty() {
            if let Some(rel) = strip_base_path(&norm, base_path) {
                if rel == "/" {
                    return Err(format!(
                        "ui.funnel_allow_paths[{idx}]: must not allow mounted root '{base_path}'"
                    ));
                }
                if is_forbidden_funnel_auth_path(rel) {
                    return Err(format!(
                        "ui.funnel_allow_paths[{idx}]: must not allow /api/auth or /api/auth/*"
                    ));
                }
            }
        }
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    Ok(out)
}


/// Builds the unified `<base>/pair#code=<qr_code>` URL for `https://` and loopback `http://`
/// origins (matching `clients/mobile/src/pairing.ts` and `imp_ui_device` `Secure` cookie rules).
pub(crate) fn build_web_pair_url(base_url: &str, qr_code: &str) -> Option<String> {
    let uri = base_url.parse::<Uri>().ok()?;
    let scheme = uri.scheme_str()?;
    let is_https = scheme.eq_ignore_ascii_case("https");
    let is_loopback_http = scheme.eq_ignore_ascii_case("http")
        && uri
            .authority()
            .and_then(|a| authority_host(a.as_str()))
            .is_some_and(|h| is_loopback_host(&h));
    if !is_https && !is_loopback_http {
        return None;
    }
    let clean = base_url.trim_end_matches('/');
    Some(format!("{clean}/pair#code={qr_code}"))
}

pub(crate) fn has_forbidden_pair_query_param(query: Option<&str>) -> bool {
    let Some(q) = query else {
        return false;
    };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let key = pair.split_once('=').map_or(pair, |(k, _)| k);
        let mut cur = key.to_string();
        for _ in 0..=MAX_PERCENT_DECODE_ROUNDS {
            if cur.eq_ignore_ascii_case("code") || cur.eq_ignore_ascii_case("token") {
                return true;
            }
            if !cur.contains('%') {
                break;
            }
            match percent_decode_strict(&cur) {
                Some(next) => cur = next,
                None => return true,
            }
        }
        if cur.contains('%') {
            return true;
        }
    }
    false
}

// ── Read-only Tailscale remote-access probe (`GET /api/auth/remote-access`) ─

/// Normalized Tailscale remote-access status reported by `GET /api/auth/remote-access`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteAccessState {
    Off,
    NotInstalled,
    DaemonStopped,
    NeedsLogin,
    NeedsMachineAuth,
    CertPending,
    Active,
    FunnelWarning,
}

/// Secret-free payload returned by `GET /api/auth/remote-access` and [`probe_remote_access`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteAccessStatus {
    pub ok: bool,
    pub state: RemoteAccessState,
    pub https_url: Option<String>,
    pub public_url: Option<String>,
    pub dns_name: Option<String>,
    pub tailnet_name: Option<String>,
    pub device_auth: bool,
    pub trusted_proxies_configured: bool,
    pub allow_funnel: bool,
    pub funnel_allow_paths: Vec<String>,
    pub funnel_active: bool,
    pub hints: Vec<String>,
}

/// Inputs governing a single read-only, non-mutating Tailscale status probe.
#[derive(Debug, Clone)]
pub struct RemoteAccessProbeOptions {
    pub tailscale_bin: Option<PathBuf>,
    pub listen_port: u16,
    pub base_path: String,
    pub public_url: Option<String>,
    pub device_auth: bool,
    pub auth_configured: bool,
    pub trusted_proxies_configured: bool,
    pub allow_funnel: bool,
    pub funnel_allow_paths: Vec<String>,
    pub timeout: Duration,
}

#[derive(Deserialize)]
struct TsStatusJson {
    #[serde(rename = "BackendState")]
    backend_state: Option<String>,
    #[serde(rename = "Self")]
    self_node: Option<TsSelfNode>,
    #[serde(rename = "CurrentTailnet")]
    current_tailnet: Option<TsTailnet>,
    #[serde(rename = "CertDomains")]
    cert_domains: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct TsSelfNode {
    #[serde(rename = "DNSName")]
    dns_name: Option<String>,
    #[serde(rename = "KeyExpiry")]
    key_expiry: Option<String>,
}

#[derive(Deserialize)]
struct TsTailnet {
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "MagicDNSEnabled")]
    magic_dns_enabled: Option<bool>,
}

#[derive(Default, Deserialize)]
struct TsServeJson {
    #[serde(rename = "TCP", default)]
    tcp: BTreeMap<String, TsServeTcp>,
    #[serde(rename = "Web", default)]
    web: BTreeMap<String, TsServeWeb>,
    #[serde(rename = "AllowFunnel", default)]
    allow_funnel: BTreeMap<String, bool>,
    #[serde(rename = "Foreground", default)]
    foreground: BTreeMap<String, TsServeJson>,
}

#[derive(Default, Deserialize)]
struct TsServeTcp {
    #[serde(rename = "HTTPS")]
    https: Option<bool>,
}

#[derive(Default, Deserialize)]
struct TsServeWeb {
    #[serde(rename = "Handlers", default)]
    handlers: BTreeMap<String, TsServeHandler>,
}

#[derive(Default, Deserialize)]
struct TsServeHandler {
    #[serde(rename = "Proxy")]
    proxy: Option<String>,
}

fn is_valid_dns_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || !host.contains('.') {
        return false;
    }
    host.split('.').all(|lbl| {
        !lbl.is_empty()
            && lbl.len() <= 63
            && !lbl.starts_with('-')
            && !lbl.ends_with('-')
            && lbl.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn clean_dns_name(raw: Option<&str>) -> Option<String> {
    let norm = raw?.trim().trim_end_matches('.').to_ascii_lowercase();
    is_valid_dns_hostname(&norm).then_some(norm)
}

fn clean_tailnet_name(raw: Option<&str>) -> Option<String> {
    let t = raw?.trim();
    (!t.is_empty() && t.len() <= 128 && !t.chars().any(char::is_control)).then(|| t.to_string())
}

fn is_key_expired(raw: Option<&str>, now_ms: i64) -> bool {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Ok(dt) = DateTime::parse_from_rfc3339(s) else {
        return false;
    };
    dt.year() > 1 && dt.timestamp_millis() <= now_ms
}

fn proxy_matches_local(raw: &str, port: u16, base_path: &str) -> bool {
    let Ok(uri) = raw.trim().parse::<Uri>() else {
        return false;
    };
    if !uri.scheme_str().is_some_and(|s| s.eq_ignore_ascii_case("http")) {
        return false;
    }
    let Some(auth) = uri.authority() else {
        return false;
    };
    let Some(host) = authority_host(auth.as_str()) else {
        return false;
    };
    if !is_loopback_host(&host) || auth.port_u16().unwrap_or(80) != port {
        return false;
    }
    let p = uri.path().trim_end_matches('/');
    p == base_path
}

fn parse_serve_host_port(key: &str) -> Option<(String, u16)> {
    let (host_raw, port_raw) = key.rsplit_once(':')?;
    let host = clean_dns_name(Some(host_raw))?;
    let port = port_raw.parse::<u16>().ok().filter(|&p| p >= 1)?;
    Some((host, port))
}

fn scan_serve_config(
    cfg: &TsServeJson,
    listen_port: u16,
    base_path: &str,
) -> (Option<(String, u16, bool)>, Vec<u16>) {
    let mut matched: Option<(String, u16, bool)> = None;
    let mut funnel_ports = Vec::new();
    let want_mount = if base_path.is_empty() { "/" } else { base_path };
    for entry in std::iter::once(cfg).chain(cfg.foreground.values()) {
        for (hp, &enabled) in &entry.allow_funnel {
            if enabled {
                let port = hp
                    .rsplit_once(':')
                    .and_then(|(_, p)| p.parse::<u16>().ok())
                    .unwrap_or(443);
                if !funnel_ports.contains(&port) {
                    funnel_ports.push(port);
                }
            }
        }
        if matched.is_none() {
            for (hp, web) in &entry.web {
                let Some((host, https_port)) = parse_serve_host_port(hp) else {
                    continue;
                };
                let hit = web.handlers.iter().any(|(mount, handler)| {
                    let norm_mount = if mount.len() > 1 {
                        mount.trim_end_matches('/')
                    } else {
                        mount.as_str()
                    };
                    handler.proxy.as_deref().is_some_and(|p| {
                        (norm_mount == want_mount && proxy_matches_local(p, listen_port, base_path))
                            || (!base_path.is_empty()
                                && norm_mount == "/"
                                && proxy_matches_local(p, listen_port, ""))
                    })
                });
                if hit {
                    let tcp_https = entry
                        .tcp
                        .get(&https_port.to_string())
                        .is_some_and(|t| t.https == Some(true));
                    matched = Some((host, https_port, tcp_https));
                    break;
                }
            }
        }
    }
    funnel_ports.sort_unstable();
    (matched, funnel_ports)
}

fn make_status(
    opts: &RemoteAccessProbeOptions,
    state: RemoteAccessState,
    hints: Vec<String>,
) -> RemoteAccessStatus {
    RemoteAccessStatus {
        ok: true,
        state,
        https_url: None,
        public_url: opts.public_url.clone(),
        dns_name: None,
        tailnet_name: None,
        device_auth: opts.device_auth,
        trusted_proxies_configured: opts.trusted_proxies_configured,
        allow_funnel: opts.allow_funnel,
        funnel_allow_paths: opts.funnel_allow_paths.clone(),
        funnel_active: false,
        hints,
    }
}

fn tailscale_up_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "Run `tailscale up` to sign in, then `imp up --tailscale`."
    } else {
        "Run `sudo tailscale up` to sign in, then `imp up --tailscale`."
    }
}

fn daemon_stopped_hint(timed_out: bool) -> Vec<String> {
    if timed_out {
        return vec![
            "Tailscale status probe timed out after 2 s. Check `tailscale status` and retry.".into(),
        ];
    }
    if cfg!(target_os = "macos") {
        vec!["Open Tailscale.app to start the daemon, then run `imp up --tailscale`.".into()]
    } else {
        vec![
            "Start tailscaled (`sudo systemctl enable --now tailscaled`), then run `imp up --tailscale`."
                .into(),
        ]
    }
}

fn not_installed_hints() -> Vec<String> {
    if cfg!(target_os = "macos") {
        vec![
            "Install Tailscale from https://tailscale.com/download/mac (and enable the CLI), then run `imp up --tailscale`."
                .into(),
        ]
    } else {
        vec![
            "Install Tailscale from https://tailscale.com/download/linux, then run `imp up --tailscale`."
                .into(),
        ]
    }
}

enum StatusCheck {
    Running(TsStatusJson),
    Done(RemoteAccessStatus),
}

fn classify_status_only(
    opts: &RemoteAccessProbeOptions,
    status_bytes: &[u8],
    now_ms: i64,
) -> StatusCheck {
    let Ok(parsed) = serde_json::from_slice::<TsStatusJson>(status_bytes) else {
        return StatusCheck::Done(make_status(
            opts,
            RemoteAccessState::DaemonStopped,
            vec!["Could not parse `tailscale status --json`. Check `tailscale status`.".into()],
        ));
    };
    let dns_name = clean_dns_name(parsed.self_node.as_ref().and_then(|s| s.dns_name.as_deref()));
    let tailnet_name =
        clean_tailnet_name(parsed.current_tailnet.as_ref().and_then(|t| t.name.as_deref()));
    let with_meta = |state, hints| {
        let mut st = make_status(opts, state, hints);
        st.dns_name = dns_name.clone();
        st.tailnet_name = tailnet_name.clone();
        StatusCheck::Done(st)
    };
    match parsed.backend_state.as_deref().map(str::trim) {
        Some("Running") => {
            let expiry = parsed.self_node.as_ref().and_then(|s| s.key_expiry.as_deref());
            if is_key_expired(expiry, now_ms) {
                return with_meta(
                    RemoteAccessState::NeedsLogin,
                    vec![format!("Tailscale node key expired. {}", tailscale_up_hint())],
                );
            }
            StatusCheck::Running(parsed)
        }
        Some("NeedsMachineAuth") => with_meta(
            RemoteAccessState::NeedsMachineAuth,
            vec![
                "Approve this machine at https://login.tailscale.com/admin/machines, then run `imp up --tailscale`."
                    .into(),
            ],
        ),
        Some("Starting") => with_meta(
            RemoteAccessState::DaemonStopped,
            vec!["Tailscale is still starting. Check `tailscale status` and retry.".into()],
        ),
        _ => with_meta(
            RemoteAccessState::NeedsLogin,
            vec![tailscale_up_hint().into()],
        ),
    }
}

pub(crate) fn classify_running_with_serve(
    opts: &RemoteAccessProbeOptions,
    status_bytes: &[u8],
    serve_bytes: &[u8],
    now_ms: i64,
) -> RemoteAccessStatus {
    let status = match classify_status_only(opts, status_bytes, now_ms) {
        StatusCheck::Running(s) => s,
        StatusCheck::Done(out) => return out,
    };
    let dns_name = clean_dns_name(status.self_node.as_ref().and_then(|s| s.dns_name.as_deref()));
    let tailnet_name =
        clean_tailnet_name(status.current_tailnet.as_ref().and_then(|t| t.name.as_deref()));
    let trimmed = std::str::from_utf8(serve_bytes).ok().map(str::trim);
    let serve: TsServeJson = match trimmed {
        Some("") | Some("null") => TsServeJson::default(),
        Some(s) => match serde_json::from_str(s) {
            Ok(v) => v,
            Err(_) => {
                let mut st = make_status(
                    opts,
                    RemoteAccessState::DaemonStopped,
                    vec![
                        "Could not parse `tailscale serve status --json`. Check `tailscale serve status`."
                            .into(),
                    ],
                );
                st.dns_name = dns_name;
                st.tailnet_name = tailnet_name;
                return st;
            }
        },
        None => {
            return make_status(
                opts,
                RemoteAccessState::DaemonStopped,
                vec!["Invalid UTF-8 from `tailscale serve status --json`.".into()],
            );
        }
    };

    let (matched, funnel_ports) = scan_serve_config(&serve, opts.listen_port, &opts.base_path);
    let https_url = matched.as_ref().map(|(host, port, _)| {
        if *port == 443 {
            format!("https://{host}{}", opts.base_path)
        } else {
            format!("https://{host}:{port}{}", opts.base_path)
        }
    });
    let funnel_active = !funnel_ports.is_empty();
    let magic_dns_ok = status
        .current_tailnet
        .as_ref()
        .is_none_or(|t| t.magic_dns_enabled != Some(false));

    let (state, mut hints) = if funnel_active {
        let port = funnel_ports[0];
        let mut h = vec![format!(
            "Tailscale Funnel is enabled; disable public exposure with `tailscale funnel --https={port} off`."
        )];
        if opts.allow_funnel {
            h.push("`[ui].allow_funnel = true` limits Funnel ingress to `[ui].funnel_allow_paths`.".into());
        } else {
            h.push("Impromptu currently rejects all Funnel requests with HTTP 403 (`[ui].allow_funnel = false`).".into());
        }
        (RemoteAccessState::FunnelWarning, h)
    } else if let Some((ref host, _, tcp_https)) = matched {
        let cert_domain_ok = status.cert_domains.as_ref().is_some_and(|domains| {
            domains
                .iter()
                .any(|d| d.trim().trim_end_matches('.').eq_ignore_ascii_case(host))
        });
        if !magic_dns_ok || !cert_domain_ok || !tcp_https {
            (
                RemoteAccessState::CertPending,
                vec![
                    "Enable MagicDNS and HTTPS Certificates at https://login.tailscale.com/admin/dns.".into(),
                    format!("Check certificate readiness with `tailscale cert {host}` or `imp status`."),
                ],
            )
        } else {
            (
                RemoteAccessState::Active,
                vec![
                    "Pair a phone with `imp pair`, or stop serving with `imp down --tailscale-off`."
                        .into(),
                ],
            )
        }
    } else {
        let mut h = vec![format!(
            "Run `imp up --tailscale --port {}` to publish over private Tailscale HTTPS.",
            opts.listen_port
        )];
        if !magic_dns_ok || dns_name.is_none() {
            h.push(
                "Enable MagicDNS and HTTPS Certificates at https://login.tailscale.com/admin/dns."
                    .into(),
            );
        }
        (RemoteAccessState::Off, h)
    };

    if matches!(state, RemoteAccessState::Active | RemoteAccessState::CertPending | RemoteAccessState::FunnelWarning) {
        if !opts.auth_configured {
            hints.push("Enable `[ui].device_auth = true` (or run `imp up --tailscale`) before sharing on a tailnet.".into());
        }
        if !opts.trusted_proxies_configured {
            hints.push("Add `127.0.0.1/32` and `::1/128` to `[ui].trusted_proxies` (or re-run `imp up --tailscale`).".into());
        }
        if let (Some(ref live), Some(ref configured)) = (&https_url, &opts.public_url) {
            if live != configured {
                hints.push("`[ui].public_url` differs from the active Tailscale HTTPS URL; re-run `imp up --tailscale`.".into());
            }
        }
    }

    let mut out = make_status(opts, state, hints);
    out.https_url = https_url;
    out.dns_name = dns_name;
    out.tailnet_name = tailnet_name;
    out.funnel_active = funnel_active;
    out
}

enum ProbeCmdErr {
    NotInstalled,
    TimedOut,
    Failed,
}

async fn run_tailscale_json(
    bin: &Path,
    args: &[&str],
    budget: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<u8>, ProbeCmdErr> {
    if budget.is_zero() {
        return Err(ProbeCmdErr::TimedOut);
    }
    let mut cmd = Command::new(bin);
    scrub_std_child_env(&mut cmd);
    cmd.args(args);
    match run_command_pgid(cmd, budget, cancel).await {
        Ok(CommandRunOutcome::Exited { code: 0, stdout })
            if stdout.len() <= MAX_PROBE_OUTPUT_BYTES =>
        {
            Ok(stdout)
        }
        Ok(CommandRunOutcome::TimedOut) => Err(ProbeCmdErr::TimedOut),
        Ok(_) => Err(ProbeCmdErr::Failed),
        Err(e) if e.kind() == ErrorKind::NotFound => Err(ProbeCmdErr::NotInstalled),
        Err(_) => Err(ProbeCmdErr::Failed),
    }
}

const MACOS_TAILSCALE_APP_CLI: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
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

fn non_running_status_rank(state: &RemoteAccessState) -> u8 {
    match state {
        RemoteAccessState::NotInstalled => 0,
        RemoteAccessState::DaemonStopped => 1,
        _ => 2,
    }
}

pub(crate) fn tailscale_probe_candidates<'a>(
    explicit: Option<&'a Path>,
    fallback: Option<&'a Path>,
) -> Vec<&'a Path> {
    if let Some(bin) = explicit {
        return vec![bin];
    }
    let primary = Path::new("tailscale");
    let mut out = vec![primary];
    if let Some(app_cli) = fallback {
        if app_cli != primary && is_executable_file(app_cli) {
            out.push(app_cli);
        }
    }
    out
}

/// Executes a bounded (`<= 2 s`), read-only `tailscale {status,serve status} --json` probe with
/// scrubbed child environment and zero host mutation.
pub async fn probe_remote_access(
    opts: &RemoteAccessProbeOptions,
    cancel: Option<&CancellationToken>,
) -> RemoteAccessStatus {
    let fallback = cfg!(target_os = "macos").then(|| Path::new(MACOS_TAILSCALE_APP_CLI));
    let candidates = tailscale_probe_candidates(opts.tailscale_bin.as_deref(), fallback);
    probe_remote_access_with_candidates(opts, &candidates, cancel).await
}

pub(crate) async fn probe_remote_access_with_candidates(
    opts: &RemoteAccessProbeOptions,
    candidates: &[&Path],
    cancel: Option<&CancellationToken>,
) -> RemoteAccessStatus {
    let cap = opts.timeout.min(MAX_REMOTE_ACCESS_PROBE_TIMEOUT);
    let deadline = tokio::time::Instant::now() + cap;
    let mut best_early: Option<(u8, RemoteAccessStatus)> = None;
    let mut selected: Option<(&Path, Vec<u8>, i64)> = None;
    for (idx, &bin) in candidates.iter().enumerate() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        // Reserve half the remaining budget so a hung primary CLI (e.g. Homebrew tailscale
        // talking to a stopped socket) cannot starve a running macOS Tailscale.app fallback.
        let budget = if idx + 1 < candidates.len() && remaining > Duration::from_millis(2) {
            remaining / 2
        } else {
            remaining
        };
        let early = match run_tailscale_json(bin, &["status", "--json"], budget, cancel).await {
            Ok(b) => {
                let now_ms = epoch_now_ms();
                match classify_status_only(opts, &b, now_ms) {
                    StatusCheck::Running(_) => {
                        selected = Some((bin, b, now_ms));
                        break;
                    }
                    StatusCheck::Done(st) => st,
                }
            }
            Err(ProbeCmdErr::NotInstalled) => {
                make_status(opts, RemoteAccessState::NotInstalled, not_installed_hints())
            }
            Err(ProbeCmdErr::TimedOut) => {
                make_status(opts, RemoteAccessState::DaemonStopped, daemon_stopped_hint(true))
            }
            Err(ProbeCmdErr::Failed) => {
                make_status(opts, RemoteAccessState::DaemonStopped, daemon_stopped_hint(false))
            }
        };
        let rank = non_running_status_rank(&early.state);
        if best_early.as_ref().is_none_or(|(best_rank, _)| rank > *best_rank) {
            best_early = Some((rank, early));
        }
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            break;
        }
    }
    let Some((bin, status_bytes, now_ms)) = selected else {
        return best_early.map(|(_, st)| st).unwrap_or_else(|| {
            make_status(opts, RemoteAccessState::NotInstalled, not_installed_hints())
        });
    };
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    let serve_bytes =
        match run_tailscale_json(bin, &["serve", "status", "--json"], remaining, cancel).await {
            Ok(b) => b,
            Err(ProbeCmdErr::NotInstalled) => {
                return make_status(opts, RemoteAccessState::NotInstalled, not_installed_hints());
            }
            Err(ProbeCmdErr::TimedOut) => {
                return make_status(
                    opts,
                    RemoteAccessState::DaemonStopped,
                    daemon_stopped_hint(true),
                );
            }
            Err(ProbeCmdErr::Failed) => {
                return make_status(
                    opts,
                    RemoteAccessState::DaemonStopped,
                    daemon_stopped_hint(false),
                );
            }
        };
    classify_running_with_serve(opts, &status_bytes, &serve_bytes, now_ms)
}

// ── Zero-dep ISO/IEC 18004 QR encoder (byte mode, ECC-M, versions 1-16) ─────

/// Encoded ISO/IEC 18004 QR symbol (`modules` holds row-major `0` = light, `1` = dark).
#[derive(Clone, PartialEq, Eq)]
pub struct QrMatrix {
    pub version: u8,
    pub size: usize,
    pub mask: u8,
    pub modules: Vec<u8>,
}

impl fmt::Debug for QrMatrix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QrMatrix")
            .field("version", &self.version)
            .field("size", &self.size)
            .field("mask", &self.mask)
            .finish_non_exhaustive()
    }
}

impl QrMatrix {
    /// Returns `true` when module `(x, y)` is dark (`false` outside bounds).
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        x < self.size && y < self.size && self.modules[y * self.size + x] != 0
    }
}

const QR_M_EC_PER_BLOCK: [usize; 16] =
    [10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28];
const QR_M_NUM_BLOCKS: [usize; 16] = [1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10];
const QR_TOTAL_CODEWORDS: [usize; 16] =
    [26, 44, 70, 100, 134, 172, 196, 242, 292, 346, 404, 466, 532, 581, 655, 733];

fn qr_gf_mul(x: u8, y: u8) -> u8 {
    let mut z: u16 = 0;
    let x16 = u16::from(x);
    for i in (0..8).rev() {
        z = (z << 1) ^ ((z >> 7) * 0x11d);
        z ^= u16::from((y >> i) & 1) * x16;
    }
    z as u8
}

fn qr_rs_divisor(degree: usize) -> Vec<u8> {
    let mut res = vec![0u8; degree];
    res[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            res[j] = qr_gf_mul(res[j], root);
            if j + 1 < degree {
                res[j] ^= res[j + 1];
            }
        }
        root = qr_gf_mul(root, 2);
    }
    res
}

fn qr_rs_remainder(data: &[u8], divisor: &[u8]) -> Vec<u8> {
    let deg = divisor.len();
    let mut res = vec![0u8; deg];
    for &byte in data {
        let factor = byte ^ res[0];
        res.copy_within(1.., 0);
        res[deg - 1] = 0;
        for (r, &d) in res.iter_mut().zip(divisor) {
            *r ^= qr_gf_mul(d, factor);
        }
    }
    res
}

fn qr_alignment_positions(version: usize) -> Vec<usize> {
    if version == 1 {
        return Vec::new();
    }
    let num_align = version / 7 + 2;
    let size = version * 4 + 17;
    let step = (size - 13).div_ceil(2 * num_align - 2) * 2;
    let mut out = vec![6];
    let mut pos = size - 7;
    while out.len() < num_align {
        out.insert(1, pos);
        pos -= step;
    }
    out
}

fn qr_mask_bit(mask: u8, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y).is_multiple_of(2),
        1 => y.is_multiple_of(2),
        2 => x.is_multiple_of(3),
        3 => (x + y).is_multiple_of(3),
        4 => (x / 3 + y / 2).is_multiple_of(2),
        5 => (x * y) % 2 + (x * y) % 3 == 0,
        6 => ((x * y) % 2 + (x * y) % 3).is_multiple_of(2),
        _ => ((x + y) % 2 + (x * y) % 3).is_multiple_of(2),
    }
}

fn qr_draw_format_bits(modules: &mut [u8], is_func: &mut [bool], size: usize, mask: u8) {
    // ECC-M format indicator is 0b00, so data = (0 << 3) | mask.
    let mut rem = u32::from(mask);
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((u32::from(mask) << 10) | rem) ^ 0x5412;
    let mut set = |x: usize, y: usize, bit: u32| {
        let idx = y * size + x;
        modules[idx] = (bit & 1) as u8;
        is_func[idx] = true;
    };
    for i in 0..=5 {
        set(8, i, bits >> i);
    }
    set(8, 7, bits >> 6);
    set(8, 8, bits >> 7);
    set(7, 8, bits >> 8);
    for i in 9..15 {
        set(14 - i, 8, bits >> i);
    }
    for i in 0..8 {
        set(size - 1 - i, 8, bits >> i);
    }
    for i in 8..15 {
        set(8, size - 15 + i, bits >> i);
    }
    set(8, size - 8, 1);
}

fn qr_finder_penalty_count(hist: &[usize; 7]) -> usize {
    let n = hist[1];
    let core = n > 0 && hist[2] == n && hist[3] == n * 3 && hist[4] == n && hist[5] == n;
    if !core {
        return 0;
    }
    usize::from(hist[0] >= n * 4 && hist[6] >= n) + usize::from(hist[6] >= n * 4 && hist[0] >= n)
}

fn qr_push_hist(hist: &mut [usize; 7], mut run: usize, size: usize) {
    if hist[0] == 0 {
        run += size;
    }
    hist.copy_within(0..6, 1);
    hist[0] = run;
}

fn qr_penalty(modules: &[u8], size: usize) -> usize {
    let mut score = 0usize;
    for vertical in [false, true] {
        for a in 0..size {
            let mut run_color = 0u8;
            let mut run_len = 0usize;
            let mut hist = [0usize; 7];
            for b in 0..size {
                let c = modules[if vertical { b * size + a } else { a * size + b }];
                if c == run_color {
                    run_len += 1;
                    if run_len == 5 {
                        score += 3;
                    } else if run_len > 5 {
                        score += 1;
                    }
                } else {
                    qr_push_hist(&mut hist, run_len, size);
                    if run_color == 0 {
                        score += qr_finder_penalty_count(&hist) * 40;
                    }
                    run_color = c;
                    run_len = 1;
                }
            }
            if run_color == 1 {
                qr_push_hist(&mut hist, run_len, size);
                run_len = 0;
            }
            qr_push_hist(&mut hist, run_len + size, size);
            score += qr_finder_penalty_count(&hist) * 40;
        }
    }
    let mut dark = 0usize;
    for y in 0..size {
        for x in 0..size {
            let c = modules[y * size + x];
            dark += usize::from(c);
            if x + 1 < size
                && y + 1 < size
                && c == modules[y * size + x + 1]
                && c == modules[(y + 1) * size + x]
                && c == modules[(y + 1) * size + x + 1]
            {
                score += 3;
            }
        }
    }
    let total = size * size;
    let diff = (dark * 20).abs_diff(total * 10);
    let k = diff.div_ceil(total).saturating_sub(1);
    score + k * 10
}

fn qr_draw_function_patterns(version: usize, size: usize) -> (Vec<u8>, Vec<bool>) {
    let mut modules = vec![0u8; size * size];
    let mut is_func = vec![false; size * size];
    let set_func = |m: &mut [u8], f: &mut [bool], x: usize, y: usize, dark: bool| {
        let idx = y * size + x;
        m[idx] = u8::from(dark);
        f[idx] = true;
    };
    for i in 0..size {
        set_func(&mut modules, &mut is_func, 6, i, i & 1 == 0);
        set_func(&mut modules, &mut is_func, i, 6, i & 1 == 0);
    }
    let s_i = size as isize;
    for (cx, cy) in [(3isize, 3isize), (s_i - 4, 3), (3, s_i - 4)] {
        for dy in -4..=4isize {
            for dx in -4..=4isize {
                let (x, y) = (cx + dx, cy + dy);
                if x >= 0 && x < s_i && y >= 0 && y < s_i {
                    let dist = dx.abs().max(dy.abs());
                    set_func(&mut modules, &mut is_func, x as usize, y as usize, dist != 2 && dist != 4);
                }
            }
        }
    }
    let align = qr_alignment_positions(version);
    for (i, &cx) in align.iter().enumerate() {
        for (j, &cy) in align.iter().enumerate() {
            if (i == 0 && (j == 0 || j + 1 == align.len()))
                || (i + 1 == align.len() && j == 0)
            {
                continue;
            }
            for dy in -2..=2isize {
                for dx in -2..=2isize {
                    set_func(
                        &mut modules,
                        &mut is_func,
                        (cx as isize + dx) as usize,
                        (cy as isize + dy) as usize,
                        dx.abs().max(dy.abs()) != 1,
                    );
                }
            }
        }
    }
    qr_draw_format_bits(&mut modules, &mut is_func, size, 0);
    if version >= 7 {
        let mut rem = version as u32;
        for _ in 0..12 {
            rem = (rem << 1) ^ ((rem >> 11) * 0x1f25);
        }
        let v_bits = ((version as u32) << 12) | rem;
        for i in 0..18 {
            let dark = (v_bits >> i) & 1 == 1;
            let (a, b) = (size - 11 + (i % 3), i / 3);
            set_func(&mut modules, &mut is_func, a, b, dark);
            set_func(&mut modules, &mut is_func, b, a, dark);
        }
    }
    (modules, is_func)
}

/// Encodes UTF-8 `text` as an ISO/IEC 18004 byte-mode ECC-M QR matrix (versions 1-16, up to
/// [`QR_MAX_BYTES`] bytes). Matches `packages/workbench/ui/settings.ts` `encodeQrMatrix` 1:1 and
/// never echoes `text` in error messages.
pub fn encode_qr(text: &str) -> Result<QrMatrix, String> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return Err("QR payload must not be empty".into());
    }
    let mut chosen = None;
    for v in 1..=QR_TOTAL_CODEWORDS.len() {
        let cap = QR_TOTAL_CODEWORDS[v - 1] - QR_M_EC_PER_BLOCK[v - 1] * QR_M_NUM_BLOCKS[v - 1];
        let count_bits = if v <= 9 { 8 } else { 16 };
        if 4 + count_bits + bytes.len() * 8 <= cap * 8 {
            chosen = Some((v, cap));
            break;
        }
    }
    let Some((version, data_codewords)) = chosen else {
        return Err(format!(
            "QR payload ({} bytes) exceeds maximum {QR_MAX_BYTES} bytes",
            bytes.len()
        ));
    };

    let cap_bits = data_codewords * 8;
    let mut bits = Vec::with_capacity(cap_bits);
    let append_bits = |out: &mut Vec<u8>, val: usize, len: usize| {
        for i in (0..len).rev() {
            out.push(((val >> i) & 1) as u8);
        }
    };
    append_bits(&mut bits, 0b0100, 4);
    append_bits(&mut bits, bytes.len(), if version <= 9 { 8 } else { 16 });
    for &b in bytes {
        append_bits(&mut bits, usize::from(b), 8);
    }
    let term = 4.min(cap_bits - bits.len());
    append_bits(&mut bits, 0, term);
    let align_pad = (8 - (bits.len() & 7)) & 7;
    append_bits(&mut bits, 0, align_pad);
    let mut pad = 0xecusize;
    while bits.len() < cap_bits {
        append_bits(&mut bits, pad, 8);
        pad ^= 0xec ^ 0x11;
    }

    let mut data = vec![0u8; data_codewords];
    for (i, &bit) in bits.iter().enumerate() {
        data[i >> 3] |= bit << (7 - (i & 7));
    }

    let ec_len = QR_M_EC_PER_BLOCK[version - 1];
    let num_blocks = QR_M_NUM_BLOCKS[version - 1];
    let short_len = data_codewords / num_blocks;
    let num_short = num_blocks - (data_codewords % num_blocks);
    let divisor = qr_rs_divisor(ec_len);
    let mut data_blocks = Vec::with_capacity(num_blocks);
    let mut ec_blocks = Vec::with_capacity(num_blocks);
    let mut offset = 0;
    for b in 0..num_blocks {
        let len = short_len + usize::from(b >= num_short);
        let slice = &data[offset..offset + len];
        offset += len;
        data_blocks.push(slice);
        ec_blocks.push(qr_rs_remainder(slice, &divisor));
    }
    let mut codewords = Vec::with_capacity(QR_TOTAL_CODEWORDS[version - 1]);
    for i in 0..=short_len {
        for blk in &data_blocks {
            if let Some(&cw) = blk.get(i) {
                codewords.push(cw);
            }
        }
    }
    for i in 0..ec_len {
        for blk in &ec_blocks {
            codewords.push(blk[i]);
        }
    }

    let size = version * 4 + 17;
    let (mut modules, mut is_func) = qr_draw_function_patterns(version, size);
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut right = (size - 1) as isize;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        let r = right as usize;
        let upward = (r + 1) & 2 == 0;
        for vert in 0..size {
            let y = if upward { size - 1 - vert } else { vert };
            for j in 0..2 {
                let x = r - j;
                let idx = y * size + x;
                if is_func[idx] {
                    continue;
                }
                modules[idx] = if bit_idx < total_bits {
                    (codewords[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1
                } else {
                    0
                };
                bit_idx += 1;
            }
        }
        right -= 2;
    }

    let toggle_mask = |m: &mut [u8], f: &[bool], mask: u8| {
        for y in 0..size {
            for x in 0..size {
                let idx = y * size + x;
                if !f[idx] && qr_mask_bit(mask, x, y) {
                    m[idx] ^= 1;
                }
            }
        }
    };
    let mut best_mask = 0u8;
    let mut best_score = usize::MAX;
    for mask in 0..8u8 {
        toggle_mask(&mut modules, &is_func, mask);
        qr_draw_format_bits(&mut modules, &mut is_func, size, mask);
        let score = qr_penalty(&modules, size);
        if score < best_score {
            best_score = score;
            best_mask = mask;
        }
        toggle_mask(&mut modules, &is_func, mask);
    }
    toggle_mask(&mut modules, &is_func, best_mask);
    qr_draw_format_bits(&mut modules, &mut is_func, size, best_mask);
    Ok(QrMatrix {
        version: version as u8,
        size,
        mask: best_mask,
        modules,
    })
}

/// Renders `qr` as compact ANSI-free Unicode half-blocks (`█`, `▀`, `▄`, ` `) with a symmetric
/// [`QR_QUIET_ZONE`]-module light border (light modules painted as foreground blocks, matching
/// standard dark-terminal QR polarity).
pub fn render_qr_terminal(qr: &QrMatrix) -> String {
    let total = qr.size + 2 * QR_QUIET_ZONE;
    let is_light = |x: usize, y: usize| -> bool {
        if y >= total || x >= total {
            return false;
        }
        if x < QR_QUIET_ZONE
            || y < QR_QUIET_ZONE
            || x >= QR_QUIET_ZONE + qr.size
            || y >= QR_QUIET_ZONE + qr.size
        {
            return true;
        }
        !qr.is_dark(x - QR_QUIET_ZONE, y - QR_QUIET_ZONE)
    };
    let rows = total.div_ceil(2);
    let mut out = String::with_capacity(rows * (total * 3 + 1));
    for r in 0..rows {
        let y = r * 2;
        for x in 0..total {
            let ch = match (is_light(x, y), is_light(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            };
            out.push(ch);
        }
        out.push('\n');
    }
    out
}

/// Renders `qr` as pure 7-bit ANSI-free ASCII (`"##"` light, `"  "` dark, 2 columns per module
/// for ~1:1 monospace aspect ratio) with a symmetric [`QR_QUIET_ZONE`]-module light border
/// (`2 * QR_QUIET_ZONE` columns horizontally, `QR_QUIET_ZONE` rows vertically).
pub fn render_qr_ascii(qr: &QrMatrix) -> String {
    let total = qr.size + 2 * QR_QUIET_ZONE;
    let mut out = String::with_capacity(total * (total * 2 + 1));
    for y in 0..total {
        for x in 0..total {
            let is_light = x < QR_QUIET_ZONE
                || y < QR_QUIET_ZONE
                || x >= QR_QUIET_ZONE + qr.size
                || y >= QR_QUIET_ZONE + qr.size
                || !qr.is_dark(x - QR_QUIET_ZONE, y - QR_QUIET_ZONE);
            out.push_str(if is_light { "##" } else { "  " });
        }
        out.push('\n');
    }
    out
}

// ── Offline `DeviceAuthStore` helpers (reusable by `imp pair`) ──────────────

/// Handle to a verified `0700` `auth_dir`, its persistent `instance_id`, and its `0600`
/// [`DeviceAuthStore`] for local CLI operations (`imp pair`).
#[derive(Debug)]
pub struct OfflineDeviceStore {
    pub auth_dir: PathBuf,
    pub instance_id: String,
    pub store: DeviceAuthStore,
}

/// Parameters for minting a single-use pairing offer via [`OfflineDeviceStore::start_pairing`].
#[derive(Debug, Clone)]
pub struct OfflinePairRequest {
    pub principal: String,
    pub scope: DeviceScope,
    pub label: Option<String>,
    pub ttl_secs: u64,
    pub base_url: Option<String>,
}

impl OfflineDeviceStore {
    /// Mints a new single-use pairing offer bound to this store's `instance_id`.
    pub fn start_pairing(&self, req: OfflinePairRequest) -> Result<PairStartOutput, DeviceAuthError> {
        self.store.start_pairing(PairStartInput {
            principal: req.principal,
            scope: req.scope,
            label: req.label,
            ttl_secs: req.ttl_secs,
            base_url: req.base_url,
            instance_id: self.instance_id.clone(),
        })
    }

    /// Returns a secret-free status snapshot for `pairing_id` (reloading from disk if changed).
    pub fn pairing_status(&self, pairing_id: &str) -> Result<PairingStatus, DeviceAuthError> {
        self.store.pairing_status(pairing_id)
    }

    /// Lists scrubbed metadata for all paired devices (active and revoked).
    pub fn list_devices(&self) -> Result<Vec<DeviceSummary>, DeviceAuthError> {
        self.store.list_devices(None)
    }

    /// Revokes a single paired device by `device_id`.
    pub fn revoke_device(&self, device_id: &str) -> Result<RevokeOutcome, DeviceAuthError> {
        self.store.revoke_device(device_id)
    }

    /// Revokes every currently active paired device, returning the number newly revoked.
    pub fn revoke_all_devices(&self) -> Result<usize, DeviceAuthError> {
        self.store.revoke_all_devices()
    }
}

/// Opens (or initializes) the persistent `0700` `auth_dir`, `0600` `instance_id`, and `0600`
/// `devices.db` after verifying `auth_dir` sits outside every `store_paths` parent tree.
pub fn open_offline_device_store(
    auth_dir: Option<&Path>,
    store_paths: &[&Path],
) -> Result<OfflineDeviceStore, String> {
    let target = match auth_dir {
        Some(raw) => validate_auth_dir_path(raw)?,
        None => default_auth_dir(),
    };
    let (verified_dir, instance_id) = ensure_auth_dir_and_instance_id(&target, store_paths)?;
    let store = DeviceAuthStore::open(&verified_dir)?;
    Ok(OfflineDeviceStore {
        auth_dir: verified_dir,
        instance_id,
        store,
    })
}

#[derive(Default, Deserialize)]
struct StoreHttpAuthDirConfig {
    #[serde(default)]
    auth_dir: Option<String>,
}

/// Loads `[ui]` from `config_path` (falling back to `[store.http].auth_dir` when `[ui].auth_dir`
/// is unset) and opens its verified [`OfflineDeviceStore`].
pub fn open_offline_device_store_for_config(
    config_path: Option<&Path>,
    store_paths: &[&Path],
) -> Result<(OfflineDeviceStore, UiConfig), String> {
    let ui_cfg = UiConfig::load_from_path(config_path)?;
    let resolved_dir = match ui_cfg.auth_dir.as_ref() {
        Some(raw) => Some(
            raw.to_str()
                .and_then(resolve_path)
                .unwrap_or_else(|| raw.clone()),
        ),
        None => match resolve_config_path(config_path).filter(|p| p.exists()) {
            Some(cfg_file) => {
                let sh: StoreHttpAuthDirConfig =
                    try_load_config_section(&cfg_file, "store.http")?;
                match sh.auth_dir.as_deref() {
                    Some(raw) if raw.chars().any(char::is_control) => {
                        return Err("store.http.auth_dir must not contain control characters".into());
                    }
                    Some(raw) if !raw.trim().is_empty() => {
                        let trimmed = raw.trim();
                        let expanded =
                            resolve_path(trimmed).unwrap_or_else(|| PathBuf::from(trimmed));
                        let resolved = if expanded.is_absolute() {
                            expanded
                        } else if let Some(parent) =
                            cfg_file.parent().filter(|p| !p.as_os_str().is_empty())
                        {
                            parent.join(expanded)
                        } else {
                            expanded
                        };
                        Some(resolved)
                    }
                    _ => None,
                }
            }
            None => None,
        },
    };
    let offline = open_offline_device_store(resolved_dir.as_deref(), store_paths)?;
    Ok((offline, ui_cfg))
}

/// Resolves the direct loopback base URL (`http://127.0.0.1:<port><base_path>`) for `imp pair --open`.
pub fn resolve_local_pairing_base_url(ui_cfg: &UiConfig) -> String {
    let port = ui_cfg.port.filter(|&p| p > 0).unwrap_or(DEFAULT_UI_PORT);
    let is_v6_loopback = ui_cfg
        .bind
        .as_deref()
        .map(|b| strip_brackets(b.trim()))
        .and_then(|b| b.parse::<Ipv6Addr>().ok())
        .is_some_and(|ip| ip.is_loopback());
    let host = if is_v6_loopback { "[::1]" } else { "127.0.0.1" };
    format!("http://{host}:{port}{}", ui_cfg.base_path)
}

/// Resolves the preferred pairing base URL (`[ui].public_url`, falling back to local loopback).
pub fn resolve_pairing_base_url(ui_cfg: &UiConfig) -> Option<String> {
    ui_cfg
        .public_url
        .clone()
        .or_else(|| Some(resolve_local_pairing_base_url(ui_cfg)))
}

#[cfg(test)]
#[path = "tailscale_test.rs"]
mod tests;

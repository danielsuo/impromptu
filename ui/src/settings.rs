//! `[ui]` settings TOML schema, defaults, validation, and runtime resolution.

use crate::config::{ensure_obj, set_if_missing};
use crate::shortcuts::{
    merge_shortcut_defaults, shortcuts_schema_fields, validate_shortcut_chord,
    validate_shortcut_collisions, validate_shortcuts, validate_shortcuts_value, ShortcutsConfig,
};
use crate::surface_verify::verify_view_spec_json;
use crate::ServerConfig;
use axum::http::{uri::Authority, Uri};
use impromptu_core::config::{
    default_config_path, opt_trimmed, resolve_config_path, try_load_config_section,
};
use impromptu_core::plugin::is_valid_plugin_ident;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::str::FromStr;

pub const MAX_BASE_PATH_BYTES: usize = 128;
pub const MAX_INSTANCE_NAME_CHARS: usize = 128;
pub const MAX_PUBLIC_URL_BYTES: usize = 2048;
pub const MAX_CORS_ORIGIN_BYTES: usize = 512;
pub use crate::tailscale::{validate_funnel_allow_path, MAX_FUNNEL_ALLOW_PATH_BYTES};

/// Built-in bundled mobile shell origins always permitted for strict Bearer-only CORS
/// (`specs/mobile-native.md` §3.2; never paired with `Access-Control-Allow-Credentials: true`).
pub const BUILTIN_MOBILE_CORS_ORIGINS: &[&str] = &[
    "capacitor://localhost",
    "https://appassets.androidplatform.net",
];

/// Canonical IPv4 or IPv6 CIDR block used by `[ui].trusted_proxies`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IpCidr {
    V4 { network: Ipv4Addr, prefix_len: u8 },
    V6 { network: Ipv6Addr, prefix_len: u8 },
}

impl IpCidr {
    /// Returns `true` if `ip` falls inside this CIDR block. IPv4-mapped IPv6 addresses
    /// (`::ffff:a.b.c.d`) also match IPv4 CIDR entries.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (*self, ip) {
            (Self::V4 { network, prefix_len }, IpAddr::V4(addr)) => {
                let mask = ipv4_mask(prefix_len);
                (u32::from(addr) & mask) == (u32::from(network) & mask)
            }
            (Self::V4 { network, prefix_len }, IpAddr::V6(addr)) => {
                addr.to_ipv4_mapped().is_some_and(|v4| {
                    let mask = ipv4_mask(prefix_len);
                    (u32::from(v4) & mask) == (u32::from(network) & mask)
                })
            }
            (Self::V6 { network, prefix_len }, IpAddr::V6(addr)) => {
                let mask = ipv6_mask(prefix_len);
                (u128::from(addr) & mask) == (u128::from(network) & mask)
            }
            (Self::V6 { .. }, IpAddr::V4(_)) => false,
        }
    }
}

fn ipv4_mask(prefix_len: u8) -> u32 {
    if prefix_len == 0 {
        0
    } else if prefix_len >= 32 {
        u32::MAX
    } else {
        u32::MAX << (32 - prefix_len)
    }
}

fn ipv6_mask(prefix_len: u8) -> u128 {
    if prefix_len == 0 {
        0
    } else if prefix_len >= 128 {
        u128::MAX
    } else {
        u128::MAX << (128 - prefix_len)
    }
}

impl FromStr for IpCidr {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("trusted proxy CIDR must not be empty".into());
        }
        let (ip_str, prefix_opt) = match trimmed.split_once('/') {
            Some((ip_part, pfx_part)) => {
                if pfx_part.is_empty() || !pfx_part.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(format!("invalid CIDR prefix length in '{trimmed}'"));
                }
                let pfx = pfx_part
                    .parse::<u8>()
                    .map_err(|_| format!("invalid CIDR prefix length in '{trimmed}'"))?;
                (ip_part, Some(pfx))
            }
            None => (trimmed, None),
        };
        let ip = ip_str
            .parse::<IpAddr>()
            .map_err(|_| format!("invalid IP address in trusted proxy CIDR '{trimmed}'"))?;
        match ip {
            IpAddr::V4(v4) => {
                let prefix_len = prefix_opt.unwrap_or(32);
                if prefix_len > 32 {
                    return Err(format!(
                        "IPv4 CIDR prefix length {prefix_len} out of range (0..=32) in '{trimmed}'"
                    ));
                }
                let network = Ipv4Addr::from(u32::from(v4) & ipv4_mask(prefix_len));
                Ok(Self::V4 { network, prefix_len })
            }
            IpAddr::V6(v6) => {
                let prefix_len = prefix_opt.unwrap_or(128);
                if prefix_len > 128 {
                    return Err(format!(
                        "IPv6 CIDR prefix length {prefix_len} out of range (0..=128) in '{trimmed}'"
                    ));
                }
                let network = Ipv6Addr::from(u128::from(v6) & ipv6_mask(prefix_len));
                Ok(Self::V6 { network, prefix_len })
            }
        }
    }
}

impl fmt::Display for IpCidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::V4 { network, prefix_len } => write!(f, "{network}/{prefix_len}"),
            Self::V6 { network, prefix_len } => write!(f, "{network}/{prefix_len}"),
        }
    }
}

impl Serialize for IpCidr {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for IpCidr {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse::<Self>().map_err(serde::de::Error::custom)
    }
}

/// Default `[ui].auth_dir` path: `${XDG_CONFIG_HOME:-~/.config}/impromptu/auth`.
pub fn default_auth_dir() -> PathBuf {
    default_config_path()
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join("auth"))
        .unwrap_or_else(|| PathBuf::from(".config/impromptu/auth"))
}

/// Validates and normalizes `[ui].base_path` (and `X-Forwarded-Prefix`).
///
/// `""` and `"/"` normalize to `""` (root). Non-root values must start with `'/'`, contain no
/// `"//"`, `.` or `..` segments, query/fragment, backslash, percent-encoding, whitespace, or
/// control/HTML-unsafe bytes, and have any single trailing `'/'` stripped. Paths at or under
/// `/.well-known` are rejected so they cannot shadow RFC 8615 discovery.
pub fn normalize_base_path(raw: &str) -> Result<String, String> {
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
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(format!(
            "ui.base_path '{trimmed}' must not contain a query string or fragment"
        ));
    }
    if trimmed.contains("//") {
        return Err(format!("ui.base_path '{trimmed}' must not contain '//'"));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~'))
    {
        return Err(format!(
            "ui.base_path '{trimmed}' contains unsupported characters (allowed: ASCII letters, digits, '/', '-', '_', '.', '~')"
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
            return Err("ui.base_path must not be mounted under '/.well-known'".into());
        }
    }
    Ok(stripped.to_string())
}

/// Strips a normalized `base_path` (`""` or `"/imp"`) from a request path on a segment boundary,
/// returning `"/"` when `path == base_path`.
pub(crate) fn strip_base_path<'a>(path: &'a str, base_path: &str) -> Option<&'a str> {
    if base_path.is_empty() {
        return Some(path);
    }
    let rest = path.strip_prefix(base_path)?;
    if rest.is_empty() {
        Some("/")
    } else if rest.starts_with('/') {
        Some(rest)
    } else {
        None
    }
}

/// Prefixes a root-relative path (e.g. `"/api/blobs/x"`) with a normalized `base_path`.
pub(crate) fn prefix_base_path(base_path: &str, path: &str) -> String {
    if base_path.is_empty() {
        path.to_string()
    } else {
        format!("{base_path}{path}")
    }
}

/// Strictly parses a userinfo-free `host[:port]` [`Authority`], rejecting empty, non-numeric,
/// zero, and `> 65535` ports (note: `http::uri::Authority::port()` silently returns `None` when a
/// numeric port overflows `u16`) as well as malformed bracketed IPv6 literals.
pub(crate) fn parse_strict_host_port(auth: &Authority) -> Option<(String, Option<u16>)> {
    let raw = auth.as_str();
    if raw.is_empty()
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
    {
        return None;
    }
    let host = auth.host();
    if host.is_empty() {
        return None;
    }
    if host.starts_with('[') {
        host.strip_prefix('[')?
            .strip_suffix(']')?
            .parse::<Ipv6Addr>()
            .ok()?;
    } else if host.bytes().any(|b| matches!(b, b'[' | b']' | b':')) {
        return None;
    }
    let rest = raw.strip_prefix(host)?;
    let port = if rest.is_empty() {
        None
    } else {
        let port_str = rest.strip_prefix(':')?;
        if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(port_str.parse::<u16>().ok().filter(|&p| p >= 1)?)
    };
    Some((host.to_ascii_lowercase(), port))
}

/// Validates and normalizes optional `[ui].public_url` (`http://` or `https://`, no userinfo,
/// query, or fragment; default ports and trailing slash stripped).
pub fn validate_public_url(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("ui.public_url must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("ui.public_url must not be empty".into());
    }
    if trimmed.len() > MAX_PUBLIC_URL_BYTES {
        return Err(format!(
            "ui.public_url exceeds {MAX_PUBLIC_URL_BYTES} bytes"
        ));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("ui.public_url must not contain whitespace".into());
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err("ui.public_url must not contain a query string or fragment".into());
    }
    let uri = trimmed
        .parse::<Uri>()
        .map_err(|_| format!("ui.public_url '{trimmed}' is not a valid URL"))?;
    let scheme = uri
        .scheme_str()
        .filter(|s| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
        .ok_or_else(|| "ui.public_url must use http:// or https://".to_string())?
        .to_ascii_lowercase();
    let auth = uri
        .authority()
        .ok_or_else(|| "ui.public_url must include a host".to_string())?;
    if auth.as_str().contains('@') {
        return Err("ui.public_url must not contain userinfo credentials".into());
    }
    let (host_lc, port) = parse_strict_host_port(auth)
        .ok_or_else(|| "ui.public_url contains an invalid host authority".to_string())?;
    let port_suffix = port
        .filter(|&p| !((scheme == "http" && p == 80) || (scheme == "https" && p == 443)))
        .map(|p| format!(":{p}"))
        .unwrap_or_default();
    let norm_path = normalize_base_path(uri.path())
        .map_err(|e| e.replace("ui.base_path", "ui.public_url path"))?;
    Ok(format!("{scheme}://{host_lc}{port_suffix}{norm_path}"))
}

/// Validates and trims optional `[ui].instance_name` (exposed as `display_name` in discovery).
pub fn validate_instance_name(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("ui.instance_name must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("ui.instance_name must not be empty".into());
    }
    if trimmed.chars().count() > MAX_INSTANCE_NAME_CHARS {
        return Err(format!(
            "ui.instance_name exceeds {MAX_INSTANCE_NAME_CHARS} characters"
        ));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn validate_auth_dir_path(path: &Path) -> Result<PathBuf, String> {
    let raw = path.to_string_lossy();
    if raw.chars().any(char::is_control) {
        return Err("ui.auth_dir must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("ui.auth_dir must not be empty".into());
    }
    if trimmed.len() == raw.len() {
        Ok(path.to_path_buf())
    } else {
        Ok(PathBuf::from(trimmed))
    }
}

/// Validates and normalizes an explicit `[ui].cors_origins` entry (`<scheme>://<host>[:<port>]`).
/// Allows only `http`, `https`, and `capacitor` schemes; rejects wildcards (`*`), `null`,
/// userinfo, paths (including trailing `/`), query strings, fragments, and invalid ports.
pub fn validate_cors_origin(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("ui.cors_origins entry must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("ui.cors_origins entry must not be empty".into());
    }
    if trimmed.len() > MAX_CORS_ORIGIN_BYTES {
        return Err(format!(
            "ui.cors_origins entry exceeds {MAX_CORS_ORIGIN_BYTES} bytes"
        ));
    }
    if trimmed == "*" || trimmed.contains('*') {
        return Err("ui.cors_origins must not contain wildcard '*'".into());
    }
    if trimmed.eq_ignore_ascii_case("null") {
        return Err("ui.cors_origins must not allow opaque 'null' origin".into());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("ui.cors_origins entry must not contain whitespace".into());
    }
    let Some((raw_scheme, raw_auth)) = trimmed.split_once("://") else {
        return Err("ui.cors_origins entry must be a <scheme>://<host>[:<port>] origin".into());
    };
    let scheme = raw_scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "capacitor") {
        return Err("ui.cors_origins entry must use http://, https://, or capacitor://".into());
    }
    if raw_auth.is_empty()
        || raw_auth
            .bytes()
            .any(|b| matches!(b, b'/' | b'\\' | b'?' | b'#' | b'@'))
    {
        return Err(
            "ui.cors_origins entry must not include userinfo, path, query, or fragment".into(),
        );
    }
    let auth: Authority = raw_auth
        .parse()
        .map_err(|_| "ui.cors_origins entry contains an invalid host authority".to_string())?;
    if auth.as_str() != raw_auth {
        return Err("ui.cors_origins entry contains an invalid host authority".into());
    }
    let (host_lc, port) = parse_strict_host_port(&auth)
        .ok_or_else(|| "ui.cors_origins entry contains an invalid host authority".to_string())?;
    let port_suffix = port
        .filter(|&p| !((scheme == "http" && p == 80) || (scheme == "https" && p == 443)))
        .map(|p| format!(":{p}"))
        .unwrap_or_default();
    Ok(format!("{scheme}://{host_lc}{port_suffix}"))
}

pub(crate) fn normalize_cors_origins(origins: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(origins.len());
    for (idx, raw) in origins.iter().enumerate() {
        let norm = validate_cors_origin(raw).map_err(|e| format!("ui.cors_origins[{idx}]: {e}"))?;
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    Ok(out)
}

/// Resolves the `auth_dir` that must be checked against store parent trees during config
/// validation: an explicit `ui.auth_dir` when set, or the fallback/default `auth_dir` whenever
/// `ui.device_auth = true` (since device auth always requires a persistent `auth_dir`).
pub(crate) fn effective_config_auth_dir(
    ui_val: Option<&Value>,
    fallback_explicit: Option<&Path>,
) -> Option<PathBuf> {
    let ui = ui_val?;
    if let Some(raw) = ui
        .get("auth_dir")
        .and_then(Value::as_str)
        .and_then(impromptu_core::config::resolve_path)
    {
        return Some(raw);
    }
    if ui.get("device_auth").and_then(Value::as_bool) == Some(true) {
        return Some(fallback_explicit.map_or_else(default_auth_dir, Path::to_path_buf));
    }
    None
}

/// `[ui]` configuration section parsed from `config.toml` / JSON5.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub enabled: bool,
    pub bind: Option<String>,
    pub port: Option<u16>,
    pub allow_remote: Option<bool>,
    pub allow_unauthenticated: Option<bool>,
    pub auth_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_auth: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_name: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_proxies: Vec<IpCidr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_funnel: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub funnel_allow_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cors_origins: Vec<String>,
    pub hot_reload: Option<bool>,
    pub allow_restart: Option<bool>,
    pub construction_mode: Option<bool>,
    pub frontend_dir: Option<String>,
    pub stale_after_secs: Option<u64>,
    pub poll_ms: Option<u64>,
    pub developer_mode: Option<bool>,
    pub theme: Option<String>,
    pub color_scheme: Option<String>,
    pub density: Option<String>,
    pub contrast: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo_fg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo_bg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo_accent: Option<String>,
    pub user_name: Option<String>,
}

pub const BUILTIN_UI_THEME_IDS: &[&str] =
    &["default", "warm-paper", "terminal", "terminal-one-dark"];
pub const DEFAULT_UI_THEME_ID: &str = "terminal-one-dark";
pub const DEFAULT_UI_COLOR_SCHEME: &str = "dark";
pub const UI_COLOR_SCHEME_VALUES: &[&str] = &["system", "light", "dark"];
pub const UI_DENSITY_VALUES: &[&str] = &["compact", "default", "comfortable"];
pub const UI_CONTRAST_VALUES: &[&str] = &["system", "normal", "more"];

impl UiConfig {
    pub fn load_from_path(cfg: Option<&Path>) -> Result<Self, String> {
        let Some(p) = resolve_config_path(cfg) else {
            return Ok(Self::default());
        };
        if !p.exists() {
            return Ok(Self::default());
        }
        let mut loaded: Self = try_load_config_section(&p, "ui")?;
        loaded.normalize_and_validate()?;
        Ok(loaded)
    }

    pub(crate) fn normalize_and_validate(&mut self) -> Result<(), String> {
        self.normalize_logo_colors()?;
        if let Some(ref raw) = self.auth_dir {
            self.auth_dir = Some(validate_auth_dir_path(raw)?);
        }
        if let Some(ref raw) = self.instance_name {
            self.instance_name = Some(validate_instance_name(raw)?);
        }
        self.base_path = normalize_base_path(&self.base_path)?;
        if let Some(ref raw) = self.public_url {
            self.public_url = Some(validate_public_url(raw)?);
        }
        self.funnel_allow_paths =
            crate::tailscale::normalize_funnel_allow_paths(&self.funnel_allow_paths, &self.base_path)?;
        self.cors_origins = normalize_cors_origins(&self.cors_origins)?;
        Ok(())
    }

    pub(crate) fn normalize_logo_colors(&mut self) -> Result<(), String> {
        if let Some(ref raw) = self.logo_fg {
            self.logo_fg = Some(crate::logo::validate_logo_color(raw, "ui.logo_fg")?);
        }
        if let Some(ref raw) = self.logo_bg {
            self.logo_bg = Some(crate::logo::validate_logo_color(raw, "ui.logo_bg")?);
        }
        if let Some(ref raw) = self.logo_accent {
            self.logo_accent = Some(crate::logo::validate_logo_color(raw, "ui.logo_accent")?);
        }
        Ok(())
    }
}

pub fn load_ui_config(cfg: Option<&Path>) -> Result<UiConfig, String> {
    UiConfig::load_from_path(cfg)
}

pub fn is_ui_enabled(cfg: Option<&Path>) -> Result<bool, String> {
    Ok(UiConfig::load_from_path(cfg)?.enabled)
}

pub(crate) const UI_RESTART_REQUIRED_KEYS: &[&str] = &[
    "ui.enabled",
    "ui.bind",
    "ui.port",
    "ui.allow_remote",
    "ui.allow_unauthenticated",
    "ui.auth_token",
    "ui.device_auth",
    "ui.auth_dir",
    "ui.instance_name",
    "ui.base_path",
    "ui.public_url",
    "ui.trusted_proxies",
    "ui.allow_funnel",
    "ui.funnel_allow_paths",
    "ui.cors_origins",
    "ui.hot_reload",
    "ui.allow_restart",
    "ui.frontend_dir",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct UiFeedbackTomlConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    pub script: Option<String>,
    pub args: Vec<String>,
    pub timeout_secs: Option<u64>,
}

/// Validates and trims an optional `[ui.feedback].channel` name using the canonical swarm channel
/// grammar (`[a-z0-9_-]+` or `imp::<plugin>`, `1..=64` bytes), rejecting empty/control chars.
pub(crate) fn validate_feedback_channel(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("ui.feedback.channel must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("ui.feedback.channel must not be empty".into());
    }
    if !impromptu_swarm::is_valid_channel_name(trimmed) {
        return Err(format!(
            "ui.feedback.channel '{trimmed}' must be 1..=64 chars of lowercase letters, digits, '-', '_', or 'imp::<plugin>'"
        ));
    }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct UiFeedbackState {
    pub developer_mode: bool,
    pub feedback_configured: bool,
    pub hook_configured: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct UiCommandTomlConfig {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct UiTomlConfig {
    #[serde(flatten)]
    pub core: UiConfig,
    pub shortcuts: ShortcutsConfig,
    pub feedback: UiFeedbackTomlConfig,
    pub commands: BTreeMap<String, UiCommandTomlConfig>,
    pub views: BTreeMap<String, Value>,
}

pub(crate) fn validate_ui_command_kind(kind: &str, field: &str) -> Result<(), String> {
    match kind {
        "open_window" | "split_pane" | "tmux_cmd" | "api_call" | "store_commit" | "node"
        | "message" | "tool" | "widget_action" | "insert_mention" | "focus_pane"
        | "focus_node" => Ok(()),
        _ => Err(format!(
            "{field} must be one of open_window, split_pane, tmux_cmd, api_call, store_commit, node, message, tool, widget_action, insert_mention, focus_pane, focus_node"
        )),
    }
}

fn validate_and_normalize_ui_commands_map(
    cmds: &mut BTreeMap<String, UiCommandTomlConfig>,
) -> Result<BTreeMap<String, String>, String> {
    let mut cmd_shortcuts = BTreeMap::new();
    for (id, cmd) in cmds.iter_mut() {
        if id.trim().is_empty() {
            return Err("ui.commands key must not be empty".into());
        }
        if cmd.title.trim().is_empty() {
            return Err(format!("ui.commands.{id}.title must be a non-empty string"));
        }
        if let Some(ref k) = cmd.kind {
            validate_ui_command_kind(k.trim(), &format!("ui.commands.{id}.kind"))?;
        }
        if cmd.aliases.iter().any(|a| a.trim().is_empty()) {
            return Err(format!("ui.commands.{id}.aliases entries must not be empty"));
        }
        if let Some(ref raw_sc) = cmd.shortcut {
            let canon = validate_shortcut_chord(&format!("commands.{id}"), raw_sc)?;
            if canon.is_empty() {
                cmd.shortcut = None;
            } else {
                cmd.shortcut = Some(canon.clone());
                cmd_shortcuts.insert(id.clone(), canon);
            }
        }
    }
    Ok(cmd_shortcuts)
}

fn validate_ui_views_map(views: &BTreeMap<String, Value>) -> Result<(), String> {
    for (kind, spec) in views {
        if !is_valid_plugin_ident(kind) {
            return Err(format!("ui.views.{kind}: invalid view kind identifier"));
        }
        let raw = serde_json::to_string(spec)
            .map_err(|e| format!("ui.views.{kind}: failed to encode spec: {e}"))?;
        verify_view_spec_json(&raw, false).map_err(|diags| {
            let summary = diags
                .iter()
                .take(3)
                .map(|d| format!("{} [{}]: {}", d.path, d.code, d.message))
                .collect::<Vec<_>>()
                .join("; ");
            format!("ui.views.{kind}: invalid ViewSpec: {summary}")
        })?;
    }
    Ok(())
}

pub(crate) fn load_ui_settings(cfg_p: Option<&Path>) -> Result<UiTomlConfig, String> {
    let Some(p) = resolve_config_path(cfg_p) else {
        return Ok(UiTomlConfig::default());
    };
    let mut cfg: UiTomlConfig = try_load_config_section(&p, "ui")?;
    cfg.core.normalize_and_validate()?;
    cfg.shortcuts = validate_shortcuts(&cfg.shortcuts)?;
    let cmd_shortcuts = validate_and_normalize_ui_commands_map(&mut cfg.commands)?;
    validate_shortcut_collisions(&cfg.shortcuts, &cmd_shortcuts)?;
    validate_ui_views_map(&cfg.views)?;
    if let Some(ref raw_ch) = cfg.feedback.channel {
        cfg.feedback.channel = Some(validate_feedback_channel(raw_ch)?);
    }
    Ok(cfg)
}

impl UiTomlConfig {
    pub(crate) fn feedback_state(&self, feedback_plugin_enabled: bool) -> UiFeedbackState {
        let hook_configured = opt_trimmed(self.feedback.script.as_deref()).is_some();
        let channel_configured = opt_trimmed(self.feedback.channel.as_deref()).is_some();
        UiFeedbackState {
            developer_mode: self.core.developer_mode.unwrap_or(false),
            feedback_configured: hook_configured || channel_configured || feedback_plugin_enabled,
            hook_configured,
        }
    }
}

pub(crate) fn load_ui_feedback_config(
    cfg_p: Option<&Path>,
) -> Result<(bool, UiFeedbackTomlConfig), String> {
    let ui_toml = load_ui_settings(cfg_p)?;
    Ok((ui_toml.core.developer_mode.unwrap_or(false), ui_toml.feedback))
}

pub fn ui_config_hot_reload(cfg_p: Option<&Path>) -> Result<Option<bool>, String> {
    let Some(p) = resolve_config_path(cfg_p) else {
        return Ok(None);
    };
    let ui_toml: UiTomlConfig = try_load_config_section(&p, "ui")?;
    Ok(ui_toml.core.hot_reload)
}

pub fn resolve_ui_auth_token(
    cli: Option<&str>,
    cfg_p: Option<&Path>,
) -> Result<Option<String>, String> {
    if let Some(tok) = opt_trimmed(cli) {
        return Ok(Some(tok));
    }
    for env_key in ["IMP_UI_TOKEN", "IMP_UI_AUTH_TOKEN"] {
        if let Some(tok) = opt_trimmed(std::env::var(env_key).ok().as_deref()) {
            return Ok(Some(tok));
        }
    }
    let Some(p) = resolve_config_path(cfg_p) else {
        return Ok(None);
    };
    let ui_toml: UiTomlConfig = try_load_config_section(&p, "ui")?;
    Ok(opt_trimmed(ui_toml.core.auth_token.as_deref()))
}

pub(crate) fn apply_ui_runtime_defaults(cfg: &ServerConfig, disk: &mut Map<String, Value>) {
    let ui_obj = ensure_obj(disk, "ui");
    set_if_missing(ui_obj, "enabled", json!(false));
    set_if_missing(ui_obj, "bind", json!(cfg.bind));
    if cfg.port > 0 {
        set_if_missing(ui_obj, "port", json!(cfg.port));
    } else {
        set_if_missing(ui_obj, "port", Value::Null);
    }
    set_if_missing(ui_obj, "allow_remote", json!(cfg.allow_remote));
    set_if_missing(ui_obj, "allow_unauthenticated", json!(cfg.allow_unauthenticated));
    set_if_missing(ui_obj, "device_auth", json!(cfg.device_auth));
    if let Some(ref ad) = cfg.auth_dir {
        set_if_missing(ui_obj, "auth_dir", json!(ad.to_string_lossy().to_string()));
    } else {
        set_if_missing(ui_obj, "auth_dir", Value::Null);
    }
    set_if_missing(
        ui_obj,
        "instance_name",
        cfg.instance_name.as_ref().map_or(Value::Null, |n| json!(n)),
    );
    set_if_missing(ui_obj, "base_path", json!(cfg.base_path));
    set_if_missing(
        ui_obj,
        "public_url",
        cfg.public_url.as_ref().map_or(Value::Null, |u| json!(u)),
    );
    set_if_missing(ui_obj, "trusted_proxies", json!(cfg.trusted_proxies));
    set_if_missing(ui_obj, "allow_funnel", json!(cfg.allow_funnel));
    set_if_missing(ui_obj, "funnel_allow_paths", json!(cfg.funnel_allow_paths));
    set_if_missing(ui_obj, "cors_origins", json!(cfg.cors_origins));
    set_if_missing(ui_obj, "hot_reload", json!(cfg.hot_reload));
    set_if_missing(ui_obj, "allow_restart", json!(cfg.allow_restart));
    set_if_missing(ui_obj, "construction_mode", json!(cfg.construction_mode));
    set_if_missing(ui_obj, "stale_after_secs", json!(cfg.stale_after_secs));
    set_if_missing(ui_obj, "poll_ms", json!(cfg.poll_ms));
    set_if_missing(ui_obj, "developer_mode", json!(false));
    set_if_missing(ui_obj, "theme", Value::Null);
    if let Some(ref fe) = cfg.frontend_dir {
        set_if_missing(ui_obj, "frontend_dir", json!(fe.to_string_lossy().to_string()));
    } else {
        set_if_missing(ui_obj, "frontend_dir", Value::Null);
    }
    // Note: `ui.auth_token` stays omitted from `config.ui` when not persisted on disk
    // so runtime/env tokens are never fabricated into config.toml on save; `schema`
    // still exposes `ui.auth_token` in the Settings view.
    merge_shortcut_defaults(ui_obj);
    let fb_obj = ensure_obj(ui_obj, "feedback");
    set_if_missing(fb_obj, "channel", Value::Null);
    set_if_missing(fb_obj, "script", Value::Null);
    set_if_missing(fb_obj, "timeout_secs", json!(30));
}

fn validate_non_empty_opt_string(v: &Value, label: &str) -> Result<(), String> {
    if v.is_null() {
        return Ok(());
    }
    let s = v
        .as_str()
        .ok_or_else(|| format!("{label} must be a string"))?;
    if s.trim().is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    Ok(())
}

pub(crate) fn validate_ui_settings_value(ui: &Value) -> Result<(), String> {
    let ui_obj = ui
        .as_object()
        .ok_or_else(|| "[ui] must be an object/table".to_string())?;
    if let Some(bind) = ui_obj.get("bind") {
        validate_non_empty_opt_string(bind, "ui.bind")?;
    }
    if let Some(port) = ui_obj.get("port") {
        if !port.is_null() {
            let p = port
                .as_u64()
                .ok_or_else(|| "ui.port must be an integer between 1 and 65535".to_string())?;
            if !(1..=65535).contains(&p) {
                return Err("ui.port must be between 1 and 65535".into());
            }
        }
    }
    for key in ["stale_after_secs", "poll_ms"] {
        if let Some(v) = ui_obj.get(key) {
            if !v.is_null() {
                let n = v
                    .as_u64()
                    .ok_or_else(|| format!("ui.{key} must be a positive integer"))?;
                if n == 0 {
                    return Err(format!("ui.{key} must be >= 1"));
                }
            }
        }
    }
    for key in [
        "enabled",
        "allow_remote",
        "allow_unauthenticated",
        "device_auth",
        "allow_funnel",
        "hot_reload",
        "allow_restart",
        "construction_mode",
        "developer_mode",
    ] {
        if let Some(v) = ui_obj.get(key) {
            if !v.is_null() && !v.is_boolean() {
                return Err(format!("ui.{key} must be a boolean"));
            }
        }
    }
    if let Some(fe) = ui_obj.get("frontend_dir") {
        validate_non_empty_opt_string(fe, "ui.frontend_dir")?;
    }
    if let Some(tok) = ui_obj.get("auth_token") {
        validate_non_empty_opt_string(tok, "ui.auth_token")?;
    }
    if let Some(ad) = ui_obj.get("auth_dir").filter(|v| !v.is_null()) {
        let raw = ad
            .as_str()
            .ok_or_else(|| "ui.auth_dir must be a string".to_string())?;
        validate_auth_dir_path(Path::new(raw))?;
    }
    if let Some(name) = ui_obj.get("instance_name").filter(|v| !v.is_null()) {
        let raw = name
            .as_str()
            .ok_or_else(|| "ui.instance_name must be a string".to_string())?;
        validate_instance_name(raw)?;
    }
    if let Some(bp) = ui_obj.get("base_path").filter(|v| !v.is_null()) {
        let raw = bp
            .as_str()
            .ok_or_else(|| "ui.base_path must be a string".to_string())?;
        normalize_base_path(raw)?;
    }
    if let Some(pu) = ui_obj.get("public_url").filter(|v| !v.is_null()) {
        let raw = pu
            .as_str()
            .ok_or_else(|| "ui.public_url must be a string".to_string())?;
        validate_public_url(raw)?;
    }
    if let Some(tp) = ui_obj.get("trusted_proxies").filter(|v| !v.is_null()) {
        let arr = tp
            .as_array()
            .ok_or_else(|| "ui.trusted_proxies must be an array of CIDR strings".to_string())?;
        for (idx, item) in arr.iter().enumerate() {
            let raw = item
                .as_str()
                .ok_or_else(|| format!("ui.trusted_proxies[{idx}] must be a string"))?;
            raw.parse::<IpCidr>()
                .map_err(|e| format!("ui.trusted_proxies[{idx}]: {e}"))?;
        }
    }
    if let Some(fp) = ui_obj.get("funnel_allow_paths").filter(|v| !v.is_null()) {
        let arr = fp
            .as_array()
            .ok_or_else(|| "ui.funnel_allow_paths must be an array of path strings".to_string())?;
        let mut raw_paths = Vec::with_capacity(arr.len());
        for (idx, item) in arr.iter().enumerate() {
            let raw = item
                .as_str()
                .ok_or_else(|| format!("ui.funnel_allow_paths[{idx}] must be a string"))?;
            raw_paths.push(raw.to_string());
        }
        let base = match ui_obj.get("base_path").and_then(Value::as_str) {
            Some(raw) => normalize_base_path(raw)?,
            None => String::new(),
        };
        crate::tailscale::normalize_funnel_allow_paths(&raw_paths, &base)?;
    }
    if let Some(co) = ui_obj.get("cors_origins").filter(|v| !v.is_null()) {
        let arr = co
            .as_array()
            .ok_or_else(|| "ui.cors_origins must be an array of origin strings".to_string())?;
        for (idx, item) in arr.iter().enumerate() {
            let raw = item
                .as_str()
                .ok_or_else(|| format!("ui.cors_origins[{idx}] must be a string"))?;
            validate_cors_origin(raw).map_err(|e| format!("ui.cors_origins[{idx}]: {e}"))?;
        }
    }
    if let Some(theme) = ui_obj.get("theme") {
        validate_non_empty_opt_string(theme, "ui.theme")?;
    }
    if let Some(un) = ui_obj.get("user_name") {
        validate_non_empty_opt_string(un, "ui.user_name")?;
    }
    for (k, allowed) in [
        ("color_scheme", UI_COLOR_SCHEME_VALUES),
        ("density", UI_DENSITY_VALUES),
        ("contrast", UI_CONTRAST_VALUES),
    ] {
        if let Some(v) = ui_obj.get(k).filter(|v| !v.is_null()) {
            let ok = v.as_str().is_some_and(|s| allowed.contains(&s));
            if !ok {
                return Err(format!("ui.{k} must be one of {}", allowed.join(", ")));
            }
        }
    }
    for key in ["logo_fg", "logo_bg", "logo_accent"] {
        if let Some(v) = ui_obj.get(key).filter(|v| !v.is_null()) {
            let raw = v
                .as_str()
                .ok_or_else(|| format!("ui.{key} must be a hex color (#RGB or #RRGGBB)"))?;
            crate::logo::validate_logo_color(raw, &format!("ui.{key}"))?;
        }
    }
    if ui_obj.get("allow_unauthenticated").and_then(Value::as_bool) == Some(true)
        && ui_obj.get("auth_token").is_some_and(|v| !v.is_null())
    {
        return Err("ui.allow_unauthenticated cannot be true when ui.auth_token is set".into());
    }
    if ui_obj.get("allow_unauthenticated").and_then(Value::as_bool) == Some(true)
        && ui_obj.get("device_auth").and_then(Value::as_bool) == Some(true)
    {
        return Err("ui.allow_unauthenticated cannot be true when ui.device_auth is true".into());
    }
    if let Some(sc_val) = ui_obj.get("shortcuts") {
        validate_shortcuts_value(sc_val)?;
    }
    let cmd_shortcuts = if let Some(cmds_val) = ui_obj.get("commands") {
        validate_ui_commands_value(cmds_val)?
    } else {
        BTreeMap::new()
    };
    if !cmd_shortcuts.is_empty() {
        let sc: ShortcutsConfig = match ui_obj.get("shortcuts") {
            Some(v) if !v.is_null() => serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid [ui.shortcuts]: {e}"))?,
            _ => ShortcutsConfig::default(),
        };
        let sc = validate_shortcuts(&sc)?;
        validate_shortcut_collisions(&sc, &cmd_shortcuts)?;
    }
    if let Some(views_val) = ui_obj.get("views") {
        validate_ui_views_value(views_val)?;
    }
    if let Some(fb_val) = ui_obj.get("feedback") {
        if !fb_val.is_null() {
            let fb_obj = fb_val
                .as_object()
                .ok_or_else(|| "[ui.feedback] must be an object/table".to_string())?;
            if let Some(ch) = fb_obj.get("channel") {
                if !ch.is_null() {
                    let raw = ch
                        .as_str()
                        .ok_or_else(|| "ui.feedback.channel must be a string".to_string())?;
                    validate_feedback_channel(raw)?;
                }
            }
            if let Some(script) = fb_obj.get("script") {
                validate_non_empty_opt_string(script, "ui.feedback.script")?;
            }
            if let Some(args) = fb_obj.get("args") {
                if !args.is_null() {
                    let arr = args
                        .as_array()
                        .ok_or_else(|| "ui.feedback.args must be an array of strings".to_string())?;
                    for (i, item) in arr.iter().enumerate() {
                        if !item.is_string() {
                            return Err(format!("ui.feedback.args[{i}] must be a string"));
                        }
                    }
                }
            }
            if let Some(t) = fb_obj.get("timeout_secs") {
                if !t.is_null() {
                    let secs = t.as_u64().ok_or_else(|| {
                        "ui.feedback.timeout_secs must be a positive integer".to_string()
                    })?;
                    if !(1..=300).contains(&secs) {
                        return Err(
                            "ui.feedback.timeout_secs must be between 1 and 300".to_string()
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn ui_schema_sections() -> Vec<Value> {
    vec![
        json!({
            "section": "ui",
            "title": "[ui]",
            "fields": [
                { "key": "enabled", "type": "boolean", "default": false, "restart_required": true, "description": "Start embedded HTTP+SSE UI alongside agent" },
                { "key": "bind", "type": "string", "default": "127.0.0.1", "restart_required": true, "description": "HTTP bind host" },
                { "key": "port", "type": "number", "nullable": true, "default": Value::Null, "restart_required": true, "description": "HTTP listen port (1-65535)" },
                { "key": "allow_remote", "type": "boolean", "default": false, "restart_required": true, "description": "Allow non-loopback requests" },
                { "key": "allow_unauthenticated", "type": "boolean", "default": false, "restart_required": true, "description": "Allow non-loopback UI bind without auth_token or device_auth (trusted networks only)" },
                { "key": "auth_token", "type": "string", "nullable": true, "secret": true, "default": Value::Null, "restart_required": true, "description": "Bearer auth token (redacted on disk)" },
                { "key": "device_auth", "type": "boolean", "default": false, "restart_required": true, "description": "Enable persistent per-device pairing, rotating Bearer tokens, and session-cookie bridging backed by <auth_dir>/devices.db" },
                { "key": "auth_dir", "type": "string", "nullable": true, "default": Value::Null, "restart_required": true, "description": "Dedicated 0700 auth state directory outside every mounted store.db parent tree (defaults to ${XDG_CONFIG_HOME:-~/.config}/impromptu/auth)" },
                { "key": "instance_name", "type": "string", "nullable": true, "default": Value::Null, "restart_required": true, "description": "Optional display name exposed in /.well-known/impromptu and /api/hello (null when unset)" },
                { "key": "base_path", "type": "string", "default": "", "restart_required": true, "description": "Optional URL subpath prefix (empty for root, e.g. /imp)" },
                { "key": "public_url", "type": "string", "nullable": true, "default": Value::Null, "restart_required": true, "description": "Optional externally reachable http(s):// base URL" },
                { "key": "trusted_proxies", "type": "array", "default": [], "restart_required": true, "description": "Immediate peer IPv4/IPv6 CIDR blocks trusted for X-Forwarded-* and proxy user headers" },
                { "key": "allow_funnel", "type": "boolean", "default": false, "restart_required": true, "description": "Permit Tailscale-Funnel-Request strictly on ui.funnel_allow_paths (default false rejects all Funnel requests with 403)" },
                { "key": "funnel_allow_paths", "type": "array", "default": [], "restart_required": true, "description": "Normalized '/' path prefixes allowed when ui.allow_funnel is true (never / or /api/auth/*)" },
                { "key": "cors_origins", "type": "array", "default": [], "restart_required": true, "description": "Additional explicit <scheme>://<host>[:<port>] origins allowed for strict Bearer-only CORS" },
                { "key": "hot_reload", "type": "boolean", "default": true, "restart_required": true, "description": "Watch frontend assets and server binary for live reload" },
                { "key": "allow_restart", "type": "boolean", "default": true, "restart_required": true, "description": "Allow in-UI server hot restart via /api/restart" },
                { "key": "construction_mode", "type": "boolean", "default": true, "description": "Enable staged UI construction choreography (default on)" },
                { "key": "frontend_dir", "type": "string", "nullable": true, "default": Value::Null, "restart_required": true, "description": "Override compiled UI assets directory" },
                { "key": "stale_after_secs", "type": "number", "default": 120, "description": "Agent offline threshold in seconds" },
                { "key": "poll_ms", "type": "number", "default": 250, "description": "Store poll interval in milliseconds" },
                { "key": "developer_mode", "type": "boolean", "default": false, "description": "Enable developer-mode feedback tools" },
                { "key": "theme", "type": "string", "nullable": true, "default": Value::Null, "description": "Active plugin theme ID (e.g. plugin:theme_id or default)" },
                { "key": "logo_fg", "type": "string", "nullable": true, "default": crate::logo::DEFAULT_LOGO_FG, "description": "Logo glyph hex color (#RGB or #RRGGBB)" },
                { "key": "logo_bg", "type": "string", "nullable": true, "default": crate::logo::DEFAULT_LOGO_BG, "description": "Logo background hex color (#RGB or #RRGGBB)" },
                { "key": "logo_accent", "type": "string", "nullable": true, "default": crate::logo::DEFAULT_LOGO_ACCENT, "description": "Logo block-cursor hex color (#RGB or #RRGGBB; tracks logo_fg when unset)" },
                { "key": "user_name", "type": "string", "nullable": true, "default": Value::Null, "description": "Display handle for human-authored messages (defaults to OS username)" },
            ],
        }),
        json!({
            "section": "ui.shortcuts",
            "title": "[ui.shortcuts]",
            "fields": shortcuts_schema_fields(),
        }),
        json!({
            "section": "ui.commands",
            "title": "[ui.commands]",
            "fields": [],
        }),
        json!({
            "section": "ui.views",
            "title": "[ui.views]",
            "fields": [],
        }),
        json!({
            "section": "ui.feedback",
            "title": "[ui.feedback]",
            "fields": [
                { "key": "channel", "type": "string", "nullable": true, "default": Value::Null, "description": "Optional chat channel where submitted feedback is posted as a root message" },
                { "key": "script", "type": "string", "nullable": true, "default": Value::Null, "description": "External script invoked by feedback sender" },
                { "key": "timeout_secs", "type": "number", "nullable": true, "default": 30, "description": "Feedback script timeout in seconds (1-300)" },
                { "key": "args", "type": "array", "nullable": true, "default": [], "description": "Extra CLI arguments passed to feedback script" },
            ],
        }),
    ]
}

fn validate_ui_commands_value(val: &Value) -> Result<BTreeMap<String, String>, String> {
    let mut cmd_shortcuts = BTreeMap::new();
    if val.is_null() {
        return Ok(cmd_shortcuts);
    }
    let map = val
        .as_object()
        .ok_or_else(|| "[ui.commands] must be an object/table".to_string())?;
    for (id, entry) in map {
        if id.trim().is_empty() {
            return Err("ui.commands key must not be empty".into());
        }
        let obj = entry
            .as_object()
            .ok_or_else(|| format!("[ui.commands.{id}] must be an object/table"))?;
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if title.is_empty() {
            return Err(format!("ui.commands.{id}.title must be a non-empty string"));
        }
        for key in ["subtitle", "description", "target", "method", "shortcut"] {
            if let Some(v) = obj.get(key) {
                validate_non_empty_opt_string(v, &format!("ui.commands.{id}.{key}"))?;
            }
        }
        if let Some(sc_v) = obj.get("shortcut").and_then(Value::as_str) {
            let canon = validate_shortcut_chord(&format!("commands.{id}"), sc_v)?;
            if !canon.is_empty() {
                cmd_shortcuts.insert(id.clone(), canon);
            }
        }
        if let Some(kind_v) = obj.get("kind") {
            if !kind_v.is_null() {
                let k = kind_v
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("ui.commands.{id}.kind must be a non-empty string"))?;
                validate_ui_command_kind(k, &format!("ui.commands.{id}.kind"))?;
            }
        }
        if let Some(aliases_v) = obj.get("aliases") {
            if !aliases_v.is_null() {
                let arr = aliases_v
                    .as_array()
                    .ok_or_else(|| format!("ui.commands.{id}.aliases must be an array of strings"))?;
                for (idx, item) in arr.iter().enumerate() {
                    if item.as_str().map(str::trim).is_none_or(str::is_empty) {
                        return Err(format!(
                            "ui.commands.{id}.aliases[{idx}] must be a non-empty string"
                        ));
                    }
                }
            }
        }
    }
    Ok(cmd_shortcuts)
}

fn validate_ui_views_value(val: &Value) -> Result<(), String> {
    if val.is_null() {
        return Ok(());
    }
    let map = val
        .as_object()
        .ok_or_else(|| "[ui.views] must be an object/table".to_string())?;
    let mut views = BTreeMap::new();
    for (k, v) in map {
        views.insert(k.clone(), v.clone());
    }
    validate_ui_views_map(&views)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_ui_settings_and_auth_token_resolution() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_p = dir.path().join("ui.toml");
        std::fs::write(
            &cfg_p,
            "[ui]\nhot_reload = false\nallow_restart = false\ndeveloper_mode = true\nauth_token = \"tok-abc\"\n[ui.feedback]\nscript = \"/bin/true\"\n",
        )
        .unwrap();

        let loaded = load_ui_settings(Some(&cfg_p)).unwrap();
        assert!(!loaded.core.enabled);
        assert_eq!(loaded.core.hot_reload, Some(false));
        assert_eq!(loaded.core.allow_restart, Some(false));
        assert_eq!(loaded.core.developer_mode, Some(true));
        assert_eq!(loaded.core.auth_token.as_deref(), Some("tok-abc"));
        assert_eq!(loaded.feedback.script.as_deref(), Some("/bin/true"));
        assert_eq!(ui_config_hot_reload(Some(&cfg_p)).unwrap(), Some(false));
        assert_eq!(
            resolve_ui_auth_token(Some("cli-tok"), Some(&cfg_p)).unwrap().as_deref(),
            Some("cli-tok")
        );
    }

    #[test]
    fn validate_ui_settings_accepts_null_optionals_and_rejects_bad_types() {
        let ok = json!({
            "enabled": false,
            "bind": "127.0.0.1",
            "port": Value::Null,
            "allow_unauthenticated": true,
            "auth_token": Value::Null,
            "construction_mode": true,
            "developer_mode": false,
            "frontend_dir": Value::Null,
            "feedback": { "script": Value::Null },
            "shortcuts": { "open_settings": "Mod+," }
        });
        assert!(validate_ui_settings_value(&ok).is_ok());
        assert!(validate_ui_settings_value(&json!({"enabled": "yes"})).is_err());
        assert!(validate_ui_settings_value(&json!({"allow_restart": "yes"})).is_err());
        assert!(validate_ui_settings_value(&json!({"allow_unauthenticated": "yes"})).is_err());
        assert!(
            validate_ui_settings_value(&json!({"allow_unauthenticated": true, "auth_token": "tok"}))
                .is_err()
        );
        assert!(validate_ui_settings_value(&json!({"port": 0})).is_err());
        assert!(validate_ui_settings_value(&json!({"frontend_dir": ""})).is_err());
        assert!(validate_ui_settings_value(&json!({"construction_mode": "yes"})).is_err());
        assert!(validate_ui_settings_value(&json!({"developer_mode": "yes"})).is_err());
        assert!(validate_ui_settings_value(&json!({"feedback": {"timeout_secs": 999}})).is_err());
        assert!(validate_ui_settings_value(&json!({"feedback": {"channel": Value::Null}})).is_ok());
        assert!(validate_ui_settings_value(&json!({"feedback": {"channel": "main"}})).is_ok());
        assert!(
            validate_ui_settings_value(&json!({"feedback": {"channel": "imp::flywheel"}})).is_ok()
        );
        for bad in ["", "   ", "imp::flywheel\n", "a\0b", "bad channel", "../x", "IMP::Flywheel", "#main"] {
            assert!(
                validate_ui_settings_value(&json!({"feedback": {"channel": bad}})).is_err(),
                "expected invalid ui.feedback.channel {bad:?} to be rejected"
            );
        }
        assert!(validate_ui_settings_value(&json!({"feedback": {"channel": 42}})).is_err());
        let serialized = serde_json::to_value(UiFeedbackTomlConfig::default()).unwrap();
        assert!(
            serialized.get("channel").is_none(),
            "None channel must be omitted when serialized: {serialized}"
        );
        let dir = tempfile::tempdir().unwrap();
        let bad_cfg = dir.path().join("bad_fb_ch.toml");
        std::fs::write(&bad_cfg, "[ui.feedback]\nchannel = \"bad\\nchan\"\n").unwrap();
        assert!(load_ui_settings(Some(&bad_cfg)).is_err());
        let ok_cfg = dir.path().join("ok_fb_ch.toml");
        std::fs::write(&ok_cfg, "[ui.feedback]\nchannel = \" imp::flywheel \"\n").unwrap();
        assert_eq!(
            load_ui_settings(Some(&ok_cfg)).unwrap().feedback.channel.as_deref(),
            Some("imp::flywheel")
        );
        let mut default_ui = load_ui_settings(None).unwrap();
        let fb_off = default_ui.feedback_state(false);
        assert!(!fb_off.developer_mode && !fb_off.feedback_configured && !fb_off.hook_configured);
        let fb_plugin = default_ui.feedback_state(true);
        assert!(fb_plugin.feedback_configured && !fb_plugin.hook_configured);
        default_ui.feedback.channel = Some("imp::flywheel".into());
        let fb_chan = default_ui.feedback_state(false);
        assert!(fb_chan.feedback_configured && !fb_chan.hook_configured);
        default_ui.feedback.channel = None;
        default_ui.feedback.script = Some("/bin/true".into());
        let fb_hook = default_ui.feedback_state(false);
        assert!(fb_hook.feedback_configured && fb_hook.hook_configured);
    }

    #[test]
    fn ui_commands_toml_load_and_validation() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_p = dir.path().join("commands.toml");
        std::fs::write(
            &cfg_p,
            "[ui.commands.open_models]\ntitle = \"Open Models\"\nkind = \"open_window\"\ntarget = \"Models\"\naliases = [\"models\"]\n",
        )
        .unwrap();

        let loaded = load_ui_settings(Some(&cfg_p)).unwrap();
        let cmd = loaded.commands.get("open_models").expect("open_models command");
        assert_eq!(cmd.title, "Open Models");
        assert_eq!(cmd.kind.as_deref(), Some("open_window"));
        assert_eq!(cmd.target.as_deref(), Some("Models"));
        assert_eq!(cmd.aliases, vec!["models"]);

        assert!(validate_ui_settings_value(&json!({
            "commands": {
                "bad": { "title": "", "kind": "open_window" }
            }
        }))
        .is_err());
        assert!(validate_ui_settings_value(&json!({
            "commands": {
                "bad_kind": { "title": "Oops", "kind": "bogus_kind" }
            }
        }))
        .is_err());
        assert!(validate_ui_settings_value(&json!({
            "commands": {
                "bad_alias": { "title": "Ok", "aliases": [""] }
            }
        }))
        .is_err());
    }

    #[test]
    fn loads_ui_config_with_disabled_default_and_strict_type_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing.toml");
        assert_eq!(load_ui_config(Some(&missing)).unwrap(), UiConfig::default());
        assert!(!is_ui_enabled(Some(&missing)).unwrap());

        let omitted = tmp.path().join("omitted.toml");
        std::fs::write(&omitted, "[store]\npath = \"/tmp/s.db\"\n").unwrap();
        assert!(!is_ui_enabled(Some(&omitted)).unwrap());

        let enabled = tmp.path().join("enabled.toml");
        std::fs::write(
            &enabled,
            "[ui]\nenabled = true\nbind = \"0.0.0.0\"\nport = 7700\nallow_remote = true\nallow_unauthenticated = true\n",
        )
        .unwrap();
        let ui_cfg = load_ui_config(Some(&enabled)).unwrap();
        assert!(ui_cfg.enabled);
        assert_eq!(ui_cfg.bind.as_deref(), Some("0.0.0.0"));
        assert_eq!(ui_cfg.port, Some(7700));
        assert_eq!(ui_cfg.allow_remote, Some(true));
        assert_eq!(ui_cfg.allow_unauthenticated, Some(true));
        assert!(is_ui_enabled(Some(&enabled)).unwrap());

        let bad = tmp.path().join("bad.toml");
        std::fs::write(&bad, "[ui]\nenabled = \"yes\"\n").unwrap();
        assert!(is_ui_enabled(Some(&bad)).is_err());
    }

    #[test]
    fn logo_color_config_normalizes_rejects_invalid_and_is_rollback_safe() {
        let default_json = serde_json::to_value(UiConfig::default()).unwrap();
        assert!(default_json.get("logo_fg").is_none(), "unset logo_fg must be omitted");
        assert!(default_json.get("logo_bg").is_none(), "unset logo_bg must be omitted");
        assert!(default_json.get("logo_accent").is_none(), "unset logo_accent must be omitted");

        // .prev rollback compatibility: an older `[ui]` struct without logo_fg/logo_bg
        // deserializes cleanly from a config that sets both keys.
        #[derive(Debug, Default, Deserialize, PartialEq, Eq)]
        #[serde(default)]
        struct PrevUiConfig {
            enabled: bool,
            theme: Option<String>,
        }
        let with_logo = UiConfig {
            enabled: true,
            theme: Some("warm-paper".into()),
            logo_fg: Some("#fff0d4".into()),
            logo_bg: Some("#1f2937".into()),
            logo_accent: Some("#17a3a2".into()),
            ..UiConfig::default()
        };
        let prev: PrevUiConfig =
            serde_json::from_value(serde_json::to_value(&with_logo).unwrap()).unwrap();
        assert_eq!(prev.theme.as_deref(), Some("warm-paper"));
        assert!(prev.enabled);

        let tmp = tempfile::tempdir().unwrap();
        let ok_cfg = tmp.path().join("logo_ok.toml");
        std::fs::write(
            &ok_cfg,
            "[ui]\nlogo_fg = \"#F0A\"\nlogo_bg = \" #1234AB \"\nlogo_accent = \"#2DC\"\n",
        )
        .unwrap();
        let loaded = load_ui_config(Some(&ok_cfg)).unwrap();
        assert_eq!(loaded.logo_fg.as_deref(), Some("#ff00aa"));
        assert_eq!(loaded.logo_bg.as_deref(), Some("#1234ab"));
        assert_eq!(loaded.logo_accent.as_deref(), Some("#22ddcc"));
        let loaded_full = load_ui_settings(Some(&ok_cfg)).unwrap();
        assert_eq!(loaded_full.core.logo_fg.as_deref(), Some("#ff00aa"));
        assert_eq!(loaded_full.core.logo_bg.as_deref(), Some("#1234ab"));
        assert_eq!(loaded_full.core.logo_accent.as_deref(), Some("#22ddcc"));

        let bad_cfg = tmp.path().join("logo_bad.toml");
        std::fs::write(&bad_cfg, "[ui]\nlogo_fg = '\"><script>'\n").unwrap();
        assert!(load_ui_config(Some(&bad_cfg)).is_err());
        assert!(load_ui_settings(Some(&bad_cfg)).is_err());

        for bad in ["", "#12", "#1234", "#12345678", "url(#x)", "\"><script>", "red", "18181b"] {
            assert!(validate_ui_settings_value(&json!({"logo_fg": bad})).is_err(), "{bad}");
            assert!(validate_ui_settings_value(&json!({"logo_bg": bad})).is_err(), "{bad}");
            assert!(validate_ui_settings_value(&json!({"logo_accent": bad})).is_err(), "{bad}");
        }
        assert!(validate_ui_settings_value(&json!({"logo_fg": 123})).is_err());
        assert!(validate_ui_settings_value(&json!({"logo_accent": 123})).is_err());
        assert!(validate_ui_settings_value(&json!({
            "logo_fg": Value::Null,
            "logo_bg": "#abc",
            "logo_accent": "#17a3a2",
        }))
        .is_ok());
    }

    #[test]
    fn mobile_m1_1_ui_config_normalization_and_validation() {
        // base_path normalization & rejection.
        assert_eq!(normalize_base_path("").unwrap(), "");
        assert_eq!(normalize_base_path("  /  ").unwrap(), "");
        assert_eq!(normalize_base_path("/imp").unwrap(), "/imp");
        assert_eq!(normalize_base_path("/imp/").unwrap(), "/imp");
        assert_eq!(normalize_base_path(" /apps/imp_1.0/~dev/ ").unwrap(), "/apps/imp_1.0/~dev");
        for bad in [
            "imp",
            "//",
            "/imp//",
            "/a//b",
            "/..",
            "/imp/..",
            "/imp/../x",
            "/.",
            "/imp/./x",
            "/imp?a=1",
            "/imp#frag",
            "/imp%2fx",
            "/imp\\x",
            "/imp x",
            "/imp\"x",
            "/imp'x",
            "/imp<x>",
            "/imp\nx",
            "/.well-known",
            "/.well-known/impromptu",
            "/.WELL-KNOWN/x",
        ] {
            assert!(normalize_base_path(bad).is_err(), "expected base_path reject: {bad:?}");
        }
        let too_long = format!("/{}", "a".repeat(MAX_BASE_PATH_BYTES));
        assert!(normalize_base_path(&too_long).is_err());

        // strip_base_path operates strictly on segment boundaries.
        assert_eq!(strip_base_path("/api/hello", ""), Some("/api/hello"));
        assert_eq!(strip_base_path("/imp", "/imp"), Some("/"));
        assert_eq!(strip_base_path("/imp/", "/imp"), Some("/"));
        assert_eq!(strip_base_path("/imp/api/hello", "/imp"), Some("/api/hello"));
        assert_eq!(strip_base_path("/imp2/api/hello", "/imp"), None);
        assert_eq!(strip_base_path("/api/hello", "/imp"), None);

        // public_url validation & normalization.
        assert_eq!(
            validate_public_url("HTTPS://Lab.Example.COM:443/imp/").unwrap(),
            "https://lab.example.com/imp"
        );
        assert_eq!(
            validate_public_url("http://127.0.0.1:80/").unwrap(),
            "http://127.0.0.1"
        );
        assert_eq!(
            validate_public_url("https://[::1]:8443/app").unwrap(),
            "https://[::1]:8443/app"
        );
        for bad in [
            "",
            "   ",
            "ftp://example.com",
            "javascript:alert(1)",
            "https://user:pass@example.com",
            "https://example.com?x=1",
            "https://example.com#x",
            "https://example.com//imp",
            "https://example.com/../imp",
            "https://example.com:",
            "https://example.com:0",
            "https://example.com:99999",
            "https://example.com:abc",
            "https://[::1]:99999",
            "https://[not-ipv6]",
            "https://exa mple.com",
            "https://example.com\r\n",
        ] {
            assert!(validate_public_url(bad).is_err(), "expected public_url reject: {bad:?}");
        }

        // instance_name validation.
        assert_eq!(validate_instance_name("  Home Lab  ").unwrap(), "Home Lab");
        assert!(validate_instance_name("").is_err());
        assert!(validate_instance_name("   ").is_err());
        assert!(validate_instance_name("Home\nLab").is_err());
        assert!(validate_instance_name(&"x".repeat(MAX_INSTANCE_NAME_CHARS + 1)).is_err());

        // IpCidr parsing, masking, IPv4-mapped IPv6, and serde round-trip.
        let v4: IpCidr = "10.20.30.40/16".parse().unwrap();
        assert_eq!(v4.to_string(), "10.20.0.0/16");
        assert!(v4.contains("10.20.255.1".parse().unwrap()));
        assert!(v4.contains("::ffff:10.20.1.2".parse().unwrap()));
        assert!(!v4.contains("10.21.0.1".parse().unwrap()));
        let bare_v4: IpCidr = "127.0.0.1".parse().unwrap();
        assert_eq!(bare_v4.to_string(), "127.0.0.1/32");
        let v4_any: IpCidr = "0.0.0.0/0".parse().unwrap();
        assert!(v4_any.contains("203.0.113.9".parse().unwrap()));
        let v6: IpCidr = "fd00:1234::1/64".parse().unwrap();
        assert_eq!(v6.to_string(), "fd00:1234::/64");
        assert!(v6.contains("fd00:1234::abcd".parse().unwrap()));
        assert!(!v6.contains("fd00:1235::1".parse().unwrap()));
        assert!(!v6.contains("127.0.0.1".parse().unwrap()));
        let v6_any: IpCidr = "::/0".parse().unwrap();
        assert!(v6_any.contains("::1".parse().unwrap()));
        for bad in ["", "127.0.0.1/33", "::1/129", "127.0.0.1/", "127.0.0.1/-1", "127.0.0.1/abc", "not-an-ip/24"] {
            assert!(bad.parse::<IpCidr>().is_err(), "expected CIDR reject: {bad:?}");
        }

        // Default UiConfig omits optional/empty new fields on serialization and defaults safely.
        let def = UiConfig::default();
        assert!(def.auth_dir.is_none());
        assert!(def.instance_name.is_none());
        assert_eq!(def.base_path, "");
        assert!(def.public_url.is_none());
        assert!(def.trusted_proxies.is_empty());
        assert!(default_auth_dir().ends_with(Path::new("impromptu").join("auth")));

        // TOML load normalizes and validates all 5 fields.
        let tmp = tempfile::tempdir().unwrap();
        let cfg_p = tmp.path().join("ui.toml");
        std::fs::write(
            &cfg_p,
            "[ui]\n\
             auth_dir = \" /var/lib/imp-auth \"\n\
             instance_name = \" Home Lab \"\n\
             base_path = \"/imp/\"\n\
             public_url = \"https://LAB.example.com:443/imp/\"\n\
             trusted_proxies = [\"127.0.0.1\", \"fd00::1/64\"]\n",
        )
        .unwrap();
        let loaded = load_ui_config(Some(&cfg_p)).unwrap();
        assert_eq!(loaded.auth_dir, Some(PathBuf::from("/var/lib/imp-auth")));
        assert_eq!(loaded.instance_name.as_deref(), Some("Home Lab"));
        assert_eq!(loaded.base_path, "/imp");
        assert_eq!(loaded.public_url.as_deref(), Some("https://lab.example.com/imp"));
        assert_eq!(
            loaded.trusted_proxies,
            vec!["127.0.0.1/32".parse().unwrap(), "fd00::/64".parse().unwrap()]
        );

        let bad_p = tmp.path().join("bad.toml");
        std::fs::write(&bad_p, "[ui]\ntrusted_proxies = [\"10.0.0.1/99\"]\n").unwrap();
        assert!(load_ui_config(Some(&bad_p)).is_err());
        assert!(validate_ui_settings_value(&json!({"base_path": "no-slash"})).is_err());
        assert!(validate_ui_settings_value(&json!({"trusted_proxies": ["bad"]})).is_err());
        assert!(validate_ui_settings_value(&json!({"auth_dir": "   "})).is_err());
        assert!(validate_ui_settings_value(&json!({"instance_name": ""})).is_err());
        assert!(validate_ui_settings_value(&json!({"public_url": "ftp://x"})).is_err());
    }

    #[test]
    fn mobile_m1_2_device_auth_and_cors_origins_validation() {
        assert_eq!(
            validate_cors_origin("  HTTPS://Shell.Example.COM:443 ").unwrap(),
            "https://shell.example.com"
        );
        assert_eq!(
            validate_cors_origin("http://127.0.0.1:80").unwrap(),
            "http://127.0.0.1"
        );
        assert_eq!(
            validate_cors_origin("http://127.0.0.1:8080").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            validate_cors_origin("capacitor://localhost").unwrap(),
            "capacitor://localhost"
        );
        assert_eq!(
            validate_cors_origin("https://[::1]:8443").unwrap(),
            "https://[::1]:8443"
        );
        for bad in [
            "",
            "*",
            "https://*.example.com",
            "null",
            "NULL",
            "https://example.com/",
            "https://example.com/app",
            "https://example.com?a=1",
            "https://example.com#frag",
            "https://user@example.com",
            "https://example.com:0",
            "https://example.com:99999",
            "https://example.com:",
            "javascript://alert",
            "file://localhost",
            "example.com",
            "https://exa mple.com",
        ] {
            assert!(validate_cors_origin(bad).is_err(), "must reject cors origin '{bad}'");
        }
        assert!(validate_ui_settings_value(&json!({
            "device_auth": true,
            "cors_origins": ["https://shell.example.com", "capacitor://localhost"]
        }))
        .is_ok());
        assert!(validate_ui_settings_value(&json!({"device_auth": "yes"})).is_err());
        assert!(validate_ui_settings_value(&json!({
            "device_auth": true,
            "allow_unauthenticated": true
        }))
        .is_err());
        assert!(validate_ui_settings_value(&json!({"cors_origins": ["*"]})).is_err());
        assert!(validate_ui_settings_value(&json!({"cors_origins": "https://a.example"})).is_err());

        let tmp = tempfile::tempdir().unwrap();
        let cfg_p = tmp.path().join("config.toml");
        std::fs::write(
            &cfg_p,
            "[ui]\ndevice_auth = true\ncors_origins = [\"https://A.Example:443\", \"https://a.example\"]\n",
        )
        .unwrap();
        let loaded = load_ui_config(Some(&cfg_p)).unwrap();
        assert_eq!(loaded.device_auth, Some(true));
        assert_eq!(loaded.cors_origins, vec!["https://a.example".to_string()]);
    }
}

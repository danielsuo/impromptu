//! Pure CLI & config validation for static-only `imp ui` (`StaticUiHost` plan).
//!
//! Intentionally free of `impromptu_ui` imports so `impromptu` library stays
//! decoupled from the web UI server (`imp/tests/architecture_test.rs`).

use crate::cli::OutputFormat;
use crate::widgets::UiCliArgs;
use impromptu_core::pkg::runtime::is_loopback_host;
#[cfg(all(feature = "pkg-postgres-store", feature = "pkg-store-http"))]
use impromptu_postgres_store::validate_argv_url_no_password;
#[cfg(feature = "pkg-store")]
pub(crate) use impromptu_store::redact_store_uri;
#[cfg(feature = "pkg-store")]
use impromptu_store::redact_uri_passwords_in_text;
#[cfg(feature = "pkg-store-http")]
use impromptu_store_http::validate_cors_origin;
#[cfg(all(feature = "pkg-postgres-store", feature = "pkg-store-http"))]
use impromptu_store_http::validate_http_base_url;
#[cfg(feature = "pkg-store-http")]
use reqwest::Url;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use zeroize::Zeroizing;

pub(crate) fn read_bounded_text_file(
    label: &str,
    path: &Path,
    max_bytes: u64,
) -> Result<Zeroizing<String>, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("failed to stat {label} '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{label} '{}' must be a regular file", path.display()));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "{label} '{}' exceeds maximum size of {max_bytes} bytes",
            path.display()
        ));
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {label} '{}': {e}", path.display()))?;
    Ok(Zeroizing::new(raw))
}

pub(crate) fn sanitize_parse_message(msg: &str) -> &str {
    // Avoid echoing arbitrary values (e.g. a misplaced secret) in parse errors.
    if msg.contains("invalid value:") {
        "invalid field value"
    } else {
        msg
    }
}

#[cfg(not(feature = "pkg-store"))]
pub(crate) fn redact_store_uri(raw: &str) -> String {
    if raw.contains("://") && raw.contains('@') {
        "<redacted-uri>".to_string()
    } else {
        impromptu_core::redact::redact_secrets(raw)
    }
}

#[cfg(not(feature = "pkg-store"))]
fn redact_uri_passwords_in_text(text: &str) -> String {
    if text.contains("://") && text.contains('@') {
        "<redacted>".to_string()
    } else {
        impromptu_core::redact::redact_secrets(text)
    }
}

const MAX_UI_CONFIG_BYTES: u64 = 1024 * 1024;
#[cfg(all(feature = "pkg-postgres-store", feature = "pkg-store-http"))]
const STORE_TOKEN_ENV_HINT: &str =
    "remove credentials from URL; browsers authenticate directly with imp store";

/// Single Store endpoint entry inside [`StaticUiFileConfig`].
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaticUiFileStoreEntry {
    pub id: String,
    pub url: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub same_origin_proxy: Option<bool>,
}

impl fmt::Debug for StaticUiFileStoreEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StaticUiFileStoreEntry")
            .field("id", &self.id)
            .field("url", &redact_store_uri(&self.url))
            .field("label", &self.label)
            .field("same_origin_proxy", &self.same_origin_proxy)
            .finish()
    }
}

/// Schema for `imp ui --ui-config <PATH>` (TOML or JSON, fail-closed `deny_unknown_fields`).
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaticUiFileConfig {
    pub listen: Option<String>,
    pub ui_dir: Option<PathBuf>,
    pub default_store: Option<String>,
    pub same_origin_proxy: Option<bool>,
    #[serde(default)]
    pub cors_origins: Vec<String>,
    #[serde(default)]
    pub stores: Vec<StaticUiFileStoreEntry>,
    pub allow_remote: Option<bool>,
    pub allow_any_https_store: Option<bool>,
    pub max_proxy_body_bytes: Option<usize>,
    pub proxy_connect_timeout_ms: Option<u64>,
    #[serde(default)]
    pub trusted_proxies: Vec<String>,
}

impl fmt::Debug for StaticUiFileConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StaticUiFileConfig")
            .field("listen", &self.listen)
            .field("ui_dir", &self.ui_dir)
            .field("default_store", &self.default_store)
            .field("same_origin_proxy", &self.same_origin_proxy)
            .field("cors_origins", &self.cors_origins)
            .field("stores", &self.stores)
            .field("allow_remote", &self.allow_remote)
            .field("allow_any_https_store", &self.allow_any_https_store)
            .field("max_proxy_body_bytes", &self.max_proxy_body_bytes)
            .field("proxy_connect_timeout_ms", &self.proxy_connect_timeout_ms)
            .field("trusted_proxies", &self.trusted_proxies)
            .finish()
    }
}

/// Validated Store target passed into `StaticUiHost` construction.
#[derive(Clone, PartialEq, Eq)]
pub struct StaticUiStoreConfig {
    pub id: String,
    pub url: String,
    pub label: Option<String>,
    pub same_origin_proxy: bool,
}

impl fmt::Debug for StaticUiStoreConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StaticUiStoreConfig")
            .field("id", &self.id)
            .field("url", &redact_store_uri(&self.url))
            .field("label", &self.label)
            .field("same_origin_proxy", &self.same_origin_proxy)
            .finish()
    }
}

/// Fully validated configuration plan for running static-only `imp ui`.
#[derive(Clone, PartialEq, Eq)]
pub struct StaticUiServePlan {
    pub listen: String,
    pub allow_remote: bool,
    pub ui_dir: Option<PathBuf>,
    pub default_store: Option<String>,
    pub stores: Vec<StaticUiStoreConfig>,
    pub cors_origins: Vec<String>,
    pub allow_any_https_store: bool,
    pub max_proxy_body_bytes: Option<usize>,
    pub proxy_connect_timeout: Option<Duration>,
    pub trusted_proxies: Vec<String>,
    pub output_format: OutputFormat,
}

impl fmt::Debug for StaticUiServePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StaticUiServePlan")
            .field("listen", &self.listen)
            .field("allow_remote", &self.allow_remote)
            .field("ui_dir", &self.ui_dir)
            .field("default_store", &self.default_store)
            .field("stores", &self.stores)
            .field("cors_origins", &self.cors_origins)
            .field("allow_any_https_store", &self.allow_any_https_store)
            .field("max_proxy_body_bytes", &self.max_proxy_body_bytes)
            .field("proxy_connect_timeout", &self.proxy_connect_timeout)
            .field("trusted_proxies", &self.trusted_proxies)
            .field("output_format", &self.output_format)
            .finish()
    }
}

/// Validates strict store ID syntax matching `StaticUiHost` (`[a-z0-9][a-z0-9_-]{0,31}`).
pub fn is_valid_static_store_id(id: &str) -> bool {
    let b = id.as_bytes();
    (1..=32).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

fn parse_store_kv(raw: &str) -> Result<(String, String), String> {
    let Some((raw_id, raw_url)) = raw.split_once('=') else {
        return Err("--endpoint requires <id>=<url> syntax (missing '=')".into());
    };
    let id = raw_id.trim();
    if !is_valid_static_store_id(id) {
        return Err(format!(
            "invalid store id '{id}': expected 1..=32 chars matching [a-z0-9][a-z0-9_-]*"
        ));
    }
    let url = raw_url.trim();
    if url.is_empty() {
        return Err(format!("--endpoint '{id}=' requires a non-empty http(s) URL"));
    }
    Ok((id.to_string(), url.to_string()))
}

#[cfg(all(feature = "pkg-postgres-store", feature = "pkg-store-http"))]
fn validate_store_url(id: &str, raw_url: &str) -> Result<String, String> {
    validate_argv_url_no_password("--endpoint", raw_url, STORE_TOKEN_ENV_HINT)?;
    let normalized = validate_http_base_url(raw_url).map_err(|e| {
        format!(
            "store '{id}' invalid URL: {}",
            redact_uri_passwords_in_text(&e)
        )
    })?;
    Ok(normalized)
}

#[cfg(not(all(feature = "pkg-postgres-store", feature = "pkg-store-http")))]
fn validate_store_url(_id: &str, _raw_url: &str) -> Result<String, String> {
    Err(crate::cli::missing_provider_error(
        "serve ui --endpoint",
        "contract:store@1",
        "pkg-store-http, pkg-postgres-store",
    ))
}

/// Extracts `<scheme>://<host>[:<port>]` origin from a normalized `http(s)://` URL.
#[cfg(feature = "pkg-store-http")]
pub fn extract_http_origin(url_str: &str) -> Result<String, String> {
    let parsed = Url::parse(url_str)
        .map_err(|e| format!("invalid store URL: {}", redact_uri_passwords_in_text(&e.to_string())))?;
    let scheme = parsed.scheme();
    if !matches!(scheme, "http" | "https") {
        return Err(format!("store URL scheme must be http or https (got '{scheme}')"));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "store URL missing host".to_string())?;
    let origin = match parsed.port() {
        Some(p) => format!("{scheme}://{host}:{p}"),
        None => format!("{scheme}://{host}"),
    };
    validate_cors_origin(&origin)
}

/// Extracts `<scheme>://<host>[:<port>]` origin from a normalized `http(s)://` URL.
#[cfg(not(feature = "pkg-store-http"))]
pub fn extract_http_origin(_url_str: &str) -> Result<String, String> {
    Err(crate::cli::missing_provider_error(
        "serve ui --endpoint",
        "contract:store@1",
        "pkg-store-http",
    ))
}

#[cfg(feature = "pkg-store-http")]
fn validate_http_cors_origin(raw: &str) -> Result<String, String> {
    let norm = validate_cors_origin(raw)?;
    if !norm.starts_with("http://") && !norm.starts_with("https://") {
        return Err(format!("--cors-origin must use http:// or https:// (got '{norm}')"));
    }
    Ok(norm)
}

#[cfg(not(feature = "pkg-store-http"))]
fn validate_http_cors_origin(_raw: &str) -> Result<String, String> {
    Err(crate::cli::missing_provider_error(
        "ui --cors-origin",
        "contract:store@1",
        "pkg-store-http",
    ))
}

fn validate_trusted_proxy_cidr(raw: &str) -> Result<String, String> {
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
    let ip: std::net::IpAddr = ip_str
        .parse()
        .map_err(|_| format!("invalid IP address in trusted proxy CIDR '{trimmed}'"))?;
    match ip {
        std::net::IpAddr::V4(v4) => {
            let prefix_len = prefix_opt.unwrap_or(32);
            if prefix_len > 32 {
                return Err(format!(
                    "IPv4 CIDR prefix length {prefix_len} out of range (0..=32) in '{trimmed}'"
                ));
            }
            let mask = if prefix_len == 0 { 0 } else { u32::MAX << (32 - prefix_len) };
            let net = std::net::Ipv4Addr::from(u32::from(v4) & mask);
            Ok(format!("{net}/{prefix_len}"))
        }
        std::net::IpAddr::V6(v6) => {
            let prefix_len = prefix_opt.unwrap_or(128);
            if prefix_len > 128 {
                return Err(format!(
                    "IPv6 CIDR prefix length {prefix_len} out of range (0..=128) in '{trimmed}'"
                ));
            }
            let mask = if prefix_len == 0 { 0 } else { u128::MAX << (128 - prefix_len) };
            let net = std::net::Ipv6Addr::from(u128::from(v6) & mask);
            Ok(format!("{net}/{prefix_len}"))
        }
    }
}

fn parse_ui_config_file(path: &Path) -> Result<StaticUiFileConfig, String> {
    let raw = read_bounded_text_file("--ui-config", path, MAX_UI_CONFIG_BYTES)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("--ui-config '{}' is empty", path.display()));
    }
    let is_json = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        || trimmed.starts_with('{');
    if is_json {
        serde_json::from_str::<StaticUiFileConfig>(trimmed).map_err(|e| {
            let msg = redact_uri_passwords_in_text(&e.to_string());
            format!(
                "invalid JSON --ui-config '{}': {}",
                path.display(),
                sanitize_parse_message(&msg)
            )
        })
    } else {
        toml::from_str::<StaticUiFileConfig>(trimmed).map_err(|e| {
            let msg = redact_uri_passwords_in_text(e.message());
            format!(
                "invalid TOML --ui-config '{}': {}",
                path.display(),
                sanitize_parse_message(&msg)
            )
        })
    }
}

fn extract_listen_host(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("--listen must be a non-empty socket address (host:port)".into());
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| format!("invalid bracketed IPv6 --listen '{trimmed}'"))?;
        let port = rest[end + 1..]
            .strip_prefix(':')
            .ok_or_else(|| format!("--listen '{trimmed}' must include :port"))?;
        if port.is_empty() || port.parse::<u16>().is_err() {
            return Err(format!("invalid port in --listen '{trimmed}'"));
        }
        return Ok(&trimmed[..=end + 1]);
    }
    let (host, port) = trimmed
        .rsplit_once(':')
        .ok_or_else(|| format!("--listen '{trimmed}' must be <host>:<port>"))?;
    if host.is_empty() || port.is_empty() || port.parse::<u16>().is_err() {
        return Err(format!("invalid --listen '{trimmed}': expected <host>:<port>"));
    }
    Ok(host)
}

/// Validates `--listen` syntax, enforces non-loopback `--allow-remote`, and resolves bind addresses.
pub async fn resolve_static_bind_addrs(
    listen: &str,
    allow_remote: bool,
) -> Result<Vec<SocketAddr>, String> {
    let host = extract_listen_host(listen)?;
    if !is_loopback_host(host) && !allow_remote {
        return Err(format!(
            "refusing to bind static imp ui to non-loopback '{listen}' without --allow-remote"
        ));
    }
    let resolved: Vec<SocketAddr> = tokio::net::lookup_host(listen.trim())
        .await
        .map_err(|e| format!("failed to resolve --listen '{listen}': {e}"))?
        .collect();
    if resolved.is_empty() {
        return Err(format!("--listen '{listen}' resolved to 0 addresses"));
    }
    if !allow_remote && resolved.iter().any(|a| !a.ip().is_loopback()) {
        return Err(format!(
            "refusing to bind static imp ui to non-loopback address resolved from '{listen}' without --allow-remote"
        ));
    }
    Ok(resolved)
}

/// Resolves and validates all CLI and `--ui-config` inputs for static-only `imp ui`.
pub fn resolve_static_ui_plan(
    args: &UiCliArgs,
    output_format: OutputFormat,
    has_resume_or_fork: bool,
) -> Result<StaticUiServePlan, String> {
    if has_resume_or_fork {
        return Err("--resume/--fork cannot be combined with ui".into());
    }
    if args.command.is_some() {
        return Err("static imp ui flags cannot be combined with ui subcommands".into());
    }
    if args.auth_token_env.is_some() {
        return Err(
            "static imp ui does not accept --auth-token-env; configure auth on imp serve state"
                .into(),
        );
    }

    let file_cfg = match args.ui_config.as_deref() {
        Some(path) => parse_ui_config_file(path)?,
        None => StaticUiFileConfig::default(),
    };

    if matches!(file_cfg.max_proxy_body_bytes, Some(0)) {
        return Err("--ui-config max_proxy_body_bytes must be > 0".into());
    }
    if matches!(file_cfg.proxy_connect_timeout_ms, Some(0)) {
        return Err("--ui-config proxy_connect_timeout_ms must be > 0".into());
    }

    let listen = args
        .listen
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            file_cfg
                .listen
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("{}:{}", args.bind.trim(), args.port));

    let allow_remote = args.allow_remote || file_cfg.allow_remote.unwrap_or(false);
    let host = extract_listen_host(&listen)?;
    if !is_loopback_host(host) && !allow_remote {
        return Err(format!(
            "refusing to bind static imp ui to non-loopback '{listen}' without --allow-remote"
        ));
    }

    let ui_dir = match (args.ui_dir.as_deref(), file_cfg.ui_dir.as_deref()) {
        (Some(p), _) => Some(p.to_path_buf()),
        (None, Some(p)) => {
            if p.is_absolute() {
                Some(p.to_path_buf())
            } else if let Some(parent) = args.ui_config.as_deref().and_then(Path::parent) {
                Some(parent.join(p))
            } else {
                Some(p.to_path_buf())
            }
        }
        (None, None) => None,
    };
    let ui_dir = ui_dir
        .map(|d| {
            let canon = std::fs::canonicalize(&d)
                .map_err(|e| format!("invalid --ui-dir '{}': {e}", d.display()))?;
            if !canon.is_dir() {
                return Err(format!("--ui-dir '{}' is not a directory", d.display()));
            }
            Ok(canon)
        })
        .transpose()?;

    let global_proxy = args.same_origin_proxy || file_cfg.same_origin_proxy.unwrap_or(false);
    let mut seen_ids = BTreeSet::new();
    let mut stores = Vec::new();

    for entry in file_cfg.stores {
        let id = entry.id.trim().to_string();
        if !is_valid_static_store_id(&id) {
            return Err(format!(
                "invalid store id '{id}' in --ui-config: expected 1..=32 chars matching [a-z0-9][a-z0-9_-]*"
            ));
        }
        if !seen_ids.insert(id.to_ascii_lowercase()) {
            return Err(format!("duplicate store id '{id}' in --ui-config"));
        }
        let url = validate_store_url(&id, &entry.url)?;
        let label = entry
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        stores.push(StaticUiStoreConfig {
            id,
            url,
            label,
            same_origin_proxy: global_proxy || entry.same_origin_proxy.unwrap_or(false),
        });
    }

    for raw in &args.store {
        let (id, raw_url) = parse_store_kv(raw)?;
        if !seen_ids.insert(id.to_ascii_lowercase()) {
            return Err(format!("duplicate store id '{id}'"));
        }
        let url = validate_store_url(&id, &raw_url)?;
        stores.push(StaticUiStoreConfig {
            id,
            url,
            label: None,
            same_origin_proxy: global_proxy,
        });
    }

    if args.same_origin_proxy && stores.is_empty() {
        return Err(
            "--same-origin-proxy requires at least one configured --endpoint <id>=<url> or --ui-config store"
                .into(),
        );
    }

    let default_store = args
        .default_store
        .as_deref()
        .or(file_cfg.default_store.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw_def| {
            if !is_valid_static_store_id(raw_def) {
                return Err(format!(
                    "invalid --default-state '{raw_def}': expected [a-z0-9][a-z0-9_-]*"
                ));
            }
            if !stores.iter().any(|s| s.id == raw_def) {
                return Err(format!(
                    "--default-state '{raw_def}' does not match any configured store"
                ));
            }
            Ok(raw_def.to_string())
        })
        .transpose()?;

    if let Some(ref def_id) = default_store {
        if let Some(pos) = stores.iter().position(|s| &s.id == def_id) {
            if pos > 0 {
                let item = stores.remove(pos);
                stores.insert(0, item);
            }
        }
    }

    let mut cors_seen = BTreeSet::new();
    let mut cors_origins = Vec::new();
    for raw in file_cfg.cors_origins.iter().chain(args.cors_origin.iter()) {
        let norm = validate_http_cors_origin(raw)?;
        if cors_seen.insert(norm.clone()) {
            cors_origins.push(norm);
        }
    }
    for st in &stores {
        if !st.same_origin_proxy {
            let origin = extract_http_origin(&st.url)?;
            if cors_seen.insert(origin.clone()) {
                cors_origins.push(origin);
            }
        }
    }

    let mut proxy_seen = BTreeSet::new();
    let mut trusted_proxies = Vec::new();
    for raw in file_cfg.trusted_proxies.iter().chain(args.trusted_proxy.iter()) {
        let norm = validate_trusted_proxy_cidr(raw)?;
        if proxy_seen.insert(norm.clone()) {
            trusted_proxies.push(norm);
        }
    }

    Ok(StaticUiServePlan {
        listen,
        allow_remote,
        ui_dir,
        default_store,
        stores,
        cors_origins,
        allow_any_https_store: file_cfg.allow_any_https_store.unwrap_or(false),
        max_proxy_body_bytes: file_cfg.max_proxy_body_bytes,
        proxy_connect_timeout: file_cfg
            .proxy_connect_timeout_ms
            .map(Duration::from_millis),
        trusted_proxies,
        output_format,
    })
}

#[cfg(all(
    test,
    feature = "pkg-store",
    feature = "pkg-store-http",
    feature = "pkg-postgres-store",
))]
mod tests {
    use super::*;

    #[test]
    fn rejects_embedded_passwords_duplicate_ids_unknown_default_and_unknown_config_fields() {
        // Password in --store URL fails closed and is redacted from Debug and Err.
        let args = UiCliArgs {
            listen: Some("127.0.0.1:0".into()),
            store: vec!["primary=http://alice:pw_secret_99@127.0.0.1:7710".into()],
            ..UiCliArgs::default()
        };
        assert!(!format!("{args:?}").contains("pw_secret_99"));
        let err = resolve_static_ui_plan(&args, OutputFormat::Json, false).unwrap_err();
        assert!(!err.contains("pw_secret_99"), "error leaked secret: {err}");

        // Invalid store ID rejected.
        let bad_id = UiCliArgs {
            listen: Some("127.0.0.1:0".into()),
            store: vec!["BadId=http://127.0.0.1:7710".into()],
            ..UiCliArgs::default()
        };
        assert!(resolve_static_ui_plan(&bad_id, OutputFormat::Text, false).is_err());

        // Duplicate store ID rejected.
        let dup = UiCliArgs {
            listen: Some("127.0.0.1:0".into()),
            store: vec![
                "alpha=http://127.0.0.1:7710".into(),
                "alpha=http://127.0.0.1:7711".into(),
            ],
            ..UiCliArgs::default()
        };
        assert!(resolve_static_ui_plan(&dup, OutputFormat::Text, false)
            .unwrap_err()
            .contains("duplicate store id"));

        // Unknown --default-state rejected.
        let bad_def = UiCliArgs {
            listen: Some("127.0.0.1:0".into()),
            store: vec!["alpha=http://127.0.0.1:7710".into()],
            default_store: Some("beta".into()),
            ..UiCliArgs::default()
        };
        assert!(resolve_static_ui_plan(&bad_def, OutputFormat::Text, false)
            .unwrap_err()
            .contains("does not match"));

        // Non-loopback bind without --allow-remote fails closed.
        let remote = UiCliArgs {
            listen: Some("0.0.0.0:7700".into()),
            ..UiCliArgs::default()
        };
        assert!(resolve_static_ui_plan(&remote, OutputFormat::Text, false)
            .unwrap_err()
            .contains("--allow-remote"));

        // --same-origin-proxy without any configured stores fails closed.
        let empty_proxy = UiCliArgs {
            listen: Some("127.0.0.1:0".into()),
            same_origin_proxy: true,
            ..UiCliArgs::default()
        };
        assert!(resolve_static_ui_plan(&empty_proxy, OutputFormat::Text, false)
            .unwrap_err()
            .contains("--same-origin-proxy"));

        // --ui-config enforces deny_unknown_fields on both TOML and JSON.
        let tmp = tempfile::tempdir().unwrap();
        let bad_toml = tmp.path().join("ui.toml");
        std::fs::write(&bad_toml, "listen = \"127.0.0.1:0\"\nbogus_field = 1\n").unwrap();
        let cfg_toml = UiCliArgs {
            ui_config: Some(bad_toml),
            ..UiCliArgs::default()
        };
        assert!(resolve_static_ui_plan(&cfg_toml, OutputFormat::Text, false).is_err());

        let good_json = tmp.path().join("ui.json");
        std::fs::write(
            &good_json,
            r#"{"listen":"127.0.0.1:0","default_store":"b","same_origin_proxy":true,"cors_origins":["https://app.example.com:443"],"trusted_proxies":["127.0.0.1","10.0.0.0/8"],"stores":[{"id":"a","url":"http://127.0.0.1:7710"},{"id":"b","url":"http://127.0.0.1:7711"}]}"#,
        )
        .unwrap();
        let ok_args = UiCliArgs {
            ui_config: Some(good_json),
            trusted_proxy: vec!["10.0.0.0/8".into(), "::1/128".into()],
            ..UiCliArgs::default()
        };
        let plan = resolve_static_ui_plan(&ok_args, OutputFormat::Jsonl, false).unwrap();
        assert_eq!(plan.default_store.as_deref(), Some("b"));
        assert_eq!(plan.stores[0].id, "b");
        assert!(plan.stores[0].same_origin_proxy);
        assert_eq!(plan.cors_origins, vec!["https://app.example.com".to_string()]);
        assert_eq!(
            plan.trusted_proxies,
            vec!["127.0.0.1/32".to_string(), "10.0.0.0/8".to_string(), "::1/128".to_string()]
        );

        let bad_proxy = UiCliArgs {
            listen: Some("127.0.0.1:0".into()),
            trusted_proxy: vec!["10.0.0.1/99".into()],
            ..UiCliArgs::default()
        };
        assert!(resolve_static_ui_plan(&bad_proxy, OutputFormat::Text, false).is_err());
    }
}

//! Strict, fail-closed configuration for `computer` (`[plugins.computer]`) and
//! `computer_policy` (`[plugins.computer_policy]`), plus confined profile-path
//! resolution.

use crate::imaging::ImageEncoding;
use impromptu_core::config::{opt_trimmed, parse_toml_str};
use impromptu_core::plugin::{GroupConfigEntry, PLUGIN_POLICY_KEYS};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

pub const PLUGIN_NAME: &str = "computer";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const GROUP_COMPUTER: &str = "computer";
pub const GROUP_COMPUTER_POLICY: &str = "computer_policy";

pub const DEFAULT_VIEWPORT_WIDTH: u32 = 1280;
pub const DEFAULT_VIEWPORT_HEIGHT: u32 = 800;
pub const DEFAULT_DEVICE_SCALE_FACTOR: f64 = 1.0;
pub const DEFAULT_MAX_CAPTURE_WIDTH: u32 = 1280;
pub const DEFAULT_MAX_CAPTURE_HEIGHT: u32 = 800;
pub const DEFAULT_MAX_INLINE_IMAGE_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_MAX_SESSIONS: usize = 4;
pub const DEFAULT_IDLE_TTL_SECS: u64 = 600;
pub const DEFAULT_ACTION_TIMEOUT_MS: u64 = 15_000;
pub const DEFAULT_NAVIGATION_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_SETTLE_MS: u64 = 200;
pub const DEFAULT_MAX_SNAPSHOT_NODES: usize = 400;
pub const DEFAULT_MAX_SNAPSHOT_BYTES: usize = 32 * 1024;
pub const DEFAULT_KEEP_LAST_SCREENSHOTS: usize = 3;
pub const DEFAULT_DNS_TIMEOUT_MS: u64 = 3_000;

const MAX_PROFILE_SLUG_LEN: usize = 64;

/// Runtime configuration for the `computer` capability group (`[plugins.computer]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ComputerConfig {
    /// Optional explicit path or executable name for Chromium/Chrome.
    pub browser_bin: Option<String>,
    /// Optional override for the state directory holding confined persistent
    /// profiles under `computer/profiles/<name>/` and downloads.
    pub state_dir: Option<String>,
    /// Launch managed Chromium instances in headless mode (`--headless=new`).
    pub headless: bool,
    /// Pass `--no-sandbox` to managed Chromium (only for restricted containers
    /// lacking Linux user namespaces; disabled by default).
    pub browser_no_sandbox: bool,
    /// Permit non-`list`/`status`/`close` operations when `computer_policy` is
    /// disabled (reserved for swapping in a replacement policy plugin).
    pub allow_without_policy: bool,
    /// Default browser viewport width in CSS/logical pixels.
    pub viewport_width: u32,
    /// Default browser viewport height in CSS/logical pixels.
    pub viewport_height: u32,
    /// Default browser `deviceScaleFactor` (`0.5..=4.0`).
    pub device_scale_factor: f64,
    /// Maximum inline screenshot/zoom output width in pixels.
    pub max_capture_width: u32,
    /// Maximum inline screenshot/zoom output height in pixels.
    pub max_capture_height: u32,
    /// Maximum decoded byte size of a single inline screenshot payload.
    pub max_inline_image_bytes: usize,
    /// Preferred inline raster encoding (`png`, `webp`, or `jpeg`).
    pub image_format: ImageEncoding,
    /// Draw a subtle crosshair/ring cursor marker at the last pointer position.
    pub draw_cursor: bool,
    /// Maximum concurrent open computer-use sessions.
    pub max_sessions: usize,
    /// Idle session TTL in seconds before automatic teardown.
    pub idle_ttl_secs: u64,
    /// Per-action/capture timeout in milliseconds.
    pub action_timeout_ms: u64,
    /// Per-navigation timeout in milliseconds.
    pub navigation_timeout_ms: u64,
    /// Default post-action settle budget in milliseconds.
    pub settle_ms: u64,
    /// Default maximum emitted accessibility-tree nodes per snapshot.
    pub max_snapshot_nodes: usize,
    /// Default maximum UTF-8 bytes of accessibility-tree text per snapshot.
    pub max_snapshot_bytes: usize,
}

impl Default for ComputerConfig {
    fn default() -> Self {
        Self {
            browser_bin: None,
            state_dir: None,
            headless: true,
            browser_no_sandbox: false,
            allow_without_policy: false,
            viewport_width: DEFAULT_VIEWPORT_WIDTH,
            viewport_height: DEFAULT_VIEWPORT_HEIGHT,
            device_scale_factor: DEFAULT_DEVICE_SCALE_FACTOR,
            max_capture_width: DEFAULT_MAX_CAPTURE_WIDTH,
            max_capture_height: DEFAULT_MAX_CAPTURE_HEIGHT,
            max_inline_image_bytes: DEFAULT_MAX_INLINE_IMAGE_BYTES,
            image_format: ImageEncoding::Png,
            draw_cursor: true,
            max_sessions: DEFAULT_MAX_SESSIONS,
            idle_ttl_secs: DEFAULT_IDLE_TTL_SECS,
            action_timeout_ms: DEFAULT_ACTION_TIMEOUT_MS,
            navigation_timeout_ms: DEFAULT_NAVIGATION_TIMEOUT_MS,
            settle_ms: DEFAULT_SETTLE_MS,
            max_snapshot_nodes: DEFAULT_MAX_SNAPSHOT_NODES,
            max_snapshot_bytes: DEFAULT_MAX_SNAPSHOT_BYTES,
        }
    }
}

impl ComputerConfig {
    /// Validates all bounds and normalizes optional string fields fail-closed.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(bin) = &self.browser_bin {
            if bin.trim().is_empty() || bin.chars().any(char::is_control) {
                return Err("computer.browser_bin must be non-empty without control chars".into());
            }
        }
        if let Some(dir) = &self.state_dir {
            if dir.trim().is_empty() || dir.chars().any(char::is_control) {
                return Err("computer.state_dir must be non-empty without control chars".into());
            }
        }
        check_range("computer.viewport_width", self.viewport_width, 320, 4096)?;
        check_range("computer.viewport_height", self.viewport_height, 240, 4096)?;
        if !self.device_scale_factor.is_finite()
            || !(0.5..=4.0).contains(&self.device_scale_factor)
        {
            return Err(format!(
                "computer.device_scale_factor ({}) must be finite in 0.5..=4.0",
                self.device_scale_factor
            ));
        }
        check_range(
            "computer.max_capture_width",
            self.max_capture_width,
            160,
            4096,
        )?;
        check_range(
            "computer.max_capture_height",
            self.max_capture_height,
            120,
            4096,
        )?;
        check_range(
            "computer.max_inline_image_bytes",
            self.max_inline_image_bytes,
            16_384,
            8 * 1024 * 1024,
        )?;
        check_range("computer.max_sessions", self.max_sessions, 1, 16)?;
        check_range("computer.idle_ttl_secs", self.idle_ttl_secs, 1, 86_400)?;
        check_range(
            "computer.action_timeout_ms",
            self.action_timeout_ms,
            200,
            120_000,
        )?;
        check_range(
            "computer.navigation_timeout_ms",
            self.navigation_timeout_ms,
            500,
            180_000,
        )?;
        check_range("computer.settle_ms", self.settle_ms, 0, 5_000)?;
        check_range(
            "computer.max_snapshot_nodes",
            self.max_snapshot_nodes,
            10,
            5_000,
        )?;
        check_range(
            "computer.max_snapshot_bytes",
            self.max_snapshot_bytes,
            1_024,
            262_144,
        )?;
        Ok(())
    }

    /// Resolves the effective state directory from config override or host context.
    pub fn effective_state_dir(&self, host_state_dir: Option<&Path>) -> Option<PathBuf> {
        if let Some(raw) = opt_trimmed(self.state_dir.as_deref()) {
            return Some(PathBuf::from(raw));
        }
        host_state_dir.map(Path::to_path_buf)
    }
}

/// Fail-closed policy configuration for `computer_policy` (`[plugins.computer_policy]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ComputerPolicyConfig {
    /// Explicitly permitted outbound hosts, `host:port`, `[ipv6]:port`, IP
    /// literals, or `*.example.com` wildcard domains. Empty (default) denies
    /// all navigation unless covered by an active `net:<domain>` grant.
    pub allow_hosts: Vec<String>,
    /// Unconditionally blocked outbound hosts/patterns (always wins over
    /// `allow_hosts` and `net:<domain>` grants).
    pub deny_hosts: Vec<String>,
    /// Block loopback, RFC1918, CGNAT, link-local, ULA, multicast, unspecified,
    /// and embedded-IPv4 transition addresses unless explicitly allowlisted.
    pub deny_private_cidrs: bool,
    /// Unconditionally block cloud instance metadata hosts and IPs (e.g.
    /// `169.254.169.254`, `fd00:ec2::254`), even if listed in `allow_hosts`.
    pub deny_metadata: bool,
    /// Permit plaintext `http://` in addition to `https://` (all other schemes
    /// such as `file://`, `javascript:`, `data:`, `chrome://`, `devtools://`
    /// remain unconditionally denied).
    pub allow_http: bool,
    /// Consult active human-issued `request_tool_access(action="net")` grants
    /// in the shared Store `tool_grants` table (read-only).
    pub allow_net_grants: bool,
    /// Permit attaching to an existing external CDP browser endpoint (opt-in;
    /// denied by default).
    pub allow_attach: bool,
    /// Hosts permitted for external CDP endpoint attachment when `allow_attach`
    /// is `true` (defaults strictly to loopback).
    pub allow_attach_hosts: Vec<String>,
    /// Permit unattended browser file downloads (denied by default).
    pub allow_downloads: bool,
    /// Permit interacting with `<input type="file">` / file choosers (denied by default).
    pub allow_file_uploads: bool,
    /// Permit interacting with password/credential/OTP/card inputs (denied by default).
    pub allow_credential_fields: bool,
    /// Permit named persistent browser profiles confined under `state_dir`.
    pub allow_persistent_profiles: bool,
    /// Number of most-recent inline `computer_*` screenshot `Part::InlineData`
    /// frames retained in turn context on `step.start` (default `3`).
    pub keep_last_screenshots: usize,
    /// Timeout in milliseconds for phase-2 DNS resolution during SSRF checks.
    pub dns_timeout_ms: u64,
}

impl Default for ComputerPolicyConfig {
    fn default() -> Self {
        Self {
            allow_hosts: Vec::new(),
            deny_hosts: Vec::new(),
            deny_private_cidrs: true,
            deny_metadata: true,
            allow_http: true,
            allow_net_grants: true,
            allow_attach: false,
            allow_attach_hosts: vec![
                "127.0.0.1".to_string(),
                "::1".to_string(),
                "localhost".to_string(),
            ],
            allow_downloads: false,
            allow_file_uploads: false,
            allow_credential_fields: false,
            allow_persistent_profiles: true,
            keep_last_screenshots: DEFAULT_KEEP_LAST_SCREENSHOTS,
            dns_timeout_ms: DEFAULT_DNS_TIMEOUT_MS,
        }
    }
}

impl ComputerPolicyConfig {
    /// Validates all policy bounds and host-pattern entries fail-closed.
    pub fn validate(&self) -> Result<(), String> {
        validate_host_list("computer_policy.allow_hosts", &self.allow_hosts)?;
        validate_host_list("computer_policy.deny_hosts", &self.deny_hosts)?;
        validate_host_list(
            "computer_policy.allow_attach_hosts",
            &self.allow_attach_hosts,
        )?;
        check_range(
            "computer_policy.keep_last_screenshots",
            self.keep_last_screenshots,
            0,
            20,
        )?;
        check_range(
            "computer_policy.dns_timeout_ms",
            self.dns_timeout_ms,
            100,
            30_000,
        )?;
        Ok(())
    }
}

/// Inputs used to resolve `computer` and `computer_policy` config from optional
/// `config.toml`, `plugin/hello` / `config/reload` payloads, and `group_configs`.
pub struct ConfigResolveInput<'a> {
    pub cfg_path: Option<&'a Path>,
    pub host_state_dir: Option<&'a Path>,
    pub plugin_config: &'a Value,
    pub group_configs: &'a BTreeMap<String, GroupConfigEntry>,
}

/// Resolved runtime state for both groups in `plugins/computer`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedConfig {
    pub computer_enabled: bool,
    pub policy_enabled: bool,
    pub computer: ComputerConfig,
    pub policy: ComputerPolicyConfig,
    pub state_dir: Option<PathBuf>,
}

/// Resolves and strictly validates both `computer` and `computer_policy`
/// configurations (never silently swallowing malformed JSON/TOML or unknown keys).
pub fn resolve_config(input: ConfigResolveInput<'_>) -> Result<ResolvedConfig, String> {
    let mut comp_map = Map::new();
    let mut pol_map = Map::new();

    if let Some(path) = input.cfg_path {
        if path.is_file() {
            let raw = std::fs::read_to_string(path)
                .map_err(|e| format!("read config '{}': {e}", path.display()))?;
            if !raw.trim().is_empty() {
                let doc: Value = parse_toml_str(&raw)
                    .map_err(|e| format!("parse config '{}': {e}", path.display()))?;
                if let Some(plugins) = doc.get("plugins").and_then(Value::as_object) {
                    if let Some(sec) = plugins.get(GROUP_COMPUTER) {
                        merge_config_object(&mut comp_map, sec, "plugins.computer")?;
                    }
                    if let Some(sec) = plugins.get(GROUP_COMPUTER_POLICY) {
                        merge_config_object(&mut pol_map, sec, "plugins.computer_policy")?;
                    }
                }
            }
        }
    }

    merge_config_object(&mut comp_map, input.plugin_config, "plugins.computer")?;
    if let Some(entry) = input.group_configs.get(GROUP_COMPUTER) {
        merge_config_object(&mut comp_map, &entry.config, "plugins.computer")?;
    }
    if let Some(entry) = input.group_configs.get(GROUP_COMPUTER_POLICY) {
        merge_config_object(&mut pol_map, &entry.config, "plugins.computer_policy")?;
    }

    let computer: ComputerConfig = serde_json::from_value(Value::Object(comp_map))
        .map_err(|e| format!("invalid plugins.computer config: {e}"))?;
    computer.validate()?;

    let policy: ComputerPolicyConfig = serde_json::from_value(Value::Object(pol_map))
        .map_err(|e| format!("invalid plugins.computer_policy config: {e}"))?;
    policy.validate()?;

    // When `group_configs` is supplied by the host, honor explicit toggles.
    // `computer` defaults to disabled (opt-in) when absent from a non-empty
    // `group_configs` map, and enabled only when explicitly requested (or when
    // a caller launches the standalone OOP plugin directly with no group map).
    let computer_enabled = match input.group_configs.get(GROUP_COMPUTER) {
        Some(entry) => entry.enabled,
        None => input.group_configs.is_empty(),
    };
    // `computer_policy` defaults to enabled (fail-closed) whenever `computer`
    // is active unless the operator explicitly sets `computer_policy.enabled = false`.
    let policy_enabled = match input.group_configs.get(GROUP_COMPUTER_POLICY) {
        Some(entry) => entry.enabled,
        None => true,
    };

    let state_dir = computer.effective_state_dir(input.host_state_dir);
    Ok(ResolvedConfig {
        computer_enabled,
        policy_enabled,
        computer,
        policy,
        state_dir,
    })
}

/// Validates a named persistent browser profile slug (`^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$`).
pub fn validate_profile_name(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw {
        return Err("profile name must be non-empty without leading/trailing whitespace".into());
    }
    if trimmed.len() > MAX_PROFILE_SLUG_LEN {
        return Err(format!(
            "profile name exceeds max length {MAX_PROFILE_SLUG_LEN}"
        ));
    }
    let mut bytes = trimmed.bytes();
    let Some(first) = bytes.next() else {
        return Err("profile name must not be empty".into());
    };
    if !first.is_ascii_alphanumeric() {
        return Err("profile name must start with an ASCII letter or digit".into());
    }
    if !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
        return Err(
            "profile name may only contain ASCII letters, digits, '_', and '-' (no path separators or dots)"
                .into(),
        );
    }
    Ok(trimmed)
}

/// Resolves and creates a `0700`-confined persistent profile directory under
/// `<state_dir>/computer/profiles/<slug>`, rejecting symlinks and traversal.
pub fn resolve_confined_profile_dir(state_dir: &Path, profile_name: &str) -> Result<PathBuf, String> {
    let slug = validate_profile_name(profile_name)?;
    let root = state_dir.join("computer").join("profiles");
    create_dir_0700(&root)?;
    let canon_root = root
        .canonicalize()
        .map_err(|e| format!("canonicalize profiles root '{}': {e}", root.display()))?;
    let candidate = canon_root.join(slug);
    if let Ok(meta) = std::fs::symlink_metadata(&candidate) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing symlinked persistent profile directory '{slug}'"
            ));
        }
        if !meta.is_dir() {
            return Err(format!(
                "persistent profile path '{slug}' exists and is not a directory"
            ));
        }
    } else {
        create_dir_0700(&candidate)?;
    }
    set_mode_0700(&candidate)?;
    let canon_profile = candidate
        .canonicalize()
        .map_err(|e| format!("canonicalize profile '{slug}': {e}"))?;
    let rel = canon_profile
        .strip_prefix(&canon_root)
        .map_err(|_| format!("profile '{slug}' escapes confined profiles root"))?;
    let mut comps = rel.components();
    if !matches!(comps.next(), Some(Component::Normal(_))) || comps.next().is_some() {
        return Err(format!("profile '{slug}' escapes confined profiles root"));
    }
    Ok(canon_profile)
}

/// Creates a directory tree and tightens the leaf directory mode to `0700` on Unix.
pub fn create_dir_0700(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|e| format!("create directory '{}': {e}", path.display()))?;
    set_mode_0700(path)
}

/// Applies `0700` permissions on Unix (no-op on non-Unix platforms).
pub fn set_mode_0700(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod 0700 '{}': {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn merge_config_object(dst: &mut Map<String, Value>, src: &Value, label: &str) -> Result<(), String> {
    if src.is_null() {
        return Ok(());
    }
    let obj = src
        .as_object()
        .ok_or_else(|| format!("{label} config must be a JSON/TOML object"))?;
    for (k, v) in obj {
        if PLUGIN_POLICY_KEYS.contains(&k.as_str()) {
            continue;
        }
        dst.insert(k.clone(), v.clone());
    }
    Ok(())
}

fn validate_host_list(field: &str, entries: &[String]) -> Result<(), String> {
    for raw in entries {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(format!("{field} must not contain empty entries"));
        }
        if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(format!(
                "{field} entry '{trimmed}' must not contain whitespace or control chars"
            ));
        }
        if trimmed == "*" {
            return Err(format!(
                "{field} does not accept bare wildcard '*'; list explicit hosts or '*.example.com'"
            ));
        }
        if trimmed.contains("://") || trimmed.contains(['/', '\\', '@', '?', '#']) {
            return Err(format!(
                "{field} entry '{trimmed}' must be a host, host:port, or '*.suffix' (not a URL)"
            ));
        }
        let host_part = if let Some(rest) = trimmed.strip_prefix('[') {
            let Some((inside, after)) = rest.split_once(']') else {
                return Err(format!("{field} entry '{trimmed}' has unclosed '['"));
            };
            if inside.parse::<std::net::Ipv6Addr>().is_err() {
                return Err(format!(
                    "{field} entry '{trimmed}' must contain a valid IPv6 literal inside brackets"
                ));
            }
            if !after.is_empty() {
                let port_str = after.strip_prefix(':').ok_or_else(|| {
                    format!("{field} entry '{trimmed}' has unexpected trailing text after ']'")
                })?;
                let port: u16 = port_str
                    .parse()
                    .map_err(|_| format!("{field} entry '{trimmed}' has invalid port"))?;
                if port == 0 {
                    return Err(format!("{field} entry '{trimmed}' port must be >= 1"));
                }
            }
            inside
        } else if trimmed.contains(['[', ']']) {
            return Err(format!("{field} entry '{trimmed}' has stray bracket"));
        } else if trimmed.matches(':').count() == 1 {
            let (h, p) = trimmed.rsplit_once(':').ok_or_else(|| {
                format!("{field} entry '{trimmed}' has invalid host:port syntax")
            })?;
            if h.is_empty() {
                return Err(format!("{field} entry '{trimmed}' is missing a host"));
            }
            let port: u16 = p
                .parse()
                .map_err(|_| format!("{field} entry '{trimmed}' has invalid port"))?;
            if port == 0 {
                return Err(format!("{field} entry '{trimmed}' port must be >= 1"));
            }
            h
        } else if trimmed.matches(':').count() >= 2 {
            if trimmed.parse::<std::net::Ipv6Addr>().is_err() {
                return Err(format!(
                    "{field} entry '{trimmed}' is not a valid IPv6 literal"
                ));
            }
            trimmed
        } else {
            trimmed
        };
        if let Some(rest) = host_part.strip_prefix("*.") {
            if rest.contains('*') || rest.split('.').filter(|s| !s.is_empty()).count() < 2 {
                return Err(format!(
                    "{field} wildcard '{trimmed}' must have at least two domain labels (e.g. '*.example.com')"
                ));
            }
        } else if host_part.contains('*') {
            return Err(format!(
                "{field} entry '{trimmed}' has invalid wildcard placement"
            ));
        }
    }
    Ok(())
}

fn check_range<T: Ord + std::fmt::Display>(
    field: &str,
    val: T,
    min: T,
    max: T,
) -> Result<(), String> {
    if val < min || val > max {
        return Err(format!("{field} ({val}) must be in {min}..={max}"));
    }
    Ok(())
}

//! Live, TTL-cached, provider-native quota collectors for available OSS providers
//! (`claude`, `codex`, `gemini`, `grok`, `agy`, `opencode`, `muse`, and custom `acp`).
//!
//! Each collector emits a canonical [`CatalogDelta`] containing a [`QuotaProfile`] with:
//! - standard compositional [`QuotaConstraint`]s (for routing, cooldowns, and snapshots), and
//! - `meta["provider_quota"]` matching the vendor-neutral `ProviderQuotaReport` v1 schema
//!   (`impromptu_models::wire::quota_contract`), preserving each provider's exact native
//!   buckets, windows, polarity (`% used` vs `% left` vs `% remaining`), units, and reset times.
//!
//! Zero fabricated data: when an available provider exposes no standalone quota API, or is
//! offline/rate-limited/unauthenticated, it emits an honest status (retaining last-known
//! buckets and `as_of_ms` separately from `checked_at_ms` on transient failures).

use crate::auto_update::parse_rfc3339_unix_secs;
use crate::command_handlers::PluginCommandRuntime;
use crate::local_io::plugin_fs::discover_config_root_and_builtin_plugins_tolerant;
use crate::plugin_setup::{
    append_builtin_setup_entries, is_blocked_probe_ip, parse_and_validate_probe_url,
    plugin_setup_node_id, PluginSetupReport,
};
use crate::secrets::{find_on_path, is_executable_file, SecretStore};
use impromptu_core::agent::models_wire::{
    canonical_quota_bucket_key, snapshots_from_profile, CatalogDelta, QuotaConstraint,
    QuotaPoolKind, QuotaProfile, RateAxisLimit, RateLimitSource, SharingScope, UnmeteredReason,
};
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::validate::{is_shell_wrapper_cmd, is_strict_https_url};
use impromptu_core::plugin::{PluginSpec, SetupSecretDecl};
use impromptu_core::redact::{
    is_sensitive_key_name, redact_exact_literals, redact_secrets, should_scrub_env_var,
    MIN_LITERAL_SECRET_LEN,
};
use impromptu_core::state::{StoreBackend, StoreBackendExt};
use impromptu_core::BoxFut;
use reqwest::dns::{Addrs as DnsAddrs, Name as DnsName, Resolve as DnsResolve, Resolving};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Key inside `QuotaProfile.meta` carrying the `ProviderQuotaReport` v1 JSON payload.
pub const PROVIDER_QUOTA_META_KEY: &str = "provider_quota";
/// Schema version for `QuotaProfile.meta["provider_quota"]`.
pub const PROVIDER_QUOTA_SCHEMA_VERSION: u32 = 1;
/// Default in-memory per-provider probe TTL (2 minutes).
pub const DEFAULT_QUOTA_CACHE_TTL_MS: i64 = 120_000;
/// Default `stale_after_ms` on collected provider profiles (10 minutes; 2x the 5-minute poll).
pub const DEFAULT_PROVIDER_QUOTA_STALE_AFTER_MS: i64 = 600_000;
/// Surface segment used in `canonical_quota_bucket_key(provider_id, "provider", "quota")`.
pub const PROVIDER_QUOTA_SURFACE: &str = "provider";
/// Bucket ID segment used in `canonical_quota_bucket_key(provider_id, "provider", "quota")`.
pub const PROVIDER_QUOTA_BUCKET_ID: &str = "quota";

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const FIVE_HOURS_MS: i64 = 5 * HOUR_MS;
const DAY_MS: i64 = 24 * HOUR_MS;
const SEVEN_DAYS_MS: i64 = 7 * DAY_MS;
const THIRTY_DAYS_MS: i64 = 30 * DAY_MS;

const MAX_CRED_FILE_BYTES: u64 = 256 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 512 * 1024;
const MAX_CMD_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_RPC_LINE_BYTES: usize = 512 * 1024;
const MAX_RPC_FRAMES: usize = 256;

const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const HTTP_PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const CMD_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const CODEX_RPC_TIMEOUT: Duration = Duration::from_secs(8);
const ACP_PROBE_TIMEOUT: Duration = Duration::from_secs(12);
const ACP_COMMANDS_WAIT: Duration = Duration::from_millis(1_500);

const CLAUDE_OAUTH_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CLAUDE_MODELS_PROBE_URL: &str = "https://api.anthropic.com/v1/models?limit=1";
const CLAUDE_KEYCHAIN_SERVICE: &str = "Claude Code-credentials";
const CODEX_WHAM_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const OPENAI_MODELS_PROBE_URL: &str = "https://api.openai.com/v1/models";
const GEMINI_MODELS_PROBE_URL: &str =
    "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1";
const GROK_MODELS_PROBE_URL: &str = "https://api.x.ai/v1/models";

const OSS_PROVIDER_IDS: &[&str] = &[
    "claude", "codex", "gemini", "grok", "agy", "opencode", "muse", "acp",
];

const FORBIDDEN_CHILD_ENV_KEYS: &[&str] = &[
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "BASH_ENV",
    "ENV",
    "PROMPT_COMMAND",
    "NODE_OPTIONS",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "RUBYOPT",
    "PERL5OPT",
    "IFS",
    "CDPATH",
];

/// Probe status mirrored onto `ProviderQuotaReport.status` v1.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaReportStatus {
    #[default]
    Ok,
    Unsupported,
    Unavailable,
    RateLimited,
    AuthRequired,
    Error,
}

/// Native quoting kind mirrored onto `ProviderQuotaBucket.kind` v1.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaBucketKind {
    PercentUsed,
    PercentRemaining,
    RateLimit,
    Credits,
    Units,
    Unmetered,
    #[default]
    Info,
}

/// Single native quota row mirrored onto `ProviderQuotaBucket` v1.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NativeQuotaBucket {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_ms: Option<i64>,
    pub kind: QuotaBucketKind,
    pub quoted_value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quoted_detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_fraction: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meter_fraction: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_label: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_local_usage: bool,
}

/// Provider-native snapshot mirrored onto `ProviderQuotaReport` v1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeQuotaReport {
    pub schema_version: u32,
    pub provider_id: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    pub status: QuotaReportStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of_ms: Option<i64>,
    pub checked_at_ms: i64,
    pub buckets: Vec<NativeQuotaBucket>,
}

/// Parsed native quota payload paired with canonical [`QuotaConstraint`]s.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedProviderQuota {
    pub status: QuotaReportStatus,
    pub status_message: Option<String>,
    pub plan_label: Option<String>,
    pub buckets: Vec<NativeQuotaBucket>,
    pub constraints: Vec<QuotaConstraint>,
}

/// Plaintext-free availability hint combining boolean auth status from `plugin_setup:<id>` Store
/// nodes with executable paths and custom ACP commands sourced **strictly** from host-local
/// [`PluginSpec`] configuration (never from Store nodes).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderSetupHint {
    pub cli_authenticated: bool,
    pub api_configured: bool,
    /// `true` when `cli_authenticated` / `api_configured` came from an evaluated setup report
    /// (distinguishes explicit `false` from a hint carrying only a host-local binary override).
    pub auth_status_known: bool,
    pub binary_path: Option<PathBuf>,
    pub custom_command: Option<String>,
    pub custom_args: Vec<String>,
    pub custom_env: BTreeMap<String, String>,
}

fn lookup_spec_config_value<'a>(spec: &'a PluginSpec, key: &str) -> Option<&'a Value> {
    spec.config
        .get(key)
        .or_else(|| {
            spec.group_configs
                .get(&spec.name)
                .and_then(|g| g.config.get(key))
        })
        .or_else(|| {
            spec.group_configs
                .values()
                .find_map(|g| g.config.get(key))
        })
}

fn lookup_spec_config_string<'a>(spec: &'a PluginSpec, key: &str) -> Option<&'a str> {
    lookup_spec_config_value(spec, key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Collects [`PluginSpec`]s strictly from host-local sources (`plugins_override`, `plugin_host`,
/// local config/plugin roots, and built-in manifests). Intentionally ignores Store `plugins` rows
/// and `plugin_setup:*` nodes so non-owner Store writers cannot steer host subprocess execution.
fn collect_host_plugin_specs(runtime: &PluginCommandRuntime) -> BTreeMap<String, (PluginSpec, bool)> {
    if let Some(ref ov) = runtime.plugins_override {
        return ov
            .iter()
            .cloned()
            .map(|(spec, enabled)| (spec.name.clone(), (spec, enabled)))
            .collect();
    }
    let cfg_p = runtime.config_path.as_deref().filter(|p| p.is_file());
    let user_cfg_p = runtime.user_config_path.as_deref().filter(|p| p.is_file());
    let mut by_name: BTreeMap<String, (PluginSpec, bool)> = BTreeMap::new();
    if let Some(ref host) = runtime.plugin_host {
        for (spec, enabled) in host.setup_entries() {
            by_name.insert(spec.name.clone(), (spec, enabled));
        }
    }
    if !runtime.plugin_roots.is_empty()
        || !runtime.builtin_plugin_roots.is_empty()
        || cfg_p.is_some()
    {
        let report = discover_config_root_and_builtin_plugins_tolerant(
            cfg_p,
            &runtime.plugin_roots,
            &runtime.builtin_plugin_roots,
        );
        for (spec, enabled, _) in report.plugins {
            by_name.entry(spec.name.clone()).or_insert((spec, enabled));
        }
    }
    let mut entries: Vec<(PluginSpec, bool)> = by_name.into_values().collect();
    let removed = BTreeSet::new();
    append_builtin_setup_entries(
        &mut entries,
        &runtime.builtin_plugin_roots,
        cfg_p,
        user_cfg_p,
        &removed,
    );
    entries
        .into_iter()
        .map(|(spec, enabled)| (spec.name.clone(), (spec, enabled)))
        .collect()
}

/// Loads [`ProviderSetupHint`]s for built-in OSS providers.
///
/// Trust boundary: `plugin_setup:<id>` Store nodes are projected UI records writable by non-owner
/// Store actors, so only boolean `cli_authenticated` / `api_configured` flags are read from
/// `store`. Executable overrides (`binary_path`) and unredacted Generic ACP
/// `custom_command` / `custom_args` / `custom_env` are sourced strictly from host-local
/// [`PluginCommandRuntime`] configuration (never from `store`).
/// Call from a blocking context (never blocks inside an async task).
pub fn load_setup_hints_from_host(
    runtime: &PluginCommandRuntime,
    store: &dyn StoreBackend,
) -> BTreeMap<String, ProviderSetupHint> {
    let host_specs = collect_host_plugin_specs(runtime);
    let mut out = BTreeMap::new();
    for &id in OSS_PROVIDER_IDS {
        let mut hint = ProviderSetupHint::default();
        if let Ok(Some(node)) = store.node_get(&plugin_setup_node_id(id)) {
            if !node.deleted {
                if let Ok(report) = serde_json::from_value::<PluginSetupReport>(node.body) {
                    hint.cli_authenticated = report.cli_access.authenticated;
                    hint.api_configured = report.api_access.configured;
                    hint.auth_status_known = true;
                }
            }
        }
        if let Some((spec, enabled)) = host_specs.get(id) {
            hint.binary_path = spec.setup.as_ref().and_then(|setup| {
                setup
                    .requires_binaries
                    .iter()
                    .filter_map(|decl| decl.config_key.as_deref())
                    .filter_map(|key| lookup_spec_config_string(spec, key))
                    .find(|raw| is_valid_acp_command(raw, &[]))
                    .map(PathBuf::from)
            });
            if id == "acp" && *enabled {
                hint.custom_command =
                    lookup_spec_config_string(spec, "command").map(str::to_string);
                if let Some(arr) = lookup_spec_config_value(spec, "args").and_then(Value::as_array)
                {
                    // Preserve raw string args (including any NUL) so `is_valid_acp_command`
                    // rejects the entire command rather than silently executing a mutated argv.
                    hint.custom_args = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                }
                if let Some(map) =
                    lookup_spec_config_value(spec, "child_env").and_then(Value::as_object)
                {
                    for (k, v) in map {
                        if let Some(s) = v.as_str() {
                            if is_allowed_extra_child_env(k, s) {
                                hint.custom_env.insert(k.clone(), s.to_string());
                            }
                        }
                    }
                }
            }
        }
        if hint.auth_status_known || hint.binary_path.is_some() || hint.custom_command.is_some() {
            out.insert(id.to_string(), hint);
        }
    }
    out
}

/// HTTP method supported by [`QuotaProbeIo::http`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaHttpMethod {
    Get,
    Post,
}

/// Outbound HTTPS probe request (headers are held in `Zeroizing` and never logged).
pub struct QuotaHttpRequest {
    pub method: QuotaHttpMethod,
    pub url: String,
    pub headers: Vec<(String, Zeroizing<String>)>,
    pub body: Option<String>,
    pub timeout: Duration,
}

/// Bounded HTTP response from [`QuotaProbeIo::http`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuotaHttpResponse {
    pub status: u16,
    /// Lowercased header names mapped to values.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// Bounded command output from [`QuotaProbeIo::run_cmd`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuotaCmdOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Request to probe an ACP v1 stdio server for quota.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpProbeRequest {
    pub exe: PathBuf,
    pub args: Vec<String>,
    pub extra_env: BTreeMap<String, String>,
    /// When `true` and `quota/status` is absent, opens an ephemeral session and sends `/usage`
    /// strictly if `available_commands_update` advertises `"usage"` (zero model turns).
    pub allow_usage_slash: bool,
    pub timeout: Duration,
}

/// Outcome of probing an ACP v1 stdio server.
#[derive(Debug, Clone, PartialEq)]
pub enum AcpProbeOutput {
    QuotaStatus(Value),
    UsageReport(String),
    Unsupported,
}

/// Injectable I/O boundary for deterministic offline testing of [`ProviderQuotaCollector`].
pub trait QuotaProbeIo: Send + Sync {
    fn home_dir(&self) -> Option<PathBuf>;
    fn env_var(&self, key: &str) -> Option<String>;
    fn find_binary(&self, name: &str) -> Option<PathBuf>;
    fn is_executable(&self, path: &Path) -> bool;
    fn read_file_bounded(&self, path: &Path, max_bytes: u64) -> Option<Zeroizing<String>>;
    fn resolve_api_key(&self, plugin: &str, key: &str) -> Option<Zeroizing<String>>;
    fn read_keychain_secret(&self, service: &str) -> BoxFut<Option<Zeroizing<String>>>;
    fn http(&self, req: QuotaHttpRequest) -> BoxFut<Result<QuotaHttpResponse, String>>;
    fn run_cmd(
        &self,
        exe: PathBuf,
        args: Vec<String>,
        timeout: Duration,
    ) -> BoxFut<Result<QuotaCmdOutput, String>>;
    fn probe_codex_app_server(
        &self,
        exe: PathBuf,
        timeout: Duration,
    ) -> BoxFut<Result<Value, String>>;
    fn probe_acp(&self, req: AcpProbeRequest) -> BoxFut<Result<AcpProbeOutput, String>>;
}

struct PinnedDnsResolver {
    host: String,
    addrs: Vec<SocketAddr>,
}

impl DnsResolve for PinnedDnsResolver {
    fn resolve(&self, name: DnsName) -> Resolving {
        let candidate = name.as_str().trim_end_matches('.').to_ascii_lowercase();
        let matched = candidate == self.host;
        let addrs = self.addrs.clone();
        Box::pin(async move {
            if matched {
                let iter: DnsAddrs = Box::new(addrs.into_iter());
                Ok(iter)
            } else {
                Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "unpinned DNS lookup blocked",
                )) as Box<dyn std::error::Error + Send + Sync>)
            }
        })
    }
}

/// Production [`QuotaProbeIo`] backed by SSRF-pinned `reqwest`, [`SecretStore`], and bounded
/// `kill_on_drop` subprocesses.
pub struct HostQuotaProbeIo {
    secret_store: Arc<SecretStore>,
}

impl Default for HostQuotaProbeIo {
    fn default() -> Self {
        Self {
            secret_store: Arc::new(SecretStore::default_host()),
        }
    }
}

impl HostQuotaProbeIo {
    pub fn with_secret_store(secret_store: Arc<SecretStore>) -> Self {
        Self { secret_store }
    }
}

// Mirrors `plugin_setup/providers.rs` env & command guards without touching `plugin_setup/**`.
fn is_valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_forbidden_child_env(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    FORBIDDEN_CHILD_ENV_KEYS.contains(&upper.as_str())
        || upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
}

fn is_allowed_extra_child_env(key: &str, value: &str) -> bool {
    is_valid_env_name(key)
        && !is_forbidden_child_env(key)
        && !key.eq_ignore_ascii_case("PATH")
        && !is_sensitive_key_name(key)
        && !should_scrub_env_var(key, &[])
        && !value.contains('\0')
}

fn is_valid_binary_override(raw: &str) -> bool {
    !raw.is_empty()
        && !raw.starts_with('-')
        && !raw.bytes().any(|b| b < 0x20 || b == 0x7f)
        && !is_shell_wrapper_cmd(&[raw.to_string()])
}

fn is_valid_acp_command(cmd: &str, args: &[String]) -> bool {
    let trimmed = cmd.trim();
    if !is_valid_binary_override(trimmed) || args.iter().any(|a| a.contains('\0')) {
        return false;
    }
    // Reject `env` and `busybox` unconditionally (even without args) so `env -S`,
    // `env LD_PRELOAD=...`, and `busybox sh` cannot bypass shell/loader guards.
    let lower = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".cmd"))
        .unwrap_or(&lower);
    if matches!(stem, "env" | "busybox") {
        return false;
    }
    if !args.is_empty() {
        let mut argv = Vec::with_capacity(1 + args.len());
        argv.push(trimmed.to_string());
        argv.extend(args.iter().cloned());
        if is_shell_wrapper_cmd(&argv) {
            return false;
        }
    }
    true
}

fn build_scrubbed_command(
    exe: &Path,
    args: &[String],
    extra_env: &BTreeMap<String, String>,
) -> Result<Command, String> {
    if exe.as_os_str().is_empty() || exe.as_os_str().as_encoded_bytes().contains(&0) {
        return Err("probe executable path is empty or contains NUL bytes".into());
    }
    if args.iter().any(|a| a.contains('\0')) {
        return Err("probe command argument contains NUL bytes".into());
    }
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in std::env::vars_os() {
        let Some(ks) = k.to_str() else {
            continue;
        };
        if !is_valid_env_name(ks)
            || is_forbidden_child_env(ks)
            || should_scrub_env_var(ks, &[])
            || v.as_encoded_bytes().contains(&0)
        {
            continue;
        }
        cmd.env(k, v);
    }
    for (k, v) in extra_env {
        if is_allowed_extra_child_env(k, v) {
            cmd.env(k, v);
        }
    }
    Ok(cmd)
}

async fn read_bounded_stream<R: tokio::io::AsyncRead + Unpin>(
    reader: R,
    max_bytes: usize,
) -> String {
    let mut buf = Vec::new();
    let _ = reader.take(max_bytes as u64).read_to_end(&mut buf).await;
    String::from_utf8_lossy(&buf).into_owned()
}

async fn run_cmd_bounded(
    exe: PathBuf,
    args: Vec<String>,
    timeout: Duration,
) -> Result<QuotaCmdOutput, String> {
    let mut cmd = build_scrubbed_command(&exe, &args, &BTreeMap::new())?;
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch {}: {e}", exe.display()))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let fut = async {
        let out_fut = async {
            match stdout {
                Some(r) => read_bounded_stream(r, MAX_CMD_OUTPUT_BYTES).await,
                None => String::new(),
            }
        };
        let err_fut = async {
            match stderr {
                Some(r) => read_bounded_stream(r, MAX_CMD_OUTPUT_BYTES).await,
                None => String::new(),
            }
        };
        let (status, out, err) = tokio::join!(child.wait(), out_fut, err_fut);
        let status = status.map_err(|e| format!("wait failed: {e}"))?;
        Ok::<_, String>(QuotaCmdOutput {
            exit_code: status.code().unwrap_or(-1),
            stdout: out,
            stderr: err,
        })
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(res) => res,
        Err(_) => {
            let _ = child.kill().await;
            Err("command timed out".into())
        }
    }
}

async fn read_rpc_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Value>, String> {
    let mut buf = Vec::new();
    let n = reader
        .take((MAX_RPC_LINE_BYTES + 1) as u64)
        .read_until(b'\n', &mut buf)
        .await
        .map_err(|e| format!("RPC read failed: {e}"))?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > MAX_RPC_LINE_BYTES {
        return Err("RPC frame exceeded size limit".into());
    }
    let line = String::from_utf8_lossy(&buf);
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(Some(Value::Null));
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(v) => Ok(Some(v)),
        Err(_) => Ok(Some(Value::Null)),
    }
}

async fn write_rpc_frame<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &Value,
) -> Result<(), String> {
    let mut raw = serde_json::to_vec(msg).map_err(|e| format!("RPC encode failed: {e}"))?;
    raw.push(b'\n');
    writer
        .write_all(&raw)
        .await
        .map_err(|e| format!("RPC write failed: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("RPC flush failed: {e}"))
}

async fn wait_rpc_response<R, F>(
    reader: &mut R,
    want_id: u64,
    mut on_notification: F,
) -> Result<Result<Value, (i64, String)>, String>
where
    R: tokio::io::AsyncBufRead + Unpin,
    F: FnMut(&str, &Value),
{
    for _ in 0..MAX_RPC_FRAMES {
        let Some(frame) = read_rpc_line(reader).await? else {
            return Err("RPC peer closed stdout before replying".into());
        };
        let Some(obj) = frame.as_object() else {
            continue;
        };
        if let Some(id) = obj.get("id").and_then(Value::as_u64) {
            if id == want_id && !obj.contains_key("method") {
                if let Some(err) = obj.get("error").and_then(Value::as_object) {
                    let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
                    let msg = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("RPC error")
                        .to_string();
                    return Ok(Err((code, msg)));
                }
                return Ok(Ok(obj.get("result").cloned().unwrap_or(Value::Null)));
            }
        }
        if let Some(method) = obj.get("method").and_then(Value::as_str) {
            let params = obj.get("params").unwrap_or(&Value::Null);
            on_notification(method, params);
        }
    }
    Err("RPC peer exceeded frame limit".into())
}

fn check_available_commands_for_usage(params: &Value) -> Option<bool> {
    let update = params.get("update")?.as_object()?;
    let kind = update
        .get("sessionUpdate")
        .or_else(|| update.get("session_update"))
        .and_then(Value::as_str)?;
    if kind != "available_commands_update" {
        return None;
    }
    let cmds = update
        .get("availableCommands")
        .or_else(|| update.get("available_commands"))
        .and_then(Value::as_array)?;
    Some(cmds.iter().any(|c| {
        c.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.trim().eq_ignore_ascii_case("usage"))
    }))
}

fn extract_agent_message_chunk(params: &Value) -> Option<&str> {
    let update = params.get("update")?.as_object()?;
    let kind = update
        .get("sessionUpdate")
        .or_else(|| update.get("session_update"))
        .and_then(Value::as_str)?;
    if kind != "agent_message_chunk" {
        return None;
    }
    let content = update.get("content")?.as_object()?;
    if content.get("type").and_then(Value::as_str) != Some("text") {
        return None;
    }
    content.get("text").and_then(Value::as_str)
}

async fn run_codex_app_server_probe(exe: PathBuf, timeout: Duration) -> Result<Value, String> {
    let args = vec!["app-server".to_string()];
    let mut cmd = build_scrubbed_command(&exe, &args, &BTreeMap::new())?;
    cmd.stdin(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch codex app-server: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("missing codex stdin")?;
    let stdout = child.stdout.take().ok_or("missing codex stdout")?;
    let mut reader = BufReader::new(stdout);
    let fut = async {
        write_rpc_frame(
            &mut stdin,
            &json!({
                "id": 1,
                "method": "initialize",
                "params": {
                    "clientInfo": { "name": "impromptu", "version": "0.1.0" },
                    "capabilities": { "experimentalApi": true }
                }
            }),
        )
        .await?;
        wait_rpc_response(&mut reader, 1, |_, _| {})
            .await?
            .map_err(|(_, m)| format!("codex initialize failed: {m}"))?;
        write_rpc_frame(&mut stdin, &json!({ "method": "initialized", "params": {} })).await?;
        write_rpc_frame(
            &mut stdin,
            &json!({ "id": 2, "method": "account/rateLimits/read", "params": {} }),
        )
        .await?;
        wait_rpc_response(&mut reader, 2, |_, _| {})
            .await?
            .map_err(|(_, m)| format!("account/rateLimits/read failed: {m}"))
    };
    let res = match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => Err("codex app-server quota probe timed out".into()),
    };
    drop(stdin);
    let _ = child.kill().await;
    res
}

/// Runs a bounded ACP v1 stdio quota probe (`quota/status`, plus optional advertised `/usage`).
pub async fn run_acp_quota_probe(req: AcpProbeRequest) -> Result<AcpProbeOutput, String> {
    let mut env = req.extra_env.clone();
    // Force UTC so CLI-formatted reset timestamps parse cleanly into exact epoch milliseconds.
    env.insert("TZ".to_string(), "UTC".to_string());
    let mut cmd = build_scrubbed_command(&req.exe, &req.args, &env)?;
    cmd.stdin(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch ACP CLI {}: {e}", req.exe.display()))?;
    let mut stdin = child.stdin.take().ok_or("missing ACP stdin")?;
    let stdout = child.stdout.take().ok_or("missing ACP stdout")?;
    let mut reader = BufReader::new(stdout);

    let fut = async {
        write_rpc_frame(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": 1,
                    "clientInfo": { "name": "impromptu", "version": "0.1.0" },
                    "clientCapabilities": {}
                }
            }),
        )
        .await?;
        let mut pushed_quota: Option<Value> = None;
        let init_res = wait_rpc_response(&mut reader, 1, |method, params| {
            if method == "quota/status_update" {
                pushed_quota = Some(params.clone());
            }
        })
        .await?
        .map_err(|(_, m)| format!("ACP initialize failed: {m}"))?;

        let has_quota_cap = init_res
            .get("agentCapabilities")
            .and_then(|c| c.get("quota"))
            .is_some_and(|q| !q.is_null() && q.as_bool() != Some(false));
        if has_quota_cap {
            write_rpc_frame(
                &mut stdin,
                &json!({ "jsonrpc": "2.0", "id": 2, "method": "quota/status", "params": {} }),
            )
            .await?;
            match wait_rpc_response(&mut reader, 2, |method, params| {
                if method == "quota/status_update" {
                    pushed_quota = Some(params.clone());
                }
            })
            .await?
            {
                Ok(val) => return Ok(AcpProbeOutput::QuotaStatus(val)),
                Err((-32601, _)) => {}
                Err((_, m)) => return Err(format!("ACP quota/status failed: {m}")),
            }
        }
        if let Some(q) = pushed_quota {
            return Ok(AcpProbeOutput::QuotaStatus(q));
        }
        if !req.allow_usage_slash {
            return Ok(AcpProbeOutput::Unsupported);
        }

        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        write_rpc_frame(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "session/new",
                "params": { "cwd": cwd, "mcpServers": [] }
            }),
        )
        .await?;
        let mut usage_advertised: Option<bool> = None;
        let sess_res = wait_rpc_response(&mut reader, 3, |method, params| {
            if method == "session/update" {
                if let Some(found) = check_available_commands_for_usage(params) {
                    usage_advertised = Some(found);
                }
            }
        })
        .await?
        .map_err(|(_, m)| format!("ACP session/new failed: {m}"))?;
        let Some(session_id) = sess_res
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            return Err("ACP session/new returned empty sessionId".into());
        };

        // `available_commands_update` is commonly emitted asynchronously right after `session/new`.
        if usage_advertised.is_none() {
            let deadline = tokio::time::Instant::now() + ACP_COMMANDS_WAIT;
            for _ in 0..32 {
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                if rem.is_zero() {
                    break;
                }
                let Ok(Ok(Some(frame))) = tokio::time::timeout(rem, read_rpc_line(&mut reader)).await
                else {
                    break;
                };
                if frame.get("method").and_then(Value::as_str) == Some("session/update") {
                    if let Some(params) = frame.get("params") {
                        if let Some(found) = check_available_commands_for_usage(params) {
                            usage_advertised = Some(found);
                            break;
                        }
                    }
                }
            }
        }

        // Never invoke `/usage` unless the server explicitly advertised it (avoids model turns).
        if usage_advertised != Some(true) {
            let _ = write_rpc_frame(
                &mut stdin,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 5,
                    "method": "session/close",
                    "params": { "sessionId": session_id }
                }),
            )
            .await;
            return Ok(AcpProbeOutput::Unsupported);
        }

        write_rpc_frame(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "session/prompt",
                "params": {
                    "sessionId": session_id,
                    "prompt": [{ "type": "text", "text": "/usage" }]
                }
            }),
        )
        .await?;
        let mut text = String::new();
        let mut prompt_quota: Option<Value> = None;
        let prompt_res = wait_rpc_response(&mut reader, 4, |method, params| {
            if method == "session/update" {
                if let Some(chunk) = extract_agent_message_chunk(params) {
                    if text.len() < MAX_CMD_OUTPUT_BYTES {
                        text.push_str(chunk);
                    }
                }
            } else if method == "quota/status_update" {
                prompt_quota = Some(params.clone());
            }
        })
        .await?;
        let _ = write_rpc_frame(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "session/close",
                "params": { "sessionId": session_id }
            }),
        )
        .await;
        if let Some(q) = prompt_quota {
            return Ok(AcpProbeOutput::QuotaStatus(q));
        }
        prompt_res.map_err(|(_, m)| format!("ACP /usage failed: {m}"))?;
        Ok(AcpProbeOutput::UsageReport(text))
    };

    let res = match tokio::time::timeout(req.timeout, fut).await {
        Ok(r) => r,
        Err(_) => Err("ACP quota probe timed out".into()),
    };
    drop(stdin);
    let _ = child.kill().await;
    res
}

async fn run_pinned_https(req: QuotaHttpRequest) -> Result<QuotaHttpResponse, String> {
    let (url, host, port) = parse_and_validate_probe_url(&req.url)?;
    let addrs = if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_probe_ip(ip) {
            return Err("quota probe blocked: non-public IP address".into());
        }
        vec![SocketAddr::new(ip, port)]
    } else {
        let resolved = tokio::time::timeout(
            req.timeout.min(HTTP_CONNECT_TIMEOUT),
            tokio::net::lookup_host((host.as_str(), port)),
        )
        .await
        .map_err(|_| "DNS lookup timed out".to_string())?
        .map_err(|e| format!("DNS lookup failed: {e}"))?;
        let public: Vec<SocketAddr> = resolved
            .filter(|a| !is_blocked_probe_ip(a.ip()))
            .collect();
        if public.is_empty() {
            return Err("quota probe blocked: no public IP resolved".into());
        }
        public
    };

    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .no_proxy()
        .connect_timeout(req.timeout.min(HTTP_CONNECT_TIMEOUT))
        .timeout(req.timeout)
        .dns_resolver(Arc::new(PinnedDnsResolver { host, addrs }))
        .build()
        .map_err(|_| "failed to build HTTPS probe client".to_string())?;

    let mut hdrs = HeaderMap::new();
    for (k, v) in &req.headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|_| format!("invalid header name '{k}'"))?;
        let mut val = HeaderValue::from_str(v.as_str())
            .map_err(|_| format!("invalid header value for '{k}'"))?;
        if matches!(
            name.as_str(),
            "authorization" | "x-api-key" | "x-goog-api-key" | "cookie"
        ) {
            val.set_sensitive(true);
        }
        hdrs.insert(name, val);
    }

    let builder = match req.method {
        QuotaHttpMethod::Get => client.get(url),
        QuotaHttpMethod::Post => {
            let b = client.post(url);
            match req.body {
                Some(body) => b.body(body),
                None => b,
            }
        }
    };

    let mut resp = builder
        .headers(hdrs)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "request timed out".to_string()
            } else if e.is_connect() {
                "unable to reach provider endpoint".to_string()
            } else {
                "HTTPS request failed".to_string()
            }
        })?;
    let status = resp.status().as_u16();
    let headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|s| (k.as_str().to_ascii_lowercase(), s.to_string()))
        })
        .collect();
    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| "failed reading provider response".to_string())?
    {
        let rem = MAX_HTTP_BODY_BYTES.saturating_sub(body.len());
        if rem == 0 {
            break;
        }
        let take = chunk.len().min(rem);
        body.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            break;
        }
    }
    Ok(QuotaHttpResponse {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

impl QuotaProbeIo for HostQuotaProbeIo {
    fn home_dir(&self) -> Option<PathBuf> {
        dirs::home_dir()
    }

    fn env_var(&self, key: &str) -> Option<String> {
        std::env::var(key)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn find_binary(&self, name: &str) -> Option<PathBuf> {
        find_on_path(name)
    }

    fn is_executable(&self, path: &Path) -> bool {
        is_executable_file(path)
    }

    fn read_file_bounded(&self, path: &Path, max_bytes: u64) -> Option<Zeroizing<String>> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > max_bytes {
            return None;
        }
        let file = fs::File::open(path).ok()?;
        let mut buf = Vec::new();
        file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
        if buf.len() as u64 > max_bytes {
            return None;
        }
        String::from_utf8(buf).ok().map(Zeroizing::new)
    }

    fn resolve_api_key(&self, plugin: &str, key: &str) -> Option<Zeroizing<String>> {
        let decl = SetupSecretDecl {
            key: key.to_string(),
            env_var: Some(key.to_string()),
            optional: true,
            ..Default::default()
        };
        if let Ok(Some((val, _))) = self.secret_store.resolve_plugin_secret_for_probe(plugin, &decl)
        {
            if !val.trim().is_empty() {
                return Some(val);
            }
        }
        None
    }

    fn read_keychain_secret(&self, service: &str) -> BoxFut<Option<Zeroizing<String>>> {
        #[cfg(target_os = "macos")]
        {
            let svc = service.to_string();
            Box::pin(async move {
                let exe = PathBuf::from("/usr/bin/security");
                let args = vec![
                    "find-generic-password".to_string(),
                    "-s".to_string(),
                    svc,
                    "-w".to_string(),
                ];
                let out = run_cmd_bounded(exe, args, Duration::from_secs(3)).await.ok()?;
                if out.exit_code != 0 {
                    return None;
                }
                let trimmed = out.stdout.trim();
                (!trimmed.is_empty()).then(|| Zeroizing::new(trimmed.to_string()))
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = service;
            Box::pin(async { None })
        }
    }

    fn http(&self, req: QuotaHttpRequest) -> BoxFut<Result<QuotaHttpResponse, String>> {
        Box::pin(run_pinned_https(req))
    }

    fn run_cmd(
        &self,
        exe: PathBuf,
        args: Vec<String>,
        timeout: Duration,
    ) -> BoxFut<Result<QuotaCmdOutput, String>> {
        Box::pin(run_cmd_bounded(exe, args, timeout))
    }

    fn probe_codex_app_server(
        &self,
        exe: PathBuf,
        timeout: Duration,
    ) -> BoxFut<Result<Value, String>> {
        Box::pin(run_codex_app_server_probe(exe, timeout))
    }

    fn probe_acp(&self, req: AcpProbeRequest) -> BoxFut<Result<AcpProbeOutput, String>> {
        Box::pin(run_acp_quota_probe(req))
    }
}

// ── Formatting, timestamp & sanitization helpers ────────────────────────────────────────────────

fn scrub_with(raw: &str, secrets: &[&str]) -> String {
    let stripped: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = stripped.trim();
    let active: Vec<&str> = secrets
        .iter()
        .copied()
        .map(str::trim)
        .filter(|s| s.len() >= MIN_LITERAL_SECRET_LEN)
        .collect();
    if active.is_empty() {
        redact_secrets(trimmed)
    } else {
        redact_secrets(&redact_exact_literals(trimmed, &active))
    }
}

fn clean_label(raw: &str) -> String {
    scrub_with(raw, &[])
}

fn slugify(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        "bucket".to_string()
    } else {
        out
    }
}

fn title_case_slug(raw: &str) -> String {
    raw.split(['_', '-'])
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut chars = p.chars();
            match chars.next() {
                Some(first) => {
                    let mut s = first.to_ascii_uppercase().to_string();
                    s.push_str(&chars.as_str().to_ascii_lowercase());
                    s
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_pct(pct: f64) -> String {
    let clamped = pct.clamp(0.0, 100.0);
    let rounded = clamped.round();
    if (clamped - rounded).abs() < 0.05 {
        format!("{rounded:.0}%")
    } else {
        format!("{clamped:.1}%")
    }
}

fn format_count(v: f64) -> String {
    if !v.is_finite() || v < 0.0 {
        return "0".to_string();
    }
    if (v - v.round()).abs() < 1e-6 && v <= i64::MAX as f64 {
        let s = (v.round() as i64).to_string();
        let mut out = String::with_capacity(s.len() + s.len() / 3);
        for (i, ch) in s.chars().enumerate() {
            if i > 0 && (s.len() - i).is_multiple_of(3) {
                out.push(',');
            }
            out.push(ch);
        }
        out
    } else {
        format!("{v:.2}")
    }
}

fn format_compact_window_ms(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    if ms % DAY_MS == 0 {
        let days = ms / DAY_MS;
        return if days == 7 {
            "7-day weekly".to_string()
        } else if days == 1 {
            "24-hour window".to_string()
        } else {
            format!("{days}-day window")
        };
    }
    if ms % HOUR_MS == 0 {
        let hrs = ms / HOUR_MS;
        return format!("{hrs}-hour window");
    }
    if ms % MINUTE_MS == 0 {
        let mins = ms / MINUTE_MS;
        return format!("{mins}-minute window");
    }
    format!("{}s window", (ms / 1_000).max(1))
}

fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let secs = parse_rfc3339_unix_secs(s)?;
    let mut frac_ms = 0_i64;
    if s.len() > 20 && s.as_bytes()[19] == b'.' {
        let digits: String = s[20..]
            .bytes()
            .take_while(u8::is_ascii_digit)
            .take(3)
            .map(char::from)
            .collect();
        if let Ok(mut n) = digits.parse::<i64>() {
            for _ in digits.len()..3 {
                n *= 10;
            }
            frac_ms = n;
        }
    }
    secs.checked_mul(1_000)?
        .checked_add(frac_ms)
        .filter(|&ms| ms > 0)
}

fn parse_epoch_or_rfc3339_ms(val: &Value) -> Option<i64> {
    if let Some(s) = val.as_str() {
        let t = s.trim();
        if let Some(ms) = parse_rfc3339_ms(t) {
            return Some(ms);
        }
        if let Ok(n) = t.parse::<i64>() {
            return normalize_epoch_ms(n);
        }
        return None;
    }
    if let Some(n) = val.as_i64() {
        return normalize_epoch_ms(n);
    }
    val.as_f64()
        .filter(|f| f.is_finite() && *f > 0.0)
        .and_then(|f| normalize_epoch_ms(f.round() as i64))
}

fn normalize_epoch_ms(n: i64) -> Option<i64> {
    if n <= 0 {
        return None;
    }
    if n >= 1_000_000_000_000 {
        Some(n)
    } else {
        n.checked_mul(1_000)
    }
}

/// Parses `"YYYY-MM-DD HH:MM UTC"` (emitted by `agy acp` `/usage` under `TZ=UTC`) into epoch ms.
fn parse_utc_minute_ms(raw: &str) -> Option<i64> {
    let t = raw.trim();
    let stem = t.strip_suffix(" UTC")?.trim();
    let (date, hm) = stem.split_once(' ')?;
    if date.len() != 10 || hm.len() != 5 {
        return None;
    }
    let iso = format!("{date}T{hm}:00Z");
    parse_rfc3339_unix_secs(&iso)?
        .checked_mul(1_000)
        .filter(|&ms| ms > 0)
}

/// Parses Go-style duration strings (`"1s"`, `"6m0s"`, `"1h2m3s"`, `"500ms"`), epoch timestamps,
/// or RFC 3339 strings from HTTP `*-ratelimit-reset-*` headers.
fn parse_header_reset_ms(raw: &str, now_ms: i64) -> Option<i64> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(ms) = parse_rfc3339_ms(t) {
        return Some(ms);
    }
    if let Ok(num) = t.parse::<f64>() {
        if !num.is_finite() || num < 0.0 {
            return None;
        }
        if num >= 1_000_000_000_000.0 {
            return Some(num.round() as i64);
        }
        if num >= 1_000_000_000.0 {
            return Some((num * 1_000.0).round() as i64);
        }
        return now_ms.checked_add((num * 1_000.0).round() as i64);
    }
    let mut rest = t;
    let mut total_ms = 0.0_f64;
    let mut saw_any = false;
    while !rest.is_empty() {
        let num_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b'.')
            .count();
        if num_len == 0 {
            return None;
        }
        let val: f64 = rest[..num_len].parse().ok()?;
        if !val.is_finite() || val < 0.0 {
            return None;
        }
        rest = &rest[num_len..];
        let unit_len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        if unit_len == 0 {
            return None;
        }
        let mult = match &rest[..unit_len] {
            "ms" => 1.0,
            "s" => 1_000.0,
            "m" => 60_000.0,
            "h" => 3_600_000.0,
            "d" => 86_400_000.0,
            _ => return None,
        };
        total_ms += val * mult;
        saw_any = true;
        rest = &rest[unit_len..];
    }
    if !saw_any || !total_ms.is_finite() {
        return None;
    }
    now_ms.checked_add(total_ms.round() as i64)
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

fn extract_http_error_message(body: &str, secrets: &[&str]) -> Option<String> {
    let parsed = serde_json::from_str::<Value>(body).ok()?;
    let msg = parsed
        .get("error")
        .and_then(|e| e.get("message").and_then(Value::as_str).or_else(|| e.as_str()))
        .or_else(|| parsed.get("message").and_then(Value::as_str))
        .or_else(|| parsed.get("detail").and_then(Value::as_str))?;
    let clean = scrub_with(msg, secrets);
    (!clean.is_empty()).then(|| clean.chars().take(240).collect())
}

fn classify_http_error(
    provider_label: &str,
    status: u16,
    body: &str,
    secrets: &[&str],
) -> (QuotaReportStatus, String) {
    let detail = extract_http_error_message(body, secrets);
    match status {
        401 => (
            QuotaReportStatus::AuthRequired,
            detail.unwrap_or_else(|| {
                format!("{provider_label} session expired (HTTP 401). Sign in again to refresh quota.")
            }),
        ),
        403 => (
            QuotaReportStatus::AuthRequired,
            detail.map_or_else(
                || format!("{provider_label} token lacks permission to read quota (HTTP 403)."),
                |d| format!("{provider_label} denied quota read (HTTP 403): {d}"),
            ),
        ),
        429 => (
            QuotaReportStatus::RateLimited,
            detail.map_or_else(
                || format!("{provider_label} quota endpoint is rate-limited (HTTP 429)."),
                |d| format!("{provider_label} rate-limited (HTTP 429): {d}"),
            ),
        ),
        _ => (
            QuotaReportStatus::Error,
            detail.map_or_else(
                || format!("{provider_label} quota request failed (HTTP {status})."),
                |d| format!("{provider_label} quota request failed (HTTP {status}): {d}"),
            ),
        ),
    }
}

fn make_rolling_constraint(
    id: &str,
    window_ms: i64,
    unit: &str,
    remaining_fraction: Option<f64>,
    remaining_units: Option<f64>,
    limit_units: Option<f64>,
    reset_at_ms: Option<i64>,
) -> QuotaConstraint {
    QuotaConstraint::RollingBudget {
        id: id.to_string(),
        window_ms: window_ms.max(1_000),
        unit: unit.to_string(),
        remaining_fraction,
        remaining_units,
        limit_units,
        reset_at_ms,
        burn_pct_per_hr: None,
        eta_to_exhaust_ms: None,
        scopes_sharing_cap: Vec::new(),
    }
}

// ── Provider-native parsers ─────────────────────────────────────────────────────────────────────

fn format_currency_minor(cents: f64, currency: &str) -> String {
    let major = cents / 100.0;
    if currency.eq_ignore_ascii_case("USD") {
        format!("${major:.2}")
    } else {
        format!("{major:.2} {}", currency.to_ascii_uppercase())
    }
}

fn claude_window_meta(key: &str) -> (String, String, i64, u32) {
    match key {
        "five_hour" => (
            "Current session".into(),
            "5-hour window".into(),
            FIVE_HOURS_MS,
            10,
        ),
        "seven_day" => (
            "All models".into(),
            "7-day weekly".into(),
            SEVEN_DAYS_MS,
            20,
        ),
        "seven_day_sonnet" => (
            "Sonnet only".into(),
            "7-day weekly".into(),
            SEVEN_DAYS_MS,
            30,
        ),
        "seven_day_opus" => (
            "Opus only".into(),
            "7-day weekly".into(),
            SEVEN_DAYS_MS,
            40,
        ),
        "seven_day_oauth_apps" => (
            "OAuth apps".into(),
            "7-day weekly".into(),
            SEVEN_DAYS_MS,
            50,
        ),
        "seven_day_cowork" => (
            "Cowork".into(),
            "7-day weekly".into(),
            SEVEN_DAYS_MS,
            60,
        ),
        other => {
            let (win_label, win_ms) = if other.contains("seven_day") || other.contains("7d") {
                ("7-day weekly".into(), SEVEN_DAYS_MS)
            } else if other.contains("five_hour") || other.contains("5h") {
                ("5-hour window".into(), FIVE_HOURS_MS)
            } else if other.contains("day") {
                ("Daily window".into(), DAY_MS)
            } else {
                ("Rolling window".into(), HOUR_MS)
            };
            (title_case_slug(other), win_label, win_ms, 80)
        }
    }
}

/// Parses Claude's `/api/oauth/usage` JSON payload, preserving Claude's native `% used` quoting,
/// every reported session/weekly/model-family bucket, and `extra_usage` spend/credits.
pub fn parse_claude_oauth_usage(
    raw: &Value,
    plan_label: Option<String>,
) -> Result<ParsedProviderQuota, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "Claude usage response must be a JSON object".to_string())?;

    let mut ordered: Vec<(u32, String, NativeQuotaBucket, QuotaConstraint)> = Vec::new();
    for (key, val) in obj {
        if key == "extra_usage" {
            continue;
        }
        let Some(win) = val.as_object() else {
            continue;
        };
        let Some(util) = win
            .get("utilization")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
        else {
            continue;
        };
        let reset_at_ms = win.get("resets_at").and_then(parse_epoch_or_rfc3339_ms);
        let (label, window_label, window_ms, rank) = claude_window_meta(key);
        let used_fraction = (util / 100.0).clamp(0.0, 1.0);
        let rem_fraction = (1.0 - used_fraction).clamp(0.0, 1.0);
        let bucket = NativeQuotaBucket {
            id: slugify(key),
            label,
            window_label: Some(window_label),
            window_ms: Some(window_ms),
            kind: QuotaBucketKind::PercentUsed,
            quoted_value: format!("{} used", format_pct(util)),
            value: Some(util.min(100.0)),
            limit: Some(100.0),
            unit: Some("%".into()),
            used_fraction: Some(used_fraction),
            reset_at_ms,
            ..Default::default()
        };
        let constraint = make_rolling_constraint(
            &bucket.id,
            window_ms,
            "percent",
            Some(rem_fraction),
            None,
            None,
            reset_at_ms,
        );
        ordered.push((rank, key.clone(), bucket, constraint));
    }
    ordered.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut buckets = Vec::with_capacity(ordered.len() + 1);
    let mut constraints = Vec::with_capacity(ordered.len() + 1);
    for (_, _, b, c) in ordered {
        buckets.push(b);
        constraints.push(c);
    }

    if let Some(extra) = obj.get("extra_usage").and_then(Value::as_object) {
        let enabled = extra
            .get("is_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if enabled {
            let currency = extra
                .get("currency")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("USD");
            let used_cents = extra
                .get("used_credits")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0);
            let limit_cents = extra
                .get("monthly_limit")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v > 0.0);
            let util = extra
                .get("utilization")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0);
            let used_fraction = util
                .map(|u| (u / 100.0).clamp(0.0, 1.0))
                .or_else(|| match (used_cents, limit_cents) {
                    (Some(u), Some(l)) => Some((u / l).clamp(0.0, 1.0)),
                    _ => None,
                });
            let (quoted_value, quoted_detail) = match (used_cents, limit_cents, util) {
                (Some(u), Some(l), Some(pct)) => (
                    format!(
                        "{} / {}",
                        format_currency_minor(u, currency),
                        format_currency_minor(l, currency)
                    ),
                    Some(format!("{} used", format_pct(pct))),
                ),
                (Some(u), Some(l), None) => (
                    format!(
                        "{} / {}",
                        format_currency_minor(u, currency),
                        format_currency_minor(l, currency)
                    ),
                    Some(format!("{} used", format_pct((u / l) * 100.0))),
                ),
                (Some(u), None, pct) => (
                    format!("{} used", format_currency_minor(u, currency)),
                    pct.map(|p| format!("{} used", format_pct(p))),
                ),
                (None, Some(l), pct) => (
                    format!("{} limit", format_currency_minor(l, currency)),
                    pct.map(|p| format!("{} used", format_pct(p))),
                ),
                (None, None, Some(pct)) => (format!("{} used", format_pct(pct)), None),
                (None, None, None) => ("Enabled".into(), None),
            };
            buckets.push(NativeQuotaBucket {
                id: "extra_usage".into(),
                label: "Extra usage".into(),
                window_label: Some("Monthly spend".into()),
                window_ms: Some(THIRTY_DAYS_MS),
                kind: QuotaBucketKind::Credits,
                quoted_value,
                quoted_detail,
                value: used_cents.map(|c| c / 100.0),
                limit: limit_cents.map(|c| c / 100.0),
                unit: Some(currency.to_ascii_uppercase()),
                used_fraction,
                ..Default::default()
            });
            if used_cents.is_some() || limit_cents.is_some() {
                let remaining = match (used_cents, limit_cents) {
                    (Some(u), Some(l)) => Some(((l - u) / 100.0).max(0.0)),
                    _ => None,
                };
                constraints.push(QuotaConstraint::CreditBalance {
                    id: "extra_usage".into(),
                    unit: currency.to_ascii_lowercase(),
                    remaining,
                    limit: limit_cents.map(|l| l / 100.0),
                    spend_window_ms: Some(THIRTY_DAYS_MS),
                    reset_at_ms: None,
                });
            }
        } else {
            buckets.push(NativeQuotaBucket {
                id: "extra_usage".into(),
                label: "Extra usage".into(),
                window_label: Some("Monthly spend".into()),
                kind: QuotaBucketKind::Info,
                quoted_value: "Disabled".into(),
                disabled: true,
                ..Default::default()
            });
        }
    }

    let (status, status_message) = if buckets.is_empty() {
        (
            QuotaReportStatus::Unavailable,
            Some("Claude returned no active quota windows for this account.".into()),
        )
    } else {
        (QuotaReportStatus::Ok, None)
    };
    Ok(ParsedProviderQuota {
        status,
        status_message,
        plan_label: plan_label.map(|p| title_case_slug(&p)).filter(|s| !s.is_empty()),
        buckets,
        constraints,
    })
}

fn codex_window_labels(window_ms: Option<i64>, slot_fallback: &str) -> (String, Option<String>) {
    let Some(ms) = window_ms.filter(|&m| m > 0) else {
        return (slot_fallback.to_string(), None);
    };
    let mins = (ms + MINUTE_MS / 2) / MINUTE_MS;
    if mins >= 28 * 24 * 60 {
        ("Monthly limit".into(), Some(format_compact_window_ms(ms)))
    } else if mins >= 7 * 24 * 60 {
        ("Weekly limit".into(), Some("7-day window".into()))
    } else if mins >= 24 * 60 && mins % (24 * 60) == 0 {
        let days = mins / (24 * 60);
        if days == 1 {
            ("Daily limit".into(), Some("24-hour window".into()))
        } else {
            (format!("{days}d limit"), Some(format!("{days}-day window")))
        }
    } else if mins >= 60 && mins % 60 == 0 {
        let hrs = mins / 60;
        (format!("{hrs}h limit"), Some(format!("{hrs}-hour window")))
    } else {
        (format!("{mins}m limit"), Some(format!("{mins}-minute window")))
    }
}

struct CodexWindowSpec<'a> {
    id: String,
    group: Option<String>,
    fallback_label: &'a str,
    used_percent: f64,
    window_ms: Option<i64>,
    reset_at_ms: Option<i64>,
}

fn push_codex_window(
    spec: CodexWindowSpec<'_>,
    buckets: &mut Vec<NativeQuotaBucket>,
    constraints: &mut Vec<QuotaConstraint>,
) {
    let used_pct = spec.used_percent.clamp(0.0, 100.0);
    let rem_pct = (100.0 - used_pct).clamp(0.0, 100.0);
    let used_fraction = used_pct / 100.0;
    let rem_fraction = rem_pct / 100.0;
    let (label, window_label) = codex_window_labels(spec.window_ms, spec.fallback_label);
    buckets.push(NativeQuotaBucket {
        id: spec.id.clone(),
        group: spec.group,
        label,
        window_label,
        window_ms: spec.window_ms,
        kind: QuotaBucketKind::PercentRemaining,
        quoted_value: format!("{} left", format_pct(rem_pct)),
        quoted_detail: Some(format!("{} used", format_pct(used_pct))),
        value: Some(rem_pct),
        limit: Some(100.0),
        unit: Some("%".into()),
        used_fraction: Some(used_fraction),
        reset_at_ms: spec.reset_at_ms,
        ..Default::default()
    });
    if let Some(win_ms) = spec.window_ms.filter(|&m| m > 0) {
        constraints.push(make_rolling_constraint(
            &spec.id,
            win_ms,
            "percent",
            Some(rem_fraction),
            None,
            None,
            spec.reset_at_ms,
        ));
    }
}

fn push_codex_credits(
    id: &str,
    group: Option<String>,
    credits: &Map<String, Value>,
    buckets: &mut Vec<NativeQuotaBucket>,
    constraints: &mut Vec<QuotaConstraint>,
) {
    let unlimited = credits
        .get("unlimited")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if unlimited {
        buckets.push(NativeQuotaBucket {
            id: id.to_string(),
            group,
            label: "Credits".into(),
            kind: QuotaBucketKind::Unmetered,
            quoted_value: "Unlimited".into(),
            unit: Some("credits".into()),
            ..Default::default()
        });
        constraints.push(QuotaConstraint::Unmetered {
            id: id.to_string(),
            reason: UnmeteredReason::ExplicitUnlimitedPlan,
        });
        return;
    }
    let has_credits = credits
        .get("has_credits")
        .or_else(|| credits.get("hasCredits"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let balance = credits.get("balance").and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
            .filter(|n| n.is_finite() && *n >= 0.0)
    });
    if !has_credits && balance.is_none() {
        return;
    }
    let quoted_value = match balance {
        Some(b) => format!("{} credits", format_count(b.round())),
        None => "Available".into(),
    };
    buckets.push(NativeQuotaBucket {
        id: id.to_string(),
        group,
        label: "Credits".into(),
        kind: QuotaBucketKind::Credits,
        quoted_value,
        value: balance,
        unit: Some("credits".into()),
        ..Default::default()
    });
    constraints.push(QuotaConstraint::CreditBalance {
        id: id.to_string(),
        unit: "credits".into(),
        remaining: balance,
        limit: None,
        spend_window_ms: None,
        reset_at_ms: None,
    });
}

fn parse_codex_wham_window(
    win: &Map<String, Value>,
    now_ms: i64,
) -> Option<(f64, Option<i64>, Option<i64>)> {
    let used_pct = win
        .get("used_percent")
        .or_else(|| win.get("usedPercent"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)?;
    let window_ms = win
        .get("limit_window_seconds")
        .and_then(Value::as_i64)
        .filter(|&s| s > 0)
        .and_then(|s| s.checked_mul(1_000))
        .or_else(|| {
            win.get("windowDurationMins")
                .or_else(|| win.get("window_duration_mins"))
                .and_then(Value::as_i64)
                .filter(|&m| m > 0)
                .and_then(|m| m.checked_mul(MINUTE_MS))
        });
    let reset_at_ms = win
        .get("reset_at")
        .or_else(|| win.get("resetsAt"))
        .or_else(|| win.get("resets_at"))
        .and_then(parse_epoch_or_rfc3339_ms)
        .or_else(|| {
            win.get("reset_after_seconds")
                .and_then(Value::as_i64)
                .filter(|&s| s > 0)
                .and_then(|s| now_ms.checked_add(s.saturating_mul(1_000)))
        });
    Some((used_pct, window_ms, reset_at_ms))
}

fn push_codex_rate_limit_pair(
    prefix: &str,
    group: Option<String>,
    rl: &Map<String, Value>,
    now_ms: i64,
    buckets: &mut Vec<NativeQuotaBucket>,
    constraints: &mut Vec<QuotaConstraint>,
) {
    if let Some(pw) = rl
        .get("primary_window")
        .or_else(|| rl.get("primary"))
        .and_then(Value::as_object)
    {
        if let Some((used_percent, window_ms, reset_at_ms)) = parse_codex_wham_window(pw, now_ms) {
            push_codex_window(
                CodexWindowSpec {
                    id: format!("{prefix}_primary"),
                    group: group.clone(),
                    fallback_label: "Primary limit",
                    used_percent,
                    window_ms,
                    reset_at_ms,
                },
                buckets,
                constraints,
            );
        }
    }
    if let Some(sw) = rl
        .get("secondary_window")
        .or_else(|| rl.get("secondary"))
        .and_then(Value::as_object)
    {
        if let Some((used_percent, window_ms, reset_at_ms)) = parse_codex_wham_window(sw, now_ms) {
            push_codex_window(
                CodexWindowSpec {
                    id: format!("{prefix}_secondary"),
                    group,
                    fallback_label: "Secondary limit",
                    used_percent,
                    window_ms,
                    reset_at_ms,
                },
                buckets,
                constraints,
            );
        }
    }
}

/// Parses Codex's `/backend-api/wham/usage` JSON payload, preserving Codex's native `% left`
/// labels (`5h limit`, `Weekly limit`, `Monthly limit`), `additional_rate_limits`, and `credits`
/// (`N credits` / `Unlimited` / `Available`).
pub fn parse_codex_wham_usage(raw: &Value, now_ms: i64) -> Result<ParsedProviderQuota, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "Codex usage response must be a JSON object".to_string())?;
    let mut buckets = Vec::new();
    let mut constraints = Vec::new();

    if let Some(rl) = obj.get("rate_limit").and_then(Value::as_object) {
        push_codex_rate_limit_pair("codex", None, rl, now_ms, &mut buckets, &mut constraints);
    }
    if let Some(cr) = obj.get("code_review_rate_limit").and_then(Value::as_object) {
        push_codex_rate_limit_pair(
            "codex_code_review",
            Some("Code review".into()),
            cr,
            now_ms,
            &mut buckets,
            &mut constraints,
        );
    }
    if let Some(credits) = obj.get("credits").and_then(Value::as_object) {
        push_codex_credits("codex_credits", None, credits, &mut buckets, &mut constraints);
    }
    if let Some(extra) = obj.get("additional_rate_limits").and_then(Value::as_array) {
        for (idx, item) in extra.iter().enumerate() {
            let Some(entry) = item.as_object() else {
                continue;
            };
            let name = entry
                .get("limit_name")
                .or_else(|| entry.get("metered_feature"))
                .and_then(Value::as_str)
                .map(clean_label)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Limit {}", idx + 1));
            let rl = entry
                .get("rate_limit")
                .and_then(Value::as_object)
                .unwrap_or(entry);
            let prefix = format!("codex_{}", slugify(&name));
            push_codex_rate_limit_pair(
                &prefix,
                Some(name),
                rl,
                now_ms,
                &mut buckets,
                &mut constraints,
            );
        }
    }

    let plan_label = obj
        .get("plan_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"))
        .map(title_case_slug);
    let reached_note = obj
        .get("rate_limit_reached_type")
        .and_then(|v| v.get("type").and_then(Value::as_str).or_else(|| v.as_str()))
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"))
        .map(|s| format!("Limit status: {}", title_case_slug(s)));

    let (status, status_message) = if buckets.is_empty() {
        (
            QuotaReportStatus::Unavailable,
            Some("Codex returned no active rate-limit windows for this account.".into()),
        )
    } else {
        (QuotaReportStatus::Ok, reached_note)
    };
    Ok(ParsedProviderQuota {
        status,
        status_message,
        plan_label,
        buckets,
        constraints,
    })
}

/// Parses a `codex app-server` `account/rateLimits/read` JSON-RPC result payload.
pub fn parse_codex_app_server_rate_limits(
    raw: &Value,
    now_ms: i64,
) -> Result<ParsedProviderQuota, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "Codex rateLimits result must be a JSON object".to_string())?;
    let mut buckets = Vec::new();
    let mut constraints = Vec::new();
    let mut plan_label: Option<String> = None;

    let mut primary_key: Option<String> = None;
    let primary_obj = obj
        .get("rateLimits")
        .or_else(|| obj.get("rate_limits"))
        .and_then(Value::as_object)
        .or_else(|| {
            (obj.contains_key("primary")
                || obj.contains_key("secondary")
                || obj.contains_key("credits"))
            .then_some(obj)
        });
    if let Some(rl) = primary_obj {
        let lid = rl
            .get("limitId")
            .or_else(|| rl.get("limit_id"))
            .and_then(Value::as_str)
            .map(slugify)
            .unwrap_or_else(|| "codex".into());
        primary_key = Some(lid.clone());
        push_codex_rate_limit_pair(&lid, None, rl, now_ms, &mut buckets, &mut constraints);
        if let Some(c) = rl.get("credits").and_then(Value::as_object) {
            push_codex_credits(
                &format!("{lid}_credits"),
                None,
                c,
                &mut buckets,
                &mut constraints,
            );
        }
        plan_label = rl
            .get("planType")
            .or_else(|| rl.get("plan_type"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"))
            .map(title_case_slug);
    }

    if let Some(by_id) = obj
        .get("rateLimitsByLimitId")
        .or_else(|| obj.get("rate_limits_by_limit_id"))
        .and_then(Value::as_object)
    {
        for (key, val) in by_id {
            let Some(rl) = val.as_object() else {
                continue;
            };
            let slug = slugify(key);
            if primary_key.as_deref() == Some(slug.as_str()) {
                continue;
            }
            let group = rl
                .get("limitName")
                .or_else(|| rl.get("limit_name"))
                .and_then(Value::as_str)
                .map(clean_label)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| clean_label(key));
            push_codex_rate_limit_pair(
                &slug,
                Some(group.clone()),
                rl,
                now_ms,
                &mut buckets,
                &mut constraints,
            );
            if let Some(c) = rl.get("credits").and_then(Value::as_object) {
                push_codex_credits(
                    &format!("{slug}_credits"),
                    Some(group),
                    c,
                    &mut buckets,
                    &mut constraints,
                );
            }
        }
    }

    if plan_label.is_none() {
        plan_label = obj
            .get("planType")
            .or_else(|| obj.get("plan_type"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"))
            .map(title_case_slug);
    }
    let spend_reached = obj
        .get("spendControlReached")
        .or_else(|| obj.get("spend_control_reached"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let (status, status_message) = if buckets.is_empty() {
        (
            QuotaReportStatus::Unavailable,
            Some("Codex returned no active rate-limit windows for this account.".into()),
        )
    } else {
        (
            QuotaReportStatus::Ok,
            spend_reached.then(|| "Spend control limit reached.".into()),
        )
    };
    Ok(ParsedProviderQuota {
        status,
        status_message,
        plan_label,
        buckets,
        constraints,
    })
}

/// Parses Gemini per-model quota bucket JSON (`{ "buckets": [{ modelId, remainingFraction,
/// remainingAmount, resetTime, tokenType }] }`) without flattening distinct models into one bar.
pub fn parse_gemini_quota_buckets(raw: &Value) -> Result<ParsedProviderQuota, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "Gemini quota response must be a JSON object".to_string())?;
    let mut buckets = Vec::new();
    let mut constraints = Vec::new();

    if let Some(arr) = obj.get("buckets").and_then(Value::as_array) {
        for (idx, item) in arr.iter().enumerate() {
            let Some(b) = item.as_object() else {
                continue;
            };
            let model_id = b
                .get("modelId")
                .or_else(|| b.get("model_id"))
                .or_else(|| b.get("displayName"))
                .and_then(Value::as_str)
                .map(clean_label)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("bucket-{}", idx + 1));
            let token_type = b
                .get("tokenType")
                .or_else(|| b.get("token_type"))
                .and_then(Value::as_str)
                .map(clean_label)
                .filter(|s| !s.is_empty());
            let rem_frac = b
                .get("remainingFraction")
                .or_else(|| b.get("remaining_fraction"))
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(0.0, 1.0));
            let rem_amt = b
                .get("remainingAmount")
                .or_else(|| b.get("remaining_amount"))
                .and_then(|v| {
                    v.as_f64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                })
                .filter(|v| v.is_finite() && *v >= 0.0);
            let reset_at_ms = b
                .get("resetTime")
                .or_else(|| b.get("reset_time"))
                .and_then(parse_epoch_or_rfc3339_ms);
            let id = match &token_type {
                Some(tt) => format!("{}_{}", slugify(&model_id), slugify(tt)),
                None => slugify(&model_id),
            };
            let window_label = token_type.as_deref().map(title_case_slug);
            match (rem_frac, rem_amt) {
                (Some(frac), amt) => {
                    let rem_pct = frac * 100.0;
                    buckets.push(NativeQuotaBucket {
                        id: id.clone(),
                        label: model_id,
                        window_label,
                        kind: QuotaBucketKind::PercentRemaining,
                        quoted_value: format!("{} remaining", format_pct(rem_pct)),
                        quoted_detail: amt.map(|a| format!("{} left", format_count(a))),
                        value: Some(rem_pct),
                        limit: Some(100.0),
                        unit: Some("%".into()),
                        used_fraction: Some((1.0 - frac).clamp(0.0, 1.0)),
                        reset_at_ms,
                        ..Default::default()
                    });
                    constraints.push(make_rolling_constraint(
                        &id,
                        DAY_MS,
                        "percent",
                        Some(frac),
                        amt,
                        None,
                        reset_at_ms,
                    ));
                }
                (None, Some(amt)) => {
                    buckets.push(NativeQuotaBucket {
                        id,
                        label: model_id,
                        window_label,
                        kind: QuotaBucketKind::Units,
                        quoted_value: format!("{} remaining", format_count(amt)),
                        value: Some(amt),
                        unit: token_type.map(|t| t.to_ascii_lowercase()),
                        reset_at_ms,
                        ..Default::default()
                    });
                }
                (None, None) => {
                    buckets.push(NativeQuotaBucket {
                        id,
                        label: model_id,
                        window_label,
                        kind: QuotaBucketKind::Info,
                        quoted_value: "Unavailable".into(),
                        reset_at_ms,
                        ..Default::default()
                    });
                }
            }
        }
    }

    let (status, status_message) = if buckets.is_empty() {
        (
            QuotaReportStatus::Unavailable,
            Some("Gemini returned no quota buckets for this account.".into()),
        )
    } else {
        (QuotaReportStatus::Ok, None)
    };
    Ok(ParsedProviderQuota {
        status,
        status_message,
        plan_label: None,
        buckets,
        constraints,
    })
}

/// Header axis descriptor for [`parse_ratelimit_headers`].
struct HeaderAxisSpec {
    id: &'static str,
    label: &'static str,
    unit: &'static str,
    window_label: &'static str,
    window_ms: i64,
    limit_hdr: &'static str,
    rem_hdr: &'static str,
    reset_hdr: &'static str,
}

const ANTHROPIC_HEADER_AXES: &[HeaderAxisSpec] = &[
    HeaderAxisSpec {
        id: "rpm",
        label: "Requests",
        unit: "RPM",
        window_label: "Per minute",
        window_ms: MINUTE_MS,
        limit_hdr: "anthropic-ratelimit-requests-limit",
        rem_hdr: "anthropic-ratelimit-requests-remaining",
        reset_hdr: "anthropic-ratelimit-requests-reset",
    },
    HeaderAxisSpec {
        id: "itpm",
        label: "Input tokens",
        unit: "ITPM",
        window_label: "Per minute",
        window_ms: MINUTE_MS,
        limit_hdr: "anthropic-ratelimit-input-tokens-limit",
        rem_hdr: "anthropic-ratelimit-input-tokens-remaining",
        reset_hdr: "anthropic-ratelimit-input-tokens-reset",
    },
    HeaderAxisSpec {
        id: "otpm",
        label: "Output tokens",
        unit: "OTPM",
        window_label: "Per minute",
        window_ms: MINUTE_MS,
        limit_hdr: "anthropic-ratelimit-output-tokens-limit",
        rem_hdr: "anthropic-ratelimit-output-tokens-remaining",
        reset_hdr: "anthropic-ratelimit-output-tokens-reset",
    },
    HeaderAxisSpec {
        id: "tpm",
        label: "Total tokens",
        unit: "TPM",
        window_label: "Per minute",
        window_ms: MINUTE_MS,
        limit_hdr: "anthropic-ratelimit-tokens-limit",
        rem_hdr: "anthropic-ratelimit-tokens-remaining",
        reset_hdr: "anthropic-ratelimit-tokens-reset",
    },
];

const STANDARD_X_RATELIMIT_AXES: &[HeaderAxisSpec] = &[
    HeaderAxisSpec {
        id: "rpm",
        label: "Requests",
        unit: "RPM",
        window_label: "Per minute",
        window_ms: MINUTE_MS,
        limit_hdr: "x-ratelimit-limit-requests",
        rem_hdr: "x-ratelimit-remaining-requests",
        reset_hdr: "x-ratelimit-reset-requests",
    },
    HeaderAxisSpec {
        id: "tpm",
        label: "Tokens",
        unit: "TPM",
        window_label: "Per minute",
        window_ms: MINUTE_MS,
        limit_hdr: "x-ratelimit-limit-tokens",
        rem_hdr: "x-ratelimit-remaining-tokens",
        reset_hdr: "x-ratelimit-reset-tokens",
    },
    HeaderAxisSpec {
        id: "rpd",
        label: "Daily requests",
        unit: "RPD",
        window_label: "Per day",
        window_ms: DAY_MS,
        limit_hdr: "x-ratelimit-limit-requests-per-day",
        rem_hdr: "x-ratelimit-remaining-requests-per-day",
        reset_hdr: "x-ratelimit-reset-requests-per-day",
    },
];

fn parse_header_axes(
    headers: &[(String, String)],
    specs: &[HeaderAxisSpec],
    now_ms: i64,
) -> Option<ParsedProviderQuota> {
    let mut buckets = Vec::new();
    let mut constraints = Vec::new();
    for spec in specs {
        let Some(limit) = header_value(headers, spec.limit_hdr)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
        else {
            continue;
        };
        let remaining = header_value(headers, spec.rem_hdr)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0);
        let reset_at_ms =
            header_value(headers, spec.reset_hdr).and_then(|s| parse_header_reset_ms(s, now_ms));
        let (quoted_value, used_fraction, meter_fraction) = match remaining {
            Some(rem) => {
                let rem_frac = (rem / limit).clamp(0.0, 1.0);
                (
                    format!(
                        "{} / {} {} left",
                        format_count(rem),
                        format_count(limit),
                        spec.unit
                    ),
                    Some((1.0 - rem_frac).clamp(0.0, 1.0)),
                    Some(rem_frac),
                )
            }
            None => (
                format!("{} {} limit", format_count(limit), spec.unit),
                None,
                None,
            ),
        };
        buckets.push(NativeQuotaBucket {
            id: spec.id.into(),
            label: spec.label.into(),
            window_label: Some(spec.window_label.into()),
            window_ms: Some(spec.window_ms),
            kind: QuotaBucketKind::RateLimit,
            quoted_value,
            value: remaining,
            limit: Some(limit),
            unit: Some(spec.unit.into()),
            used_fraction,
            meter_fraction,
            reset_at_ms,
            ..Default::default()
        });
        constraints.push(QuotaConstraint::RateLimit {
            id: spec.id.into(),
            window_ms: spec.window_ms,
            source: RateLimitSource::ResponseHeaders,
            retry_after_ms: None,
            axes: vec![RateAxisLimit {
                unit: spec.unit.to_ascii_lowercase(),
                limit,
                remaining,
                reset_at_ms,
                burndown_multiplier: None,
            }],
        });
    }
    if buckets.is_empty() {
        return None;
    }
    Some(ParsedProviderQuota {
        status: QuotaReportStatus::Ok,
        status_message: None,
        plan_label: None,
        buckets,
        constraints,
    })
}

/// Parses standard `x-ratelimit-*` RPM/TPM/RPD headers (OpenAI / Gemini gateways).
pub fn parse_standard_ratelimit_headers(
    headers: &[(String, String)],
    now_ms: i64,
) -> Option<ParsedProviderQuota> {
    parse_header_axes(headers, STANDARD_X_RATELIMIT_AXES, now_ms)
}

/// Parses `anthropic-ratelimit-*` RPM/ITPM/OTPM/TPM headers.
pub fn parse_anthropic_ratelimit_headers(
    headers: &[(String, String)],
    now_ms: i64,
) -> Option<ParsedProviderQuota> {
    parse_header_axes(headers, ANTHROPIC_HEADER_AXES, now_ms)
}

/// Parses the `### Quota` section emitted by AGY's server-handled ACP `/usage` slash command.
pub fn parse_agy_usage_report(report: &str) -> ParsedProviderQuota {
    let mut in_quota = false;
    let mut current_group: Option<String> = None;
    let mut buckets = Vec::new();
    let mut constraints = Vec::new();
    let mut notes = Vec::new();

    for raw_line in report.lines() {
        let trimmed = raw_line.trim();
        if trimmed.eq_ignore_ascii_case("### Quota") {
            in_quota = true;
            continue;
        }
        if !in_quota {
            continue;
        }
        if trimmed.starts_with('#') {
            break;
        }
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = raw_line.strip_prefix("  - ").or_else(|| raw_line.strip_prefix("    - "))
        {
            let Some((raw_name, raw_val)) = rest.split_once(':') else {
                continue;
            };
            let label = clean_label(raw_name);
            if label.is_empty() {
                continue;
            }
            let val_trimmed = raw_val.trim();
            let (core_val, reset_raw) = if let Some(idx) = val_trimmed.rfind(" (resets ") {
                if val_trimmed.ends_with(')') {
                    (
                        val_trimmed[..idx].trim(),
                        Some(val_trimmed[idx + " (resets ".len()..val_trimmed.len() - 1].trim()),
                    )
                } else {
                    (val_trimmed, None)
                }
            } else {
                (val_trimmed, None)
            };
            let reset_at_ms = reset_raw.and_then(|r| parse_utc_minute_ms(r).or_else(|| parse_rfc3339_ms(r)));
            let reset_label = if reset_at_ms.is_none() {
                reset_raw.map(clean_label).filter(|s| !s.is_empty())
            } else {
                None
            };
            let id = match &current_group {
                Some(g) => format!("{}_{}", slugify(g), slugify(&label)),
                None => slugify(&label),
            };
            if core_val.eq_ignore_ascii_case("disabled") {
                buckets.push(NativeQuotaBucket {
                    id,
                    group: current_group.clone(),
                    label,
                    kind: QuotaBucketKind::Info,
                    quoted_value: "Disabled".into(),
                    disabled: true,
                    ..Default::default()
                });
            } else if core_val.eq_ignore_ascii_case("quota info unavailable") {
                buckets.push(NativeQuotaBucket {
                    id,
                    group: current_group.clone(),
                    label,
                    kind: QuotaBucketKind::Info,
                    quoted_value: "Unavailable".into(),
                    reset_at_ms,
                    reset_label,
                    ..Default::default()
                });
            } else if let Some(pct_str) = core_val.strip_suffix('%') {
                if let Ok(pct) = pct_str.trim().parse::<f64>() {
                    if pct.is_finite() && pct >= 0.0 {
                        let rem_pct = pct.clamp(0.0, 100.0);
                        let rem_frac = rem_pct / 100.0;
                        let win_ms = infer_window_ms_from_label(&label);
                        buckets.push(NativeQuotaBucket {
                            id: id.clone(),
                            group: current_group.clone(),
                            label,
                            window_ms: win_ms,
                            kind: QuotaBucketKind::PercentRemaining,
                            quoted_value: format!("{} remaining", format_pct(rem_pct)),
                            value: Some(rem_pct),
                            limit: Some(100.0),
                            unit: Some("%".into()),
                            used_fraction: Some((1.0 - rem_frac).clamp(0.0, 1.0)),
                            reset_at_ms,
                            reset_label,
                            ..Default::default()
                        });
                        constraints.push(make_rolling_constraint(
                            &id,
                            win_ms.unwrap_or(DAY_MS),
                            "percent",
                            Some(rem_frac),
                            None,
                            None,
                            reset_at_ms,
                        ));
                        continue;
                    }
                }
                buckets.push(NativeQuotaBucket {
                    id,
                    group: current_group.clone(),
                    label,
                    kind: QuotaBucketKind::Info,
                    quoted_value: clean_label(core_val),
                    reset_at_ms,
                    reset_label,
                    ..Default::default()
                });
            } else if let Ok(amt) = core_val.parse::<f64>() {
                if amt.is_finite() && amt >= 0.0 {
                    let is_credits = label.to_ascii_lowercase().contains("credit");
                    buckets.push(NativeQuotaBucket {
                        id: id.clone(),
                        group: current_group.clone(),
                        label,
                        kind: if is_credits {
                            QuotaBucketKind::Credits
                        } else {
                            QuotaBucketKind::Units
                        },
                        quoted_value: if is_credits {
                            format!("{} credits", format_count(amt))
                        } else {
                            format!("{} remaining", format_count(amt))
                        },
                        value: Some(amt),
                        unit: is_credits.then(|| "credits".into()),
                        reset_at_ms,
                        reset_label,
                        ..Default::default()
                    });
                    if is_credits {
                        constraints.push(QuotaConstraint::CreditBalance {
                            id,
                            unit: "credits".into(),
                            remaining: Some(amt),
                            limit: None,
                            spend_window_ms: None,
                            reset_at_ms,
                        });
                    }
                }
            } else {
                buckets.push(NativeQuotaBucket {
                    id,
                    group: current_group.clone(),
                    label,
                    kind: QuotaBucketKind::Info,
                    quoted_value: clean_label(core_val),
                    reset_at_ms,
                    reset_label,
                    ..Default::default()
                });
            }
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("- **") {
            if let Some((grp, desc)) = rest.split_once("**:") {
                let g = clean_label(grp);
                let d = clean_label(desc);
                if !g.is_empty() && !d.is_empty() {
                    buckets.push(NativeQuotaBucket {
                        id: slugify(&g),
                        label: g,
                        kind: QuotaBucketKind::Info,
                        quoted_value: d,
                        ..Default::default()
                    });
                }
                current_group = None;
            } else if let Some(grp) = rest.strip_suffix("**") {
                let g = clean_label(grp);
                current_group = (!g.is_empty()).then_some(g);
            }
            continue;
        }

        if let Some(note) = trimmed.strip_prefix("- ") {
            let clean = clean_label(note);
            if !clean.is_empty() {
                notes.push(clean);
            }
        }
    }

    if !buckets.is_empty() {
        return ParsedProviderQuota {
            status: QuotaReportStatus::Ok,
            status_message: None,
            plan_label: None,
            buckets,
            constraints,
        };
    }
    let msg = if notes.is_empty() {
        "AGY returned no account quota summary.".to_string()
    } else {
        notes.join(" ")
    };
    let lower = msg.to_ascii_lowercase();
    let status = if lower.contains("unable to retrieve") || lower.contains("failed") {
        QuotaReportStatus::Error
    } else if lower.contains("not available with") {
        QuotaReportStatus::Unsupported
    } else {
        QuotaReportStatus::Unavailable
    };
    ParsedProviderQuota {
        status,
        status_message: Some(msg),
        plan_label: None,
        buckets,
        constraints,
    }
}

fn infer_window_ms_from_label(label: &str) -> Option<i64> {
    let lower = label.to_ascii_lowercase();
    if lower.contains("weekly") || lower.contains("7-day") || lower.contains("7d") {
        Some(SEVEN_DAYS_MS)
    } else if lower.contains("daily") || lower.contains("24-hour") || lower.contains("24h") {
        Some(DAY_MS)
    } else if lower.contains("5-hour") || lower.contains("5h") {
        Some(FIVE_HOURS_MS)
    } else if lower.contains("monthly") {
        Some(THIRTY_DAYS_MS)
    } else {
        None
    }
}

/// Parses an ACP `quota/status` (`{ "pools": [{ poolId, label, meters: [...] }] }`) response.
pub fn parse_acp_quota_status(raw: &Value, provider_label: &str) -> Result<ParsedProviderQuota, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| format!("{provider_label} ACP quota/status must be a JSON object"))?;
    let mut buckets = Vec::new();
    let mut constraints = Vec::new();

    let pools = obj.get("pools").and_then(Value::as_array);
    let multi_pool = pools.is_some_and(|p| p.len() > 1);
    if let Some(pools) = pools {
        for (p_idx, pool_val) in pools.iter().enumerate() {
            let Some(pool) = pool_val.as_object() else {
                continue;
            };
            let pool_id = pool
                .get("poolId")
                .or_else(|| pool.get("pool_id"))
                .and_then(Value::as_str)
                .map(clean_label)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("pool-{}", p_idx + 1));
            let pool_label = pool
                .get("label")
                .and_then(Value::as_str)
                .map(clean_label)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| pool_id.clone());
            let group = multi_pool.then_some(pool_label);
            let Some(meters) = pool.get("meters").and_then(Value::as_array) else {
                continue;
            };
            for (m_idx, m_val) in meters.iter().enumerate() {
                let Some(m) = m_val.as_object() else {
                    continue;
                };
                let meter_id = m
                    .get("meterId")
                    .or_else(|| m.get("meter_id"))
                    .and_then(Value::as_str)
                    .map(clean_label)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("meter-{}", m_idx + 1));
                let label = m
                    .get("label")
                    .and_then(Value::as_str)
                    .map(clean_label)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| title_case_slug(&meter_id));
                let id = format!("{}_{}", slugify(&pool_id), slugify(&meter_id));
                let unit = m
                    .get("unit")
                    .and_then(Value::as_str)
                    .map(clean_label)
                    .filter(|s| !s.is_empty());
                let window_ms = m
                    .get("windowMs")
                    .or_else(|| m.get("window_ms"))
                    .and_then(Value::as_i64)
                    .filter(|&w| w > 0);
                let window_label = window_ms.map(format_compact_window_ms);
                let reset_at_ms = m
                    .get("resetsAtMs")
                    .or_else(|| m.get("resets_at_ms"))
                    .or_else(|| m.get("resetsAt"))
                    .and_then(parse_epoch_or_rfc3339_ms);
                let used_pct = m
                    .get("usedPercent")
                    .or_else(|| m.get("used_percent"))
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v >= 0.0);
                let used = m
                    .get("used")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v >= 0.0);
                let limit = m
                    .get("limit")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                let remaining = m
                    .get("remaining")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v >= 0.0);

                if let Some(pct) = used_pct {
                    let clamped = pct.clamp(0.0, 100.0);
                    let used_frac = clamped / 100.0;
                    let detail = match (used, limit) {
                        (Some(u), Some(l)) => {
                            let suffix = unit.as_deref().map_or(String::new(), |s| format!(" {s}"));
                            Some(format!("{} / {}{suffix}", format_count(u), format_count(l)))
                        }
                        _ => None,
                    };
                    buckets.push(NativeQuotaBucket {
                        id: id.clone(),
                        group: group.clone(),
                        label,
                        window_label,
                        window_ms,
                        kind: QuotaBucketKind::PercentUsed,
                        quoted_value: format!("{} used", format_pct(clamped)),
                        quoted_detail: detail,
                        value: Some(clamped),
                        limit: Some(100.0),
                        unit: unit.clone().or_else(|| Some("%".into())),
                        used_fraction: Some(used_frac),
                        reset_at_ms,
                        ..Default::default()
                    });
                    if let Some(w) = window_ms {
                        constraints.push(make_rolling_constraint(
                            &id,
                            w,
                            unit.as_deref().unwrap_or("percent"),
                            Some((1.0 - used_frac).clamp(0.0, 1.0)),
                            remaining,
                            limit,
                            reset_at_ms,
                        ));
                    }
                } else if let (Some(rem), Some(lim)) = (remaining, limit) {
                    let rem_frac = (rem / lim).clamp(0.0, 1.0);
                    let suffix = unit.as_deref().map_or(String::new(), |s| format!(" {s}"));
                    buckets.push(NativeQuotaBucket {
                        id: id.clone(),
                        group: group.clone(),
                        label,
                        window_label,
                        window_ms,
                        kind: QuotaBucketKind::Units,
                        quoted_value: format!(
                            "{} / {}{suffix} remaining",
                            format_count(rem),
                            format_count(lim)
                        ),
                        value: Some(rem),
                        limit: Some(lim),
                        unit: unit.clone(),
                        used_fraction: Some((1.0 - rem_frac).clamp(0.0, 1.0)),
                        meter_fraction: Some(rem_frac),
                        reset_at_ms,
                        ..Default::default()
                    });
                    if let Some(w) = window_ms {
                        constraints.push(make_rolling_constraint(
                            &id,
                            w,
                            unit.as_deref().unwrap_or("units"),
                            Some(rem_frac),
                            Some(rem),
                            Some(lim),
                            reset_at_ms,
                        ));
                    }
                } else if let (Some(u), Some(lim)) = (used, limit) {
                    let used_frac = (u / lim).clamp(0.0, 1.0);
                    let suffix = unit.as_deref().map_or(String::new(), |s| format!(" {s}"));
                    buckets.push(NativeQuotaBucket {
                        id: id.clone(),
                        group: group.clone(),
                        label,
                        window_label,
                        window_ms,
                        kind: QuotaBucketKind::Units,
                        quoted_value: format!(
                            "{} / {}{suffix} used",
                            format_count(u),
                            format_count(lim)
                        ),
                        value: Some(u),
                        limit: Some(lim),
                        unit: unit.clone(),
                        used_fraction: Some(used_frac),
                        reset_at_ms,
                        ..Default::default()
                    });
                    if let Some(w) = window_ms {
                        constraints.push(make_rolling_constraint(
                            &id,
                            w,
                            unit.as_deref().unwrap_or("units"),
                            Some((1.0 - used_frac).clamp(0.0, 1.0)),
                            Some((lim - u).max(0.0)),
                            Some(lim),
                            reset_at_ms,
                        ));
                    }
                } else if let Some(rem) = remaining {
                    let suffix = unit.as_deref().map_or(String::new(), |s| format!(" {s}"));
                    buckets.push(NativeQuotaBucket {
                        id,
                        group: group.clone(),
                        label,
                        window_label,
                        window_ms,
                        kind: QuotaBucketKind::Units,
                        quoted_value: format!("{}{suffix} remaining", format_count(rem)),
                        value: Some(rem),
                        unit,
                        reset_at_ms,
                        ..Default::default()
                    });
                } else {
                    buckets.push(NativeQuotaBucket {
                        id,
                        group: group.clone(),
                        label,
                        window_label,
                        window_ms,
                        kind: QuotaBucketKind::Info,
                        quoted_value: "Unavailable".into(),
                        reset_at_ms,
                        ..Default::default()
                    });
                }
            }
        }
    }

    let (status, status_message) = if buckets.is_empty() {
        (
            QuotaReportStatus::Unavailable,
            Some(format!("{provider_label} returned no quota pools via ACP quota/status.")),
        )
    } else {
        (QuotaReportStatus::Ok, None)
    };
    Ok(ParsedProviderQuota {
        status,
        status_message,
        plan_label: None,
        buckets,
        constraints,
    })
}

// ── Credential & availability helpers ───────────────────────────────────────────────────────────

struct ClaudeOauthCred {
    access_token: Zeroizing<String>,
    plan_label: Option<String>,
    expires_at_ms: Option<i64>,
}

fn parse_claude_cred_json(raw: &str) -> Option<ClaudeOauthCred> {
    let val = serde_json::from_str::<Value>(raw).ok()?;
    let oauth = val.get("claudeAiOauth")?.as_object()?;
    let token = oauth
        .get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let plan_label = oauth
        .get("subscriptionType")
        .or_else(|| oauth.get("rateLimitTier"))
        .and_then(Value::as_str)
        .map(clean_label)
        .filter(|s| !s.is_empty());
    let expires_at_ms = oauth.get("expiresAt").and_then(parse_epoch_or_rfc3339_ms);
    Some(ClaudeOauthCred {
        access_token: Zeroizing::new(token.to_string()),
        plan_label,
        expires_at_ms,
    })
}

struct CodexAuthCred {
    access_token: Option<Zeroizing<String>>,
    account_id: Option<String>,
    api_key: Option<Zeroizing<String>>,
}

fn parse_codex_auth_json(raw: &str) -> Option<CodexAuthCred> {
    let val = serde_json::from_str::<Value>(raw).ok()?;
    let obj = val.as_object()?;
    let tokens = obj.get("tokens").and_then(Value::as_object);
    let access_token = tokens
        .and_then(|t| t.get("access_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| Zeroizing::new(s.to_string()));
    let account_id = tokens
        .and_then(|t| t.get("account_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let api_key = obj
        .get("OPENAI_API_KEY")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| Zeroizing::new(s.to_string()));
    if access_token.is_none() && api_key.is_none() {
        return None;
    }
    Some(CodexAuthCred {
        access_token,
        account_id,
        api_key,
    })
}

fn json_has_non_empty_entry(raw: &str, allow_string_values: bool) -> bool {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    let Some(obj) = val.as_object() else {
        return false;
    };
    obj.values().any(|v| {
        v.as_object().is_some_and(|m| !m.is_empty())
            || (allow_string_values && v.as_str().is_some_and(|s| !s.trim().is_empty()))
    })
}

fn resolve_hint_binary(
    io: &dyn QuotaProbeIo,
    hint: Option<&ProviderSetupHint>,
    name: &str,
) -> Option<PathBuf> {
    if let Some(p) = hint.and_then(|h| h.binary_path.as_ref()) {
        if let Some(raw) = p.to_str().filter(|s| is_valid_acp_command(s, &[])) {
            if p.is_absolute() || p.components().count() > 1 {
                if io.is_executable(p) {
                    return Some(p.clone());
                }
            } else if let Some(found) = io.find_binary(raw) {
                return Some(found);
            }
        }
    }
    io.find_binary(name)
}

fn parse_gemini_oauth_token(raw: &str) -> Option<Zeroizing<String>> {
    let val = serde_json::from_str::<Value>(raw).ok()?;
    let tok = val
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(Zeroizing::new(tok.to_string()))
}

// ── Per-provider probe runners ──────────────────────────────────────────────────────────────────

struct ProviderProbeResult {
    report: NativeQuotaReport,
    constraints: Vec<QuotaConstraint>,
}

#[derive(Clone, Copy)]
struct ProviderMeta {
    id: &'static str,
    display_name: &'static str,
    sort_order: u32,
}

fn build_report(
    meta: ProviderMeta,
    auth_label: Option<&str>,
    source_label: Option<&str>,
    parsed: ParsedProviderQuota,
    now_ms: i64,
) -> ProviderProbeResult {
    let as_of_ms = (parsed.status == QuotaReportStatus::Ok).then_some(now_ms);
    ProviderProbeResult {
        report: NativeQuotaReport {
            schema_version: PROVIDER_QUOTA_SCHEMA_VERSION,
            provider_id: meta.id.into(),
            display_name: meta.display_name.into(),
            sort_order: Some(meta.sort_order),
            plan_label: parsed.plan_label,
            auth_label: auth_label.map(str::to_string),
            source_label: source_label.map(str::to_string),
            source_url: None,
            status: parsed.status,
            status_message: parsed.status_message,
            as_of_ms,
            checked_at_ms: now_ms,
            buckets: parsed.buckets,
        },
        constraints: parsed.constraints,
    }
}

fn status_only(
    meta: ProviderMeta,
    auth_label: Option<&str>,
    source_label: Option<&str>,
    status: QuotaReportStatus,
    message: impl Into<String>,
    now_ms: i64,
) -> ProviderProbeResult {
    build_report(
        meta,
        auth_label,
        source_label,
        ParsedProviderQuota {
            status,
            status_message: Some(message.into()),
            ..Default::default()
        },
        now_ms,
    )
}

async fn probe_claude(
    io: &dyn QuotaProbeIo,
    hint: Option<&ProviderSetupHint>,
    now_ms: i64,
) -> Option<ProviderProbeResult> {
    let meta = ProviderMeta {
        id: "claude",
        display_name: "Claude",
        sort_order: 10,
    };
    let cred_dir = io
        .env_var("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| io.home_dir().map(|h| h.join(".claude")));
    let mut oauth = cred_dir
        .as_deref()
        .and_then(|d| io.read_file_bounded(&d.join(".credentials.json"), MAX_CRED_FILE_BYTES))
        .and_then(|raw| parse_claude_cred_json(&raw));
    let cli_authed = hint.is_some_and(|h| h.cli_authenticated);
    let auth_known = hint.is_some_and(|h| h.auth_status_known);
    if oauth.is_none()
        && (cli_authed || (!auth_known && resolve_hint_binary(io, hint, "claude").is_some()))
    {
        oauth = io
            .read_keychain_secret(CLAUDE_KEYCHAIN_SERVICE)
            .await
            .and_then(|raw| parse_claude_cred_json(&raw));
    }

    if let Some(cred) = oauth {
        let tok = cred.access_token.as_str();
        if cred.expires_at_ms.is_some_and(|exp| exp <= now_ms) {
            return Some(status_only(
                meta,
                Some("OAuth subscription"),
                Some("Claude OAuth usage API"),
                QuotaReportStatus::AuthRequired,
                "Claude OAuth token is expired. Run `claude` or sign in again to refresh quota.",
                now_ms,
            ));
        }
        let req = QuotaHttpRequest {
            method: QuotaHttpMethod::Get,
            url: CLAUDE_OAUTH_USAGE_URL.into(),
            headers: vec![
                ("authorization".into(), Zeroizing::new(format!("Bearer {tok}"))),
                ("accept".into(), Zeroizing::new("application/json".into())),
                ("user-agent".into(), Zeroizing::new("impromptu".into())),
                ("anthropic-version".into(), Zeroizing::new("2023-06-01".into())),
                ("anthropic-beta".into(), Zeroizing::new("oauth-2025-04-20".into())),
            ],
            body: None,
            timeout: HTTP_PROBE_TIMEOUT,
        };
        return Some(match io.http(req).await {
            Ok(resp) if (200..300).contains(&resp.status) => {
                match serde_json::from_str::<Value>(&resp.body)
                    .map_err(|e| format!("invalid Claude usage JSON: {e}"))
                    .and_then(|v| parse_claude_oauth_usage(&v, cred.plan_label))
                {
                    Ok(parsed) => build_report(
                        meta,
                        Some("OAuth subscription"),
                        Some("Claude OAuth usage API"),
                        parsed,
                        now_ms,
                    ),
                    Err(err) => status_only(
                        meta,
                        Some("OAuth subscription"),
                        Some("Claude OAuth usage API"),
                        QuotaReportStatus::Error,
                        scrub_with(&err, &[tok]),
                        now_ms,
                    ),
                }
            }
            Ok(resp) => {
                let (st, msg) = classify_http_error("Claude", resp.status, &resp.body, &[tok]);
                status_only(
                    meta,
                    Some("OAuth subscription"),
                    Some("Claude OAuth usage API"),
                    st,
                    msg,
                    now_ms,
                )
            }
            Err(err) => status_only(
                meta,
                Some("OAuth subscription"),
                Some("Claude OAuth usage API"),
                QuotaReportStatus::Unavailable,
                format!("Claude quota unavailable: {}", scrub_with(&err, &[tok])),
                now_ms,
            ),
        });
    }

    if let Some(api_key) = io.resolve_api_key("claude", "ANTHROPIC_API_KEY") {
        let key = api_key.as_str();
        let req = QuotaHttpRequest {
            method: QuotaHttpMethod::Get,
            url: CLAUDE_MODELS_PROBE_URL.into(),
            headers: vec![
                ("x-api-key".into(), Zeroizing::new(key.to_string())),
                ("anthropic-version".into(), Zeroizing::new("2023-06-01".into())),
                ("accept".into(), Zeroizing::new("application/json".into())),
            ],
            body: None,
            timeout: HTTP_PROBE_TIMEOUT,
        };
        return Some(match io.http(req).await {
            Ok(resp) if (200..300).contains(&resp.status) => {
                if let Some(parsed) = parse_anthropic_ratelimit_headers(&resp.headers, now_ms) {
                    build_report(
                        meta,
                        Some("API key"),
                        Some("Anthropic response headers"),
                        parsed,
                        now_ms,
                    )
                } else {
                    status_only(
                        meta,
                        Some("API key"),
                        Some("Anthropic API"),
                        QuotaReportStatus::Unsupported,
                        "Anthropic API keys report RPM/ITPM/OTPM limits on inference response headers; no standalone quota endpoint is exposed.",
                        now_ms,
                    )
                }
            }
            Ok(resp) => {
                let (st, msg) = classify_http_error("Claude", resp.status, &resp.body, &[key]);
                status_only(meta, Some("API key"), Some("Anthropic API"), st, msg, now_ms)
            }
            Err(err) => status_only(
                meta,
                Some("API key"),
                Some("Anthropic API"),
                QuotaReportStatus::Unavailable,
                format!("Claude API unavailable: {}", scrub_with(&err, &[key])),
                now_ms,
            ),
        });
    }

    if cli_authed {
        return Some(status_only(
            meta,
            Some("CLI login"),
            Some("Claude CLI"),
            QuotaReportStatus::Unavailable,
            "Claude CLI is signed in, but no readable OAuth credential was found in .credentials.json or the OS keychain.",
            now_ms,
        ));
    }
    None
}

async fn is_openai_codex_binary(io: &dyn QuotaProbeIo, exe: &Path) -> bool {
    let Ok(out) = io
        .run_cmd(exe.to_path_buf(), vec!["--version".into()], CMD_PROBE_TIMEOUT)
        .await
    else {
        return false;
    };
    if out.exit_code != 0 {
        return false;
    }
    let first = out.stdout.lines().next().unwrap_or("").trim().to_ascii_lowercase();
    first.starts_with("codex-cli")
}

async fn probe_codex(
    io: &dyn QuotaProbeIo,
    hint: Option<&ProviderSetupHint>,
    now_ms: i64,
) -> Option<ProviderProbeResult> {
    let meta = ProviderMeta {
        id: "codex",
        display_name: "Codex",
        sort_order: 20,
    };
    let codex_home = io
        .env_var("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| io.home_dir().map(|h| h.join(".codex")));
    let auth = codex_home
        .as_deref()
        .and_then(|d| io.read_file_bounded(&d.join("auth.json"), MAX_CRED_FILE_BYTES))
        .and_then(|raw| parse_codex_auth_json(&raw));

    if let Some(tok) = auth.as_ref().and_then(|a| a.access_token.as_ref()) {
        let tok_str = tok.as_str();
        let mut headers = vec![
            (
                "authorization".into(),
                Zeroizing::new(format!("Bearer {tok_str}")),
            ),
            ("accept".into(), Zeroizing::new("application/json".into())),
            ("user-agent".into(), Zeroizing::new("impromptu".into())),
        ];
        if let Some(acct) = auth.as_ref().and_then(|a| a.account_id.as_deref()) {
            headers.push(("chatgpt-account-id".into(), Zeroizing::new(acct.to_string())));
        }
        let req = QuotaHttpRequest {
            method: QuotaHttpMethod::Get,
            url: CODEX_WHAM_USAGE_URL.into(),
            headers,
            body: None,
            timeout: HTTP_PROBE_TIMEOUT,
        };
        return Some(match io.http(req).await {
            Ok(resp) if (200..300).contains(&resp.status) => {
                match serde_json::from_str::<Value>(&resp.body)
                    .map_err(|e| format!("invalid Codex usage JSON: {e}"))
                    .and_then(|v| parse_codex_wham_usage(&v, now_ms))
                {
                    Ok(parsed) => build_report(
                        meta,
                        Some("ChatGPT subscription"),
                        Some("Codex usage API"),
                        parsed,
                        now_ms,
                    ),
                    Err(err) => status_only(
                        meta,
                        Some("ChatGPT subscription"),
                        Some("Codex usage API"),
                        QuotaReportStatus::Error,
                        scrub_with(&err, &[tok_str]),
                        now_ms,
                    ),
                }
            }
            Ok(resp) => {
                let (st, msg) = classify_http_error("Codex", resp.status, &resp.body, &[tok_str]);
                status_only(
                    meta,
                    Some("ChatGPT subscription"),
                    Some("Codex usage API"),
                    st,
                    msg,
                    now_ms,
                )
            }
            Err(err) => {
                if let Some(exe) = resolve_hint_binary(io, hint, "codex") {
                    if is_openai_codex_binary(io, &exe).await {
                        if let Ok(val) = io.probe_codex_app_server(exe, CODEX_RPC_TIMEOUT).await {
                            if let Ok(parsed) = parse_codex_app_server_rate_limits(&val, now_ms) {
                                return Some(build_report(
                                    meta,
                                    Some("ChatGPT subscription"),
                                    Some("codex app-server"),
                                    parsed,
                                    now_ms,
                                ));
                            }
                        }
                    }
                }
                status_only(
                    meta,
                    Some("ChatGPT subscription"),
                    Some("Codex usage API"),
                    QuotaReportStatus::Unavailable,
                    format!("Codex quota unavailable: {}", scrub_with(&err, &[tok_str])),
                    now_ms,
                )
            }
        });
    }

    // Keychain-backed Codex CLI login fallback (only when `plugin_setup` confirms auth AND the
    // binary reports `codex-cli`, so unrelated binaries named `codex` are never invoked).
    if hint.is_some_and(|h| h.cli_authenticated) {
        if let Some(exe) = resolve_hint_binary(io, hint, "codex") {
            if is_openai_codex_binary(io, &exe).await {
                return Some(match io.probe_codex_app_server(exe, CODEX_RPC_TIMEOUT).await {
                    Ok(val) => match parse_codex_app_server_rate_limits(&val, now_ms) {
                        Ok(parsed) => build_report(
                            meta,
                            Some("ChatGPT subscription"),
                            Some("codex app-server"),
                            parsed,
                            now_ms,
                        ),
                        Err(err) => status_only(
                            meta,
                            Some("ChatGPT subscription"),
                            Some("codex app-server"),
                            QuotaReportStatus::Error,
                            clean_label(&err),
                            now_ms,
                        ),
                    },
                    Err(err) => status_only(
                        meta,
                        Some("ChatGPT subscription"),
                        Some("codex app-server"),
                        QuotaReportStatus::Unavailable,
                        format!("Codex quota unavailable: {}", clean_label(&err)),
                        now_ms,
                    ),
                });
            }
        }
    }

    let api_key = io
        .resolve_api_key("codex", "OPENAI_API_KEY")
        .or_else(|| auth.and_then(|a| a.api_key));
    if let Some(api_key) = api_key {
        let key = api_key.as_str();
        let req = QuotaHttpRequest {
            method: QuotaHttpMethod::Get,
            url: OPENAI_MODELS_PROBE_URL.into(),
            headers: vec![
                ("authorization".into(), Zeroizing::new(format!("Bearer {key}"))),
                ("accept".into(), Zeroizing::new("application/json".into())),
            ],
            body: None,
            timeout: HTTP_PROBE_TIMEOUT,
        };
        return Some(match io.http(req).await {
            Ok(resp) if (200..300).contains(&resp.status) => {
                if let Some(parsed) = parse_standard_ratelimit_headers(&resp.headers, now_ms) {
                    build_report(
                        meta,
                        Some("API key"),
                        Some("OpenAI response headers"),
                        parsed,
                        now_ms,
                    )
                } else {
                    status_only(
                        meta,
                        Some("API key"),
                        Some("OpenAI API"),
                        QuotaReportStatus::Unsupported,
                        "OpenAI API keys report RPM/TPM limits on inference response headers; no standalone remaining-quota endpoint is exposed.",
                        now_ms,
                    )
                }
            }
            Ok(resp) => {
                let (st, msg) = classify_http_error("Codex", resp.status, &resp.body, &[key]);
                status_only(meta, Some("API key"), Some("OpenAI API"), st, msg, now_ms)
            }
            Err(err) => status_only(
                meta,
                Some("API key"),
                Some("OpenAI API"),
                QuotaReportStatus::Unavailable,
                format!("OpenAI API unavailable: {}", scrub_with(&err, &[key])),
                now_ms,
            ),
        });
    }

    None
}

async fn probe_gemini(
    io: &dyn QuotaProbeIo,
    hint: Option<&ProviderSetupHint>,
    gemini_quota_endpoint: Option<&str>,
    now_ms: i64,
) -> Option<ProviderProbeResult> {
    let meta = ProviderMeta {
        id: "gemini",
        display_name: "Gemini",
        sort_order: 30,
    };
    let oauth_token = io
        .home_dir()
        .and_then(|h| io.read_file_bounded(&h.join(".gemini/oauth_creds.json"), MAX_CRED_FILE_BYTES))
        .and_then(|raw| parse_gemini_oauth_token(&raw));

    if let (Some(tok), Some(endpoint)) = (oauth_token.as_ref(), gemini_quota_endpoint) {
        let tok_str = tok.as_str();
        let req = QuotaHttpRequest {
            method: QuotaHttpMethod::Post,
            url: endpoint.to_string(),
            headers: vec![
                (
                    "authorization".into(),
                    Zeroizing::new(format!("Bearer {tok_str}")),
                ),
                ("content-type".into(), Zeroizing::new("application/json".into())),
                ("accept".into(), Zeroizing::new("application/json".into())),
            ],
            body: Some("{}".into()),
            timeout: HTTP_PROBE_TIMEOUT,
        };
        return Some(match io.http(req).await {
            Ok(resp) if (200..300).contains(&resp.status) => {
                match serde_json::from_str::<Value>(&resp.body)
                    .map_err(|e| format!("invalid Gemini quota JSON: {e}"))
                    .and_then(|v| parse_gemini_quota_buckets(&v))
                {
                    Ok(parsed) => build_report(
                        meta,
                        Some("OAuth login"),
                        Some("Gemini quota endpoint"),
                        parsed,
                        now_ms,
                    ),
                    Err(err) => status_only(
                        meta,
                        Some("OAuth login"),
                        Some("Gemini quota endpoint"),
                        QuotaReportStatus::Error,
                        scrub_with(&err, &[tok_str]),
                        now_ms,
                    ),
                }
            }
            Ok(resp) => {
                let (st, msg) = classify_http_error("Gemini", resp.status, &resp.body, &[tok_str]);
                status_only(
                    meta,
                    Some("OAuth login"),
                    Some("Gemini quota endpoint"),
                    st,
                    msg,
                    now_ms,
                )
            }
            Err(err) => status_only(
                meta,
                Some("OAuth login"),
                Some("Gemini quota endpoint"),
                QuotaReportStatus::Unavailable,
                format!("Gemini quota unavailable: {}", scrub_with(&err, &[tok_str])),
                now_ms,
            ),
        });
    }

    if oauth_token.is_some() || hint.is_some_and(|h| h.cli_authenticated) {
        if let Some(exe) = resolve_hint_binary(io, hint, "gemini") {
            let req = AcpProbeRequest {
                exe,
                args: vec!["--acp".into()],
                extra_env: BTreeMap::new(),
                allow_usage_slash: false,
                timeout: ACP_PROBE_TIMEOUT,
            };
            match io.probe_acp(req).await {
                Ok(AcpProbeOutput::QuotaStatus(val)) => {
                    let parsed = if val.get("buckets").is_some() {
                        parse_gemini_quota_buckets(&val)
                    } else {
                        parse_acp_quota_status(&val, "Gemini")
                    };
                    return Some(match parsed {
                        Ok(p) => build_report(
                            meta,
                            Some("CLI login"),
                            Some("Gemini CLI ACP quota/status"),
                            p,
                            now_ms,
                        ),
                        Err(err) => status_only(
                            meta,
                            Some("CLI login"),
                            Some("Gemini CLI ACP quota/status"),
                            QuotaReportStatus::Error,
                            clean_label(&err),
                            now_ms,
                        ),
                    });
                }
                Ok(AcpProbeOutput::UsageReport(_)) | Ok(AcpProbeOutput::Unsupported) => {}
                Err(err) => {
                    return Some(status_only(
                        meta,
                        Some("CLI login"),
                        Some("Gemini CLI ACP"),
                        QuotaReportStatus::Unavailable,
                        format!("Gemini CLI quota unavailable: {}", clean_label(&err)),
                        now_ms,
                    ));
                }
            }
        }
    }

    if let Some(api_key) = io.resolve_api_key("gemini", "GEMINI_API_KEY") {
        let key = api_key.as_str();
        let req = QuotaHttpRequest {
            method: QuotaHttpMethod::Get,
            url: GEMINI_MODELS_PROBE_URL.into(),
            headers: vec![
                ("x-goog-api-key".into(), Zeroizing::new(key.to_string())),
                ("accept".into(), Zeroizing::new("application/json".into())),
            ],
            body: None,
            timeout: HTTP_PROBE_TIMEOUT,
        };
        return Some(match io.http(req).await {
            Ok(resp) if (200..300).contains(&resp.status) => {
                if let Some(parsed) = parse_standard_ratelimit_headers(&resp.headers, now_ms) {
                    build_report(
                        meta,
                        Some("API key"),
                        Some("Gemini response headers"),
                        parsed,
                        now_ms,
                    )
                } else {
                    status_only(
                        meta,
                        Some("API key"),
                        Some("Gemini Developer API"),
                        QuotaReportStatus::Unsupported,
                        "Gemini Developer API does not expose a standalone remaining-quota endpoint; per-model RPM/TPM/RPD limits appear when returned in response headers or HTTP 429 responses.",
                        now_ms,
                    )
                }
            }
            Ok(resp) => {
                let (st, msg) = classify_http_error("Gemini", resp.status, &resp.body, &[key]);
                status_only(
                    meta,
                    Some("API key"),
                    Some("Gemini Developer API"),
                    st,
                    msg,
                    now_ms,
                )
            }
            Err(err) => status_only(
                meta,
                Some("API key"),
                Some("Gemini Developer API"),
                QuotaReportStatus::Unavailable,
                format!("Gemini API unavailable: {}", scrub_with(&err, &[key])),
                now_ms,
            ),
        });
    }

    if oauth_token.is_some() || hint.is_some_and(|h| h.cli_authenticated) {
        return Some(status_only(
            meta,
            Some("CLI login"),
            Some("Gemini CLI"),
            QuotaReportStatus::Unsupported,
            "Gemini CLI is signed in, but this CLI did not advertise ACP quota/status and no quota endpoint is configured.",
            now_ms,
        ));
    }
    None
}

async fn probe_grok(io: &dyn QuotaProbeIo, now_ms: i64) -> Option<ProviderProbeResult> {
    let meta = ProviderMeta {
        id: "grok",
        display_name: "Grok (xAI)",
        sort_order: 35,
    };
    let api_key = io.resolve_api_key("grok", "XAI_API_KEY")?;
    let key = api_key.as_str();
    let req = QuotaHttpRequest {
        method: QuotaHttpMethod::Get,
        url: GROK_MODELS_PROBE_URL.into(),
        headers: vec![
            ("authorization".into(), Zeroizing::new(format!("Bearer {key}"))),
            ("accept".into(), Zeroizing::new("application/json".into())),
        ],
        body: None,
        timeout: HTTP_PROBE_TIMEOUT,
    };
    Some(match io.http(req).await {
        Ok(resp) if (200..300).contains(&resp.status) => {
            if let Some(parsed) = parse_standard_ratelimit_headers(&resp.headers, now_ms) {
                build_report(
                    meta,
                    Some("API key"),
                    Some("xAI response headers"),
                    parsed,
                    now_ms,
                )
            } else {
                status_only(
                    meta,
                    Some("API key"),
                    Some("xAI API"),
                    QuotaReportStatus::Unsupported,
                    "xAI API does not expose a standalone remaining-quota endpoint; rate limits appear when returned in response headers or HTTP 429 responses.",
                    now_ms,
                )
            }
        }
        Ok(resp) => {
            let (st, msg) = classify_http_error("Grok (xAI)", resp.status, &resp.body, &[key]);
            status_only(meta, Some("API key"), Some("xAI API"), st, msg, now_ms)
        }
        Err(err) => status_only(
            meta,
            Some("API key"),
            Some("xAI API"),
            QuotaReportStatus::Unavailable,
            format!("xAI API unavailable: {}", scrub_with(&err, &[key])),
            now_ms,
        ),
    })
}

async fn probe_agy(
    io: &dyn QuotaProbeIo,
    hint: Option<&ProviderSetupHint>,
    now_ms: i64,
) -> Option<ProviderProbeResult> {
    let meta = ProviderMeta {
        id: "agy",
        display_name: "AGY",
        sort_order: 40,
    };
    let cli_authed = hint.is_some_and(|h| h.cli_authenticated);
    let api_configured = hint.is_some_and(|h| h.api_configured)
        || io.resolve_api_key("agy", "GEMINI_API_KEY").is_some();
    let exe = resolve_hint_binary(io, hint, "agy");

    let mut authed = cli_authed;
    if !authed && !hint.is_some_and(|h| h.auth_status_known) {
        if let Some(ref bin) = exe {
            if let Ok(out) = io
                .run_cmd(
                    bin.clone(),
                    vec!["login".into(), "--status".into()],
                    CMD_PROBE_TIMEOUT,
                )
                .await
            {
                authed = out.exit_code == 0
                    && crate::plugin_setup::parse_cli_status_stdout(&out.stdout) == Some(true);
            }
        }
    }

    if authed {
        let Some(bin) = exe else {
            return Some(status_only(
                meta,
                Some("CLI login"),
                Some("AGY ACP"),
                QuotaReportStatus::Unavailable,
                "AGY CLI binary was not found on PATH.",
                now_ms,
            ));
        };
        let req = AcpProbeRequest {
            exe: bin,
            args: vec!["acp".into()],
            extra_env: BTreeMap::new(),
            allow_usage_slash: true,
            timeout: ACP_PROBE_TIMEOUT,
        };
        return Some(match io.probe_acp(req).await {
            Ok(AcpProbeOutput::QuotaStatus(val)) => match parse_acp_quota_status(&val, "AGY") {
                Ok(parsed) => build_report(
                    meta,
                    Some("CLI login"),
                    Some("AGY ACP quota/status"),
                    parsed,
                    now_ms,
                ),
                Err(err) => status_only(
                    meta,
                    Some("CLI login"),
                    Some("AGY ACP quota/status"),
                    QuotaReportStatus::Error,
                    clean_label(&err),
                    now_ms,
                ),
            },
            Ok(AcpProbeOutput::UsageReport(text)) => build_report(
                meta,
                Some("CLI login"),
                Some("AGY ACP /usage"),
                parse_agy_usage_report(&text),
                now_ms,
            ),
            Ok(AcpProbeOutput::Unsupported) => status_only(
                meta,
                Some("CLI login"),
                Some("AGY ACP"),
                QuotaReportStatus::Unsupported,
                "AGY CLI did not advertise ACP quota/status or the /usage command.",
                now_ms,
            ),
            Err(err) => status_only(
                meta,
                Some("CLI login"),
                Some("AGY ACP"),
                QuotaReportStatus::Unavailable,
                format!("AGY quota unavailable: {}", clean_label(&err)),
                now_ms,
            ),
        });
    }

    if api_configured && exe.is_some() {
        return Some(status_only(
            meta,
            Some("API key"),
            Some("AGY"),
            QuotaReportStatus::Unsupported,
            "AGY is configured with an API key; account quota is only reported for signed-in AGY CLI sessions.",
            now_ms,
        ));
    }
    None
}

struct AcpPresetSpec<'a> {
    meta: ProviderMeta,
    available: bool,
    auth_label: &'a str,
    extra_env: BTreeMap<String, String>,
    unsupported_msg: &'a str,
}

async fn probe_acp_preset(
    io: &dyn QuotaProbeIo,
    hint: Option<&ProviderSetupHint>,
    spec: AcpPresetSpec<'_>,
    now_ms: i64,
) -> Option<ProviderProbeResult> {
    let AcpPresetSpec {
        meta,
        available,
        auth_label,
        extra_env,
        unsupported_msg,
    } = spec;
    if !available {
        return None;
    }
    let Some(exe) = resolve_hint_binary(io, hint, meta.id) else {
        return Some(status_only(
            meta,
            Some(auth_label),
            Some("ACP quota/status"),
            QuotaReportStatus::Unsupported,
            unsupported_msg,
            now_ms,
        ));
    };
    let req = AcpProbeRequest {
        exe,
        args: vec!["acp".into()],
        extra_env,
        allow_usage_slash: false,
        timeout: ACP_PROBE_TIMEOUT,
    };
    Some(match io.probe_acp(req).await {
        Ok(AcpProbeOutput::QuotaStatus(val)) => {
            match parse_acp_quota_status(&val, meta.display_name) {
                Ok(parsed) => build_report(
                    meta,
                    Some(auth_label),
                    Some("ACP quota/status"),
                    parsed,
                    now_ms,
                ),
                Err(err) => status_only(
                    meta,
                    Some(auth_label),
                    Some("ACP quota/status"),
                    QuotaReportStatus::Error,
                    clean_label(&err),
                    now_ms,
                ),
            }
        }
        Ok(AcpProbeOutput::UsageReport(_)) | Ok(AcpProbeOutput::Unsupported) => status_only(
            meta,
            Some(auth_label),
            Some("ACP"),
            QuotaReportStatus::Unsupported,
            unsupported_msg,
            now_ms,
        ),
        Err(err) => status_only(
            meta,
            Some(auth_label),
            Some("ACP"),
            QuotaReportStatus::Unavailable,
            format!("{} quota unavailable: {}", meta.display_name, clean_label(&err)),
            now_ms,
        ),
    })
}

async fn probe_opencode(
    io: &dyn QuotaProbeIo,
    hint: Option<&ProviderSetupHint>,
    now_ms: i64,
) -> Option<ProviderProbeResult> {
    let data_dir = io
        .env_var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| io.home_dir().map(|h| h.join(".local/share")));
    let file_authed = data_dir
        .as_deref()
        .and_then(|d| io.read_file_bounded(&d.join("opencode/auth.json"), MAX_CRED_FILE_BYTES))
        .is_some_and(|raw| json_has_non_empty_entry(&raw, false));
    let cli_authed = file_authed || hint.is_some_and(|h| h.cli_authenticated);
    let api_authed = hint.is_some_and(|h| h.api_configured)
        || (resolve_hint_binary(io, hint, "opencode").is_some()
            && ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"]
                .iter()
                .any(|k| io.resolve_api_key("opencode", k).is_some()));
    let auth_label = if cli_authed { "CLI login" } else { "API key" };
    probe_acp_preset(
        io,
        hint,
        AcpPresetSpec {
            meta: ProviderMeta {
                id: "opencode",
                display_name: "OpenCode",
                sort_order: 50,
            },
            available: cli_authed || api_authed,
            auth_label,
            extra_env: BTreeMap::new(),
            unsupported_msg: "OpenCode does not expose an ACP quota/status endpoint; check your upstream model provider's quota.",
        },
        now_ms,
    )
    .await
}

async fn probe_muse(
    io: &dyn QuotaProbeIo,
    hint: Option<&ProviderSetupHint>,
    now_ms: i64,
) -> Option<ProviderProbeResult> {
    let cfg_dir = io
        .env_var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| io.home_dir().map(|h| h.join(".config")));
    let file_authed = cfg_dir
        .as_deref()
        .and_then(|d| io.read_file_bounded(&d.join("muse/auth.json"), MAX_CRED_FILE_BYTES))
        .is_some_and(|raw| json_has_non_empty_entry(&raw, true));
    let cli_authed = file_authed || hint.is_some_and(|h| h.cli_authenticated);
    let api_authed = hint.is_some_and(|h| h.api_configured)
        || io.resolve_api_key("muse", "META_API_KEY").is_some();
    let auth_label = if cli_authed { "CLI login" } else { "API key" };
    let mut env = BTreeMap::new();
    env.insert("MUSE_EXPERIMENTAL_ACP".into(), "on".into());
    probe_acp_preset(
        io,
        hint,
        AcpPresetSpec {
            meta: ProviderMeta {
                id: "muse",
                display_name: "Muse",
                sort_order: 60,
            },
            available: cli_authed || api_authed,
            auth_label,
            extra_env: env,
            unsupported_msg: "Muse CLI does not expose quota via ACP quota/status.",
        },
        now_ms,
    )
    .await
}

async fn probe_generic_acp(
    io: &dyn QuotaProbeIo,
    hint: Option<&ProviderSetupHint>,
    now_ms: i64,
) -> Option<ProviderProbeResult> {
    let hint = hint?;
    let cmd_raw = hint.custom_command.as_deref()?.trim();
    if cmd_raw.is_empty() {
        return None;
    }
    let meta = ProviderMeta {
        id: "acp",
        display_name: "ACP",
        sort_order: 70,
    };
    if !is_valid_acp_command(cmd_raw, &hint.custom_args) {
        return Some(status_only(
            meta,
            Some("Custom command"),
            Some("ACP"),
            QuotaReportStatus::Unsupported,
            "Custom ACP wrapper or invalid commands are not probed automatically for quota.",
            now_ms,
        ));
    }
    let candidate = Path::new(cmd_raw);
    let exe = if candidate.is_absolute() || candidate.components().count() > 1 {
        io.is_executable(candidate).then(|| candidate.to_path_buf())
    } else {
        io.find_binary(cmd_raw)
    };
    let Some(exe) = exe else {
        return Some(status_only(
            meta,
            Some("Custom command"),
            Some("ACP"),
            QuotaReportStatus::Unavailable,
            "Configured ACP command binary was not found.",
            now_ms,
        ));
    };
    let extra_env = hint
        .custom_env
        .iter()
        .filter(|(k, v)| is_allowed_extra_child_env(k, v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let req = AcpProbeRequest {
        exe,
        args: hint.custom_args.clone(),
        extra_env,
        allow_usage_slash: false,
        timeout: ACP_PROBE_TIMEOUT,
    };
    Some(match io.probe_acp(req).await {
        Ok(AcpProbeOutput::QuotaStatus(val)) => match parse_acp_quota_status(&val, "ACP") {
            Ok(parsed) => build_report(
                meta,
                Some("Custom command"),
                Some("ACP quota/status"),
                parsed,
                now_ms,
            ),
            Err(err) => status_only(
                meta,
                Some("Custom command"),
                Some("ACP quota/status"),
                QuotaReportStatus::Error,
                clean_label(&err),
                now_ms,
            ),
        },
        Ok(AcpProbeOutput::UsageReport(_)) | Ok(AcpProbeOutput::Unsupported) => status_only(
            meta,
            Some("Custom command"),
            Some("ACP"),
            QuotaReportStatus::Unsupported,
            "This ACP agent does not advertise the quota/status capability.",
            now_ms,
        ),
        Err(err) => status_only(
            meta,
            Some("Custom command"),
            Some("ACP"),
            QuotaReportStatus::Unavailable,
            format!("ACP quota unavailable: {}", clean_label(&err)),
            now_ms,
        ),
    })
}

async fn probe_one_provider(
    id: &str,
    io: &dyn QuotaProbeIo,
    hint: Option<&ProviderSetupHint>,
    gemini_quota_endpoint: Option<&str>,
    now_ms: i64,
) -> Option<ProviderProbeResult> {
    match id {
        "claude" => probe_claude(io, hint, now_ms).await,
        "codex" => probe_codex(io, hint, now_ms).await,
        "gemini" => probe_gemini(io, hint, gemini_quota_endpoint, now_ms).await,
        "grok" => probe_grok(io, now_ms).await,
        "agy" => probe_agy(io, hint, now_ms).await,
        "opencode" => probe_opencode(io, hint, now_ms).await,
        "muse" => probe_muse(io, hint, now_ms).await,
        "acp" => probe_generic_acp(io, hint, now_ms).await,
        _ => None,
    }
}

// ── TTL-cached single-flight collector ──────────────────────────────────────────────────────────

#[derive(Clone)]
struct LastGoodSample {
    buckets: Vec<NativeQuotaBucket>,
    plan_label: Option<String>,
    as_of_ms: i64,
}

#[derive(Clone)]
struct CachedProviderEntry {
    checked_at_ms: i64,
    visible: bool,
    display_name: String,
    last_good: Option<LastGoodSample>,
}

/// Result of one [`ProviderQuotaCollector::collect`] pass.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProviderQuotaCollectOutcome {
    pub deltas: Vec<CatalogDelta>,
    pub warnings: Vec<String>,
}

/// TTL-cached, single-flight collector probing available OSS providers in parallel.
pub struct ProviderQuotaCollector {
    io: Arc<dyn QuotaProbeIo>,
    ttl_ms: i64,
    gemini_quota_endpoint: Option<String>,
    cache: Mutex<BTreeMap<String, CachedProviderEntry>>,
    refresh_lock: tokio::sync::Mutex<()>,
}

impl Default for ProviderQuotaCollector {
    fn default() -> Self {
        Self::new(Arc::new(HostQuotaProbeIo::default()))
    }
}

impl ProviderQuotaCollector {
    pub fn new(io: Arc<dyn QuotaProbeIo>) -> Self {
        Self {
            io,
            ttl_ms: DEFAULT_QUOTA_CACHE_TTL_MS,
            gemini_quota_endpoint: None,
            cache: Mutex::new(BTreeMap::new()),
            refresh_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn with_ttl_ms(mut self, ttl_ms: i64) -> Self {
        self.ttl_ms = ttl_ms.max(0);
        self
    }

    /// Optional strict `https://` quota endpoint used when Gemini CLI OAuth credentials exist.
    ///
    /// Because this endpoint receives the user's Gemini OAuth `Bearer` token, callers must pass
    /// only a trusted Google API endpoint: URLs that fail [`is_strict_https_url`],
    /// [`parse_and_validate_probe_url`], or do not target a `*.googleapis.com` host are ignored.
    pub fn with_gemini_quota_endpoint(mut self, url: Option<String>) -> Self {
        self.gemini_quota_endpoint = url
            .map(|u| u.trim().to_string())
            .filter(|u| {
                is_strict_https_url(u)
                    && parse_and_validate_probe_url(u)
                        .is_ok_and(|(_, host, _)| host.ends_with(".googleapis.com"))
            });
        self
    }

    /// Probes available providers (optionally filtered to one `provider_id`), respecting the
    /// per-provider TTL unless `force` is `true`, and returns normalized [`CatalogDelta`]s.
    pub async fn collect(
        &self,
        setup_hints: &BTreeMap<String, ProviderSetupHint>,
        provider_filter: Option<&str>,
        force: bool,
        now_ms: i64,
        cancel: &CancellationToken,
    ) -> ProviderQuotaCollectOutcome {
        if cancel.is_cancelled() {
            return ProviderQuotaCollectOutcome::default();
        }
        let _guard = tokio::select! {
            biased;
            () = cancel.cancelled() => return ProviderQuotaCollectOutcome::default(),
            g = self.refresh_lock.lock() => g,
        };
        let now = now_ms.max(0);
        let filter = provider_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let targets: Vec<&'static str> = {
            let cache = lock_or_recover(&self.cache);
            OSS_PROVIDER_IDS
                .iter()
                .copied()
                .filter(|&id| filter.as_deref().is_none_or(|f| f == id))
                .filter(|&id| {
                    if force || self.ttl_ms == 0 {
                        return true;
                    }
                    match cache.get(id) {
                        Some(entry) => now.saturating_sub(entry.checked_at_ms) >= self.ttl_ms,
                        None => true,
                    }
                })
                .collect()
        };
        if targets.is_empty() {
            return ProviderQuotaCollectOutcome::default();
        }

        let mut set = tokio::task::JoinSet::new();
        for id in targets {
            let io = Arc::clone(&self.io);
            let hint = setup_hints.get(id).cloned();
            let gem_ep = self.gemini_quota_endpoint.clone();
            set.spawn(async move {
                let res = probe_one_provider(id, io.as_ref(), hint.as_ref(), gem_ep.as_deref(), now)
                    .await;
                (id, res)
            });
        }

        let mut gathered: BTreeMap<&'static str, Option<ProviderProbeResult>> = BTreeMap::new();
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    set.abort_all();
                    return ProviderQuotaCollectOutcome::default();
                }
                next = set.join_next() => match next {
                    Some(Ok((id, res))) => {
                        gathered.insert(id, res);
                    }
                    Some(Err(_)) => {}
                    None => break,
                }
            }
        }

        let mut outcome = ProviderQuotaCollectOutcome::default();
        let mut cache = lock_or_recover(&self.cache);
        for (id, maybe_res) in gathered {
            let prev = cache.get(id).cloned();
            match maybe_res {
                Some(mut res) => {
                    let mut next_good = prev.as_ref().and_then(|p| p.last_good.clone());
                    if res.report.status == QuotaReportStatus::Ok {
                        next_good = Some(LastGoodSample {
                            buckets: res.report.buckets.clone(),
                            plan_label: res.report.plan_label.clone(),
                            as_of_ms: res.report.as_of_ms.unwrap_or(now),
                        });
                    } else if matches!(
                        res.report.status,
                        QuotaReportStatus::RateLimited
                            | QuotaReportStatus::Error
                            | QuotaReportStatus::Unavailable
                            | QuotaReportStatus::AuthRequired
                    ) {
                        if let Some(ref good) = next_good {
                            if res.report.buckets.is_empty() {
                                res.report.buckets = good.buckets.clone();
                                res.report.as_of_ms = Some(good.as_of_ms);
                            }
                            if res.report.plan_label.is_none() {
                                res.report.plan_label = good.plan_label.clone();
                            }
                        }
                        if matches!(
                            res.report.status,
                            QuotaReportStatus::RateLimited | QuotaReportStatus::Error
                        ) {
                            if let Some(ref msg) = res.report.status_message {
                                outcome.warnings.push(format!("{}: {msg}", res.report.display_name));
                            }
                        }
                    }
                    let display_name = res.report.display_name.clone();
                    match build_provider_delta(id, res.report, res.constraints, false, now) {
                        Ok(delta) => {
                            outcome.deltas.push(delta);
                            cache.insert(
                                id.to_string(),
                                CachedProviderEntry {
                                    checked_at_ms: now,
                                    visible: true,
                                    display_name,
                                    last_good: next_good,
                                },
                            );
                        }
                        Err(err) => {
                            outcome.warnings.push(format!("{display_name}: {err}"));
                        }
                    }
                }
                None => {
                    if let Some(ref old) = prev {
                        if old.visible {
                            let hidden_report = NativeQuotaReport {
                                schema_version: PROVIDER_QUOTA_SCHEMA_VERSION,
                                provider_id: id.to_string(),
                                display_name: old.display_name.clone(),
                                sort_order: None,
                                plan_label: None,
                                auth_label: None,
                                source_label: None,
                                source_url: None,
                                status: QuotaReportStatus::Unavailable,
                                status_message: None,
                                as_of_ms: None,
                                checked_at_ms: now,
                                buckets: Vec::new(),
                            };
                            if let Ok(delta) =
                                build_provider_delta(id, hidden_report, Vec::new(), true, now)
                            {
                                outcome.deltas.push(delta);
                            }
                        }
                    }
                    cache.insert(
                        id.to_string(),
                        CachedProviderEntry {
                            checked_at_ms: now,
                            visible: false,
                            display_name: id.to_string(),
                            last_good: None,
                        },
                    );
                }
            }
        }
        outcome
    }
}

fn build_provider_delta(
    provider_id: &str,
    report: NativeQuotaReport,
    constraints: Vec<QuotaConstraint>,
    hidden: bool,
    now_ms: i64,
) -> Result<CatalogDelta, String> {
    let bucket_key =
        canonical_quota_bucket_key(provider_id, PROVIDER_QUOTA_SURFACE, PROVIDER_QUOTA_BUCKET_ID);
    let report_val = serde_json::to_value(&report).map_err(|e| e.to_string())?;
    let mut meta = Map::new();
    meta.insert(PROVIDER_QUOTA_META_KEY.to_string(), report_val);
    meta.insert("hidden".to_string(), Value::Bool(hidden));
    meta.insert("provider_enabled".to_string(), Value::Bool(!hidden));
    let profile = QuotaProfile {
        bucket_key,
        provider: provider_id.to_string(),
        surface: PROVIDER_QUOTA_SURFACE.to_string(),
        bucket_id: PROVIDER_QUOTA_BUCKET_ID.to_string(),
        display_name: report.display_name,
        pool_kind: QuotaPoolKind::Account,
        sharing_scope: SharingScope::Isolated,
        stale_after_ms: DEFAULT_PROVIDER_QUOTA_STALE_AFTER_MS,
        updated_ms: now_ms,
        errors_429_tracked: false,
        constraints,
        meta: Some(Value::Object(meta)),
        ..Default::default()
    }
    .normalized()?;
    let snapshots = if hidden || report.status != QuotaReportStatus::Ok {
        Vec::new()
    } else {
        snapshots_from_profile(&profile)
    };
    Ok(CatalogDelta {
        provider: provider_id.to_string(),
        discovered_at_ms: now_ms,
        replace_provider_models: false,
        models: Vec::new(),
        quota_profiles: vec![profile],
        quota_snapshots: snapshots,
        health_events: Vec::new(),
    })
}

#[cfg(test)]
mod tests;

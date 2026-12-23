//! Public types, traits, configuration, spec hashing, and timing helpers for [`super::PluginHost`].

use impromptu_core::plugin::{GroupConfigEntry, PluginSpec};
use impromptu_core::Event;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginRunState {
    Stopped,
    Starting,
    Running,
    Stopping,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRuntimeStatus {
    pub name: String,
    pub state: PluginRunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pgid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_heartbeat_ms: Option<i64>,
    pub restarts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub spec_hash: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lock_held: bool,
}

impl PluginRuntimeStatus {
    pub(super) fn stopped(name: impl Into<String>, spec_hash: u64, lock_held: bool) -> Self {
        Self {
            name: name.into(),
            state: PluginRunState::Stopped,
            pid: None,
            pgid: None,
            started_at_ms: None,
            last_heartbeat_ms: None,
            restarts: 0,
            last_error: None,
            spec_hash,
            lock_held,
        }
    }

    pub(super) fn error(
        name: impl Into<String>,
        spec_hash: u64,
        restarts: u32,
        last_error: impl Into<String>,
        last_heartbeat_ms: Option<i64>,
        lock_held: bool,
    ) -> Self {
        Self {
            state: PluginRunState::Error,
            restarts,
            last_error: Some(last_error.into()),
            last_heartbeat_ms,
            ..Self::stopped(name, spec_hash, lock_held)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesiredPluginEntry {
    pub name: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub removed: bool,
    pub source: String,
}

pub trait DesiredPluginSource: Send + Sync {
    fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String>;
    fn ensure_tables(&self, spec: &PluginSpec) -> Result<(), String>;
}

pub trait EmitSink: Send + Sync {
    fn emit_plugin_event(&self, plugin: &str, event: Event) -> Result<(), String>;
    fn emit_status(&self, _status: &PluginRuntimeStatus) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct PluginHostConfig {
    pub agent_id: String,
    pub principal: Option<String>,
    pub cfg_path: Option<PathBuf>,
    /// Optional user `config.toml` overlaid onto `cfg_path` during reconciliation when `cfg_path`
    /// points to a bundle-default config (e.g. `state_dir()/imp.default.toml`) or base file,
    /// preserving bundle defaults (`grant_manifest = true`) while reflecting live user edits.
    pub user_cfg_path: Option<PathBuf>,
    pub lock_path: Option<PathBuf>,
    pub extra_env: BTreeMap<String, String>,
    pub plugin_configs: BTreeMap<String, serde_json::Value>,
    pub group_configs: BTreeMap<String, GroupConfigEntry>,
    pub shutdown_grace: Duration,
    pub term_grace: Duration,
    pub backoff_base: Duration,
    pub backoff_cap: Duration,
    pub max_rapid_crashes: u32,
    pub stable_uptime: Duration,
    pub tick_interval: Duration,
}

impl Default for PluginHostConfig {
    fn default() -> Self {
        Self {
            agent_id: "plugin-host".into(),
            principal: None,
            cfg_path: None,
            user_cfg_path: None,
            lock_path: None,
            extra_env: BTreeMap::new(),
            plugin_configs: BTreeMap::new(),
            group_configs: BTreeMap::new(),
            shutdown_grace: Duration::from_millis(500),
            term_grace: Duration::from_millis(1000),
            backoff_base: Duration::from_secs(1),
            backoff_cap: Duration::from_secs(16),
            max_rapid_crashes: 5,
            stable_uptime: Duration::from_secs(30),
            tick_interval: Duration::from_secs(1),
        }
    }
}

pub(super) fn host_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub(super) fn backoff_delay(base: Duration, cap: Duration, rapid_crashes: u32) -> Duration {
    let shift = rapid_crashes.saturating_sub(1).min(16);
    base.saturating_mul(1u32 << shift).min(cap)
}

fn fnv1a_bytes(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x100000001b3);
    }
    *hash ^= 0xff;
    *hash = hash.wrapping_mul(0x100000001b3);
}

fn fnv1a_str(hash: &mut u64, s: &str) {
    fnv1a_bytes(hash, s.as_bytes());
}

/// Hashes only process-spawn/security-boundary properties (excludes live-reloadable `config` and
/// `group_configs`). When [`compute_spawn_hash`] matches across reconciles and the child advertises
/// `config/reload`, [`super::PluginHost`] reloads config and `[[groups]]` toggles in place without
/// restarting the child process.
pub fn compute_spawn_hash(spec: &PluginSpec, extra_env: &BTreeMap<String, String>) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    fnv1a_str(&mut h, &spec.name);
    fnv1a_str(&mut h, spec.version.as_deref().unwrap_or(""));
    for c in &spec.cmd {
        fnv1a_str(&mut h, c);
    }
    fnv1a_str(&mut h, if spec.cmd_overridden { "cmd:override" } else { "cmd:default" });
    fnv1a_str(&mut h, &spec.cwd.to_string_lossy());
    let mut merged_env = spec.env.clone();
    for (k, v) in extra_env {
        merged_env.insert(k.clone(), v.clone());
    }
    for (k, v) in &merged_env {
        fnv1a_str(&mut h, k);
        fnv1a_str(&mut h, v);
    }
    for cap in spec.allowed.as_strings() {
        fnv1a_str(&mut h, &cap);
    }
    for item in spec
        .emit_allow
        .iter()
        .chain(spec.tables_allow.iter())
        .chain(spec.read_tables.iter())
        .chain(spec.write_tables.iter())
    {
        fnv1a_str(&mut h, item);
    }
    if let Ok(json_tables) = serde_json::to_string(&spec.tables) {
        fnv1a_str(&mut h, &json_tables);
    }
    if let Ok(json_access) = serde_json::to_string(&spec.table_access) {
        fnv1a_str(&mut h, &json_access);
    }
    fnv1a_bytes(
        &mut h,
        &[
            u8::from(spec.handshake.unwrap_or(false)),
            u8::from(spec.handshake.is_some()),
        ],
    );
    fnv1a_bytes(
        &mut h,
        &spec.handshake_timeout_ms.unwrap_or(0).to_le_bytes(),
    );
    h
}

pub fn compute_spec_hash(spec: &PluginSpec, extra_env: &BTreeMap<String, String>) -> u64 {
    let mut h = compute_spawn_hash(spec, extra_env);
    if !spec.config.is_null() {
        if let Ok(json_cfg) = serde_json::to_string(&spec.config) {
            fnv1a_str(&mut h, &json_cfg);
        }
    }
    if !spec.group_configs.is_empty() {
        if let Ok(json_groups) = serde_json::to_string(&spec.group_configs) {
            fnv1a_str(&mut h, &json_groups);
        }
    }
    h
}

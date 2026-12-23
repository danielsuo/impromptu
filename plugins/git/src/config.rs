//! Strict `[plugins.git]` and `[plugins.git.snapshots]` configuration.

use crate::contract::{
    DEFAULT_MAX_BLOB_BYTES, DEFAULT_MAX_MANIFEST_FILES, DEFAULT_MAX_PATCH_BYTES, PROVIDER_ID,
};
use impromptu_core::config::{load_config_json, state_dir as default_core_state_dir};
use impromptu_core::plugin::lifecycle::PLUGIN_POLICY_KEYS;
use impromptu_core::plugin::{resolve_named_plugin_group, GroupConfigEntry};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Default per-command Git subprocess timeout in milliseconds (`specs/diff-mode.md` §4.4).
pub const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 15_000;
/// Minimum allowed per-command timeout in milliseconds.
pub const MIN_COMMAND_TIMEOUT_MS: u64 = 100;
/// Minimum allowed `max_patch_bytes` bound.
pub const MIN_PATCH_BYTES: usize = 1_024;
/// Default maximum retained snapshots per `change_key` (`specs/diff-mode.md` §5.2).
pub const DEFAULT_MAX_SNAPSHOTS_PER_CHANGE: usize = 50;
/// Default snapshot retention age in days (`specs/diff-mode.md` §5.2).
pub const DEFAULT_SNAPSHOT_RETENTION_DAYS: u32 = 30;

fn default_git_bin() -> String {
    "git".to_string()
}

fn default_command_timeout_ms() -> u64 {
    DEFAULT_COMMAND_TIMEOUT_MS
}

fn default_max_manifest_files() -> usize {
    DEFAULT_MAX_MANIFEST_FILES
}

fn default_max_patch_bytes() -> usize {
    DEFAULT_MAX_PATCH_BYTES
}

fn default_max_blob_bytes() -> usize {
    DEFAULT_MAX_BLOB_BYTES
}

fn default_plugin_roots() -> Vec<String> {
    vec!["plugins".to_string()]
}

fn default_max_snapshots_per_change() -> usize {
    DEFAULT_MAX_SNAPSHOTS_PER_CHANGE
}

fn default_retention_days() -> u32 {
    DEFAULT_SNAPSHOT_RETENTION_DAYS
}

/// Retention settings under `[plugins.git.snapshots]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SnapshotConfig {
    /// Maximum retained snapshots per `change_key` (default `50`, minimum `1`).
    #[serde(default = "default_max_snapshots_per_change")]
    pub max_snapshots_per_change: usize,
    /// Maximum age in days for retained snapshots (`0` disables age-based pruning; default `30`).
    #[serde(default = "default_retention_days")]
    pub retention_days: u32,
}

impl Default for SnapshotConfig {
    fn default() -> Self {
        Self {
            max_snapshots_per_change: default_max_snapshots_per_change(),
            retention_days: default_retention_days(),
        }
    }
}

/// Strict declarative configuration for `[plugins.git]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GitConfig {
    /// Git executable name or path (default `"git"`).
    #[serde(default = "default_git_bin")]
    pub git_bin: String,
    /// Directory roots permitted for explicit `repo_root` overrides.
    /// When empty, explicit `repo_root` values must lie inside the runtime `cwd`.
    #[serde(default)]
    pub allowed_roots: Vec<PathBuf>,
    /// Optional state directory override holding read-only sidecar snapshots
    /// under `<state_dir>/git/snapshots/`.
    #[serde(default)]
    pub state_dir: Option<PathBuf>,
    /// Per-command Git subprocess timeout in milliseconds (default `15_000`).
    #[serde(default = "default_command_timeout_ms")]
    pub command_timeout_ms: u64,
    /// Maximum changed files indexed per `ChangeSnapshot` (default `10_000`).
    #[serde(default = "default_max_manifest_files")]
    pub max_manifest_files: usize,
    /// Maximum raw unified patch bytes indexed per `ChangeSnapshot` (default 50 MiB).
    #[serde(default = "default_max_patch_bytes")]
    pub max_patch_bytes: usize,
    /// Maximum inline blob payload bytes returned with `blob:<sha256>` (default 2 MiB).
    #[serde(default = "default_max_blob_bytes")]
    pub max_blob_bytes: usize,
    /// Repository-relative plugin root prefixes for generated frontend `dist/` classification.
    #[serde(default = "default_plugin_roots")]
    pub plugin_roots: Vec<String>,
    /// Local snapshot retention bounds (`[plugins.git.snapshots]`).
    #[serde(default)]
    pub snapshots: SnapshotConfig,
}

impl Default for GitConfig {
    fn default() -> Self {
        Self {
            git_bin: default_git_bin(),
            allowed_roots: Vec::new(),
            state_dir: None,
            command_timeout_ms: default_command_timeout_ms(),
            max_manifest_files: default_max_manifest_files(),
            max_patch_bytes: default_max_patch_bytes(),
            max_blob_bytes: default_max_blob_bytes(),
            plugin_roots: default_plugin_roots(),
            snapshots: SnapshotConfig::default(),
        }
    }
}

impl GitConfig {
    /// Validates all configuration bounds and executable/path hygiene at the boundary.
    pub fn validate(&self) -> Result<(), String> {
        let bin = self.git_bin.trim();
        if bin.is_empty() || bin.starts_with('-') || self.git_bin.chars().any(char::is_control) {
            return Err(format!(
                "invalid [plugins.git].git_bin '{}': must be non-empty without leading '-' or control chars",
                self.git_bin
            ));
        }
        if self.command_timeout_ms < MIN_COMMAND_TIMEOUT_MS {
            return Err(format!(
                "invalid [plugins.git].command_timeout_ms {}: must be >= {MIN_COMMAND_TIMEOUT_MS}",
                self.command_timeout_ms
            ));
        }
        if self.max_manifest_files == 0 {
            return Err("invalid [plugins.git].max_manifest_files: must be >= 1".into());
        }
        if self.max_patch_bytes < MIN_PATCH_BYTES {
            return Err(format!(
                "invalid [plugins.git].max_patch_bytes {}: must be >= {MIN_PATCH_BYTES}",
                self.max_patch_bytes
            ));
        }
        if self.max_blob_bytes == 0 {
            return Err("invalid [plugins.git].max_blob_bytes: must be >= 1".into());
        }
        if self.snapshots.max_snapshots_per_change == 0 {
            return Err(
                "invalid [plugins.git.snapshots].max_snapshots_per_change: must be >= 1".into(),
            );
        }
        for root in &self.allowed_roots {
            let s = root.to_string_lossy();
            if s.is_empty() || s.starts_with('-') || s.chars().any(char::is_control) {
                return Err(format!("invalid [plugins.git].allowed_roots entry '{s}'"));
            }
        }
        if let Some(sd) = &self.state_dir {
            let s = sd.to_string_lossy();
            if s.is_empty() || s.starts_with('-') || s.chars().any(char::is_control) {
                return Err(format!("invalid [plugins.git].state_dir '{s}'"));
            }
        }
        for prefix in &self.plugin_roots {
            if prefix.is_empty()
                || prefix.starts_with('/')
                || prefix.starts_with('-')
                || prefix.contains("..")
                || prefix.contains('\\')
                || prefix.chars().any(char::is_control)
            {
                return Err(format!(
                    "invalid [plugins.git].plugin_roots entry '{prefix}'"
                ));
            }
        }
        Ok(())
    }

    pub fn command_timeout(&self) -> Duration {
        Duration::from_millis(self.command_timeout_ms.max(MIN_COMMAND_TIMEOUT_MS))
    }

    pub fn effective_state_dir(&self) -> PathBuf {
        self.state_dir
            .clone()
            .unwrap_or_else(default_core_state_dir)
    }

    pub fn plugin_root_refs(&self) -> Vec<&str> {
        self.plugin_roots.iter().map(String::as_str).collect()
    }
}

fn strip_policy_keys(
    raw: &Value,
    label: &str,
) -> Result<(Option<bool>, Map<String, Value>), String> {
    match raw {
        Value::Null => Ok((None, Map::new())),
        Value::Object(obj) => {
            let mut enabled = None;
            let mut out = Map::new();
            for (k, v) in obj {
                if k == "enabled" {
                    let b = v.as_bool().ok_or_else(|| {
                        format!("invalid {label}.enabled: expected boolean, got {v}")
                    })?;
                    enabled = Some(b);
                } else if PLUGIN_POLICY_KEYS.contains(&k.as_str()) {
                    continue;
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
            Ok((enabled, out))
        }
        other => Err(format!("invalid {label}: expected object, got {other}")),
    }
}

fn merge_objects(dst: &mut Map<String, Value>, src: Map<String, Value>) {
    for (k, v) in src {
        if let (Some(Value::Object(existing)), Value::Object(incoming)) =
            (dst.get_mut(&k), v.clone())
        {
            merge_objects(existing, incoming);
        } else {
            dst.insert(k, v);
        }
    }
}

/// Inputs for resolving `[plugins.git]` across config file, host `config`, and `group_configs`.
pub struct ConfigResolveInput<'a> {
    pub cfg_path: Option<&'a Path>,
    pub host_state_dir: Option<&'a Path>,
    pub plugin_config: &'a Value,
    pub group_configs: &'a BTreeMap<String, GroupConfigEntry>,
}

/// Resolves `(enabled, GitConfig)` failing closed on unknown fields or invalid bounds.
pub fn resolve_git_config(input: ConfigResolveInput<'_>) -> Result<(bool, GitConfig), String> {
    let mut enabled = true;
    let mut merged = Map::new();

    if let Some(path) = input.cfg_path.filter(|p| p.exists()) {
        let doc = load_config_json(path)?;
        let entry =
            resolve_named_plugin_group(doc.as_object(), "agent", PROVIDER_ID, true, None, None)?;
        enabled = entry.enabled;
        let (_, file_map) = strip_policy_keys(&entry.config, "[plugins.git]")?;
        merge_objects(&mut merged, file_map);
    }

    let (top_enabled, top_map) = strip_policy_keys(input.plugin_config, "hello/reload config")?;
    if let Some(b) = top_enabled {
        enabled = b;
    }
    merge_objects(&mut merged, top_map);

    if let Some(entry) = input.group_configs.get(PROVIDER_ID) {
        enabled = entry.enabled;
        let (grp_enabled, grp_map) = strip_policy_keys(&entry.config, "[plugins.git] group")?;
        if let Some(b) = grp_enabled {
            enabled = enabled && b;
        }
        merge_objects(&mut merged, grp_map);
    }

    if !enabled {
        return Ok((false, GitConfig::default()));
    }

    let has_explicit_state_dir = merged.get("state_dir").is_some_and(|v| !v.is_null());
    let mut cfg: GitConfig = serde_json::from_value(Value::Object(merged))
        .map_err(|e| format!("invalid [plugins.git] config: {e}"))?;
    if !has_explicit_state_dir {
        if let Some(sd) = input.host_state_dir {
            cfg.state_dir = Some(sd.to_path_buf());
        }
    }
    cfg.validate()?;
    Ok((true, cfg))
}

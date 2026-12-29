//! Filesystem-backed [`ConfigProvider`] and [`RuntimeConfigProvider`] implementation
//! (`specs/packages.md` §§2.1, 5.3, 7.3 `W4.1a`).

use impromptu_core::pkg::runtime::{
    opt_trimmed, prepare_merged_config_for_save, ConfigFormat, ConfigProvider, ConfigSnapshot,
    RuntimeConfigProvider, RuntimePaths, SpawnLineage,
};
use impromptu_core::RefFut;
use serde_json::{Map, Value};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

fn xdg_path(env_key: &str, fallback: Option<PathBuf>, default_base: &str, sub: &str) -> PathBuf {
    std::env::var_os(env_key)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or(fallback)
        .unwrap_or_else(|| PathBuf::from(default_base))
        .join(sub)
}

/// Resolves the default operator `config.toml` path from `XDG_CONFIG_HOME` / OS config dir.
pub fn default_config_path() -> PathBuf {
    xdg_path(
        "XDG_CONFIG_HOME",
        dirs::config_dir(),
        ".config",
        "impromptu/config.toml",
    )
}

/// Resolves the default operator state directory from `XDG_STATE_HOME` / OS state dir.
pub fn default_state_dir() -> PathBuf {
    let fallback = dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")));
    xdg_path("XDG_STATE_HOME", fallback, "/tmp", "impromptu")
}

/// Resolves the full [`RuntimePaths`] layout from the host environment and optional `--config`.
pub fn resolve_runtime_paths(explicit_config: Option<&Path>) -> RuntimePaths {
    let config_path = explicit_config
        .map(Path::to_path_buf)
        .unwrap_or_else(default_config_path);
    let mut paths = RuntimePaths::from_config_and_state(config_path, default_state_dir());
    paths.cache_dir = std::env::var_os("XDG_CACHE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::cache_dir)
        .map(|base| base.join("impromptu"));
    paths.repo_root = std::env::var_os("IMP_REPO_ROOT")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    paths
}

/// Captures [`SpawnLineage`] from `IMP_PARENT_AGENT_ID` and `IMP_SPAWN_DEPTH`.
pub fn current_spawn_lineage() -> SpawnLineage {
    let parent_agent_id = std::env::var("IMP_PARENT_AGENT_ID")
        .ok()
        .and_then(|raw| opt_trimmed(Some(&raw)));
    let spawn_depth = std::env::var("IMP_SPAWN_DEPTH")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .unwrap_or(0);
    SpawnLineage {
        parent_agent_id,
        spawn_depth,
    }
}

pub use super::fs_io::{write_file_atomic, write_file_atomic_mode};

fn load_snapshot_sync(paths: &RuntimePaths) -> Result<ConfigSnapshot, String> {
    let Some(cfg_path) = paths.config_path.as_deref() else {
        return Ok(ConfigSnapshot::empty(paths.clone()));
    };
    let raw = match fs::read_to_string(cfg_path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(ConfigSnapshot::empty(paths.clone()));
        }
        Err(err) => return Err(format!("failed to read {}: {err}", cfg_path.display())),
    };
    let format = ConfigFormat::from_path(cfg_path);
    ConfigSnapshot::parse_str(&raw, format, paths.clone())
        .map_err(|err| format!("{}: {err}", cfg_path.display()))
}

fn save_snapshot_sync(
    paths: &RuntimePaths,
    next: &Value,
    existing: Option<&Value>,
) -> Result<ConfigSnapshot, String> {
    let cfg_path = paths
        .config_path
        .as_deref()
        .ok_or_else(|| "cannot save config: RuntimePaths.config_path is not set".to_string())?;
    let format = ConfigFormat::from_path(cfg_path);
    // Fail closed if an existing config file is unreadable or corrupt rather than
    // silently treating it as empty and dropping secrets during [REDACTED] restoration.
    let loaded_existing;
    let base = match existing {
        Some(val) => val,
        None => {
            loaded_existing = match fs::read_to_string(cfg_path) {
                Ok(raw) if raw.trim().is_empty() => Value::Object(Map::new()),
                Ok(raw) => impromptu_core::pkg::runtime::parse_config_str(
                    Some(format.as_str()),
                    &raw,
                )
                .map_err(|err| {
                    format!(
                        "failed to parse existing config {} before save: {err}",
                        cfg_path.display()
                    )
                })?,
                Err(err) if err.kind() == ErrorKind::NotFound => Value::Object(Map::new()),
                Err(err) => {
                    return Err(format!(
                        "failed to read existing config {} before save: {err}",
                        cfg_path.display()
                    ));
                }
            };
            &loaded_existing
        }
    };
    let (merged, rendered) = prepare_merged_config_for_save(next, base, format)?;
    let snapshot = ConfigSnapshot::from_root(merged, paths.clone(), format, true)?;
    write_file_atomic(cfg_path, rendered.as_bytes())?;
    Ok(snapshot)
}

/// Host filesystem-backed [`ConfigProvider`] and [`RuntimeConfigProvider`].
///
/// Holds an immutable [`ConfigSnapshot`] so `config_value`, `package_enabled`,
/// `slot_enabled`, and borrowed `provider_for(&self) -> Option<&str>` never observe
/// torn reads. Call [`Self::reload`], [`Self::reloaded`], or
/// [`RuntimeConfigProvider::reload_snapshot`] to observe subsequent disk changes.
#[derive(Debug, Clone, PartialEq)]
pub struct FsConfigProvider {
    snapshot: ConfigSnapshot,
}

impl FsConfigProvider {
    /// Loads configuration using host-resolved [`RuntimePaths`] and an optional explicit path.
    pub fn load(explicit_config: Option<&Path>) -> Result<Self, String> {
        Self::load_with_paths(resolve_runtime_paths(explicit_config))
    }

    /// Loads configuration from an explicit `config_path` and the default host state dir.
    pub fn load_from_path(config_path: &Path) -> Result<Self, String> {
        Self::load(Some(config_path))
    }

    /// Loads configuration strictly from caller-supplied [`RuntimePaths`].
    pub fn load_with_paths(paths: RuntimePaths) -> Result<Self, String> {
        Ok(Self {
            snapshot: load_snapshot_sync(&paths)?,
        })
    }

    /// Wraps an already-validated [`ConfigSnapshot`] without touching disk.
    pub fn from_snapshot(snapshot: ConfigSnapshot) -> Self {
        Self { snapshot }
    }

    /// Re-reads the config file from disk and returns a new provider.
    pub fn reloaded(&self) -> Result<Self, String> {
        Self::load_with_paths(self.snapshot.paths().clone())
    }

    /// Re-reads the config file in place, preserving the prior snapshot on error.
    pub fn reload(&mut self) -> Result<(), String> {
        self.snapshot = load_snapshot_sync(self.snapshot.paths())?;
        Ok(())
    }

    /// Synchronously validates, restores `[REDACTED]` secrets, and atomically writes config.
    pub fn save_sync(&self, next: &Value, existing: Option<&Value>) -> Result<ConfigSnapshot, String> {
        save_snapshot_sync(self.snapshot.paths(), next, existing)
    }

    /// Synchronously saves config and updates this provider's in-memory snapshot.
    pub fn save_and_reload(
        &mut self,
        next: &Value,
        existing: Option<&Value>,
    ) -> Result<&ConfigSnapshot, String> {
        self.snapshot = self.save_sync(next, existing)?;
        Ok(&self.snapshot)
    }
}

impl ConfigProvider for FsConfigProvider {
    fn config_value(&self, key: &str) -> Option<Value> {
        self.snapshot.config_value(key)
    }

    fn package_enabled(&self, package: &str) -> Option<bool> {
        self.snapshot.package_enabled(package)
    }

    fn slot_enabled(&self, package: &str, slot_addr: &str) -> Option<bool> {
        self.snapshot.slot_enabled(package, slot_addr)
    }

    fn provider_for(&self, contract: &str) -> Option<&str> {
        self.snapshot.provider_for(contract)
    }
}

impl RuntimeConfigProvider for FsConfigProvider {
    fn paths(&self) -> &RuntimePaths {
        self.snapshot.paths()
    }

    fn snapshot(&self) -> &ConfigSnapshot {
        &self.snapshot
    }

    fn reload_snapshot(&self) -> RefFut<'_, Result<ConfigSnapshot, String>> {
        let paths = self.snapshot.paths().clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || load_snapshot_sync(&paths))
                .await
                .map_err(|err| format!("config reload task failed: {err}"))?
        })
    }

    fn save_config<'a>(
        &'a self,
        next: &'a Value,
        existing: Option<&'a Value>,
    ) -> RefFut<'a, Result<ConfigSnapshot, String>> {
        let paths = self.snapshot.paths().clone();
        let next = next.clone();
        let existing = existing.cloned();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                save_snapshot_sync(&paths, &next, existing.as_ref())
            })
            .await
            .map_err(|err| format!("config save task failed: {err}"))?
        })
    }

    fn write_atomic<'a>(
        &'a self,
        path: &'a Path,
        content: &'a [u8],
        force_0600: bool,
    ) -> RefFut<'a, Result<(), String>> {
        let path = path.to_path_buf();
        let bytes = content.to_vec();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || write_file_atomic_mode(&path, &bytes, force_0600))
                .await
                .map_err(|err| format!("atomic write task failed: {err}"))?
        })
    }

    fn resolve_path(&self, raw: &str) -> Option<PathBuf> {
        match self.snapshot.paths().repo_root.as_deref() {
            Some(repo) => super::fs_io::resolve_path_with_roots(raw, &[("//", repo)]),
            None => super::fs_io::resolve_path_with_roots(raw, &[]),
        }
    }
}

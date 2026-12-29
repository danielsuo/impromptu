//! Pure zero-I/O runtime config, path, and mounted-slot contracts (`specs/packages.md`
//! §§2.1, 2.7, 2.8, 5.3, 5.5, 7.3 `W4.1a`).
//!
//! Re-exports the canonical [`ConfigProvider`] and [`ExecPlugins`] traits from
//! [`super::hooks`] (single source of truth) and adds dyn-compatible [`RefFut`]
//! host supertraits ([`RuntimeConfigProvider`], [`RuntimeExecPlugins`]), pure data
//! structs, and pure config/path helpers with zero filesystem, network, process,
//! or environment access.

use super::error::{PkgError, PkgErrorCode};
use super::manifest::SlotKind;
use super::ui_types::{is_proto_segment, TrustRing};
use crate::plugin::lifecycle::{ConfigReloadParams, ConfigReloadResult, GroupConfigEntry};
use crate::plugin::manifest::PluginSpec;
use crate::plugin::protocol::{LayoutDescriptor, TableDecl, WidgetDescriptor};
use crate::RefFut;
use ::core::net::{IpAddr, SocketAddr};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

pub use super::hooks::{ConfigProvider, ExecPlugins};
pub use crate::plugin::manifest::reject_legacy_plugin_config_keys;

pub const TRUSTED_CONFIG_PATH: &str = "config_path";
pub const TRUSTED_TIMEOUT_SECS: &str = "timeout_secs";
pub const TRUSTED_TRACE_ID: &str = "trace_id";
pub const DEFAULT_TIMEOUT_SECS: u64 = 30;
pub const DEFAULT_RELOAD_TIMEOUT_MS: u64 = 5_000;
pub const PACKAGES_PROVIDERS_KEY: &str = "providers";

const REDACTED_PLACEHOLDER: &str = "[REDACTED]";
const REDACTED_PRIVATE_KEY_PLACEHOLDER: &str = "[REDACTED_PRIVATE_KEY]";

/// Serialization format for an operator configuration document.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ConfigFormat {
    #[default]
    Toml,
    Json,
    Jsonc,
}

impl ConfigFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Toml => "toml",
            Self::Json => "json",
            Self::Jsonc => "jsonc",
        }
    }

    pub const fn is_json(self) -> bool {
        matches!(self, Self::Json | Self::Jsonc)
    }

    pub fn from_path(path: &Path) -> Self {
        match path.extension().and_then(|e| e.to_str()) {
            Some(ext) if ext.eq_ignore_ascii_case("json") => Self::Json,
            Some(ext) if ext.eq_ignore_ascii_case("jsonc") => Self::Jsonc,
            _ => Self::Toml,
        }
    }

    pub fn parse_label(label: Option<&str>) -> Result<Self, String> {
        let Some(raw) = label.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::Toml);
        };
        if raw.eq_ignore_ascii_case("toml") {
            Ok(Self::Toml)
        } else if raw.eq_ignore_ascii_case("json") {
            Ok(Self::Json)
        } else if raw.eq_ignore_ascii_case("jsonc") {
            Ok(Self::Jsonc)
        } else {
            Err(format!(
                "unsupported config format '{raw}' (expected 'toml', 'json', or 'jsonc')"
            ))
        }
    }
}

/// Pure, pre-resolved host directory and file layout (zero environment or disk access).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimePaths {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<PathBuf>,
    pub config_root: PathBuf,
    pub state_dir: PathBuf,
    pub packages_dir: PathBuf,
    pub protocols_dir: PathBuf,
    pub lockfile_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_roots: Vec<PathBuf>,
}

impl RuntimePaths {
    /// Builds canonical paths from a config root directory and state directory.
    pub fn from_roots(config_root: PathBuf, state_dir: PathBuf) -> Self {
        let packages_dir = config_root.join("packages");
        let protocols_dir = config_root.join("protocols");
        let lockfile_path = config_root.join("packages.lock.toml");
        Self {
            config_path: None,
            config_root,
            state_dir,
            packages_dir,
            protocols_dir,
            lockfile_path,
            cache_dir: None,
            repo_root: None,
            plugin_roots: Vec::new(),
        }
    }

    /// Builds canonical paths anchored at an explicit `config_path` and `state_dir`.
    pub fn from_config_and_state(config_path: PathBuf, state_dir: PathBuf) -> Self {
        let config_root = config_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let mut paths = Self::from_roots(config_root, state_dir);
        paths.config_path = Some(config_path);
        paths
    }

    pub fn package_dir(&self, name: &str) -> PathBuf {
        self.packages_dir.join(name)
    }

    /// Resolves a sibling database path adjacent to `store_path`, falling back to
    /// `self.state_dir` when `store_path` is empty.
    pub fn sibling_db_path_for_store(&self, store_path: &Path, filename: &str) -> PathBuf {
        match store_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(filename),
            _ if store_path.as_os_str().is_empty() => self.state_dir.join(filename),
            _ => PathBuf::from(filename),
        }
    }

    /// Resolves the sibling `traces.db` path adjacent to `store_path`.
    pub fn traces_db_path_for_store(&self, store_path: &Path) -> PathBuf {
        self.sibling_db_path_for_store(store_path, "traces.db")
    }

    /// Pure prefix-based path resolution against `extra_roots` and `self.repo_root`
    /// (for `//`-prefixed paths), without shell or environment expansion.
    pub fn resolve_prefixed_path(&self, raw: &str, extra_roots: &[(&str, &Path)]) -> Option<PathBuf> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(mapped) =
            extra_roots.iter().find_map(|&(pfx, root)| trimmed.strip_prefix(pfx).map(|t| root.join(t)))
        {
            return Some(mapped);
        }
        if let (Some(repo), Some(tail)) = (self.repo_root.as_deref(), trimmed.strip_prefix("//")) {
            return Some(repo.join(tail));
        }
        Some(PathBuf::from(trimmed))
    }
}

/// Per-package enable and per-slot toggle table (`[packages.<name>]`, `specs/packages.md` §5.3).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackageToggleConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub slots: BTreeMap<String, bool>,
}

/// Validated `[packages]` section (`[packages.providers]` + `[packages.<name>]`,
/// `specs/packages.md` §5.3).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackagesConfig {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub packages: BTreeMap<String, PackageToggleConfig>,
}

impl PackagesConfig {
    /// Parses and validates `[packages]` from a config root JSON object fail-closed.
    pub fn from_config_root(root: &Value) -> Result<Self, String> {
        let root_obj = root
            .as_object()
            .ok_or_else(|| "config root must be a table/object".to_string())?;
        let Some(pkgs_val) = root_obj.get("packages") else {
            return Ok(Self::default());
        };
        let pkgs_obj = pkgs_val
            .as_object()
            .ok_or_else(|| "invalid [packages]: expected a table/object".to_string())?;

        let mut out = Self::default();
        for (name, val) in pkgs_obj {
            let trimmed_name = name.trim();
            if trimmed_name.is_empty()
                || trimmed_name != name
                || name.chars().any(char::is_control)
                || is_proto_segment(name)
            {
                return Err(format!("invalid [packages] entry key '{name}'"));
            }
            if name == PACKAGES_PROVIDERS_KEY {
                let prov_obj = val.as_object().ok_or_else(|| {
                    "invalid [packages.providers]: expected a table/object".to_string()
                })?;
                for (contract, provider_val) in prov_obj {
                    let c = contract.trim();
                    if c.is_empty()
                        || c != contract
                        || contract.chars().any(char::is_control)
                        || is_proto_segment(contract)
                    {
                        return Err(format!(
                            "invalid [packages.providers] contract key '{contract}'"
                        ));
                    }
                    let raw_provider = provider_val.as_str().ok_or_else(|| {
                        format!(
                            "invalid [packages.providers].{contract}: expected a non-empty string"
                        )
                    })?;
                    let provider = raw_provider.trim();
                    if provider.is_empty()
                        || provider.chars().any(char::is_control)
                        || is_proto_segment(provider)
                    {
                        return Err(format!(
                            "invalid [packages.providers].{contract}: provider must be a non-empty valid name"
                        ));
                    }
                    out.providers.insert(contract.clone(), provider.to_string());
                }
                continue;
            }

            if !val.is_object() {
                return Err(format!(
                    "invalid [packages.{name}]: expected a table/object"
                ));
            }
            let entry: PackageToggleConfig = serde_json::from_value(val.clone())
                .map_err(|e| format!("invalid [packages.{name}]: {e}"))?;
            for slot_addr in entry.slots.keys() {
                let s = slot_addr.trim();
                if s.is_empty()
                    || s != slot_addr
                    || slot_addr.chars().any(char::is_control)
                    || slot_addr.split('/').any(|seg| seg.is_empty() || is_proto_segment(seg))
                {
                    return Err(format!(
                        "invalid [packages.{name}.slots] key '{slot_addr}'"
                    ));
                }
            }
            out.packages.insert(name.clone(), entry);
        }
        Ok(out)
    }

    pub fn package_enabled(&self, package: &str) -> Option<bool> {
        if package == PACKAGES_PROVIDERS_KEY {
            return None;
        }
        self.packages.get(package).and_then(|entry| entry.enabled)
    }

    /// Looks up a slot override by `<slot>`, `<slot>/<id>`, or `<package>/<slot>[/<id>]`.
    pub fn slot_enabled(&self, package: &str, slot_addr: &str) -> Option<bool> {
        if package == PACKAGES_PROVIDERS_KEY {
            return None;
        }
        let addr = slot_addr.trim();
        if addr.is_empty() {
            return None;
        }
        let entry = self.packages.get(package)?;
        if let Some(&enabled) = entry.slots.get(addr) {
            return Some(enabled);
        }
        let stripped = addr.strip_prefix(package)?.strip_prefix('/')?;
        entry.slots.get(stripped).copied()
    }

    pub fn provider_for(&self, contract: &str) -> Option<&str> {
        self.providers.get(contract).map(String::as_str)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfigSnapshot {
    root: Value,
    paths: RuntimePaths,
    #[serde(default)]
    format: ConfigFormat,
    #[serde(default)]
    exists: bool,
}

/// Immutable, validated snapshot of an operator configuration document.
///
/// Guarantees `root` is a JSON object and `packages` is derived fail-closed from `root`,
/// so all [`ConfigProvider`] lookups on a single snapshot are mutually consistent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawConfigSnapshot")]
pub struct ConfigSnapshot {
    root: Value,
    #[serde(skip_serializing)]
    packages: PackagesConfig,
    paths: RuntimePaths,
    format: ConfigFormat,
    exists: bool,
}

impl TryFrom<RawConfigSnapshot> for ConfigSnapshot {
    type Error = String;

    fn try_from(raw: RawConfigSnapshot) -> Result<Self, Self::Error> {
        Self::from_root(raw.root, raw.paths, raw.format, raw.exists)
    }
}

impl ConfigSnapshot {
    /// Creates an empty snapshot representing a missing config file (`exists = false`).
    pub fn empty(paths: RuntimePaths) -> Self {
        let format = paths
            .config_path
            .as_deref()
            .map(ConfigFormat::from_path)
            .unwrap_or_default();
        Self {
            root: Value::Object(Map::new()),
            packages: PackagesConfig::default(),
            paths,
            format,
            exists: false,
        }
    }

    /// Validates a parsed JSON object root and extracts its [`PackagesConfig`].
    pub fn from_root(
        root: Value,
        paths: RuntimePaths,
        format: ConfigFormat,
        exists: bool,
    ) -> Result<Self, String> {
        let packages = PackagesConfig::from_config_root(&root)?;
        Ok(Self {
            root,
            packages,
            paths,
            format,
            exists,
        })
    }

    /// Parses raw TOML or JSON/JSONC config text into a validated snapshot (`exists = true`).
    pub fn parse_str(raw: &str, format: ConfigFormat, paths: RuntimePaths) -> Result<Self, String> {
        if raw.trim().is_empty() {
            return Self::from_root(Value::Object(Map::new()), paths, format, true);
        }
        let root = parse_config_str(Some(format.as_str()), raw)?;
        Self::from_root(root, paths, format, true)
    }

    pub fn root(&self) -> &Value {
        &self.root
    }

    pub fn packages(&self) -> &PackagesConfig {
        &self.packages
    }

    pub fn paths(&self) -> &RuntimePaths {
        &self.paths
    }

    pub const fn format(&self) -> ConfigFormat {
        self.format
    }

    pub const fn exists(&self) -> bool {
        self.exists
    }

    pub fn lookup(&self, key: &str) -> Option<&Value> {
        lookup_config_value(&self.root, key)
    }
}

impl ConfigProvider for ConfigSnapshot {
    fn config_value(&self, key: &str) -> Option<Value> {
        self.lookup(key).cloned()
    }

    fn package_enabled(&self, package: &str) -> Option<bool> {
        self.packages.package_enabled(package)
    }

    fn slot_enabled(&self, package: &str, slot_addr: &str) -> Option<bool> {
        self.packages.slot_enabled(package, slot_addr)
    }

    fn provider_for(&self, contract: &str) -> Option<&str> {
        self.packages.provider_for(contract)
    }
}

/// Typed, non-object-safe convenience helpers layered over [`ConfigProvider`].
pub trait ConfigProviderExt: ConfigProvider {
    fn try_config_section<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, String> {
        match self.config_value(key) {
            None => Ok(None),
            Some(val) => serde_json::from_value(val)
                .map(Some)
                .map_err(|e| format!("invalid [{key}]: {e}")),
        }
    }

    fn config_section<T: DeserializeOwned + Default>(&self, key: &str) -> Result<T, String> {
        Ok(self.try_config_section(key)?.unwrap_or_default())
    }

    /// Computes effective slot enablement: a disabled package disables its slots;
    /// otherwise the explicit slot override wins over `slot_default`.
    fn effective_slot_enabled(
        &self,
        package: &str,
        slot_addr: &str,
        package_default: bool,
        slot_default: bool,
    ) -> bool {
        if !self.package_enabled(package).unwrap_or(package_default) {
            return false;
        }
        self.slot_enabled(package, slot_addr).unwrap_or(slot_default)
    }
}

impl<T: ConfigProvider + ?Sized> ConfigProviderExt for T {}

/// Dyn-compatible, zero-I/O host configuration contract extending [`ConfigProvider`]
/// with resolved [`RuntimePaths`], snapshot reload, redacted-safe save, and atomic writes.
pub trait RuntimeConfigProvider: ConfigProvider {
    fn paths(&self) -> &RuntimePaths;

    fn snapshot(&self) -> &ConfigSnapshot;

    fn reload_snapshot(&self) -> RefFut<'_, Result<ConfigSnapshot, String>>;

    fn save_config<'a>(
        &'a self,
        next: &'a Value,
        existing: Option<&'a Value>,
    ) -> RefFut<'a, Result<ConfigSnapshot, String>>;

    fn write_atomic<'a>(
        &'a self,
        path: &'a Path,
        content: &'a [u8],
        force_0600: bool,
    ) -> RefFut<'a, Result<(), String>>;

    fn resolve_path(&self, raw: &str) -> Option<PathBuf>;
}

/// Pure, pre-captured parent/depth metadata for child-agent detection (zero env reads).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnLineage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<String>,
    #[serde(default)]
    pub spawn_depth: usize,
}

impl SpawnLineage {
    pub fn is_child(&self, trusted: &BTreeMap<String, Value>) -> bool {
        trusted.contains_key("spawn_id")
            || opt_trimmed(self.parent_agent_id.as_deref()).is_some()
            || self.spawn_depth > 0
    }
}

/// Lifecycle state of a single mounted slot managed by an [`ExecPlugins`] host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlotLifecycleState {
    Pending,
    Prepared,
    Registered,
    Shutdown,
}

impl SlotLifecycleState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Prepared => "prepared",
            Self::Registered => "registered",
            Self::Shutdown => "shutdown",
        }
    }
}

/// Pure point-in-time status record for one mounted plugin/package slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SlotRuntimeStatus {
    pub slot_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_kind: Option<SlotKind>,
    pub trust_ring: TrustRing,
    pub state: SlotLifecycleState,
    pub has_cmd: bool,
    pub alive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inproc: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub supports_config_reload: bool,
}

/// Pure descriptor binding a [`PluginSpec`] to its slot address and server-derived [`TrustRing`].
#[derive(Debug, Clone)]
pub struct MountedSlotSpec {
    pub slot_name: String,
    pub package_name: Option<String>,
    pub slot_kind: Option<SlotKind>,
    pub slot_addr: Option<String>,
    pub trust_ring: TrustRing,
    pub spec: PluginSpec,
    pub enabled: bool,
}

impl MountedSlotSpec {
    pub fn from_plugin_spec(spec: PluginSpec, trust_ring: TrustRing) -> Self {
        let slot_name = spec.name.clone();
        Self {
            slot_name,
            package_name: None,
            slot_kind: None,
            slot_addr: None,
            trust_ring,
            spec,
            enabled: true,
        }
    }

    pub fn for_package_slot(
        package_name: impl Into<String>,
        slot_kind: SlotKind,
        slot_addr: impl Into<String>,
        trust_ring: TrustRing,
        spec: PluginSpec,
    ) -> Result<Self, PkgError> {
        let package_name = package_name.into();
        let slot_addr = slot_addr.into();
        let slot_name = format!("{package_name}/{slot_addr}");
        let mounted = Self {
            slot_name,
            package_name: Some(package_name),
            slot_kind: Some(slot_kind),
            slot_addr: Some(slot_addr),
            trust_ring,
            spec,
            enabled: true,
        };
        mounted.validate()?;
        Ok(mounted)
    }

    /// Enforces slot-level execution invariants (`specs/packages.md` §3.5, `INV-PKG-08`).
    pub fn validate(&self) -> Result<(), PkgError> {
        let sn = self.slot_name.trim();
        if sn.is_empty() || sn != self.slot_name || self.slot_name.chars().any(char::is_control) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "slot_name",
                format!("invalid mounted slot_name '{}'", self.slot_name),
            ));
        }
        let pn = self.spec.name.trim();
        if pn.is_empty() || pn != self.spec.name || self.spec.name.chars().any(char::is_control) {
            return Err(PkgError::at(
                PkgErrorCode::ManifestInvalid,
                "spec.name",
                format!("invalid plugin spec name '{}' for slot '{sn}'", self.spec.name),
            ));
        }
        if let Some(pkg) = &self.package_name {
            let t = pkg.trim();
            if t.is_empty() || t != pkg || pkg.chars().any(char::is_control) || is_proto_segment(pkg)
            {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    "package_name",
                    format!("invalid package_name '{pkg}' for slot '{sn}'"),
                ));
            }
        }
        if let Some(addr) = &self.slot_addr {
            let t = addr.trim();
            if t.is_empty()
                || t != addr
                || addr.chars().any(char::is_control)
                || addr.split('/').any(|seg| seg.is_empty() || is_proto_segment(seg))
            {
                return Err(PkgError::at(
                    PkgErrorCode::ManifestInvalid,
                    "slot_addr",
                    format!("invalid slot_addr '{addr}' for slot '{sn}'"),
                ));
            }
        }
        if self.trust_ring == TrustRing::Ring0 {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                sn,
                format!("slot '{sn}' cannot mount with kernel-only TrustRing::Ring0"),
            ));
        }
        if self.trust_ring == TrustRing::Ring3b && !self.spec.cmd.is_empty() {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                sn,
                format!("Ring3b slot '{sn}' cannot declare an executable cmd"),
            ));
        }
        if matches!(self.slot_kind, Some(SlotKind::Ui | SlotKind::Skill))
            && !self.spec.cmd.is_empty()
        {
            return Err(PkgError::at(
                PkgErrorCode::SlotViolation,
                sn,
                format!(
                    "asset-only '{}' slot '{sn}' cannot declare an executable cmd",
                    self.slot_kind.map_or("unknown", SlotKind::as_str)
                ),
            ));
        }
        Ok(())
    }
}

fn default_agent_id() -> String {
    "agent".to_string()
}

const fn default_reload_timeout_ms() -> u64 {
    DEFAULT_RELOAD_TIMEOUT_MS
}

/// Pure host execution options for constructing an [`ExecPlugins`] runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecPluginsConfig {
    #[serde(default = "default_agent_id")]
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_env: BTreeMap<String, String>,
    #[serde(default)]
    pub replay_mode: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_rerun: Option<String>,
    #[serde(default)]
    pub skip_spawn: bool,
    #[serde(default)]
    pub is_subagent: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known_event_producers: Vec<String>,
    #[serde(default = "default_reload_timeout_ms")]
    pub reload_timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<PathBuf>,
}

impl Default for ExecPluginsConfig {
    fn default() -> Self {
        Self {
            agent_id: default_agent_id(),
            extra_env: BTreeMap::new(),
            replay_mode: false,
            replay_rerun: None,
            skip_spawn: false,
            is_subagent: false,
            known_event_producers: Vec::new(),
            reload_timeout_ms: DEFAULT_RELOAD_TIMEOUT_MS,
            config_path: None,
        }
    }
}

impl ExecPluginsConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.agent_id.trim().is_empty() {
            return Err("ExecPluginsConfig.agent_id must not be empty".to_string());
        }
        if self.reload_timeout_ms == 0 {
            return Err("ExecPluginsConfig.reload_timeout_ms must be greater than 0".to_string());
        }
        Ok(())
    }
}

/// Dyn-compatible, zero-I/O host slot lifecycle contract extending [`ExecPlugins`]
/// with preparation, inspection, explicit-params reload, config reload, and full shutdown.
pub trait RuntimeExecPlugins: ExecPlugins {
    fn mounted_slots(&self) -> &[MountedSlotSpec];

    fn slot_status(&self, slot_name: &str) -> Option<SlotRuntimeStatus>;

    fn plugin_roots(&self) -> Vec<PathBuf>;

    fn has_persistent_children(&self) -> bool;

    fn has_background_sources(&self) -> bool;

    fn plugin_config_schemas(&self) -> Vec<(String, Value)>;

    fn declared_tables_by_plugin(&self) -> Vec<(String, Vec<TableDecl>)>;

    fn static_ui_descriptors(
        &self,
        enforce_allow: bool,
    ) -> Result<(Vec<WidgetDescriptor>, Vec<LayoutDescriptor>), String>;

    fn prepare(&mut self) -> RefFut<'_, Result<(), String>>;

    fn reload_slot_with<'a>(
        &'a self,
        slot_name: &'a str,
        params: ConfigReloadParams,
    ) -> RefFut<'a, Result<ConfigReloadResult, String>>;

    fn reload_from_config<'a>(
        &'a self,
        cfg_path: Option<&'a Path>,
        plugin_configs: &'a BTreeMap<String, Value>,
        group_overrides: &'a BTreeMap<String, GroupConfigEntry>,
    ) -> RefFut<'a, Result<Vec<(String, ConfigReloadResult)>, String>>;

    fn shutdown_all(&self) -> RefFut<'_, ()>;
}

// ── Pure zero-I/O config & path helpers (retained in core::pkg for W4.1a-2/W4.1b) ─────────────

pub fn config_path(trusted: &BTreeMap<String, Value>) -> Option<PathBuf> {
    trusted
        .get(TRUSTED_CONFIG_PATH)
        .and_then(Value::as_str)
        .map(PathBuf::from)
}

pub fn timeout_secs(trusted: &BTreeMap<String, Value>) -> u64 {
    trusted
        .get(TRUSTED_TIMEOUT_SECS)
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
}

pub fn trace_id(trusted: &BTreeMap<String, Value>) -> Option<&str> {
    trusted.get(TRUSTED_TRACE_ID).and_then(Value::as_str)
}

/// Looks up `key` as an exact top-level property first, then as a dotted path.
pub fn lookup_config_value<'a>(root: &'a Value, key: &str) -> Option<&'a Value> {
    if key.is_empty() {
        return None;
    }
    if let Some(exact) = root.get(key) {
        return Some(exact);
    }
    key.split('.').try_fold(root, |cur, seg| {
        if seg.is_empty() {
            None
        } else {
            cur.get(seg)
        }
    })
}

pub fn parse_toml_str<T: DeserializeOwned>(raw: &str) -> Result<T, String> {
    toml::from_str(raw).map_err(|e| format!("invalid TOML: {e}"))
}

pub fn parse_config_str(format: Option<&str>, raw: &str) -> Result<Value, String> {
    let fmt = ConfigFormat::parse_label(format)?;
    let val: Value = if fmt.is_json() {
        json5::from_str(raw).map_err(|e| format!("invalid JSON5: {e}"))?
    } else {
        toml::from_str(raw).map_err(|e| format!("invalid TOML: {e}"))?
    };
    if !val.is_object() {
        return Err("config root must be a table/object".into());
    }
    Ok(val)
}

pub fn strip_json_nulls(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if !v.is_null() {
                    out.insert(k.clone(), strip_json_nulls(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(strip_json_nulls).collect()),
        other => other.clone(),
    }
}

pub fn render_config_toml(val: &Value) -> Result<String, String> {
    if !val.is_object() {
        return Err("config root must be a table/object".into());
    }
    let clean = strip_json_nulls(val);
    toml::to_string_pretty(&clean).map_err(|e| format!("TOML serialization error: {e}"))
}

fn is_redacted_placeholder(s: &str) -> bool {
    s == REDACTED_PLACEHOLDER || s == REDACTED_PRIVATE_KEY_PLACEHOLDER
}

pub fn find_unresolved_redacted(val: &Value, path: &str) -> Option<String> {
    match val {
        Value::String(s) if is_redacted_placeholder(s) => {
            Some(if path.is_empty() {
                "<root>".into()
            } else {
                path.into()
            })
        }
        Value::Object(map) => {
            for (k, v) in map {
                let next_path = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if let Some(hit) = find_unresolved_redacted(v, &next_path) {
                    return Some(hit);
                }
            }
            None
        }
        Value::Array(items) => {
            for (idx, v) in items.iter().enumerate() {
                let next_path = format!("{path}[{idx}]");
                if let Some(hit) = find_unresolved_redacted(v, &next_path) {
                    return Some(hit);
                }
            }
            None
        }
        _ => None,
    }
}

pub fn restore_redacted_secrets(next: &Value, existing: &Value) -> Value {
    match (next, existing) {
        (Value::String(s), Value::String(_)) if is_redacted_placeholder(s) => existing.clone(),
        (Value::Object(nm), Value::Object(em)) => {
            let mut out = Map::with_capacity(nm.len());
            for (k, nv) in nm {
                let resolved = match em.get(k) {
                    Some(ev) => restore_redacted_secrets(nv, ev),
                    None => nv.clone(),
                };
                out.insert(k.clone(), resolved);
            }
            Value::Object(out)
        }
        (Value::Array(na), Value::Array(ea)) => Value::Array(
            na.iter()
                .enumerate()
                .map(|(i, nv)| match ea.get(i) {
                    Some(ev) => restore_redacted_secrets(nv, ev),
                    None => nv.clone(),
                })
                .collect(),
        ),
        _ => next.clone(),
    }
}

/// Restores `[REDACTED]` placeholders from `existing`, strips object nulls, rejects any
/// unresolved placeholder or malformed `[packages]` section, and renders to `format`.
pub fn prepare_merged_config_for_save(
    next: &Value,
    existing: &Value,
    format: ConfigFormat,
) -> Result<(Value, String), String> {
    if !next.is_object() {
        return Err("config root must be a table/object".into());
    }
    let merged = strip_json_nulls(&restore_redacted_secrets(next, existing));
    if let Some(bad_path) = find_unresolved_redacted(&merged, "") {
        return Err(format!(
            "unresolved [REDACTED] placeholder at '{bad_path}': enter a real value or remove the key"
        ));
    }
    PackagesConfig::from_config_root(&merged)?;
    let rendered = if format.is_json() {
        serde_json::to_string_pretty(&merged)
            .map(|mut s| {
                s.push('\n');
                s
            })
            .map_err(|e| format!("JSON serialization error: {e}"))?
    } else {
        render_config_toml(&merged)?
    };
    Ok((merged, rendered))
}

pub fn append_system_prompt(sys: &mut String, extra: impl AsRef<str>) {
    let s = extra.as_ref().trim();
    if !s.is_empty() {
        if !sys.trim().is_empty() {
            sys.push_str("\n\n");
        }
        sys.push_str(s);
    }
}

pub fn opt_trimmed(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

pub fn match_role_iter<'a, I, T>(entries: I, role: Option<&str>) -> Option<&'a T>
where
    I: IntoIterator<Item = (&'a String, &'a T)>,
{
    let rk = role.map(str::trim).filter(|s| !s.is_empty())?;
    let mut ci_match = None;
    for (k, v) in entries {
        if k == rk {
            return Some(v);
        }
        if ci_match.is_none() && k.eq_ignore_ascii_case(rk) {
            ci_match = Some(v);
        }
    }
    ci_match
}

pub fn match_role_entry<'a, T>(
    roles: &'a BTreeMap<String, T>,
    role: Option<&str>,
) -> Option<&'a T> {
    match_role_iter(roles.iter(), role)
}

pub fn resolve_role_and_swarm_models(
    root: &Value,
    path: &Path,
    role: Option<&str>,
) -> Result<(Option<String>, Option<String>), String> {
    let check = |lbl: &str, v: Option<&str>| match v {
        Some(s) if s.trim().is_empty() => {
            Err(format!("invalid {lbl} in {}: must not be empty", path.display()))
        }
        Some(s) => Ok(Some(s.trim().to_string())),
        None => Ok(None),
    };
    let swarm_m = check("swarm.model", root.get("swarm").and_then(|s| s["model"].as_str()))?;
    let mut role_m = None;
    if let Some(rmap) = root.get("roles").and_then(Value::as_object) {
        let mut exact = None;
        let mut ci = None;
        let rk = role.map(str::trim).filter(|s| !s.is_empty());
        for (n, rc) in rmap {
            let m = check(&format!("model for roles.{n}"), rc["model"].as_str())?;
            if let Some(k) = rk {
                if n == k {
                    exact = Some(m);
                } else if ci.is_none() && n.eq_ignore_ascii_case(k) {
                    ci = Some(m);
                }
            }
        }
        role_m = exact.or(ci).flatten();
    }
    Ok((role_m, swarm_m))
}

pub fn strip_brackets(host: &str) -> &str {
    host.trim().trim_start_matches('[').trim_end_matches(']')
}

pub fn is_loopback_host(host: &str) -> bool {
    let h = strip_brackets(host);
    h.eq_ignore_ascii_case("localhost") || h.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

pub fn is_loopback_addr(addr: &str) -> bool {
    let t = addr.trim();
    t.parse::<SocketAddr>().is_ok_and(|sa| sa.ip().is_loopback())
        || t.rsplit_once(':')
            .is_some_and(|(h, p)| p.parse::<u16>().is_ok() && is_loopback_host(h))
}

/// Pure lexical `.` and `..` folding with zero filesystem canonicalization.
pub fn fold_lexical_path(path: &Path) -> PathBuf {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if cur
                    .components()
                    .next_back()
                    .is_some_and(|x| matches!(x, Component::Normal(_)))
                {
                    cur.pop();
                } else {
                    cur.push(comp);
                }
            }
            other => cur.push(other),
        }
    }
    cur
}

/// Returns `true` when `manifest_toml` declares `scope = "store"` at top level or on any
/// `[[groups]]` entry.
pub fn manifest_declares_store_scope(manifest_toml: &str) -> bool {
    let Ok(v) = toml::from_str::<toml::Value>(manifest_toml) else {
        return false;
    };
    if v.get("scope")
        .and_then(toml::Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("store"))
    {
        return true;
    }
    v.get("groups")
        .and_then(toml::Value::as_array)
        .is_some_and(|groups| {
            groups.iter().any(|g| {
                g.get("scope")
                    .and_then(toml::Value::as_str)
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("store"))
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_paths() -> RuntimePaths {
        RuntimePaths::from_config_and_state(
            PathBuf::from("/cfg/impromptu/config.toml"),
            PathBuf::from("/state/impromptu"),
        )
    }

    #[test]
    fn traits_are_dyn_compatible_and_snapshot_implements_config_provider() {
        fn _assert_dyn(
            _: Option<&dyn ConfigProvider>,
            _: Option<&dyn RuntimeConfigProvider>,
            _: Option<&dyn ExecPlugins>,
            _: Option<&dyn RuntimeExecPlugins>,
        ) {
        }
        let raw = r#"
[packages.providers]
store = "store"
protocol = "swarm"

[packages.race]
enabled = true

[packages.race.slots]
ui = false
"tool/bench" = true
"#;
        let snap = ConfigSnapshot::parse_str(raw, ConfigFormat::Toml, sample_paths()).unwrap();
        let prov: &dyn ConfigProvider = &snap;
        assert_eq!(prov.provider_for("store"), Some("store"));
        assert_eq!(prov.provider_for("protocol"), Some("swarm"));
        assert_eq!(prov.package_enabled("race"), Some(true));
        assert_eq!(prov.package_enabled("providers"), None);
        assert_eq!(prov.slot_enabled("race", "ui"), Some(false));
        assert_eq!(prov.slot_enabled("race", "tool/bench"), Some(true));
        assert_eq!(prov.slot_enabled("race", "race/tool/bench"), Some(true));
        assert_eq!(prov.slot_enabled("race", "other/tool/bench"), None);
        assert!(!prov.effective_slot_enabled("race", "ui", true, true));
        assert!(prov.effective_slot_enabled("race", "protocol", true, true));
        assert_eq!(prov.config_value("packages.race.enabled"), Some(json!(true)));
        assert_eq!(prov.config_value(""), None);
        assert_eq!(prov.config_value("packages..race"), None);

        let roundtrip: ConfigSnapshot =
            serde_json::from_value(serde_json::to_value(&snap).unwrap()).unwrap();
        assert_eq!(roundtrip, snap);
        assert!(serde_json::from_value::<ConfigSnapshot>(json!({
            "root": [],
            "paths": sample_paths(),
        }))
        .is_err());
    }

    #[test]
    fn packages_config_and_mounted_slot_fail_closed() {
        for bad in [
            json!([]),
            json!({"packages": "nope"}),
            json!({"packages": {"providers": "nope"}}),
            json!({"packages": {"providers": {"store": ""}}}),
            json!({"packages": {"providers": {"store": 42}}}),
            json!({"packages": {"providers": {"__proto__": "store"}}}),
            json!({"packages": {"__proto__": {"enabled": true}}}),
            json!({"packages": {"race": {"enabled": "yes"}}}),
            json!({"packages": {"race": {"unknown": 1}}}),
            json!({"packages": {"race": {"slots": {"ui": "false"}}}}),
            json!({"packages": {"race": {"slots": {"tool/": true}}}}),
            json!({"packages": {"race": {"slots": {"constructor": true}}}}),
        ] {
            assert!(PackagesConfig::from_config_root(&bad).is_err(), "expected err for {bad}");
        }

        let exec_spec = PluginSpec {
            name: "bench".into(),
            cmd: vec!["./bench".into()],
            ..Default::default()
        };
        assert!(MountedSlotSpec::from_plugin_spec(exec_spec.clone(), TrustRing::Ring0)
            .validate()
            .is_err());
        assert!(MountedSlotSpec::from_plugin_spec(exec_spec.clone(), TrustRing::Ring3b)
            .validate()
            .is_err());
        assert!(MountedSlotSpec::for_package_slot(
            "race",
            SlotKind::Ui,
            "ui",
            TrustRing::Ring2,
            exec_spec.clone(),
        )
        .is_err());
        assert!(MountedSlotSpec::for_package_slot(
            "race",
            SlotKind::Skill,
            "skill/race",
            TrustRing::Ring2,
            exec_spec.clone(),
        )
        .is_err());
        assert!(MountedSlotSpec::for_package_slot(
            "race",
            SlotKind::Tool,
            "tool/bench",
            TrustRing::Ring2,
            exec_spec,
        )
        .is_ok());

        let asset_spec = PluginSpec {
            name: "ui_only".into(),
            ..Default::default()
        };
        assert!(MountedSlotSpec::for_package_slot(
            "race",
            SlotKind::Ui,
            "ui",
            TrustRing::Ring3b,
            asset_spec,
        )
        .is_ok());
    }

    #[test]
    fn pure_path_loopback_and_redaction_helpers() {
        let mut paths = sample_paths();
        paths.repo_root = Some(PathBuf::from("/repo"));
        assert_eq!(paths.packages_dir, PathBuf::from("/cfg/impromptu/packages"));
        assert_eq!(paths.protocols_dir, PathBuf::from("/cfg/impromptu/protocols"));
        assert_eq!(
            paths.traces_db_path_for_store(Path::new("/data/store.db")),
            PathBuf::from("/data/traces.db")
        );
        assert_eq!(
            paths.traces_db_path_for_store(Path::new("")),
            PathBuf::from("/state/impromptu/traces.db")
        );
        assert_eq!(
            paths.resolve_prefixed_path("//a/b", &[]),
            Some(PathBuf::from("/repo/a/b"))
        );
        assert_eq!(fold_lexical_path(Path::new("a/b/../c/./d")), PathBuf::from("a/c/d"));

        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("[::1]"));
        assert!(!is_loopback_host("0.0.0.0"));
        assert!(is_loopback_addr("[::1]:7700"));
        assert!(!is_loopback_addr("example.com:7700"));

        let existing = json!({"secret": "s3cr3t"});
        let (merged, _) = prepare_merged_config_for_save(
            &json!({"secret": "[REDACTED]", "drop": null}),
            &existing,
            ConfigFormat::Toml,
        )
        .unwrap();
        assert_eq!(merged, json!({"secret": "s3cr3t"}));
        assert!(prepare_merged_config_for_save(
            &json!({"new_secret": "[REDACTED]"}),
            &existing,
            ConfigFormat::Toml,
        )
        .is_err());
    }
}

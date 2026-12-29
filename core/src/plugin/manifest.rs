//! LLM-free manifest types, policy descriptors, group resolution, and validation for `plugin.toml`.

use super::super::config::match_role_iter;
use super::lifecycle::{GroupConfigEntry, HostContext, PLUGIN_POLICY_KEYS, RESERVED_PLUGINS_TABLE_KEYS};
use super::protocol::{
    CallbackDecl, Capability, CapabilitySet, CommandDecl, LayoutDecl, ModelDecl, ObjectDecl,
    SkillDecl, TableAccess, TableAccessDecl, TableDecl, ThemeDecl, ToolDecl, WidgetDecl,
};
use super::validate::{
    is_reserved_core_table, is_valid_plugin_ident, validate_callback_decl,
    validate_manifest_table_file, validate_plugin_name,
};
use crate::contracts::PluginGroupKind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Rejects removed legacy plugin config sections (`[plugins.oop]`, `[store.plugins]`,
/// `[stores.<alias>.plugins.oop]`) with actionable migration errors.
pub fn reject_legacy_plugin_config_keys(
    root: &Map<String, Value>,
    path: Option<&Path>,
) -> Result<(), String> {
    let in_path = path.map(|p| format!(" in {}", p.display())).unwrap_or_default();
    let has_oop = |obj: &Map<String, Value>| {
        obj.get("plugins")
            .and_then(Value::as_object)
            .and_then(|p| p.get("oop"))
            .is_some_and(|v| !v.is_null())
    };
    if has_oop(root) {
        return Err(format!(
            "legacy [plugins.oop] section is no longer supported{in_path}; move entries directly under [plugins.<name>]"
        ));
    }
    if root
        .get("store")
        .and_then(Value::as_object)
        .and_then(|s| s.get("plugins"))
        .is_some_and(|v| !v.is_null())
    {
        return Err(format!(
            "legacy [store.plugins] section is no longer supported{in_path}; move entries under [plugins] (routed automatically by plugin.toml scope)"
        ));
    }
    if let Some(stores) = root.get("stores").and_then(Value::as_object) {
        for (alias, st) in stores {
            if st.as_object().is_some_and(has_oop) {
                return Err(format!(
                    "legacy [stores.{alias}.plugins.oop] section is no longer supported{in_path}; move entries under [stores.{alias}.plugins.<name>]"
                ));
            }
        }
    }
    Ok(())
}

/// Single-source capability & subagent declaration inside `plugin.toml` (`[capabilities]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestCapabilities {
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub emit_allow: Vec<String>,
    #[serde(default)]
    pub tables_allow: Vec<String>,
    #[serde(default)]
    pub read_tables: Vec<String>,
    #[serde(default)]
    pub write_tables: Vec<String>,
    #[serde(default)]
    pub allow_in_subagent: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PluginsConfig {
    pub paths: Vec<String>,
    #[serde(default)]
    pub disabled: Vec<String>,
    #[serde(flatten)]
    pub entries: BTreeMap<String, Value>,
}

impl PluginsConfig {
    /// Parses `[plugins.<name>]` host capability/lifecycle policy entries, rejecting legacy
    /// `[plugins.oop]` with a migration error.
    pub fn parse_policies(&self) -> Result<BTreeMap<String, PluginPolicyConfig>, String> {
        if self.entries.get("oop").is_some_and(|v| !v.is_null()) {
            return Err(
                "legacy [plugins.oop] section is no longer supported; move entries directly under [plugins.<name>]"
                    .to_string(),
            );
        }
        let mut out = BTreeMap::new();
        for (name, val) in &self.entries {
            if RESERVED_PLUGINS_TABLE_KEYS.contains(&name.as_str()) {
                continue;
            }
            match val {
                Value::Null => {}
                Value::Bool(b) => {
                    out.insert(
                        name.clone(),
                        PluginPolicyConfig { enabled: Some(*b), ..Default::default() },
                    );
                }
                Value::Object(_) => {
                    let pol: PluginPolicyConfig = serde_json::from_value(val.clone())
                        .map_err(|e| format!("invalid [plugins.{name}] policy: {e}"))?;
                    out.insert(name.clone(), pol);
                }
                _ => return Err(format!("invalid [plugins.{name}]: expected table or boolean")),
            }
        }
        for d in &self.disabled {
            let key = d.trim();
            if key.is_empty() || RESERVED_PLUGINS_TABLE_KEYS.contains(&key) {
                continue;
            }
            let entry = out.entry(key.to_string()).or_default();
            if entry.enabled.is_none() {
                entry.enabled = Some(false);
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PluginPolicyConfig {
    pub enabled: Option<bool>,
    pub grant_manifest: bool,
    pub allow: Option<Vec<String>>,
    pub allow_in_subagent: Option<bool>,
    pub emit_allow: Option<Vec<String>>,
    pub tables_allow: Option<Vec<String>>,
    pub read_tables: Option<Vec<String>>,
    pub write_tables: Option<Vec<String>>,
    pub env: BTreeMap<String, String>,
    pub cmd: Option<CmdField>,
    pub source: Option<String>,
    pub rev: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum CmdField {
    Single(String),
    Args(Vec<String>),
}

impl CmdField {
    pub fn into_vec(self) -> Vec<String> {
        match self {
            Self::Single(s) => {
                let t = s.trim();
                if t.is_empty() { vec![] } else { vec![t.to_string()] }
            }
            Self::Args(v) => v.into_iter().filter(|s| !s.trim().is_empty()).collect(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum SkillItem {
    Path(String),
    Decl(SkillDecl),
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum LayoutItem {
    Path(String),
    Decl(LayoutDecl),
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum ThemeItem {
    Path(String),
    Decl(ThemeDecl),
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum TableItem {
    Access(TableAccessDecl),
    Decl(TableDecl),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ManifestStateKeys {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write: Vec<String>,
}

impl ManifestStateKeys {
    pub fn is_empty(&self) -> bool {
        self.read.is_empty() && self.write.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PluginGroupDecl {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<PluginGroupKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_enabled: Option<bool>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emit_schemes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callbacks: Vec<CallbackDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emits: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lifecycle_emits: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub event_schemas: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state_reads: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state_writes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_schema: Option<Value>,
}

impl PluginGroupDecl {
    pub fn effective_scope(&self, plugin_scope: Option<&str>) -> &'static str {
        let raw = self
            .scope
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| plugin_scope.map(str::trim).filter(|s| !s.is_empty()));
        if raw.is_some_and(|s| s.eq_ignore_ascii_case("store")) { "store" } else { "agent" }
    }

    pub fn is_default_enabled(&self) -> bool {
        self.default_enabled.unwrap_or(true)
    }

    pub fn claims_callback_pattern(&self, pattern: &str) -> bool {
        fn patterns_overlap(a: &str, b: &str) -> bool {
            a == b
                || a == "*"
                || b == "*"
                || (a.ends_with(".*") && b.starts_with(&a[..a.len() - 1]))
                || (b.ends_with(".*") && a.starts_with(&b[..b.len() - 1]))
        }
        let p = pattern.trim();
        self.callbacks.iter().any(|c| patterns_overlap(c.pattern.trim(), p))
            || self.on.iter().any(|o| patterns_overlap(o.trim(), p))
    }

    pub fn claims_tool(&self, tool_name: &str) -> bool {
        let t = tool_name.trim();
        self.tools.iter().any(|g| g.trim() == t)
    }
}

/// Single OS-specific install or uninstall recipe under `[[setup.requires_binaries]]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetupRecipe {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cmd: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_bin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
}

impl SetupRecipe {
    /// Returns `true` when the recipe executes a shell pipeline (`shell = "..."`) or wraps a shell
    /// interpreter (`cmd = ["sh", "-c", ...]`), preventing shell-badge bypass.
    pub fn uses_shell(&self) -> bool {
        self.shell.as_deref().is_some_and(|s| !s.trim().is_empty())
            || super::validate::is_shell_wrapper_cmd(&self.cmd)
    }

    /// Formats the exact human-visible command preview shown before confirmation.
    pub fn display_command(&self) -> String {
        if let Some(sh) = self.shell.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            sh.to_string()
        } else {
            self.cmd.join(" ")
        }
    }
}

/// Per-OS install or uninstall recipe lists (`macos`, `linux`, `windows`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SetupOsRecipes {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub macos: Vec<SetupRecipe>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linux: Vec<SetupRecipe>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<SetupRecipe>,
}

impl SetupOsRecipes {
    pub fn is_empty(&self) -> bool {
        self.macos.is_empty() && self.linux.is_empty() && self.windows.is_empty()
    }

    pub const fn current_os() -> &'static str {
        if cfg!(target_os = "macos") {
            "macos"
        } else if cfg!(target_os = "windows") {
            "windows"
        } else {
            "linux"
        }
    }

    pub fn for_os(&self, os: &str) -> &[SetupRecipe] {
        match os {
            "macos" => &self.macos,
            "linux" => &self.linux,
            "windows" => &self.windows,
            _ => &[],
        }
    }

    pub fn iter_all(&self) -> [(&'static str, &[SetupRecipe]); 3] {
        [("macos", &self.macos), ("linux", &self.linux), ("windows", &self.windows)]
    }
}

/// Declarative external binary dependency (`[[setup.requires_binaries]]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetupBinaryDecl {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub version_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_regex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_match: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub any_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_uninstall_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "SetupOsRecipes::is_empty")]
    pub install: SetupOsRecipes,
    #[serde(default, skip_serializing_if = "SetupOsRecipes::is_empty")]
    pub uninstall: SetupOsRecipes,
}

impl SetupBinaryDecl {
    pub fn effective_binary(&self) -> &str {
        self.binary.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or_else(|| self.name.trim())
    }

    pub fn effective_version_args(&self) -> Vec<&str> {
        if self.version_args.is_empty() {
            vec!["--version"]
        } else {
            self.version_args.iter().map(String::as_str).collect()
        }
    }
}

/// Output parsing mode for `[setup.auth]` readiness probes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupAuthProbeFormat {
    ExitCode,
    Json,
}

/// Per-preset CLI authentication metadata under `[setup.auth.presets.<id>]` for multi-preset
/// runtimes (e.g. headless loopback OAuth, OOB stdin, and scoped `provider-homes/<name>`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SetupAuthPresetDecl {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_cmd: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_login_cmd: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub loopback_callback: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub oob_code_stdin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_home: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_home_env: Option<String>,
}

/// Declarative authentication probe & login/logout recipe (`[setup.auth]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SetupAuthDecl {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_rpc: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub probe_cmd: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_format: Option<SetupAuthProbeFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok_json_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_cmd: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_login_cmd: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logout_cmd: Vec<String>,
    /// Whether `login_cmd` may run headlessly via the loopback OAuth callback bridge.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub loopback_callback: bool,
    /// Whether `login_cmd` accepts a single-line out-of-band authorization code on piped `stdin`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub oob_code_stdin: bool,
    /// Optional scoped subdirectory name under `provider-homes/` (`^[a-z0-9][a-z0-9_-]{0,63}$`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_home: Option<String>,
    /// Optional environment variable pointing at the scoped `provider-homes/<name>` directory
    /// (defaults to `XDG_CONFIG_HOME` when `provider_home` is set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_home_env: Option<String>,
    /// Optional per-preset auth recipes for multi-preset runtimes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub presets: BTreeMap<String, SetupAuthPresetDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub satisfies_secrets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
}

/// Live verification probe kind for `[[setup.secrets]].validate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupValidateKind {
    HttpGet,
    Rpc,
    AuthProbe,
}

/// Declarative live verification probe (`[[setup.secrets]].validate`, zero secrets in URL).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetupValidateSpec {
    pub kind: SetupValidateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

/// Ordered happy-path onboarding step kind for `[[setup.steps]]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupStepKind {
    Detect,
    Install,
    Auth,
    Secret,
    Verify,
}

/// Single declarative happy-path onboarding step (`[[setup.steps]]`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetupStepDecl {
    pub id: String,
    pub kind: SetupStepKind,
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_key: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
}

/// Declarative plugin secret dependency (`[[setup.secrets]]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetupSecretDecl {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_var: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub find_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validate: Option<SetupValidateSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_with: Vec<String>,
}

impl SetupSecretDecl {
    pub fn effective_env_var(&self) -> &str {
        self.env_var.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or_else(|| self.key.trim())
    }
}

/// Platform-wide declarative `[setup]` section in `plugin.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ManifestSetup {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_any_binary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<SetupStepDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires_binaries: Vec<SetupBinaryDecl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<SetupAuthDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<SetupSecretDecl>,
}

impl ManifestSetup {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn declared_env_vars(&self) -> Vec<&str> {
        self.secrets.iter().map(SetupSecretDecl::effective_env_var).collect()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(default)]
pub struct PluginManifest<T = ToolDecl> {
    pub name: Option<String>,
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<PluginGroupKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_enabled: Option<bool>,
    #[serde(default)]
    pub pinned: bool,
    pub rpc_version: Option<u32>,
    pub contracts: BTreeMap<String, u32>,
    pub cmd: Option<CmdField>,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub handshake: Option<bool>,
    pub handshake_timeout_ms: Option<u64>,
    pub skills: Vec<SkillItem>,
    pub tools: Vec<T>,
    pub callbacks: Vec<CallbackDecl>,
    pub events: Vec<CallbackDecl>,
    pub widgets: Vec<WidgetDecl>,
    pub commands: Vec<CommandDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<ObjectDecl>,
    pub layouts: Vec<LayoutItem>,
    pub themes: Vec<ThemeItem>,
    pub tables: Vec<TableItem>,
    pub models: Vec<ModelDecl>,
    #[serde(default)]
    pub capabilities: ManifestCapabilities,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emit_schemes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub isolated_edge_kinds: Vec<String>,
    #[serde(default)]
    pub consumes: Vec<String>,
    #[serde(default)]
    pub emits: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lifecycle_emits: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub event_schemas: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "ManifestStateKeys::is_empty")]
    pub state_keys: ManifestStateKeys,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<ManifestSetup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<PluginGroupDecl>,
}

impl<T> Default for PluginManifest<T> {
    fn default() -> Self {
        Self {
            name: None, version: None, description: None, scope: None, kind: None,
            default_enabled: None, pinned: false, rpc_version: None, contracts: BTreeMap::new(),
            cmd: None, args: Vec::new(), cwd: None, env: BTreeMap::new(), handshake: None,
            handshake_timeout_ms: None, skills: Vec::new(), tools: Vec::new(),
            callbacks: Vec::new(), events: Vec::new(), widgets: Vec::new(), commands: Vec::new(),
            objects: Vec::new(), layouts: Vec::new(), themes: Vec::new(), tables: Vec::new(),
            models: Vec::new(), capabilities: ManifestCapabilities::default(),
            requires: Vec::new(), emit_schemes: Vec::new(), isolated_edge_kinds: Vec::new(),
            consumes: Vec::new(), emits: Vec::new(), lifecycle_emits: Vec::new(),
            event_schemas: BTreeMap::new(), state_keys: ManifestStateKeys::default(),
            setup: None, config_schema: None, groups: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PluginSpec<T = ToolDecl> {
    pub name: String,
    pub version: Option<String>,
    pub description: Option<String>,
    pub scope: Option<String>,
    pub kind: Option<PluginGroupKind>,
    pub default_enabled: Option<bool>,
    pub pinned: bool,
    pub rpc_version: u32,
    pub contracts: BTreeMap<String, u32>,
    pub root_dir: PathBuf,
    pub cmd: Vec<String>,
    pub cmd_overridden: bool,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub handshake: Option<bool>,
    pub handshake_timeout_ms: Option<u64>,
    pub allowed: CapabilitySet,
    pub allow_in_subagent: bool,
    pub emit_allow: Vec<String>,
    pub requires: Vec<String>,
    pub emit_schemes: Vec<String>,
    pub isolated_edge_kinds: Vec<String>,
    pub consumes: Vec<String>,
    pub emits: Vec<String>,
    pub lifecycle_emits: Vec<String>,
    pub event_schemas: BTreeMap<String, Value>,
    pub state_keys: ManifestStateKeys,
    pub tables_allow: Vec<String>,
    pub read_tables: Vec<String>,
    pub write_tables: Vec<String>,
    pub tools: Vec<T>,
    pub callbacks: Vec<CallbackDecl>,
    pub skill_paths: Vec<PathBuf>,
    pub skills: Vec<SkillDecl>,
    pub widgets: Vec<WidgetDecl>,
    pub commands: Vec<CommandDecl>,
    pub objects: Vec<ObjectDecl>,
    pub layouts: Vec<LayoutDecl>,
    pub themes: Vec<ThemeDecl>,
    pub tables: Vec<TableDecl>,
    pub table_access: Vec<TableAccessDecl>,
    pub models: Vec<ModelDecl>,
    pub groups: Vec<PluginGroupDecl>,
    pub group_configs: BTreeMap<String, GroupConfigEntry>,
    pub group_config_error: Option<String>,
    pub host: HostContext,
    pub config: Value,
    pub has_background_source: bool,
    pub setup: Option<ManifestSetup>,
    pub scoped_secrets: Vec<crate::redact::ScopedSecretEnv>,
    pub config_schema: Option<Value>,
}

impl<T> PluginSpec<T> {
    /// Maps the `tools` vector without duplicating any other manifest field.
    pub fn map_tools<U>(self, mut f: impl FnMut(T) -> U) -> PluginSpec<U> {
        let Ok(mapped) = self.try_map_tools(|t| Ok::<U, std::convert::Infallible>(f(t)));
        mapped
    }

    /// Fallibly maps the `tools` vector without duplicating any other manifest field.
    pub fn try_map_tools<U, E>(self, f: impl FnMut(T) -> Result<U, E>) -> Result<PluginSpec<U>, E> {
        let tools = self.tools.into_iter().map(f).collect::<Result<Vec<U>, E>>()?;
        Ok(PluginSpec {
            name: self.name,
            version: self.version,
            description: self.description,
            scope: self.scope,
            kind: self.kind,
            default_enabled: self.default_enabled,
            pinned: self.pinned,
            rpc_version: self.rpc_version,
            contracts: self.contracts,
            root_dir: self.root_dir,
            cmd: self.cmd,
            cmd_overridden: self.cmd_overridden,
            cwd: self.cwd,
            env: self.env,
            handshake: self.handshake,
            handshake_timeout_ms: self.handshake_timeout_ms,
            allowed: self.allowed,
            allow_in_subagent: self.allow_in_subagent,
            emit_allow: self.emit_allow,
            requires: self.requires,
            emit_schemes: self.emit_schemes,
            isolated_edge_kinds: self.isolated_edge_kinds,
            consumes: self.consumes,
            emits: self.emits,
            lifecycle_emits: self.lifecycle_emits,
            event_schemas: self.event_schemas,
            state_keys: self.state_keys,
            tables_allow: self.tables_allow,
            read_tables: self.read_tables,
            write_tables: self.write_tables,
            tools,
            callbacks: self.callbacks,
            skill_paths: self.skill_paths,
            skills: self.skills,
            widgets: self.widgets,
            commands: self.commands,
            objects: self.objects,
            layouts: self.layouts,
            themes: self.themes,
            tables: self.tables,
            table_access: self.table_access,
            models: self.models,
            groups: self.groups,
            group_configs: self.group_configs,
            group_config_error: self.group_config_error,
            host: self.host,
            config: self.config,
            has_background_source: self.has_background_source,
            setup: self.setup,
            scoped_secrets: self.scoped_secrets,
            config_schema: self.config_schema,
        })
    }

    pub fn is_store_scope(&self) -> bool {
        self.scope.as_deref().is_some_and(|s| s.trim().eq_ignore_ascii_case("store"))
    }

    pub fn is_agent_oop_eligible(&self) -> bool {
        if self.is_store_scope() {
            return false;
        }
        self.groups.is_empty() || self.groups_in_scope("agent").next().is_some()
    }

    pub fn is_store_oop_eligible(&self) -> bool {
        if self.groups.is_empty() {
            self.is_store_scope()
        } else {
            self.groups_in_scope("store").next().is_some()
        }
    }

    pub fn effective_scope(&self) -> &'static str {
        if self.is_store_scope() { "store" } else { "agent" }
    }

    pub fn declares_scope(&self, target_scope: &str) -> bool {
        if self.groups.is_empty() {
            self.effective_scope().eq_ignore_ascii_case(target_scope)
        } else {
            self.groups_in_scope(target_scope).next().is_some()
        }
    }

    pub fn groups_in_scope<'a>(
        &'a self,
        target_scope: &'a str,
    ) -> impl Iterator<Item = &'a PluginGroupDecl> + 'a {
        let plugin_scope = self.scope.as_deref();
        self.groups
            .iter()
            .filter(move |g| g.effective_scope(plugin_scope).eq_ignore_ascii_case(target_scope))
    }

    pub fn is_group_enabled_with(
        &self,
        group: &str,
        group_configs: &BTreeMap<String, GroupConfigEntry>,
    ) -> bool {
        if let Some(entry) = group_configs.get(group) {
            return entry.enabled;
        }
        if self.groups.is_empty() && group == self.name {
            return self.default_enabled.unwrap_or(true);
        }
        self.groups
            .iter()
            .find(|g| g.name == group)
            .is_none_or(PluginGroupDecl::is_default_enabled)
    }

    pub fn is_group_enabled(&self, group: &str) -> bool {
        self.is_group_enabled_with(group, &self.group_configs)
    }

    pub fn has_any_enabled_group(&self) -> bool {
        let scope = self.effective_scope();
        let mut saw_group = false;
        for g in self.groups_in_scope(scope) {
            saw_group = true;
            if self.is_group_enabled(&g.name) {
                return true;
            }
        }
        if saw_group { false } else { self.is_group_enabled(&self.name) }
    }

    pub fn is_tool_enabled_with(
        &self,
        tool_name: &str,
        group_configs: &BTreeMap<String, GroupConfigEntry>,
    ) -> bool {
        let scope = self.effective_scope();
        let mut claimed = false;
        for g in self.groups_in_scope(scope) {
            if g.claims_tool(tool_name) {
                claimed = true;
                if self.is_group_enabled_with(&g.name, group_configs) {
                    return true;
                }
            }
        }
        if claimed {
            return false;
        }
        if self.groups.iter().any(|g| g.claims_tool(tool_name)) {
            return false;
        }
        if self.groups.is_empty() || self.groups_in_scope(scope).any(|g| g.name == self.name) {
            return self.is_group_enabled_with(&self.name, group_configs);
        }
        true
    }

    pub fn is_tool_enabled_by_groups(&self, tool_name: &str) -> bool {
        self.is_tool_enabled_with(tool_name, &self.group_configs)
    }

    pub fn is_callback_enabled_with(
        &self,
        pattern: &str,
        group_configs: &BTreeMap<String, GroupConfigEntry>,
    ) -> bool {
        let scope = self.effective_scope();
        let mut claimed = false;
        for g in self.groups_in_scope(scope) {
            if g.claims_callback_pattern(pattern) {
                claimed = true;
                if self.is_group_enabled_with(&g.name, group_configs) {
                    return true;
                }
            }
        }
        if claimed {
            false
        } else if self.groups.is_empty() {
            self.is_group_enabled_with(&self.name, group_configs)
        } else {
            true
        }
    }

    pub fn is_callback_enabled_by_groups(&self, pattern: &str) -> bool {
        self.is_callback_enabled_with(pattern, &self.group_configs)
    }

    pub fn is_model_enabled_by_groups(&self, model_name: &str) -> bool {
        let scope = self.effective_scope();
        if self.groups_in_scope(scope).any(|g| g.name == model_name) {
            return self.is_group_enabled(model_name);
        }
        if self.groups.is_empty() {
            return self.is_group_enabled(&self.name);
        }
        true
    }

    pub fn allows_group_state_key(&self, key: &str, write: bool) -> bool {
        if key.starts_with("state:") || (write && key.starts_with("policy.")) {
            return false;
        }
        fn matches_pat(pat: &str, key: &str) -> bool {
            let p = pat.trim();
            if p.is_empty() || p == "*" {
                return false;
            }
            match p.strip_suffix('*') {
                Some(prefix) => !prefix.is_empty() && key.starts_with(prefix),
                None => p == key,
            }
        }
        let scope = self.effective_scope();
        self.groups_in_scope(scope).any(|g| {
            g.state_writes.iter().any(|p| matches_pat(p, key))
                || (!write && g.state_reads.iter().any(|p| matches_pat(p, key)))
        })
    }

    pub fn check_table_access(&self, table: &str, write: bool) -> Result<(), String> {
        let has = |list: &[String]| list.iter().any(|a| a == "*" || a == table);
        let read_ok = has(&self.tables_allow) || has(&self.read_tables) || has(&self.write_tables);
        let write_ok = has(&self.tables_allow) || has(&self.write_tables);
        let permitted = if write { write_ok } else { read_ok };
        if self.tables.iter().any(|t| t.name == table) {
            let no_policy = self.tables_allow.is_empty()
                && self.read_tables.is_empty()
                && self.write_tables.is_empty();
            if no_policy || permitted {
                return Ok(());
            }
            return Err(format!("table '{table}' is not permitted for plugin '{}'", self.name));
        }
        if let Some(decl) = self.table_access.iter().find(|d| d.name == table) {
            if write && decl.access == TableAccess::Read && !has(&self.write_tables) {
                return Err(format!("table '{table}' is read-only for plugin '{}'", self.name));
            }
            if !permitted {
                return Err(format!(
                    "third-party/core table '{table}' requires explicit [plugins.{}].{{tables_allow,read_tables,write_tables}}",
                    self.name
                ));
            }
            return Ok(());
        }
        Err(format!("table '{table}' is not declared by plugin '{}'", self.name))
    }

    pub fn allows_omnibox(&self) -> bool {
        self.allowed.allows(Capability::Widgets)
            || self.allowed.allows(Capability::Layouts)
            || self.allowed.allows(Capability::Themes)
            || self.allowed.allows(Capability::Tools)
            || self.allowed.allows(Capability::Tables)
    }

    pub fn declared_table_file(&self, table: &str) -> Option<&str> {
        if let Some(decl) = self.tables.iter().find(|t| t.name == table) {
            return decl.file.as_deref().map(str::trim).filter(|s| !s.is_empty());
        }
        self.table_access
            .iter()
            .find(|a| a.name == table)
            .and_then(|a| a.file.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

// ── Group config resolution ───────────────────────────────────────────────────────────────────

fn merge_config_object(dst: &mut Value, src: &Map<String, Value>) {
    if src.is_empty() {
        return;
    }
    match dst {
        Value::Object(map) => {
            for (k, v) in src {
                map.insert(k.clone(), v.clone());
            }
        }
        _ => *dst = Value::Object(src.clone()),
    }
}

fn apply_group_layer(
    entry: &mut GroupConfigEntry,
    raw: &Value,
    label: &str,
    strip_host_keys: bool,
) -> Result<(), String> {
    match raw {
        Value::Null => Ok(()),
        Value::Bool(b) => {
            entry.enabled = *b;
            Ok(())
        }
        Value::Object(obj) => {
            let mut rest = Map::new();
            for (k, v) in obj {
                if k == "enabled" {
                    let Some(b) = v.as_bool() else {
                        return Err(format!("invalid {label}.enabled: expected boolean"));
                    };
                    entry.enabled = b;
                    if !strip_host_keys {
                        rest.insert(k.clone(), v.clone());
                    }
                } else if strip_host_keys && PLUGIN_POLICY_KEYS.contains(&k.as_str()) {
                    continue;
                } else {
                    rest.insert(k.clone(), v.clone());
                }
            }
            merge_config_object(&mut entry.config, &rest);
            Ok(())
        }
        _ => Err(format!("invalid {label}: expected table or boolean")),
    }
}

fn is_in_plugins_disabled(root: &Map<String, Value>, name: &str) -> bool {
    root.get("plugins")
        .and_then(Value::as_object)
        .and_then(|p| p.get("disabled"))
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str().map(str::trim) == Some(name)))
}

fn plugins_table_entry<'a>(root: &'a Map<String, Value>, group: &str) -> Option<&'a Value> {
    if RESERVED_PLUGINS_TABLE_KEYS.contains(&group) {
        return None;
    }
    root.get("plugins")?.as_object()?.get(group)
}

fn scoped_overlay_entry<'a>(
    root: &'a Map<String, Value>,
    scope: &str,
    group: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> Option<(String, &'a Value)> {
    if RESERVED_PLUGINS_TABLE_KEYS.contains(&group) {
        return None;
    }
    if scope.eq_ignore_ascii_case("store") {
        let alias = store_alias.map(str::trim).filter(|s| !s.is_empty())?;
        let val = root
            .get("stores")?
            .as_object()?
            .get(alias)?
            .as_object()?
            .get("plugins")?
            .as_object()?
            .get(group)?;
        Some((format!("[stores.{alias}.plugins.{group}]"), val))
    } else {
        let roles_val = root.get("roles")?.as_object()?;
        let val = match_role_iter(roles_val.iter(), role)?
            .get("plugins")?
            .as_object()?
            .get(group)?;
        Some((format!("[roles.{}.plugins.{group}]", role.unwrap_or("default")), val))
    }
}

fn apply_group_override(entry: &mut GroupConfigEntry, ov: Option<&GroupConfigEntry>) -> bool {
    let Some(ov) = ov else {
        return false;
    };
    entry.enabled = ov.enabled;
    if let Some(obj) = ov.config.as_object() {
        merge_config_object(&mut entry.config, obj);
    } else if !ov.config.is_null() {
        entry.config = ov.config.clone();
    }
    true
}

pub fn resolve_named_plugin_group(
    root: Option<&Map<String, Value>>,
    scope: &str,
    group: &str,
    default_enabled: bool,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> Result<GroupConfigEntry, String> {
    let mut entry = GroupConfigEntry { enabled: default_enabled, config: Value::Null };
    let Some(root) = root else {
        return Ok(entry);
    };
    reject_legacy_plugin_config_keys(root, None)?;
    if !scope.eq_ignore_ascii_case("store")
        && !matches!(group, "plugins" | "store" | "stores" | "roles")
    {
        if let Some(top) = root.get(group).filter(|v| v.is_object()) {
            apply_group_layer(&mut entry, top, &format!("[{group}]"), true)?;
        }
    }
    if is_in_plugins_disabled(root, group) {
        entry.enabled = false;
    }
    if let Some(gval) = plugins_table_entry(root, group) {
        apply_group_layer(&mut entry, gval, &format!("[plugins.{group}]"), true)?;
    }
    if let Some((label, gval)) = scoped_overlay_entry(root, scope, group, role, store_alias) {
        apply_group_layer(&mut entry, gval, &label, true)?;
    }
    Ok(entry)
}

pub fn validate_plugins_group_entries(root: &Map<String, Value>, _scope: &str) -> Result<(), String> {
    reject_legacy_plugin_config_keys(root, None)?;
    if let Some(po) = root.get("plugins").and_then(Value::as_object) {
        for (k, v) in po {
            if RESERVED_PLUGINS_TABLE_KEYS.contains(&k.as_str()) {
                continue;
            }
            let mut dummy = GroupConfigEntry::default();
            apply_group_layer(&mut dummy, v, &format!("[plugins.{k}]"), true)?;
            if v.is_object() {
                let _: PluginPolicyConfig = serde_json::from_value(v.clone())
                    .map_err(|e| format!("invalid [plugins.{k}] policy: {e}"))?;
            }
        }
    }
    Ok(())
}

pub fn resolve_spec_group_configs<T>(
    spec: &PluginSpec<T>,
    root: Option<&Map<String, Value>>,
    role: Option<&str>,
    store_alias: Option<&str>,
    overrides: &BTreeMap<String, GroupConfigEntry>,
) -> Result<BTreeMap<String, GroupConfigEntry>, String> {
    if let Some(r) = root {
        validate_plugins_group_entries(r, spec.effective_scope())?;
    }
    if spec.groups.is_empty() {
        let gscope = spec.effective_scope();
        let def_en = spec.default_enabled.unwrap_or(true);
        let mut entry =
            resolve_named_plugin_group(root, gscope, &spec.name, def_en, role, store_alias)?;
        let has_override = apply_group_override(&mut entry, overrides.get(&spec.name));
        if spec.pinned
            && !entry.enabled
            && (has_override
                || def_en
                || has_explicit_group_disable(root, gscope, &spec.name, role, store_alias))
        {
            return Err(format!(
                "plugin '{}' group '{}' is pinned and cannot be disabled",
                spec.name, spec.name
            ));
        }
        let explicit_group_cfg =
            has_scoped_plugin_group_config(root, gscope, &spec.name, role, store_alias);
        let mut out = BTreeMap::new();
        if has_override
            || entry.enabled != def_en
            || (explicit_group_cfg && !entry.config.is_null())
        {
            out.insert(spec.name.clone(), entry);
        }
        return Ok(out);
    }
    let mut out = BTreeMap::new();
    let eff_scope = spec.effective_scope();
    let plugin_disabled_at_pkg =
        plugin_level_disabled_in_config(spec, root, eff_scope, role, store_alias);
    for g in spec.groups_in_scope(eff_scope) {
        let mut entry = resolve_named_plugin_group(
            root,
            eff_scope,
            &g.name,
            g.is_default_enabled(),
            role,
            store_alias,
        )?;
        let has_override = apply_group_override(&mut entry, overrides.get(&g.name));
        if plugin_disabled_at_pkg
            && !has_override
            && !has_explicit_group_enable(root, eff_scope, &g.name, role, store_alias)
            && !g.pinned
        {
            entry.enabled = false;
        }
        if g.pinned && !entry.enabled {
            return Err(format!(
                "plugin '{}' group '{}' is pinned and cannot be disabled",
                spec.name, g.name
            ));
        }
        out.insert(g.name.clone(), entry);
    }
    Ok(out)
}

fn explicit_group_entry_enabled(val: &Value) -> Option<bool> {
    val.as_bool().or_else(|| val.as_object()?.get("enabled")?.as_bool())
}

fn has_non_policy_keys(val: &Value) -> bool {
    val.as_object()
        .is_some_and(|obj| obj.keys().any(|k| !PLUGIN_POLICY_KEYS.contains(&k.as_str())))
}

fn explicit_group_enabled_override(
    root: Option<&Map<String, Value>>,
    scope: &str,
    group: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> Option<bool> {
    let root = root?;
    let mut explicit = plugins_table_entry(root, group).and_then(explicit_group_entry_enabled);
    if let Some((_, val)) = scoped_overlay_entry(root, scope, group, role, store_alias) {
        if let Some(b) = explicit_group_entry_enabled(val) {
            explicit = Some(b);
        }
    }
    explicit
}

fn has_explicit_group_disable(
    root: Option<&Map<String, Value>>,
    scope: &str,
    group: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> bool {
    explicit_group_enabled_override(root, scope, group, role, store_alias) == Some(false)
}

fn has_scoped_plugin_group_config(
    root: Option<&Map<String, Value>>,
    scope: &str,
    group: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> bool {
    let Some(root) = root else {
        return false;
    };
    plugins_table_entry(root, group).is_some_and(has_non_policy_keys)
        || scoped_overlay_entry(root, scope, group, role, store_alias)
            .is_some_and(|(_, v)| has_non_policy_keys(v))
}

pub fn has_explicit_group_enable(
    root: Option<&Map<String, Value>>,
    scope: &str,
    group: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> bool {
    explicit_group_enabled_override(root, scope, group, role, store_alias) == Some(true)
}

fn plugin_level_disabled_in_config<T>(
    spec: &PluginSpec<T>,
    root: Option<&Map<String, Value>>,
    scope: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> bool {
    if spec.groups.iter().any(|g| g.name == spec.name) {
        return false;
    }
    match explicit_group_enabled_override(root, scope, &spec.name, role, store_alias) {
        Some(b) => !b,
        None => {
            root.is_some_and(|r| is_in_plugins_disabled(r, &spec.name))
                || spec.default_enabled == Some(false)
        }
    }
}

pub fn merge_scoped_plugin_config_stripping_enabled(
    dst: &mut Value,
    root: Option<&Map<String, Value>>,
    scope: &str,
    name: &str,
    role: Option<&str>,
    store_alias: Option<&str>,
) {
    if let Some(obj) = dst.as_object_mut() {
        for key in PLUGIN_POLICY_KEYS {
            obj.remove(*key);
        }
    }
    if RESERVED_PLUGINS_TABLE_KEYS.contains(&name) {
        return;
    }
    let Some(root) = root else {
        return;
    };
    let merge_stripped = |target: &mut Value, src: &Value| {
        let Some(obj) = src.as_object() else {
            return;
        };
        let mut filtered = Map::new();
        for (k, v) in obj {
            if !PLUGIN_POLICY_KEYS.contains(&k.as_str()) {
                filtered.insert(k.clone(), v.clone());
            }
        }
        merge_config_object(target, &filtered);
    };
    if let Some(val) = plugins_table_entry(root, name) {
        merge_stripped(dst, val);
    }
    if let Some((_, val)) = scoped_overlay_entry(root, scope, name, role, store_alias) {
        merge_stripped(dst, val);
    }
}

pub fn is_plugin_name_enabled_in_config(
    root: Option<&Map<String, Value>>,
    scope: &str,
    name: &str,
    default_enabled: bool,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> bool {
    resolve_named_plugin_group(root, scope, name, default_enabled, role, store_alias)
        .map_or(default_enabled, |e| e.enabled)
}

pub fn is_spec_enabled_in_config<T>(
    spec: &PluginSpec<T>,
    root: Option<&Map<String, Value>>,
    role: Option<&str>,
    store_alias: Option<&str>,
) -> bool {
    let scope = spec.effective_scope();
    let in_scope: Vec<&PluginGroupDecl> = spec.groups_in_scope(scope).collect();
    if in_scope.is_empty() {
        let def_en = spec.default_enabled.unwrap_or(true);
        return spec.group_configs.get(&spec.name).map_or_else(
            || is_plugin_name_enabled_in_config(root, scope, &spec.name, def_en, role, store_alias),
            |e| e.enabled,
        );
    }
    if plugin_level_disabled_in_config(spec, root, scope, role, store_alias)
        && !in_scope
            .iter()
            .any(|g| has_explicit_group_enable(root, scope, &g.name, role, store_alias))
    {
        return false;
    }
    in_scope.iter().any(|g| {
        spec.group_configs.get(&g.name).map_or_else(
            || {
                is_plugin_name_enabled_in_config(
                    root,
                    scope,
                    &g.name,
                    g.is_default_enabled(),
                    role,
                    store_alias,
                )
            },
            |e| e.enabled,
        )
    })
}

// ── Manifest table & group validation ─────────────────────────────────────────────────────────

pub fn validate_manifest_tables(
    plugin: &str,
    items: Vec<TableItem>,
) -> Result<(Vec<TableDecl>, Vec<TableAccessDecl>), String> {
    let mut tables = Vec::new();
    let mut table_access = Vec::new();
    for item in items {
        match item {
            TableItem::Access(a) => {
                let name = a.name.trim();
                if !is_valid_plugin_ident(name) {
                    return Err(format!("plugin '{plugin}': invalid table name '{}'", a.name));
                }
                let file = validate_manifest_table_file(plugin, name, a.file.as_deref())?;
                table_access.push(TableAccessDecl { name: name.to_string(), access: a.access, file });
            }
            TableItem::Decl(mut t) => {
                let tname = t.name.trim().to_string();
                if !is_valid_plugin_ident(&tname) {
                    return Err(format!("plugin '{plugin}': invalid table name '{}'", t.name));
                }
                if is_reserved_core_table(&tname) {
                    return Err(format!(
                        "plugin '{plugin}': reserved Store table '{}' cannot be defined as an owned table; use access = \"read\"|\"read_write\"",
                        t.name
                    ));
                }
                if t.columns.is_empty() {
                    return Err(format!(
                        "plugin '{plugin}': table '{}' must define columns or access = \"read\"|\"read_write\"",
                        t.name
                    ));
                }
                t.file = validate_manifest_table_file(plugin, &tname, t.file.as_deref())?;
                tables.push(t);
            }
        }
    }
    Ok((tables, table_access))
}

pub fn validate_manifest_groups(
    plugin: &str,
    groups: &[PluginGroupDecl],
) -> Result<Vec<PluginGroupDecl>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(groups.len());
    for g in groups {
        let gname = validate_plugin_name(&g.name)
            .map_err(|e| format!("plugin '{plugin}' [[groups]]: {e}"))?;
        if !seen.insert(gname.clone()) {
            return Err(format!("plugin '{plugin}': duplicate [[groups]] name '{gname}'"));
        }
        let scope = g
            .scope
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| match s.to_ascii_lowercase().as_str() {
                "agent" => Ok("agent".to_string()),
                "store" => Ok("store".to_string()),
                other => Err(format!(
                    "plugin '{plugin}' group '{gname}': invalid scope '{other}' (expected 'agent' or 'store')"
                )),
            })
            .transpose()?;
        for cb in &g.callbacks {
            validate_callback_decl(cb)
                .map_err(|e| format!("plugin '{plugin}' group '{gname}': {e}"))?;
        }
        for pat in &g.on {
            if pat.trim().is_empty() {
                return Err(format!(
                    "plugin '{plugin}' group '{gname}': 'on' pattern must not be empty"
                ));
            }
        }
        for req in &g.requires {
            if req.trim().is_empty() {
                return Err(format!(
                    "plugin '{plugin}' group '{gname}': 'requires' entry must not be empty"
                ));
            }
        }
        for scheme in &g.emit_schemes {
            let s = scheme.trim().trim_end_matches("://");
            if s.is_empty()
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_'))
            {
                return Err(format!(
                    "plugin '{plugin}' group '{gname}': invalid 'emit_schemes' entry '{scheme}'"
                ));
            }
        }
        let mut normalized = g.clone();
        normalized.name = gname;
        normalized.scope = scope;
        normalized.emit_schemes = g
            .emit_schemes
            .iter()
            .map(|s| s.trim().trim_end_matches("://").to_ascii_lowercase())
            .collect();
        out.push(normalized);
    }
    Ok(out)
}

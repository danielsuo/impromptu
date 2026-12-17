//! Pure manifest types, policy descriptors, and validation for external `plugin.toml` folders.

mod groups;
mod validate;

pub use groups::{
    has_explicit_group_enable, is_plugin_name_enabled_in_config, is_spec_enabled_in_config,
    merge_scoped_plugin_config_stripping_enabled, resolve_named_plugin_group,
    resolve_spec_group_configs, validate_plugins_group_entries, PLUGIN_POLICY_KEYS,
    RESERVED_PLUGINS_TABLE_KEYS,
};
pub use validate::{
    is_reserved_core_table, is_safe_iframe_url, is_valid_plugin_ident, resolve_command_descriptor,
    resolve_layout_descriptor_with, resolve_object_descriptor, resolve_theme_descriptor_with,
    resolve_widget_descriptor_with, theme_decl_from_path, validate_callback_decl,
    validate_command_decl, validate_manifest_commands, validate_manifest_groups,
    validate_manifest_objects, validate_manifest_tables, validate_object_decl,
    validate_plugin_name, RESERVED_LOCAL_PLUGIN_NAME,
};

use super::protocol::{
    CallbackDecl, CapabilitySet, CommandDecl, LayoutDecl, ModelDecl, ObjectDecl, SkillDecl,
    TableAccess,
    TableAccessDecl, TableDecl, ThemeDecl, ToolDecl, WidgetDecl,
};
use super::rpc::{GroupConfigEntry, HostContext};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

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
    /// Parses `[plugins.<name>]` host capability/lifecycle policy entries from the unified
    /// `[plugins]` table, rejecting legacy `[plugins.oop]` with a migration error.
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
                        PluginPolicyConfig {
                            enabled: Some(*b),
                            ..Default::default()
                        },
                    );
                }
                Value::Object(_) => {
                    let pol: PluginPolicyConfig = serde_json::from_value(val.clone())
                        .map_err(|e| format!("invalid [plugins.{name}] policy: {e}"))?;
                    out.insert(name.clone(), pol);
                }
                _ => {
                    return Err(format!(
                        "invalid [plugins.{name}]: expected table or boolean"
                    ));
                }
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
    /// When true (bundled default plugins or explicit operator opt-in), inherit the plugin's
    /// declared `[capabilities]` from `plugin.toml` as the base grant; any explicit `Some(...)`
    /// field in `[plugins.<name>]` (including `Some(false)` or `Some([])`) overrides/narrows
    /// the manifest grant. Defaults to `false` (strict default-deny for untrusted 3P plugins).
    pub grant_manifest: bool,
    pub allow: Option<Vec<String>>,
    pub allow_in_subagent: Option<bool>,
    pub emit_allow: Option<Vec<String>>,
    pub tables_allow: Option<Vec<String>>,
    pub read_tables: Option<Vec<String>>,
    pub write_tables: Option<Vec<String>>,
    pub env: BTreeMap<String, String>,
    /// Optional explicit command override forcing out-of-process execution of the given binary
    /// (even when a built-in in-process factory is registered for this plugin name).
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
                if t.is_empty() {
                    vec![]
                } else {
                    vec![t.to_string()]
                }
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

/// Classification of an individual `[[groups]]` `core::Plugin` within a plugin manifest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PluginGroupKind {
    #[default]
    Capability,
    Policy,
    Adapter,
    Observer,
}

impl PluginGroupKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Capability => "capability",
            Self::Policy => "policy",
            Self::Adapter => "adapter",
            Self::Observer => "observer",
        }
    }
}

/// Declared non-graph and graph `StateFn` key access in `plugin.toml` (`[state_keys]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ManifestStateKeys {
    #[serde(default, alias = "reads", skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<String>,
    #[serde(default, alias = "writes", skip_serializing_if = "Vec::is_empty")]
    pub write: Vec<String>,
}

impl ManifestStateKeys {
    pub fn is_empty(&self) -> bool {
        self.read.is_empty() && self.write.is_empty()
    }
}

/// Additive `[[groups]]` declaration allowing one OOP binary to package multiple independently
/// toggleable `core::Plugin` groups (e.g. `shell` + `safe_shell` + `loop_breaker`).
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
        if raw.is_some_and(|s| s.eq_ignore_ascii_case("store")) {
            "store"
        } else {
            "agent"
        }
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

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(default)]
pub struct PluginManifest {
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
    pub tools: Vec<ToolDecl>,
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
    pub config_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<PluginGroupDecl>,
}

#[derive(Debug, Clone, Default)]
pub struct PluginSpec {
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
    /// `true` when `cmd` was explicitly overridden via `[plugins.<name>].cmd`, bypassing any
    /// registered in-process built-in factory so the external command is spawned over stdio.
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
    pub tools: Vec<ToolDecl>,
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
    pub config_schema: Option<Value>,
}

impl PluginSpec {
    pub fn is_store_scope(&self) -> bool {
        self.scope.as_deref().is_some_and(|s| s.trim().eq_ignore_ascii_case("store"))
    }

    /// Returns `true` when this plugin should be hosted by the Agent OOP supervisor (`scope = "agent"`
    /// unsplit plugins, or multi-group manifests that declare at least one `agent`-scoped group).
    pub fn is_agent_oop_eligible(&self) -> bool {
        if self.is_store_scope() {
            return false;
        }
        if self.groups.is_empty() {
            return true;
        }
        self.groups_in_scope("agent").next().is_some()
    }

    /// Returns `true` when this plugin should be hosted by the Store OOP supervisor (`scope = "store"`
    /// unsplit plugins, or multi-group manifests that declare at least one `store`-scoped group).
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

    /// Returns `true` when at least one declared group in this spec's effective scope is enabled,
    /// or — for unsplit manifests (`groups.is_empty()`) — when the implicit primary group
    /// (`self.name`) is enabled in `group_configs`.
    pub fn has_any_enabled_group(&self) -> bool {
        let scope = self.effective_scope();
        let mut saw_group = false;
        for g in self.groups_in_scope(scope) {
            saw_group = true;
            if self.is_group_enabled(&g.name) {
                return true;
            }
        }
        if saw_group {
            false
        } else {
            self.is_group_enabled(&self.name)
        }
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
        // Ungrouped/dynamic tools (e.g. drop-in [tools] or unsplit manifests) follow the primary capability group.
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

    /// Returns `true` when `key` matches any declared `state_writes` (or `state_reads` when
    /// `!write`) pattern across this spec's `[[groups]]`, preserving strict fail-closed access
    /// against `policy.*` and raw `state:*` host namespaces.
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
        use super::Capability;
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

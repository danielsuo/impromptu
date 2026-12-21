use crate::policy::ToolPolicy;
use impromptu_core::matches_event_pattern;
use impromptu_core::rpc::MethodSpec;
use crate::plugin_host::PluginRuntimeStatus;
use impromptu_core::plugin::{
    CallbackDelivery,
    CallbackMode,
    ModelDecl,
    OnTimeout,
    PluginManifest,
    PluginSpec,
    StateView,
    ToolDecl,
};
use impromptu_turn::DoorClass;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::Path;

pub fn event_matches_pattern(pattern: &str, kind: &str) -> bool {
    matches_event_pattern(pattern, kind)
}

/// Loads any `[[models]]` declarations from `<root_dir>/plugin.toml` without spawning the plugin,
/// returning `Ok(Vec::new())` when `plugin.toml` is absent and `Err` on read or TOML parse failure.
pub fn try_load_manifest_models(root_dir: &Path) -> Result<Vec<ModelDecl>, String> {
    let path = root_dir.join("plugin.toml");
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("failed to read '{}': {e}", path.display())),
    };
    impromptu_core::config::parse_toml_str::<PluginManifest>(&raw)
        .map(|m| m.models)
        .map_err(|e| format!("failed to parse '{}': {e}", path.display()))
}

/// Loads any `[[models]]` declarations from `<root_dir>/plugin.toml` without spawning the plugin.
pub fn load_manifest_models(root_dir: &Path) -> Vec<ModelDecl> {
    match try_load_manifest_models(root_dir) {
        Ok(models) => models,
        Err(err) => {
            eprintln!("[plugin] warning: {err}");
            Vec::new()
        }
    }
}

/// Canonical snake_case label for a [`DoorClass`].
pub fn door_class_label(door: DoorClass) -> &'static str {
    match door {
        DoorClass::Read => "read",
        DoorClass::TwoWay => "two_way",
        DoorClass::OneWay => "one_way",
    }
}

fn door_rank(door: DoorClass) -> u8 {
    match door {
        DoorClass::Read => 0,
        DoorClass::TwoWay => 1,
        DoorClass::OneWay => 2,
    }
}

/// Evaluates whether `tool_name` (with reversibility `door`) is permitted by `policy`.
pub fn check_tool_policy(
    policy: &ToolPolicy,
    tool_name: &str,
    door: DoorClass,
) -> (bool, Option<String>) {
    if policy.exempt.iter().any(|e| e == tool_name) {
        return (true, None);
    }
    if policy.deny.iter().any(|d| d == tool_name) {
        return (false, Some(format!("blocked by active tool_policy.deny ('{tool_name}')")));
    }
    if !policy.allow.is_empty() && !policy.allow.iter().any(|a| a == tool_name) {
        return (false, Some(format!("not listed in active tool_policy.allow ('{tool_name}')")));
    }
    if let Some(max_d) = policy.max_door {
        let one_way_ok =
            door == DoorClass::OneWay && policy.one_way_allow.iter().any(|a| a == tool_name);
        if door_rank(door) > door_rank(max_d) && !one_way_ok {
            return (
                false,
                Some(format!(
                    "tool door '{}' exceeds active max_door '{}'",
                    door_class_label(door),
                    door_class_label(max_d)
                )),
            );
        }
    }
    (true, None)
}

/// Collects active `IMP_*` environment overrides as a structured config layer JSON object.
pub fn collect_imp_env_layer(extra_vars: &[(&str, &str)]) -> Value {
    let mut root = Map::new();
    let policy = ToolPolicy::from_env();
    let mut tp = Map::new();
    if std::env::var_os("IMP_TOOL_POLICY_ALLOW").is_some() {
        tp.insert("allow".into(), json!(policy.allow));
    }
    if std::env::var_os("IMP_TOOL_POLICY_DENY").is_some() {
        tp.insert("deny".into(), json!(policy.deny));
    }
    if std::env::var_os("IMP_TOOL_POLICY_EXEMPT").is_some() {
        tp.insert("exempt".into(), json!(policy.exempt));
    }
    if std::env::var_os("IMP_TOOL_RESPECT_SKILLS").is_some() {
        tp.insert("respect_skills".into(), json!(policy.respect_skills));
    }
    if let Some(max_d) = policy.max_door {
        tp.insert("max_door".into(), json!(door_class_label(max_d)));
    }
    if std::env::var_os("IMP_TOOL_POLICY_ONE_WAY_ALLOW").is_some() {
        tp.insert("one_way_allow".into(), json!(policy.one_way_allow));
    }
    if std::env::var_os("IMP_TOOL_CONFIRM_ONE_WAY").is_some() {
        tp.insert("confirm_one_way".into(), json!(policy.require_one_way_confirmation));
    }
    if !tp.is_empty() {
        root.insert("tool_policy".into(), Value::Object(tp));
    }

    let mut st = Map::new();
    for (env_k, sub_k) in [
        ("IMP_STORE_PATH", "path"),
        ("IMP_STORE_TARGET", "target"),
    ] {
        if let Ok(v) = std::env::var(env_k) {
            let s = v.trim();
            if !s.is_empty() {
                st.insert(sub_k.into(), json!(s));
            }
        }
    }
    if !st.is_empty() {
        root.insert("store".into(), Value::Object(st));
    }

    for &(env_k, cfg_k) in [
        ("IMP_HEADLESS", "headless"),
        (
            impromptu_core::plugin::supervisor::PLUGIN_BIN_DIR_ENV,
            "plugin_bin_dir",
        ),
        ("IMP_REPO_ROOT", "repo_root"),
    ]
    .iter()
    .chain(extra_vars.iter())
    {
        if let Ok(v) = std::env::var(env_k) {
            let s = v.trim();
            if !s.is_empty() {
                root.insert(cfg_k.into(), json!(s));
            }
        }
    }
    Value::Object(root)
}

/// Per-plugin input supplied to [`build_runtime_inspection`].
#[derive(Debug, Clone)]
pub struct PluginInspectInput {
    pub spec: PluginSpec,
    pub enabled: bool,
    pub source: String,
    pub runtime: Option<PluginRuntimeStatus>,
    pub models: Vec<ModelDecl>,
    pub live_tools: Option<Vec<ToolDecl>>,
    pub live_methods: Option<Vec<MethodSpec>>,
    pub parse_error: Option<String>,
}

/// Ordered configuration layer supplied to [`build_config_provenance`] (lowest to highest priority).
#[derive(Debug, Clone)]
pub struct ConfigLayerInput {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub path: Option<String>,
    pub loaded: bool,
    pub values: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginInspectEntry {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub rpc_version: u32,
    pub enabled: bool,
    pub source: String,
    pub path: String,
    pub cmd: Vec<String>,
    pub allowed_capabilities: Vec<String>,
    pub allow_in_subagent: bool,
    pub emit_allow: Vec<String>,
    pub has_background_source: bool,
    pub live_probed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<PluginRuntimeStatus>,
    pub tools_count: usize,
    pub hooks_count: usize,
    pub tables_count: usize,
    pub widgets_count: usize,
    pub layouts_count: usize,
    pub skills_count: usize,
    pub models_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookInspectEntry {
    pub order: usize,
    pub plugin: String,
    pub pattern: String,
    pub mode: CallbackMode,
    pub priority: i32,
    pub state: StateView,
    pub delivery: CallbackDelivery,
    pub on_timeout: OnTimeout,
    pub timeout_ms: u64,
    pub one_shot: bool,
    pub enabled: bool,
    pub permitted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolInspectEntry {
    pub name: String,
    pub source: String,
    pub source_kind: String,
    pub description: String,
    pub door: DoorClass,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    pub enabled: bool,
    pub permitted: bool,
    pub live_verified: bool,
    pub parameters: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_renderer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MethodInspectEntry {
    pub method: String,
    pub mode: String,
    pub category: String,
    pub providers: Vec<String>,
    pub live_verified: bool,
    pub input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunk_schema: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableInspectEntry {
    pub name: String,
    pub core_table: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_key: Option<String>,
    pub versioned: bool,
    pub columns: Vec<Value>,
    pub readers: Vec<String>,
    pub writers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigLayer {
    pub id: String,
    pub kind: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub loaded: bool,
    pub precedence: usize,
    pub key_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigOverrideEntry {
    pub layer_id: String,
    pub layer_kind: String,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigKeyProvenance {
    pub key: String,
    pub value: Value,
    pub source_id: String,
    pub source_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overridden: Vec<ConfigOverrideEntry>,
    pub is_override: bool,
    pub restart_required: bool,
    pub redacted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigInspection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    pub exists: bool,
    pub effective: Value,
    pub layers: Vec<ConfigLayer>,
    pub entries: Vec<ConfigKeyProvenance>,
    pub override_count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectSummary {
    pub plugins_total: usize,
    pub plugins_active: usize,
    pub plugins_running: usize,
    pub hooks_total: usize,
    pub hooks_active: usize,
    pub tools_total: usize,
    pub tools_active: usize,
    pub methods_total: usize,
    pub tables_total: usize,
    pub config_keys: usize,
    pub config_overrides: usize,
    pub warnings_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeInspection {
    pub imp_version: String,
    pub rpc_version: u32,
    pub live: bool,
    pub summary: InspectSummary,
    pub plugins: Vec<PluginInspectEntry>,
    pub hooks: Vec<HookInspectEntry>,
    pub tools: Vec<ToolInspectEntry>,
    pub methods: Vec<MethodInspectEntry>,
    pub tables: Vec<TableInspectEntry>,
    pub config: ConfigInspection,
    pub contract_warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcDryRunResult {
    pub dry_run: bool,
    pub persisted: bool,
    pub valid: bool,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub providers: Vec<String>,
    pub request: Value,
    pub errors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunk_schema: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simulated_result: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDryRunResult {
    pub dry_run: bool,
    pub persisted: bool,
    pub valid: bool,
    pub tool: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub door: Option<DoorClass>,
    pub enabled: bool,
    pub permitted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    pub args: Value,
    pub errors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Value>,
}

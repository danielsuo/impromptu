//! Single typed `core::rpc` schema contract, constants, config/event DTOs, and collected
//! [`MethodSpec`] catalog for `packages/skills/` (honoring `tools/verify/doctor.sh:1205`).

use crate::local_io::find_builtin_plugin_bin;
use impromptu_core::agent::Message;
use impromptu_core::plugin::{
    core_contract_methods, OnTimeout, CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    find_contract_method, MethodSpec, RpcError, RpcErrorCode, RPC_CANCEL_METHOD,
    RPC_METHODS_METHOD,
};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

// ── Plugin, version, event, table, and capability constants ──────────────────────────────────────

pub const PLUGIN_NAME: &str = "skills";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const SKILLS_PLUGIN_TOML: &str = include_str!("../plugin.toml");

pub const EVENT_APP_START: &str = "app.start";
pub const EVENT_TURN_START: &str = "turn.start";
pub const EVENT_TURN_DONE: &str = "turn.done";
pub const EVENT_COMPACTION_DONE: &str = "compaction.done";
pub const EVENT_TOOL_CALL: &str = "tool.call";
pub const EVENT_TOOL_DONE: &str = "tool.done";

pub const SKILLS_CONSUMED_EVENTS: &[&str] = &[
    EVENT_APP_START,
    EVENT_TURN_START,
    EVENT_TURN_DONE,
    EVENT_COMPACTION_DONE,
    EVENT_TOOL_CALL,
    EVENT_TOOL_DONE,
];

pub const CALLBACK_TIMEOUT_APP_START_MS: u64 = 20_000;
pub const CALLBACK_TIMEOUT_TURN_START_MS: u64 = 10_000;
pub const CALLBACK_TIMEOUT_TURN_DONE_MS: u64 = 10_000;
pub const CALLBACK_TIMEOUT_COMPACTION_DONE_MS: u64 = 10_000;
pub const CALLBACK_TIMEOUT_TOOL_CALL_MS: u64 = 5_000;
pub const CALLBACK_TIMEOUT_TOOL_DONE_MS: u64 = 5_000;

/// Maximum number of configured `pinned_skills` entries.
pub const MAX_PINNED_SKILLS: usize = 16;
/// Hard per-skill byte ceiling (`4k` tokens = `16 KiB`) for an inlined pinned skill body.
pub const MAX_PINNED_SKILL_BYTES: usize = 16 * 1024;
/// Hard total byte ceiling (`8k` tokens = `32 KiB`) for the rendered pinned-skills block
/// (tracked separately from `Knowledge` K4 KB budgets).
pub const MAX_PINNED_SKILLS_TOTAL_BYTES: usize = 32 * 1024;
/// Explicit marker appended when a pinned skill body exceeds [`MAX_PINNED_SKILL_BYTES`].
pub const PINNED_SKILL_TRUNCATED_MARKER: &str =
    "\n...[truncated at 16 KiB (4k token) per-skill limit]";
/// Explicit marker appended when combined pinned skills exceed [`MAX_PINNED_SKILLS_TOTAL_BYTES`].
pub const PINNED_SKILLS_TOTAL_TRUNCATED_MARKER: &str =
    "\n...[truncated at 32 KiB (8k token) total pinned_skills limit]";

/// Maximum number of `prompt_files` entries per channel.
pub const MAX_CHANNEL_PROMPT_FILES: usize = 16;
/// Maximum bytes read from a single channel prompt file (`64 KiB`).
pub const MAX_CHANNEL_PROMPT_FILE_BYTES: usize = 64 * 1024;
/// Maximum combined bytes injected across channel prompt files (`128 KiB`).
pub const MAX_CHANNEL_PROMPT_TOTAL_BYTES: usize = 128 * 1024;
/// Maximum UTF-8 byte length of a confined relative path (`pinned_skills` / `prompt_files`).
pub const MAX_CONFINED_REL_PATH_BYTES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillCallbackSpec {
    pub pattern: &'static str,
    pub timeout_ms: u64,
    pub on_timeout: OnTimeout,
}

pub const SKILLS_CALLBACK_SPECS: &[SkillCallbackSpec] = &[
    SkillCallbackSpec {
        pattern: EVENT_APP_START,
        timeout_ms: CALLBACK_TIMEOUT_APP_START_MS,
        on_timeout: OnTimeout::FailOpen,
    },
    SkillCallbackSpec {
        pattern: EVENT_TURN_START,
        timeout_ms: CALLBACK_TIMEOUT_TURN_START_MS,
        on_timeout: OnTimeout::FailOpen,
    },
    SkillCallbackSpec {
        pattern: EVENT_TURN_DONE,
        timeout_ms: CALLBACK_TIMEOUT_TURN_DONE_MS,
        on_timeout: OnTimeout::FailOpen,
    },
    SkillCallbackSpec {
        pattern: EVENT_COMPACTION_DONE,
        timeout_ms: CALLBACK_TIMEOUT_COMPACTION_DONE_MS,
        on_timeout: OnTimeout::FailOpen,
    },
    SkillCallbackSpec {
        pattern: EVENT_TOOL_CALL,
        timeout_ms: CALLBACK_TIMEOUT_TOOL_CALL_MS,
        on_timeout: OnTimeout::FailClosed,
    },
    SkillCallbackSpec {
        pattern: EVENT_TOOL_DONE,
        timeout_ms: CALLBACK_TIMEOUT_TOOL_DONE_MS,
        on_timeout: OnTimeout::FailOpen,
    },
];

pub const TABLE_SKILLS: &str = "skills";
pub const TABLE_ROLE_SKILLS: &str = "role_skills";
pub const TABLE_AGENT_SKILLS: &str = "agent_skills";
pub const TABLE_SKILL_PATHS: &str = "skill_paths";

pub const SKILLS_TABLE_NAMES: &[&str] = &[
    TABLE_SKILLS,
    TABLE_ROLE_SKILLS,
    TABLE_AGENT_SKILLS,
    TABLE_SKILL_PATHS,
];

pub const CAPABILITY_EVENTS_BLOCKING: &str = "events.blocking";
pub const CAPABILITY_TABLES: &str = "tables";
pub const CAPABILITY_GRAPH_READ: &str = "graph.read";

pub const SKILLS_CAPABILITIES: &[&str] = &[
    CAPABILITY_EVENTS_BLOCKING,
    CAPABILITY_TABLES,
    CAPABILITY_GRAPH_READ,
];

pub const SKILLS_BIN_NAME: &str = "impromptu-skills";

// ── Null-safe deserialization & validation helpers ───────────────────────────────────────────────

/// Deserializes `T` while defaulting explicit JSON `null` to `T::default()`.
pub fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn invalid_params(msg: impl Into<String>) -> RpcError {
    RpcError::new(RpcErrorCode::InvalidParams, msg.into())
}

fn validate_non_empty_str(ctx: &str, field: &str, val: &str) -> Result<(), String> {
    if val.trim().is_empty() || val.contains('\0') {
        return Err(format!(
            "invalid {ctx} '{field}': must be a non-empty valid string"
        ));
    }
    Ok(())
}

fn validate_non_empty_opt(ctx: &str, field: &str, val: Option<&str>) -> Result<(), String> {
    if let Some(s) = val {
        validate_non_empty_str(ctx, field, s)?;
    }
    Ok(())
}

/// Normalizes a role identifier for comparison (`trim`, ASCII lowercase, `-` -> `_`).
pub(crate) fn role_id_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    !a.is_empty()
        && a.len() == b.len()
        && a.bytes().zip(b.bytes()).all(|(x, y)| {
            let nx = if x == b'-' { b'_' } else { x.to_ascii_lowercase() };
            let ny = if y == b'-' { b'_' } else { y.to_ascii_lowercase() };
            nx == ny
        })
}

/// Validates and normalizes a channel key (`"#general"` / `"channel:general"` / `"general"` -> `"general"`).
pub fn normalize_channel_key(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("channel:")
        .or_else(|| trimmed.strip_prefix('#'))
        .unwrap_or(trimmed);
    if stripped.is_empty()
        || stripped.len() > 128
        || stripped.chars().any(|c| c.is_control() || c.is_whitespace() || c == '/' || c == '\\')
    {
        return Err(format!(
            "invalid channel identifier '{raw}': must be 1..=128 non-whitespace characters"
        ));
    }
    Ok(stripped.to_ascii_lowercase())
}

/// Validates that `raw` is a clean, confined relative path (rejecting empty, `> 256` B, control
/// bytes, backslashes, absolute paths, `~`, `//`, drive prefixes, `.`, and `..` segments).
/// When `require_skill_md` is `true`, the final path segment must be `"SKILL.md"`.
pub fn validate_confined_relative_path(
    ctx: &str,
    raw: &str,
    require_skill_md: bool,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CONFINED_REL_PATH_BYTES {
        return Err(format!(
            "invalid {ctx} '{raw}': path must be 1..={MAX_CONFINED_REL_PATH_BYTES} bytes"
        ));
    }
    if trimmed.bytes().any(|b| b.is_ascii_control() || b == b'\\') || trimmed.contains('\0') {
        return Err(format!(
            "invalid {ctx} '{raw}': control characters and backslashes are not allowed"
        ));
    }
    let has_drive_prefix = trimmed.as_bytes().get(1) == Some(&b':')
        && trimmed.as_bytes()[0].is_ascii_alphabetic();
    if trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.starts_with('~')
        || trimmed.contains("//")
        || has_drive_prefix
        || Path::new(trimmed).is_absolute()
    {
        return Err(format!(
            "invalid {ctx} '{raw}': must be a relative path (no absolute, '~', or '//' segments)"
        ));
    }
    let segments: Vec<&str> = trimmed.split('/').collect();
    for seg in &segments {
        if seg.is_empty() || *seg == "." || *seg == ".." {
            return Err(format!(
                "invalid {ctx} '{raw}': path must not contain '.' or '..' segments"
            ));
        }
    }
    if !Path::new(trimmed)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(format!(
            "invalid {ctx} '{raw}': path must contain only normal relative components"
        ));
    }
    if require_skill_md && segments.last() != Some(&"SKILL.md") {
        return Err(format!(
            "invalid {ctx} '{raw}': pinned skill path must target a 'SKILL.md' file"
        ));
    }
    Ok(segments.join("/"))
}

/// Validates a single channel's `prompt_files` list (`<= 16` confined relative paths).
pub fn validate_channel_prompt_files(ctx: &str, files: &[String]) -> Result<Vec<String>, String> {
    if files.len() > MAX_CHANNEL_PROMPT_FILES {
        return Err(format!(
            "invalid {ctx}: cannot exceed {MAX_CHANNEL_PROMPT_FILES} files (got {})",
            files.len()
        ));
    }
    let mut out = Vec::with_capacity(files.len());
    for (idx, raw) in files.iter().enumerate() {
        out.push(validate_confined_relative_path(
            &format!("{ctx}[{idx}]"),
            raw,
            false,
        )?);
    }
    Ok(out)
}

/// Declarative eager skill-body pin (`{ path, roles }`, `<= 16` entries total).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PinnedSkillConfig {
    #[schemars(length(min = 1, max = 256))]
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "deserialize_null_default")]
    pub roles: Vec<String>,
}

impl PinnedSkillConfig {
    pub fn validate(&self, ctx: &str) -> Result<(), String> {
        let _ = validate_confined_relative_path(&format!("{ctx}.path"), &self.path, true)?;
        for (idx, role) in self.roles.iter().enumerate() {
            let trimmed = role.trim();
            if trimmed.is_empty()
                || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err(format!(
                    "invalid {ctx}.roles[{idx}] '{role}': must be a non-empty role identifier"
                ));
            }
        }
        Ok(())
    }

    /// Returns `true` if this pinned skill applies to `role`.
    /// Empty `roles` (or `"*"`) matches all roles; non-empty `roles` requires an explicit match.
    pub fn matches_role(&self, role: Option<&str>) -> bool {
        if self.roles.is_empty() || self.roles.iter().any(|r| r.trim() == "*") {
            return true;
        }
        let Some(active) = role.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        self.roles.iter().any(|r| role_id_eq(r, active))
    }
}

/// Validates a `pinned_skills` slice (`<= 16` entries, valid relative `SKILL.md` paths & roles).
pub fn validate_pinned_skills(entries: &[PinnedSkillConfig]) -> Result<(), String> {
    if entries.len() > MAX_PINNED_SKILLS {
        return Err(format!(
            "invalid skills config 'pinned_skills': cannot exceed {MAX_PINNED_SKILLS} entries (got {})",
            entries.len()
        ));
    }
    for (idx, entry) in entries.iter().enumerate() {
        entry.validate(&format!("skills config 'pinned_skills[{idx}]'"))?;
    }
    Ok(())
}

// ── Plugin config & typed event payload contracts ────────────────────────────────────────────────

/// `[skills]` / `plugin/hello` configuration for `impromptu-skills`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SkillsPluginConfig {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub paths: Vec<String>,
    #[schemars(length(min = 1))]
    pub workspace: Option<String>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub enforce_allowed_tools: bool,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub no_global_skills: bool,
    #[schemars(length(min = 1))]
    pub skills_cli: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "deserialize_null_default")]
    pub pinned_skills: Vec<PinnedSkillConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", deserialize_with = "deserialize_null_default")]
    pub channel_prompt_files: BTreeMap<String, Vec<String>>,
}

impl SkillsPluginConfig {
    pub fn validate(&self) -> Result<(), String> {
        for (idx, p) in self.paths.iter().enumerate() {
            if p.trim().is_empty() || p.contains('\0') {
                return Err(format!(
                    "invalid skills config 'paths[{idx}]': must be a non-empty valid path"
                ));
            }
        }
        validate_non_empty_opt("skills config", "workspace", self.workspace.as_deref())?;
        validate_non_empty_opt("skills config", "skills_cli", self.skills_cli.as_deref())?;
        validate_pinned_skills(&self.pinned_skills)?;
        for (ch, files) in &self.channel_prompt_files {
            let norm = normalize_channel_key(ch)
                .map_err(|e| format!("invalid skills config 'channel_prompt_files': {e}"))?;
            let _ = validate_channel_prompt_files(
                &format!("skills config 'channel_prompt_files.{norm}'"),
                files,
            )?;
        }
        Ok(())
    }

    pub fn from_plugin_value(value: &Value) -> Result<Self, RpcError> {
        if value.is_null() {
            return Ok(Self::default());
        }
        if !value.is_object() {
            return Err(invalid_params(
                "invalid skills config: expected a JSON object or null",
            ));
        }
        let cfg: Self = serde_json::from_value(value.clone())
            .map_err(|e| invalid_params(format!("invalid skills config: {e}")))?;
        cfg.validate().map_err(invalid_params)?;
        Ok(cfg)
    }

    /// Returns the JSON Schema for [`SkillsPluginConfig`].
    pub fn json_schema() -> Value {
        impromptu_core::rpc::schema::schema_for::<Self>()
    }

    /// Returns the Settings UI section descriptor advertised via `plugin/hello` (`config_schema`),
    /// consumed by `clients/web/src/config.rs` (`/api/config/schema`) and `ui/features/settings/`.
    pub fn ui_config_schema() -> Value {
        serde_json::json!({
            "section": PLUGIN_NAME,
            "title": "Skills Plugin",
            "fields": [
                { "key": "paths", "type": "string_list", "label": "Skill search paths" },
                { "key": "no_global_skills", "type": "boolean", "label": "Disable host-global user skills/instructions" }
            ]
        })
    }
}

/// Returns the JSON Schema for [`SkillsPluginConfig`].
pub fn config_schema() -> Value {
    SkillsPluginConfig::json_schema()
}

/// Typed `app.start` event payload consumed by `impromptu-skills`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillsAppStartPayload {
    #[schemars(length(min = 1))]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub channel: Option<String>,
}

impl SkillsAppStartPayload {
    pub fn validate(&self) -> Result<(), String> {
        validate_non_empty_opt("app.start payload", "cwd", self.cwd.as_deref())?;
        if let Some(ref ch) = self.channel {
            normalize_channel_key(ch).map_err(|e| format!("invalid app.start payload: {e}"))?;
        }
        Ok(())
    }

    pub fn from_event_payload(value: &Value) -> Result<Self, RpcError> {
        if value.is_null() {
            return Ok(Self::default());
        }
        if !value.is_object() {
            return Err(invalid_params(
                "invalid app.start payload: expected a JSON object or null",
            ));
        }
        let parsed: Self = serde_json::from_value(value.clone())
            .map_err(|e| invalid_params(format!("invalid app.start payload: {e}")))?;
        parsed.validate().map_err(invalid_params)?;
        Ok(parsed)
    }
}

/// Typed `turn.start` event payload consumed by `impromptu-skills`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillsTurnStartPayload {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub user_input: String,
    #[schemars(length(min = 1))]
    pub cwd: Option<String>,
    #[schemars(length(min = 1))]
    pub task_id: Option<String>,
    #[schemars(length(min = 1))]
    pub path: Option<String>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub paths: Vec<String>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub changed_files: Vec<String>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub files: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub bust_cache: bool,
}

impl SkillsTurnStartPayload {
    pub fn validate(&self) -> Result<(), String> {
        validate_non_empty_opt("turn.start payload", "cwd", self.cwd.as_deref())?;
        validate_non_empty_opt("turn.start payload", "task_id", self.task_id.as_deref())?;
        validate_non_empty_opt("turn.start payload", "path", self.path.as_deref())?;
        for (label, list) in [
            ("paths", &self.paths),
            ("changed_files", &self.changed_files),
            ("files", &self.files),
        ] {
            for (idx, item) in list.iter().enumerate() {
                validate_non_empty_str("turn.start payload", &format!("{label}[{idx}]"), item)?;
            }
        }
        Ok(())
    }

    pub fn from_event_payload(value: &Value) -> Result<Self, RpcError> {
        if value.is_null() {
            return Ok(Self::default());
        }
        if !value.is_object() {
            return Err(invalid_params(
                "invalid turn.start payload: expected a JSON object or null",
            ));
        }
        let parsed: Self = serde_json::from_value(value.clone())
            .map_err(|e| invalid_params(format!("invalid turn.start payload: {e}")))?;
        parsed.validate().map_err(invalid_params)?;
        Ok(parsed)
    }
}

/// Typed `turn.done` event payload consumed by `impromptu-skills`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillsTurnDonePayload {}

impl SkillsTurnDonePayload {
    pub fn from_event_payload(value: &Value) -> Result<Self, RpcError> {
        if value.is_null() {
            return Ok(Self::default());
        }
        if !value.is_object() {
            return Err(invalid_params(
                "invalid turn.done payload: expected a JSON object or null",
            ));
        }
        serde_json::from_value(value.clone())
            .map_err(|e| invalid_params(format!("invalid turn.done payload: {e}")))
    }
}

/// Typed `compaction.done` event payload consumed by `impromptu-skills`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillsCompactionDonePayload {
    pub compaction_count: Option<usize>,
    pub freed_tokens: Option<u32>,
}

impl SkillsCompactionDonePayload {
    pub fn from_event_payload(value: &Value) -> Result<Self, RpcError> {
        if value.is_null() {
            return Ok(Self::default());
        }
        if !value.is_object() {
            return Err(invalid_params(
                "invalid compaction.done payload: expected a JSON object or null",
            ));
        }
        serde_json::from_value(value.clone())
            .map_err(|e| invalid_params(format!("invalid compaction.done payload: {e}")))
    }
}

/// Typed `tool.call` event payload consumed by `impromptu-skills`.
///
/// Omits struct-level `#[serde(default)]` so `"name"` stays `required` in JSON Schema and runtime
/// decoding fails closed (`-32602`) when `"name"` is missing, `null`, or blank.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SkillsToolCallPayload {
    #[serde(default)]
    pub id: Option<String>,
    #[schemars(length(min = 1))]
    pub name: String,
    #[serde(default)]
    pub args: Value,
}

impl SkillsToolCallPayload {
    pub fn validate(&self) -> Result<(), String> {
        validate_non_empty_str("tool.call payload", "name", &self.name)
    }

    pub fn from_event_payload(value: &Value) -> Result<Self, RpcError> {
        if !value.is_object() {
            return Err(invalid_params(
                "invalid tool.call payload: expected a JSON object with non-empty 'name'",
            ));
        }
        let parsed: Self = serde_json::from_value(value.clone())
            .map_err(|e| invalid_params(format!("invalid tool.call payload: {e}")))?;
        parsed.validate().map_err(invalid_params)?;
        Ok(parsed)
    }
}

/// Typed `tool.done` event payload consumed by `impromptu-skills`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillsToolDonePayload {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub ok: bool,
    pub call: Option<SkillsToolCallPayload>,
    pub result: Option<Value>,
}

impl SkillsToolDonePayload {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(ref call) = self.call {
            call.validate()?;
        }
        Ok(())
    }

    pub fn from_event_payload(value: &Value) -> Result<Self, RpcError> {
        if value.is_null() {
            return Ok(Self::default());
        }
        if !value.is_object() {
            return Err(invalid_params(
                "invalid tool.done payload: expected a JSON object or null",
            ));
        }
        let parsed: Self = serde_json::from_value(value.clone())
            .map_err(|e| invalid_params(format!("invalid tool.done payload: {e}")))?;
        parsed.validate().map_err(invalid_params)?;
        Ok(parsed)
    }
}

// ── Collected `MethodSpec` contract catalog ──────────────────────────────────────────────────────

pub const METHOD_SKILL_READ: &str = "skill/read";
pub const METHOD_SKILLS_RELOAD: &str = "skills/reload";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillReadParams {
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillReadResult {
    pub body: String,
}

/// Typed request parameters for the `skills/reload` RPC.
///
/// Defaults to `bust_cache = false` (preserving the turn-1 frozen prompt prefix and appending
/// `<skills_delta>` on change). Passing `bust_cache = true` schedules a deliberate full refresh
/// of the frozen `<available_skills>` index, `pinned_skills` block, and `allowed_patterns`
/// snapshot on the next `turn.start`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SkillsReloadParams {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub bust_cache: bool,
}

/// Typed response returned by the `skills/reload` RPC.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillsReloadResult {
    pub ok: bool,
    pub bust_cache: bool,
    pub pending_bust_cache: bool,
}

/// Returns the canonical [`MethodSpec`] for `skill/read`.
pub fn skill_read_method_spec() -> MethodSpec {
    MethodSpec::rpc::<SkillReadParams, SkillReadResult>(METHOD_SKILL_READ)
}

/// Returns the canonical [`MethodSpec`] for `skills/reload`.
pub fn skills_reload_method_spec() -> MethodSpec {
    MethodSpec::rpc::<SkillsReloadParams, SkillsReloadResult>(METHOD_SKILLS_RELOAD)
}

/// Returns plugin-specific `skills/*` [`MethodSpec`] entries served by `impromptu-skills`.
pub fn skills_rpc_methods() -> Vec<MethodSpec> {
    vec![skills_reload_method_spec()]
}

mod arc_vec_serde {
    use impromptu_core::agent::Message;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub fn serialize<S: Serializer>(v: &Arc<Vec<Message>>, s: S) -> Result<S::Ok, S::Error> {
        v.as_ref().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<Vec<Message>>, D::Error> {
        Vec::<Message>::deserialize(d).map(Arc::new)
    }
}

/// Wire-compatible turn state patch emitted by `impromptu-skills` callbacks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillsStatePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub append_system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepend_system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tainted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Vec<Value>>")]
    pub replace_messages: Option<Vec<Message>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub append_messages: Vec<Message>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub plugin_state_patch: BTreeMap<String, Value>,
}

/// Wire-compatible turn state snapshot consumed by `impromptu-skills` callbacks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillsTurnState {
    pub turns: u64,
    pub shutting_down: bool,
    pub tainted: bool,
    #[serde(default, skip_serializing_if = "crate::is_false")]
    pub preserve_wire_tool_specs: bool,
    #[serde(default, with = "arc_vec_serde")]
    pub messages: Arc<Vec<Message>>,
    pub plugin_state: BTreeMap<String, Value>,
    pub system_prompt: String,
    pub tool_specs: Vec<Value>,
}

impl SkillsTurnState {
    /// Applies a [`SkillsStatePatch`] using the host turn-state merge semantics.
    pub fn apply_patch(&mut self, patch: SkillsStatePatch) {
        if patch.tainted == Some(true) {
            self.tainted = true;
        }
        for (prepend, raw) in [(true, patch.prepend_system), (false, patch.append_system)] {
            if let Some(t) = raw.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                self.system_prompt = match (self.system_prompt.trim().is_empty(), prepend) {
                    (true, _) => t.to_string(),
                    (false, true) => format!("{t}\n{}", self.system_prompt),
                    (false, false) => format!("{}\n{t}", self.system_prompt),
                };
            }
        }
        if let Some(allow) = patch.allow_tools {
            self.tool_specs
                .retain(|v| v["name"].as_str().is_some_and(|n| allow.iter().any(|a| a == n)));
            impromptu_core::tool::sort_tool_specs(&mut self.tool_specs);
        }
        if let Some(deny) = patch.deny_tools {
            self.tool_specs
                .retain(|v| v["name"].as_str().is_none_or(|n| !deny.iter().any(|d| d == n)));
            impromptu_core::tool::sort_tool_specs(&mut self.tool_specs);
        }
        if let Some(msgs) = patch.replace_messages {
            self.messages = Arc::new(msgs);
        }
        if !patch.append_messages.is_empty() {
            Arc::make_mut(&mut self.messages).extend(patch.append_messages);
        }
        for (k, v) in patch.plugin_state_patch {
            self.plugin_state.insert(k, v);
        }
    }
}

/// Returns the collected [`MethodSpec`] catalog served by `impromptu-skills` over `core::rpc`.
///
/// Matches `plugin_builder().method_specs()` and the live NDJSON `HelloReply.methods` /
/// `rpc/methods` responses 1:1.
pub fn skills_plugin_methods() -> Vec<MethodSpec> {
    let catalog = core_contract_methods();
    let mut specs: Vec<MethodSpec> = [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_LIST,
        METHOD_EVENT_HANDLE,
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
        impromptu_core::plugin::METHOD_CONFIG_RELOAD,
    ]
    .into_iter()
    .map(|m| {
        find_contract_method(&catalog, m)
            .cloned()
            .unwrap_or_else(|| panic!("missing contract method spec: {m}"))
    })
    .collect();
    specs.extend(skills_rpc_methods());
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

/// Returns the host-bound `PluginPeer` [`MethodSpec`] catalog invoked by `impromptu-skills`.
///
/// `impromptu-skills` invokes no host-bound `PluginPeer` RPCs (`event/emit`, `agent/spawn`, etc.);
/// when compiled with `feature = "store"` and given a `store_target`, `SkillsStoreBridge` opens a
/// Store handle via `RpcStoreOpener` (`store_backend_methods()`).
pub fn skills_host_methods() -> Vec<MethodSpec> {
    Vec::new()
}

/// Returns the deduplicated [`MethodSpec`] contract catalog for `impromptu-skills`.
pub fn methods() -> Vec<MethodSpec> {
    let mut out = skills_plugin_methods();
    for spec in skills_host_methods() {
        if !out.iter().any(|existing| existing.method == spec.method) {
            out.push(spec);
        }
    }
    out
}

/// Resolves the `impromptu-skills` standalone binary path across Cargo, build runfiles, and `PATH`.
pub fn find_skills_bin() -> Option<PathBuf> {
    find_builtin_plugin_bin(
        "IMP_SKILLS_BIN",
        Some("CARGO_BIN_EXE_impromptu-skills"),
        SKILLS_BIN_NAME,
    )
}

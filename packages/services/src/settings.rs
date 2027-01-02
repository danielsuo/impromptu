//! Rolled-up JSON-Schema-backed `SettingsCatalog`, 6-layer `build_config_provenance`,
//! and secret-safe `SettingsSnapshot` projection for core and plugin settings.

mod scopes;

pub(crate) use scopes::is_admin_editable_store_settings_body;
pub use scopes::{
    classify_setting_scope, merge_scoped_settings_layers, patch_store_settings, patch_user_prefs,
    patch_user_profile, read_store_settings, read_user_prefs, read_user_profile,
    require_host_operator, require_host_operator_context, resolve_effective_settings,
    user_prefs_node_id, ChannelAclInput, EffectiveSettingsView, ScopedSettingsError, SettingScope,
    SettingsScope, StoreSettingsAccess, StoreSettingsView, UserNavRailPrefs,
    UserNotificationPrefs, UserPrefs, UserPrefsView, UserProfile, UserProfileView,
    UserShortcutPrefs, MAX_PROFILE_AVATAR_BYTES, MAX_PROFILE_BIO_CHARS,
    MAX_PROFILE_DISPLAY_NAME_CHARS, MAX_PROFILE_HANDLE_BYTES, MAX_PROFILE_TITLE_CHARS,
    MAX_STORE_SETTINGS_BYTES, MAX_USER_PREFS_BYTES, MAX_USER_PROFILE_BYTES,
    STORE_SETTINGS_NODE_ID, STORE_SETTINGS_TAG_KIND_POLICY, USER_PREFS_STATE_KEY,
    USER_PREFS_TAG_STATE, USER_PREFS_TAG_VISIBILITY_SELF,
};

use impromptu_core::redact::{
    is_sensitive_key_name, normalize_sensitive_key_name, REDACTED,
};
use impromptu_core::contracts::PluginGroupKind;
use impromptu_core::plugin::{
    PluginGroupDecl,
    PluginSpec,
    PLUGIN_POLICY_KEYS,
    RESERVED_PLUGINS_TABLE_KEYS,
};
use sha2::{Digest, Sha256};

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Canonical winning setting provenance layer exposed on `SettingFieldView.source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingSource {
    Default,
    User,
    Role,
    Env,
    Cli,
}

/// Ordered 6-layer configuration precedence stack (lowest to highest):
/// `0: Default` < `1: BundleDefault` < `2: User` < `3: Role` < `4: Env` < `5: Cli`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceLayerKind {
    Default,
    BundleDefault,
    User,
    Role,
    Env,
    Cli,
}

impl ProvenanceLayerKind {
    pub const fn as_setting_source(self) -> SettingSource {
        match self {
            Self::Default | Self::BundleDefault => SettingSource::Default,
            Self::User => SettingSource::User,
            Self::Role => SettingSource::Role,
            Self::Env => SettingSource::Env,
            Self::Cli => SettingSource::Cli,
        }
    }

    pub const fn as_secret_source(self) -> SecretSource {
        match self {
            Self::Default | Self::BundleDefault => SecretSource::None,
            Self::User | Self::Role => SecretSource::User,
            Self::Env => SecretSource::Env,
            Self::Cli => SecretSource::Cli,
        }
    }

    pub const fn is_immutable_lock(self) -> bool {
        matches!(self, Self::Env | Self::Cli)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReloadMode {
    #[default]
    Hot,
    Restart,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SettingDoor {
    #[default]
    TwoWay,
    OneWay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsCategory {
    Appearance,
    General,
    Models,
    Swarm,
    Plugins,
}

impl SettingsCategory {
    pub const fn rank(self) -> u8 {
        match self {
            Self::Appearance => 0,
            Self::General => 1,
            Self::Models => 2,
            Self::Swarm => 3,
            Self::Plugins => 4,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "appearance" => Some(Self::Appearance),
            "general" => Some(Self::General),
            "models" => Some(Self::Models),
            "swarm" => Some(Self::Swarm),
            "plugins" => Some(Self::Plugins),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingControlKind {
    Boolean,
    String,
    Secret,
    Integer,
    Number,
    Enum,
    StringList,
    Chord,
    RecordMap,
}

impl SettingControlKind {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "boolean" | "bool" => Some(Self::Boolean),
            "string" => Some(Self::String),
            "secret" => Some(Self::Secret),
            "integer" | "int" => Some(Self::Integer),
            "number" | "float" => Some(Self::Number),
            "enum" => Some(Self::Enum),
            "string_list" => Some(Self::StringList),
            "chord" => Some(Self::Chord),
            "record_map" => Some(Self::RecordMap),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingOwnerKind {
    Core,
    Plugin,
    Group,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingOwner {
    pub kind: SettingOwnerKind,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_kind: Option<PluginGroupKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

impl SettingOwner {
    pub fn core(id: impl Into<String>) -> Self {
        Self {
            kind: SettingOwnerKind::Core,
            id: id.into(),
            group_kind: None,
            scope: None,
            pinned: None,
        }
    }

    pub fn plugin(
        id: impl Into<String>,
        kind: Option<PluginGroupKind>,
        scope: Option<String>,
        pinned: bool,
    ) -> Self {
        Self {
            kind: SettingOwnerKind::Plugin,
            id: id.into(),
            group_kind: kind,
            scope,
            pinned: pinned.then_some(true),
        }
    }

    pub fn group(decl: &PluginGroupDecl, plugin_scope: Option<&str>) -> Self {
        Self {
            kind: SettingOwnerKind::Group,
            id: decl.name.clone(),
            group_kind: decl.kind,
            scope: Some(decl.effective_scope(plugin_scope).to_string()),
            pinned: decl.pinned.then_some(true),
        }
    }

    pub fn is_pinned(&self) -> bool {
        self.pinned == Some(true)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretSource {
    None,
    User,
    Env,
    Cli,
}

/// Opaque presence-only secret metadata — never includes value plaintext, length, or prefix/suffix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretState {
    pub configured: bool,
    pub source: SecretSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
}

impl SecretState {
    pub const fn unset() -> Self {
        Self {
            configured: false,
            source: SecretSource::None,
            source_label: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingFieldView {
    pub path: String,
    pub key: String,
    pub title: String,
    pub description: String,
    pub owner: SettingOwner,
    pub control: SettingControlKind,
    pub schema: Value,
    pub default_value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_state: Option<SecretState>,
    pub source: SettingSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_reason: Option<String>,
    pub locked: bool,
    pub modified: bool,
    pub reload: ReloadMode,
    pub pending_restart: bool,
    pub door: SettingDoor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advanced: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSectionView {
    pub id: String,
    pub category: SettingsCategory,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub order: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_group_title: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contracts: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_field: Option<SettingFieldView>,
    pub fields: Vec<SettingFieldView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsFileView {
    pub path: String,
    pub exists: bool,
    pub writable: bool,
    pub base_hash: String,
    pub override_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSnapshot {
    pub file: SettingsFileView,
    pub pending_restart_keys: Vec<String>,
    pub allow_restart: bool,
    pub sections: Vec<SettingsSectionView>,
    pub unmodeled_sections: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<crate::shortcuts::ShortcutDiagnostic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inactive_shortcut_overrides: Vec<crate::shortcuts::InactivePluginShortcuts>,
}

/// Canonical definition of one leaf field inside [`SettingsCatalog`].
#[derive(Debug, Clone)]
pub struct SettingFieldSpec {
    pub path: String,
    pub segments: Vec<String>,
    pub section_id: String,
    pub key: String,
    pub title: String,
    pub description: String,
    pub owner: SettingOwner,
    pub control: SettingControlKind,
    pub schema: Value,
    pub default_value: Value,
    pub reload: ReloadMode,
    pub door: SettingDoor,
    pub advanced: bool,
    pub is_group_toggle: bool,
}

/// Canonical definition of one section inside [`SettingsCatalog`].
#[derive(Debug, Clone)]
pub struct SettingsSectionSpec {
    pub id: String,
    pub segments: Vec<String>,
    pub category: SettingsCategory,
    pub title: String,
    pub description: Option<String>,
    pub order: i32,
    pub plugin: Option<String>,
    pub enabled_field: Option<SettingFieldSpec>,
    pub fields: Vec<SettingFieldSpec>,
    /// Optional schema governing arbitrary dynamic entries directly under `[id]`
    /// (for example `[models.entries.<model>]` or `[roles.<role>]`).
    pub additional_entry_schema: Option<Value>,
    pub owner: SettingOwner,
    pub default_reload: ReloadMode,
    pub default_door: SettingDoor,
}

/// Unified core + plugin declarative settings catalog.
#[derive(Debug, Clone, Default)]
pub struct SettingsCatalog {
    sections: Vec<SettingsSectionSpec>,
    by_path: BTreeMap<String, SettingFieldSpec>,
    setup_secrets: BTreeMap<String, BTreeSet<String>>,
    plugin_contracts: BTreeMap<String, BTreeMap<String, u32>>,
    explicit_title_sections: BTreeSet<String>,
}

pub const CONTRACT_AGENT_RUNTIME: &str = "agent_runtime";
pub const SETTINGS_GROUP_AGENT_RUNTIMES: &str = "agent_runtimes";
pub const SETTINGS_GROUP_AGENT_RUNTIMES_TITLE: &str = "Agent Runtimes";

fn resolve_contract_group(
    contracts: &BTreeMap<String, u32>,
) -> (Option<String>, Option<String>) {
    if contracts.get(CONTRACT_AGENT_RUNTIME) == Some(&1) {
        (
            Some(SETTINGS_GROUP_AGENT_RUNTIMES.to_string()),
            Some(SETTINGS_GROUP_AGENT_RUNTIMES_TITLE.to_string()),
        )
    } else {
        (None, None)
    }
}

/// Resolved target of a settings path against [`SettingsCatalog`].
#[derive(Debug, Clone)]
pub enum ResolvedSettingTarget {
    /// Known declared leaf setting field (or inline `[plugins.<id>].enabled` toggle).
    Field(Box<SettingFieldSpec>),
    /// Dynamic child entry inside a `record_map` field or open map section (e.g.
    /// `models.entries."gemini:gemini-2.5-pro".timeout_secs` or `ui.shortcuts.custom."view.chat"`).
    DynamicLeaf {
        path: String,
        segments: Vec<String>,
        control: SettingControlKind,
        value_schema: Option<Value>,
        reload: ReloadMode,
        door: SettingDoor,
    },
}

const ONE_WAY_PATHS: &[&str] = &[
    "ui.allow_remote",
    "ui.allow_unauthenticated",
    "ui.auth_token",
    "upgrade.allow_remote",
    "upgrade.apply_cmd",
    "plugins.paths",
    "tools.paths",
    "tools.env_passthrough",
];

/// Returns `true` when a TOML/JSON leaf key name MUST be treated as an opaque secret.
pub fn is_secret_setting_key(key: &str) -> bool {
    if is_sensitive_key_name(key) {
        return true;
    }
    let norm = normalize_sensitive_key_name(key);
    norm == "token" || (norm.len() > "_token".len() && norm.ends_with("_token"))
}

pub fn is_bare_toml_key(seg: &str) -> bool {
    !seg.is_empty()
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Formats one TOML path segment, quoting keys that contain `.`, `:`, whitespace, etc.
pub fn format_setting_segment(seg: &str) -> String {
    if is_bare_toml_key(seg) {
        return seg.to_string();
    }
    let mut out = String::with_capacity(seg.len() + 2);
    out.push('"');
    for ch in seg.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn join_setting_path(segments: &[String]) -> String {
    segments
        .iter()
        .map(|s| format_setting_segment(s))
        .collect::<Vec<_>>()
        .join(".")
}

/// Splits a canonical TOML setting path into unescaped key segments, preserving dots inside
/// quoted keys (for example `models.entries."gemini:gemini-2.5-pro".timeout_secs`).
pub fn split_setting_path(raw: &str) -> Result<Vec<String>, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("setting path must not be empty".into());
    }
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    loop {
        match chars.peek().copied() {
            None => return Err(format!("invalid setting path '{raw}': trailing '.'")),
            Some('.') => return Err(format!("invalid setting path '{raw}': empty segment")),
            Some('"') => {
                chars.next();
                let mut seg = String::new();
                let mut closed = false;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => match chars.next() {
                            Some('"') => seg.push('"'),
                            Some('\\') => seg.push('\\'),
                            Some('n') => seg.push('\n'),
                            Some('r') => seg.push('\r'),
                            Some('t') => seg.push('\t'),
                            Some(other) => {
                                return Err(format!(
                                    "invalid escape '\\{other}' in setting path '{raw}'"
                                ));
                            }
                            None => {
                                return Err(format!(
                                    "unterminated escape in setting path '{raw}'"
                                ));
                            }
                        },
                        other => seg.push(other),
                    }
                }
                if !closed {
                    return Err(format!("unclosed quote in setting path '{raw}'"));
                }
                if seg.is_empty() {
                    return Err(format!("empty quoted segment in setting path '{raw}'"));
                }
                out.push(seg);
            }
            Some('\'') => {
                chars.next();
                let mut seg = String::new();
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '\'' {
                        closed = true;
                        break;
                    }
                    seg.push(c);
                }
                if !closed {
                    return Err(format!("unclosed literal quote in setting path '{raw}'"));
                }
                if seg.is_empty() {
                    return Err(format!("empty quoted segment in setting path '{raw}'"));
                }
                out.push(seg);
            }
            Some(_) => {
                let mut seg = String::new();
                while let Some(&c) = chars.peek() {
                    if c == '.' {
                        break;
                    }
                    if !(c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                        return Err(format!(
                            "invalid character '{c}' in unquoted segment of setting path '{raw}'"
                        ));
                    }
                    seg.push(c);
                    chars.next();
                }
                if seg.is_empty() {
                    return Err(format!("empty segment in setting path '{raw}'"));
                }
                out.push(seg);
            }
        }
        match chars.peek().copied() {
            None => break,
            Some('.') => {
                chars.next();
            }
            Some(c) => {
                return Err(format!(
                    "expected '.' after quoted segment in setting path '{raw}', got '{c}'"
                ));
            }
        }
    }
    Ok(out)
}

pub fn canonical_value_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => {
            if let (Some(ia), Some(ib)) = (na.as_i64(), nb.as_i64()) {
                ia == ib
            } else if let (Some(ua), Some(ub)) = (na.as_u64(), nb.as_u64()) {
                ua == ub
            } else if let (Some(fa), Some(fb)) = (na.as_f64(), nb.as_f64()) {
                (fa - fb).abs() <= f64::EPSILON
            } else {
                false
            }
        }
        (Value::Array(aa), Value::Array(ab)) => {
            aa.len() == ab.len()
                && aa
                    .iter()
                    .zip(ab.iter())
                    .all(|(x, y)| canonical_value_eq(x, y))
        }
        (Value::Object(oa), Value::Object(ob)) => {
            oa.len() == ob.len()
                && oa
                    .iter()
                    .all(|(k, va)| ob.get(k).is_some_and(|vb| canonical_value_eq(va, vb)))
        }
        _ => a == b,
    }
}

pub fn lookup_segments<'a>(root: &'a Value, segments: &[String]) -> Option<&'a Value> {
    let mut cur = root;
    for seg in segments {
        cur = cur.as_object()?.get(seg)?;
    }
    Some(cur)
}

pub fn insert_segments(root: &mut Map<String, Value>, segments: &[String], val: Value) {
    let Some((first, rest)) = segments.split_first() else {
        return;
    };
    if rest.is_empty() {
        root.insert(first.clone(), val);
        return;
    }
    let entry = root
        .entry(first.clone())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    if let Some(sub) = entry.as_object_mut() {
        insert_segments(sub, rest, val);
    }
}

fn humanize_key(key: &str) -> String {
    humanize_identifier(key, false)
}

fn humanize_section_title(key: &str) -> String {
    humanize_identifier(key, true)
}

fn humanize_identifier(key: &str, title_case: bool) -> String {
    let words: Vec<&str> = key.split(['_', '-']).filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return key.to_string();
    }
    let mut out = String::with_capacity(key.len() + 8);
    for (idx, w) in words.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let mapped = match w.to_ascii_lowercase().as_str() {
            "id" => "ID",
            "ids" => "IDs",
            "ui" => "UI",
            "url" => "URL",
            "urls" => "URLs",
            "api" => "API",
            "cli" => "CLI",
            "ttl" => "TTL",
            "ms" => "(ms)",
            "secs" => "(s)",
            "https" => "HTTPS",
            "http" => "HTTP",
            "sse" => "SSE",
            "jsonl" => "JSONL",
            "toml" => "TOML",
            "acl" => "ACL",
            "acls" => "ACLs",
            "rbac" => "RBAC",
            "mcp" => "MCP",
            "js" => "JS",
            "fs" => "FS",
            "lsp" => "LSP",
            "postgres" | "postgresql" => "PostgreSQL",
            "db" => "DB",
            "rpc" => "RPC",
            "qr" => "QR",
            "ota" => "OTA",
            "vcs" => "VCS",
            "ssh" => "SSH",
            "tls" => "TLS",
            "ssl" => "SSL",
            "acp" => "ACP",
            "json" => "JSON",
            "sql" => "SQL",
            "sqlite" => "SQLite",
            "openai" => "OpenAI",
            "oidc" => "OIDC",
            "oauth" => "OAuth",
            "dns" => "DNS",
            "tcp" => "TCP",
            "udp" => "UDP",
            "ip" => "IP",
            "uri" => "URI",
            "uris" => "URIs",
            "cpu" => "CPU",
            "gpu" => "GPU",
            "os" => "OS",
            "io" => "IO",
            "ts" => "TS",
            "css" => "CSS",
            "html" => "HTML",
            "llm" => "LLM",
            "ws" => "WS",
            "jwt" => "JWT",
            "uuid" => "UUID",
            "uid" => "UID",
            _ => "",
        };
        if !mapped.is_empty() {
            out.push_str(mapped);
        } else if title_case || idx == 0 {
            let mut cs = w.chars();
            if let Some(first) = cs.next() {
                for uc in first.to_uppercase() {
                    out.push(uc);
                }
                out.push_str(cs.as_str());
            }
        } else {
            out.push_str(w);
        }
    }
    out
}

fn schema_marks_secret(obj: &Map<String, Value>) -> bool {
    obj.get("x-secret").and_then(Value::as_bool) == Some(true)
        || obj.get("secret").and_then(Value::as_bool) == Some(true)
        || obj.get("format").and_then(Value::as_str) == Some("password")
}

fn primary_schema_type(obj: &Map<String, Value>) -> Option<&str> {
    match obj.get("type") {
        Some(Value::String(s)) if s != "null" => return Some(s.as_str()),
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(s) = item.as_str().filter(|s| *s != "null") {
                    return Some(s);
                }
            }
        }
        _ => {}
    }
    for kw in ["anyOf", "oneOf"] {
        if let Some(arr) = obj.get(kw).and_then(Value::as_array) {
            for sub in arr {
                if let Some(so) = sub.as_object() {
                    if let Some(t) = primary_schema_type(so) {
                        return Some(t);
                    }
                }
            }
        }
    }
    None
}

fn schema_has_enum(obj: &Map<String, Value>) -> bool {
    if obj
        .get("enum")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|v| !v.is_null()))
    {
        return true;
    }
    for kw in ["anyOf", "oneOf"] {
        if let Some(arr) = obj.get(kw).and_then(Value::as_array) {
            if arr.iter().any(|sub| {
                sub.as_object().is_some_and(|so| {
                    so.get("enum")
                        .and_then(Value::as_array)
                        .is_some_and(|a| a.iter().any(|v| !v.is_null()))
                })
            }) {
                return true;
            }
        }
    }
    false
}

fn schema_allows_null(obj: &Map<String, Value>) -> bool {
    match obj.get("type") {
        Some(Value::String(s)) if s == "null" => return true,
        Some(Value::Array(arr)) if arr.iter().any(|v| v.as_str() == Some("null")) => return true,
        _ => {}
    }
    for kw in ["anyOf", "oneOf"] {
        if let Some(arr) = obj.get(kw).and_then(Value::as_array) {
            if arr
                .iter()
                .any(|sub| sub.get("type").and_then(Value::as_str) == Some("null"))
            {
                return true;
            }
        }
    }
    false
}

fn infer_control_kind(key: &str, obj: &Map<String, Value>) -> SettingControlKind {
    if is_secret_setting_key(key) || schema_marks_secret(obj) {
        return SettingControlKind::Secret;
    }
    if let Some(explicit) = obj
        .get("x-control")
        .and_then(Value::as_str)
        .and_then(SettingControlKind::parse)
    {
        return explicit;
    }
    if schema_has_enum(obj) {
        return SettingControlKind::Enum;
    }
    match primary_schema_type(obj) {
        Some("boolean") => SettingControlKind::Boolean,
        Some("integer") => SettingControlKind::Integer,
        Some("number") => SettingControlKind::Number,
        Some("array") => {
            let item_ty = obj
                .get("items")
                .and_then(Value::as_object)
                .and_then(primary_schema_type);
            match item_ty {
                None | Some("string") => SettingControlKind::StringList,
                _ => SettingControlKind::RecordMap,
            }
        }
        Some("object") => SettingControlKind::RecordMap,
        _ => SettingControlKind::String,
    }
}

fn infer_default_value(control: SettingControlKind, obj: &Map<String, Value>) -> Value {
    if control == SettingControlKind::Secret {
        return Value::Null;
    }
    if let Some(def) = obj.get("default") {
        return def.clone();
    }
    if schema_allows_null(obj) {
        return Value::Null;
    }
    match control {
        SettingControlKind::Boolean => Value::Bool(false),
        SettingControlKind::StringList => Value::Array(Vec::new()),
        SettingControlKind::RecordMap => {
            if primary_schema_type(obj) == Some("array") {
                Value::Array(Vec::new())
            } else {
                Value::Object(Map::new())
            }
        }
        _ => Value::Null,
    }
}

fn parse_reload_mode(obj: &Map<String, Value>, fallback: ReloadMode) -> ReloadMode {
    match obj
        .get("x-reload")
        .or_else(|| obj.get("reload"))
        .and_then(Value::as_str)
        .map(str::trim)
    {
        Some(s) if s.eq_ignore_ascii_case("restart") => ReloadMode::Restart,
        Some(s) if s.eq_ignore_ascii_case("hot") => ReloadMode::Hot,
        _ => fallback,
    }
}

fn classify_door(path: &str, obj: &Map<String, Value>, owner: &SettingOwner, is_toggle: bool) -> SettingDoor {
    if is_toggle && owner.group_kind == Some(PluginGroupKind::Policy) {
        return SettingDoor::OneWay;
    }
    if ONE_WAY_PATHS.contains(&path) {
        return SettingDoor::OneWay;
    }
    match obj.get("x-door").and_then(Value::as_str).map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("one-way") || s.eq_ignore_ascii_case("one_way") => {
            SettingDoor::OneWay
        }
        _ => SettingDoor::TwoWay,
    }
}

fn sanitize_field_schema(raw: &Map<String, Value>, is_secret: bool) -> Value {
    let mut out = raw.clone();
    if is_secret {
        out.remove("default");
        out.remove("examples");
        out.remove("const");
        out.insert("x-secret".into(), Value::Bool(true));
    }
    Value::Object(out)
}

fn build_group_enabled_field(
    group_name: &str,
    default_enabled: bool,
    owner: SettingOwner,
    description: Option<&str>,
) -> SettingFieldSpec {
    let section_id = format!("plugins.{}", format_setting_segment(group_name));
    let segments = vec!["plugins".into(), group_name.to_string(), "enabled".into()];
    let path = join_setting_path(&segments);
    let door = if owner.group_kind == Some(PluginGroupKind::Policy) {
        SettingDoor::OneWay
    } else {
        SettingDoor::TwoWay
    };
    let desc = description
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Enable or disable the '{group_name}' plugin group."));
    let schema = json!({
        "type": "boolean",
        "default": default_enabled,
        "title": "Enabled",
        "description": desc,
        "x-reload": "hot",
    });
    SettingFieldSpec {
        path,
        segments,
        section_id,
        key: "enabled".into(),
        title: "Enabled".into(),
        description: desc,
        owner,
        control: SettingControlKind::Boolean,
        schema,
        default_value: Value::Bool(default_enabled),
        reload: ReloadMode::Hot,
        door,
        advanced: false,
        is_group_toggle: true,
    }
}

fn build_field_spec(
    section_id: &str,
    section_segments: &[String],
    key: &str,
    prop_val: &Value,
    owner: &SettingOwner,
    default_reload: ReloadMode,
) -> Option<SettingFieldSpec> {
    let obj = prop_val.as_object()?;
    let mut segments = section_segments.to_vec();
    segments.push(key.to_string());
    let path = join_setting_path(&segments);
    let control = infer_control_kind(key, obj);
    let is_secret = control == SettingControlKind::Secret;
    let default_value = infer_default_value(control, obj);
    let reload = parse_reload_mode(obj, default_reload);
    let door = classify_door(&path, obj, owner, false);
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| humanize_key(key));
    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let advanced = obj.get("x-advanced").and_then(Value::as_bool).unwrap_or(false);
    let schema = sanitize_field_schema(obj, is_secret);
    Some(SettingFieldSpec {
        path,
        segments,
        section_id: section_id.to_string(),
        key: key.to_string(),
        title,
        description,
        owner: owner.clone(),
        control,
        schema,
        default_value,
        reload,
        door,
        advanced,
        is_group_toggle: false,
    })
}

fn default_category_for_section(section_id: &str) -> SettingsCategory {
    if section_id == "ui"
        || section_id == "ui.shortcuts"
        || section_id.starts_with("ui.shortcuts.")
    {
        SettingsCategory::Appearance
    } else if section_id == "general"
        || section_id.starts_with("ui.")
        || section_id == "upgrade"
        || section_id == "store"
        || section_id == "stores"
        || section_id == "skills"
        || section_id == "tools"
        || section_id == "plugins.tool_policy"
        || section_id == "plugins.tool_policy.auto_mode"
    {
        SettingsCategory::General
    } else if section_id == "models"
        || section_id.starts_with("models.")
        || section_id == "gemini"
        || section_id == "grok"
        || section_id == "plugins.quota_guard"
        || section_id == "plugins.gemini"
        || section_id == "plugins.grok"
        || section_id == "plugins.models"
    {
        SettingsCategory::Models
    } else if section_id == "swarm" || section_id == "roles" || section_id == "spawn" {
        SettingsCategory::Swarm
    } else {
        SettingsCategory::Plugins
    }
}

fn section_segments_for(section_id: &str) -> Vec<String> {
    if section_id == "general" {
        Vec::new()
    } else {
        split_setting_path(section_id).unwrap_or_else(|_| {
            section_id.split('.').map(str::to_string).collect()
        })
    }
}

impl SettingsCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sections(&self) -> &[SettingsSectionSpec] {
        &self.sections
    }

    pub fn field(&self, path: &str) -> Option<&SettingFieldSpec> {
        if let Some(f) = self.by_path.get(path) {
            return Some(f);
        }
        let segs = split_setting_path(path).ok()?;
        let canon = join_setting_path(&segs);
        self.by_path.get(&canon)
    }

    pub fn section(&self, id: &str) -> Option<&SettingsSectionSpec> {
        self.sections.iter().find(|s| s.id == id)
    }

    /// Returns `(plugin_id, secret_key)` when `segments` attempts to write a declared
    /// `[[setup.secrets]]` key into `config.toml` (e.g. `plugins.<id>.<KEY>` or
    /// `plugins.<id>.env.<KEY>` or `plugins.policy.<id>.env.<KEY>`).
    pub fn matching_setup_secret<'a>(&'a self, segments: &[String]) -> Option<(&'a str, &'a str)> {
        let (plugin, leaf) = match segments {
            [p, id, leaf] if p == "plugins" => (id.as_str(), leaf.as_str()),
            [p, id, env, leaf] if p == "plugins" && env == "env" => (id.as_str(), leaf.as_str()),
            [p, pol, id, env, leaf] if p == "plugins" && pol == "policy" && env == "env" => {
                (id.as_str(), leaf.as_str())
            }
            _ => return None,
        };
        let (pid, keys) = self.setup_secrets.get_key_value(plugin)?;
        let matched = keys.iter().find(|k| k.eq_ignore_ascii_case(leaf))?;
        Some((pid.as_str(), matched.as_str()))
    }

    /// Resolves `path` to either a declared field or a dynamic `record_map` leaf.
    pub fn resolve_target(&self, path: &str) -> Result<Option<ResolvedSettingTarget>, String> {
        let segs = split_setting_path(path)?;
        let canon = join_setting_path(&segs);
        if let Some(f) = self.by_path.get(&canon) {
            return Ok(Some(ResolvedSettingTarget::Field(Box::new(f.clone()))));
        }
        // Check if `segs` descends into a declared `RecordMap` field (e.g. `ui.shortcuts.custom."x"`).
        for prefix_len in (1..segs.len()).rev() {
            let parent_path = join_setting_path(&segs[..prefix_len]);
            if let Some(parent) = self.by_path.get(&parent_path) {
                if parent.control == SettingControlKind::RecordMap
                    && primary_schema_type(
                        parent
                            .schema
                            .as_object()
                            .unwrap_or(&Map::new()),
                    ) != Some("array")
                {
                    let tail = &segs[prefix_len..];
                    let leaf_key = segs.last().map(String::as_str).unwrap_or("");
                    let value_schema = descend_object_schema(&parent.schema, tail);
                    if matches!(value_schema, Some(Value::Bool(false))) {
                        return Ok(None);
                    }
                    let control = resolve_dynamic_control(leaf_key, value_schema.as_ref());
                    return Ok(Some(ResolvedSettingTarget::DynamicLeaf {
                        path: canon,
                        segments: segs,
                        control,
                        value_schema,
                        reload: parent.reload,
                        door: parent.door,
                    }));
                }
                return Ok(None);
            }
        }
        // Select the longest matching section prefix across ALL sections first so an open parent
        // section (e.g. `models` or `plugins.mcp`) never shadows a closed child section
        // (e.g. `models.policy`, `models.retry`, `plugins.mcp.reconnect`) or allows overwriting a
        // child section table itself as a dynamic scalar.
        let mut best_sec: Option<&SettingsSectionSpec> = None;
        for sec in &self.sections {
            if !sec.segments.is_empty()
                && segs.len() >= sec.segments.len()
                && segs[..sec.segments.len()] == sec.segments[..]
                && best_sec.is_none_or(|b| sec.segments.len() > b.segments.len())
            {
                best_sec = Some(sec);
            }
        }
        if let Some(sec) = best_sec {
            if segs.len() == sec.segments.len() {
                return Ok(None);
            }
            let Some(ref entry_schema) = sec.additional_entry_schema else {
                return Ok(None);
            };
            let tail = &segs[sec.segments.len() + 1..];
            let leaf_key = segs.last().map(String::as_str).unwrap_or("");
            let value_schema = if tail.is_empty() {
                Some(entry_schema.clone())
            } else {
                descend_object_schema(entry_schema, tail)
            };
            if matches!(value_schema, Some(Value::Bool(false))) {
                return Ok(None);
            }
            let reload = value_schema
                .as_ref()
                .and_then(Value::as_object)
                .map(|o| parse_reload_mode(o, sec.default_reload))
                .unwrap_or(sec.default_reload);
            let control = resolve_dynamic_control(leaf_key, value_schema.as_ref());
            return Ok(Some(ResolvedSettingTarget::DynamicLeaf {
                path: canon,
                segments: segs,
                control,
                value_schema,
                reload,
                door: sec.default_door,
            }));
        }
        Ok(None)
    }

    /// Returns `true` when `segments` resolves to a declared or dynamic-schema `Secret` leaf
    /// (including `"x-secret": true` sub-properties whose key name is not heuristically secret).
    pub fn is_secret_segments(&self, segments: &[String]) -> bool {
        if segments.iter().any(|k| is_secret_setting_key(k)) {
            return true;
        }
        for len in 1..=segments.len() {
            let canon = join_setting_path(&segments[..len]);
            match self.resolve_target(&canon) {
                Ok(Some(ResolvedSettingTarget::Field(f)))
                    if f.control == SettingControlKind::Secret =>
                {
                    return true;
                }
                Ok(Some(ResolvedSettingTarget::DynamicLeaf {
                    control: SettingControlKind::Secret,
                    ..
                })) => {
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// Returns `true` when `name` identifies a pinned plugin/group whose `plugins.<name>.enabled`
    /// toggle cannot be disabled (including via `plugins.disabled`).
    pub fn is_pinned_group(&self, name: &str) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let toggle_path = join_setting_path(&[
            "plugins".to_string(),
            trimmed.to_string(),
            "enabled".to_string(),
        ]);
        if self
            .by_path
            .get(&toggle_path)
            .is_some_and(|f| f.is_group_toggle && f.owner.is_pinned())
        {
            return true;
        }
        // Also protect the owning plugin name of any pinned group so `plugins.disabled = ["<plugin>"]`
        // cannot suppress a plugin subprocess hosting a pinned group.
        self.sections.iter().any(|s| {
            s.plugin.as_deref() == Some(trimmed)
                && s.enabled_field
                    .as_ref()
                    .is_some_and(|ef| ef.owner.is_pinned())
        })
    }

    /// Returns immediate child key names under `parent_segments` owned by nested sections
    /// (for example `{"policy", "retry", "entries"}` under `["models"]`).
    pub fn child_section_keys(&self, parent_segments: &[String]) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for sec in &self.sections {
            if sec.segments.len() > parent_segments.len()
                && sec.segments[..parent_segments.len()] == parent_segments[..]
            {
                out.insert(sec.segments[parent_segments.len()].clone());
            }
        }
        out
    }

    /// Registers a JSON Schema Draft 2020-12 section (plus any nested `"x-sections"` sub-tables).
    pub fn add_section_schema(
        &mut self,
        owner: SettingOwner,
        default_section_id: &str,
        plugin: Option<&str>,
        enabled_field: Option<SettingFieldSpec>,
        schema: &Value,
    ) {
        let Some(obj) = schema.as_object() else {
            return;
        };
        let section_id = obj
            .get("x-section")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_section_id)
            .to_string();
        let segments = section_segments_for(&section_id);
        let category = obj
            .get("x-category")
            .and_then(Value::as_str)
            .and_then(SettingsCategory::parse)
            .unwrap_or_else(|| default_category_for_section(&section_id));
        let explicit_title = obj
            .get("x-title")
            .or_else(|| obj.get("title"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let title_explicit = explicit_title.is_some();
        let title = explicit_title.unwrap_or_else(|| {
            humanize_section_title(segments.last().map(String::as_str).unwrap_or(&section_id))
        });
        let description = obj
            .get("x-description")
            .or_else(|| obj.get("description"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let order = obj
            .get("x-order")
            .and_then(Value::as_i64)
            .and_then(|n| i32::try_from(n).ok())
            .unwrap_or(100);
        let default_reload = parse_reload_mode(obj, ReloadMode::Hot);
        let default_door = match obj.get("x-door").and_then(Value::as_str) {
            Some(s) if s.eq_ignore_ascii_case("one-way") => SettingDoor::OneWay,
            _ => SettingDoor::TwoWay,
        };
        let additional_entry_schema = match obj.get("additionalProperties") {
            Some(v) if v.is_object() || v.as_bool() == Some(true) => Some(v.clone()),
            _ => None,
        };

        let is_plugin_group_section =
            segments.len() == 2 && segments[0] == "plugins" && enabled_field.is_some();
        let mut fields = Vec::new();
        if let Some(props) = obj.get("properties").and_then(Value::as_object) {
            for (key, prop) in props {
                // Skip duplicate `enabled` leaf when already surfaced as `enabledField` on `[plugins.<g>]`.
                if is_plugin_group_section && key == "enabled" {
                    continue;
                }
                if let Some(spec) =
                    build_field_spec(&section_id, &segments, key, prop, &owner, default_reload)
                {
                    fields.push(spec);
                }
            }
        }

        self.upsert_section(
            SettingsSectionSpec {
                id: section_id,
                segments,
                category,
                title,
                description,
                order,
                plugin: plugin.map(str::to_string),
                enabled_field,
                fields,
                additional_entry_schema,
                owner: owner.clone(),
                default_reload,
                default_door,
            },
            title_explicit,
        );

        if let Some(extra) = obj.get("x-sections").and_then(Value::as_array) {
            for sub in extra {
                if let Some(sub_id) = sub
                    .get("x-section")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.add_section_schema(owner.clone(), sub_id, plugin, None, sub);
                }
            }
        }
    }

    /// Inserts or replaces one explicitly owned leaf field inside an existing section (used by
    /// the host to mount `SettingOwner::plugin` `[ui.shortcuts.plugins.<name>]` fields inside the
    /// core-guarded `ui.shortcuts.plugins` section without letting plugins overwrite the section).
    pub fn add_owned_field(
        &mut self,
        section_id: &str,
        owner: SettingOwner,
        key: &str,
        prop_schema: &Value,
    ) {
        let Some(sec) = self.sections.iter_mut().find(|s| s.id == section_id) else {
            return;
        };
        let Some(spec) = build_field_spec(
            &sec.id,
            &sec.segments,
            key,
            prop_schema,
            &owner,
            sec.default_reload,
        ) else {
            return;
        };
        self.by_path.insert(spec.path.clone(), spec.clone());
        if let Some(prev) = sec.fields.iter_mut().find(|f| f.key == spec.key) {
            *prev = spec;
        } else {
            sec.fields.push(spec);
            sec.fields.sort_by(|a, b| a.key.cmp(&b.key));
        }
    }

    /// Registers a discovered [`PluginSpec`]'s `[config_schema]` and every `[[groups]]` schema.
    pub fn add_plugin_spec(&mut self, spec: &PluginSpec) {
        if let Some(ref setup) = spec.setup {
            if !setup.secrets.is_empty() {
                let entry = self.setup_secrets.entry(spec.name.clone()).or_default();
                for s in &setup.secrets {
                    entry.insert(s.key.clone());
                    entry.insert(s.effective_env_var().to_string());
                }
            }
        }
        let plugin_owner = SettingOwner::plugin(
            spec.name.clone(),
            spec.kind,
            Some(spec.effective_scope().to_string()),
            spec.pinned,
        );
        let single_enable = spec.groups.is_empty().then(|| {
            build_group_enabled_field(
                &spec.name,
                spec.default_enabled.unwrap_or(true),
                plugin_owner.clone(),
                spec.description.as_deref(),
            )
        });

        if !spec.contracts.is_empty() {
            self.plugin_contracts
                .insert(spec.name.clone(), spec.contracts.clone());
        }
        let mut primary_enabled_attached = false;
        let mut primary_section_id: Option<String> = None;
        if let Some(schema) = spec
            .config_schema
            .as_ref()
            .filter(|s| is_json_schema_section(s))
        {
            let default_sec = format!("plugins.{}", format_setting_segment(&spec.name));
            let mut enriched = schema.clone();
            if let Some(o) = enriched.as_object_mut() {
                if !o.contains_key("x-description") && !o.contains_key("description") {
                    if let Some(ref d) = spec.description {
                        o.insert("x-description".into(), Value::String(d.clone()));
                    }
                }
            }
            let resolved_sec = enriched
                .get("x-section")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&default_sec)
                .to_string();
            self.add_section_schema(
                plugin_owner.clone(),
                &default_sec,
                Some(&spec.name),
                single_enable.clone(),
                &enriched,
            );
            primary_section_id = Some(resolved_sec);
            primary_enabled_attached = single_enable.is_some();
        }

        if spec.groups.is_empty() {
            if !primary_enabled_attached {
                if let Some(en) = single_enable {
                    let sec_id = format!("plugins.{}", format_setting_segment(&spec.name));
                    self.upsert_section(
                        SettingsSectionSpec {
                            segments: vec!["plugins".into(), spec.name.clone()],
                            id: sec_id,
                            category: SettingsCategory::Plugins,
                            title: humanize_section_title(&spec.name),
                            description: spec.description.clone(),
                            order: 200,
                            plugin: Some(spec.name.clone()),
                            enabled_field: Some(en),
                            fields: Vec::new(),
                            additional_entry_schema: None,
                            owner: plugin_owner,
                            default_reload: ReloadMode::Hot,
                            default_door: SettingDoor::TwoWay,
                        },
                        false,
                    );
                }
            }
            return;
        }

        for (idx, group) in spec.groups.iter().enumerate() {
            let g_owner = SettingOwner::group(group, spec.scope.as_deref());
            let en = build_group_enabled_field(
                &group.name,
                group.is_default_enabled(),
                g_owner.clone(),
                group.description.as_deref(),
            );
            let default_sec = format!("plugins.{}", format_setting_segment(&group.name));
            if let Some(gschema) = group
                .config_schema
                .as_ref()
                .filter(|s| is_json_schema_section(s))
            {
                let mut enriched = gschema.clone();
                if let Some(o) = enriched.as_object_mut() {
                    if !o.contains_key("x-description") && !o.contains_key("description") {
                        if let Some(ref d) = group.description {
                            o.insert("x-description".into(), Value::String(d.clone()));
                        }
                    }
                    if !o.contains_key("x-order") {
                        o.insert("x-order".into(), json!(200 + idx as i32));
                    }
                }
                self.add_section_schema(
                    g_owner,
                    &default_sec,
                    Some(&spec.name),
                    Some(en),
                    &enriched,
                );
            } else {
                // Single schema-less group matching `spec.name` attaches its toggle onto a
                // relocated non-core primary `x-section` instead of emitting a duplicate stub.
                if spec.groups.len() == 1 && group.name == spec.name {
                    if let Some(ref primary_id) = primary_section_id {
                        if primary_id != &default_sec {
                            let can_write_toggle = self
                                .by_path
                                .get(&en.path)
                                .is_none_or(|prev| prev.owner.kind != SettingOwnerKind::Core);
                            if can_write_toggle {
                                if let Some(existing) = self.sections.iter_mut().find(|s| {
                                    s.id == *primary_id
                                        && s.owner.kind != SettingOwnerKind::Core
                                        && s.enabled_field.is_none()
                                }) {
                                    self.by_path.insert(en.path.clone(), en.clone());
                                    existing.enabled_field = Some(en);
                                    if existing.description.is_none() {
                                        existing.description = group.description.clone();
                                    }
                                    continue;
                                }
                            }
                        }
                    }
                }
                let category = default_category_for_section(&default_sec);
                self.upsert_section(
                    SettingsSectionSpec {
                        segments: vec!["plugins".into(), group.name.clone()],
                        id: default_sec,
                        category,
                        title: humanize_section_title(&group.name),
                        description: group.description.clone(),
                        order: 200 + idx as i32,
                        plugin: Some(spec.name.clone()),
                        enabled_field: Some(en),
                        fields: Vec::new(),
                        additional_entry_schema: None,
                        owner: g_owner,
                        default_reload: ReloadMode::Hot,
                        default_door: SettingDoor::TwoWay,
                    },
                    false,
                );
            }
        }
    }

    fn upsert_section(&mut self, mut incoming: SettingsSectionSpec, title_explicit: bool) {
        let incoming_is_core = incoming.owner.kind == SettingOwnerKind::Core;
        // Host owns `ui.shortcuts` and all `ui.shortcuts.*` sections; plugins cannot hijack them
        // via `[config_schema]` `x-section` (per-plugin fields are mounted via `add_owned_field`).
        if !incoming_is_core
            && (incoming.id == "ui.shortcuts" || incoming.id.starts_with("ui.shortcuts."))
        {
            return;
        }
        let can_write_path = |by_path: &BTreeMap<String, SettingFieldSpec>, path: &str| -> bool {
            incoming_is_core
                || by_path
                    .get(path)
                    .is_none_or(|prev| prev.owner.kind != SettingOwnerKind::Core)
        };
        if let Some(existing) = self.sections.iter_mut().find(|s| s.id == incoming.id) {
            let existing_is_core = existing.owner.kind == SettingOwnerKind::Core;
            // Non-core plugins MUST NOT overwrite core section metadata, dynamic-entry rules, or
            // core-owned fields (e.g. a third-party plugin declaring `"x-section" = "ui"`).
            if existing_is_core && !incoming_is_core {
                return;
            }
            let incoming_is_stub =
                incoming.fields.is_empty() && incoming.additional_entry_schema.is_none();
            if let Some(en) = incoming.enabled_field.take() {
                if can_write_path(&self.by_path, &en.path) {
                    self.by_path.insert(en.path.clone(), en.clone());
                    existing.enabled_field = Some(en);
                }
            }
            if !incoming_is_stub {
                if incoming.description.is_some() {
                    existing.description = incoming.description;
                }
                if incoming.additional_entry_schema.is_some() {
                    existing.additional_entry_schema = incoming.additional_entry_schema;
                }
                existing.category = incoming.category;
                if title_explicit || !self.explicit_title_sections.contains(&existing.id) {
                    existing.title = incoming.title;
                }
                if title_explicit {
                    self.explicit_title_sections.insert(existing.id.clone());
                }
                existing.order = incoming.order;
                existing.default_reload = incoming.default_reload;
                existing.default_door = incoming.default_door;
            } else {
                if existing.description.is_none() && incoming.description.is_some() {
                    existing.description = incoming.description;
                }
                if title_explicit && !self.explicit_title_sections.contains(&existing.id) {
                    existing.title = incoming.title;
                    self.explicit_title_sections.insert(existing.id.clone());
                }
            }
            if incoming.plugin.is_some() && existing.plugin.is_none() {
                existing.plugin = incoming.plugin;
            }
            for f in incoming.fields {
                if !can_write_path(&self.by_path, &f.path) {
                    continue;
                }
                self.by_path.insert(f.path.clone(), f.clone());
                if let Some(prev) = existing.fields.iter_mut().find(|p| p.key == f.key) {
                    *prev = f;
                } else {
                    existing.fields.push(f);
                }
            }
        } else {
            if let Some(ref en) = incoming.enabled_field {
                if can_write_path(&self.by_path, &en.path) {
                    self.by_path.insert(en.path.clone(), en.clone());
                } else {
                    incoming.enabled_field = None;
                }
            }
            incoming.fields.retain(|f| can_write_path(&self.by_path, &f.path));
            for f in &incoming.fields {
                self.by_path.insert(f.path.clone(), f.clone());
            }
            if title_explicit {
                self.explicit_title_sections.insert(incoming.id.clone());
            }
            self.sections.push(incoming);
        }
        self.sections
            .sort_by(|a, b| (a.category.rank(), a.order, &a.id).cmp(&(b.category.rank(), b.order, &b.id)));
    }

    /// Synthesizes Layer-0 schema defaults as a nested JSON object (omitting secrets).
    pub fn default_values_object(&self) -> Value {
        let mut root = Map::new();
        for sec in &self.sections {
            if let Some(ref en) = sec.enabled_field {
                insert_segments(&mut root, &en.segments, en.default_value.clone());
            }
            for f in &sec.fields {
                if f.control != SettingControlKind::Secret && !f.default_value.is_null() {
                    insert_segments(&mut root, &f.segments, f.default_value.clone());
                }
            }
        }
        Value::Object(root)
    }

    /// Returns all registered field specs (including inline `enabledField` toggles).
    pub fn all_fields(&self) -> impl Iterator<Item = &SettingFieldSpec> {
        self.by_path.values()
    }

    /// Collects Layer-4 environment overrides for any field declaring `"x-env": ["ENV_VAR", ...]`.
    pub fn build_env_layer<F>(&self, mut get_env: F) -> SettingsLayerInput
    where
        F: FnMut(&str) -> Option<String>,
    {
        let mut root = Map::new();
        let mut labels = BTreeMap::new();
        for field in self.by_path.values() {
            let env_names: Vec<&str> = match field.schema.get("x-env") {
                Some(Value::String(s)) => vec![s.as_str()],
                Some(Value::Array(arr)) => arr.iter().filter_map(Value::as_str).collect(),
                _ => continue,
            };
            for env_name in env_names {
                let Some(raw) = get_env(env_name) else {
                    continue;
                };
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(parsed) = coerce_env_value(field.control, &raw, trimmed) {
                    insert_segments(&mut root, &field.segments, parsed);
                    labels.insert(field.path.clone(), env_name.to_string());
                    break;
                }
            }
        }
        let loaded = !root.is_empty() || !labels.is_empty();
        SettingsLayerInput {
            kind: ProvenanceLayerKind::Env,
            loaded,
            values: Value::Object(root),
            labels,
            default_label: None,
        }
    }
}

fn coerce_env_value(control: SettingControlKind, raw: &str, trimmed: &str) -> Option<Value> {
    match control {
        SettingControlKind::Secret => Some(Value::String(trimmed.to_string())),
        SettingControlKind::String | SettingControlKind::Enum | SettingControlKind::Chord => {
            Some(Value::String(trimmed.to_string()))
        }
        SettingControlKind::Boolean => match trimmed.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(Value::Bool(true)),
            "0" | "false" | "no" | "off" => Some(Value::Bool(false)),
            _ => None,
        },
        SettingControlKind::Integer => trimmed.parse::<i64>().ok().map(|n| json!(n)),
        SettingControlKind::Number => trimmed
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(|n| json!(n)),
        SettingControlKind::StringList => {
            let sep = if raw.contains(',') || !raw.contains(':') {
                ','
            } else {
                ':'
            };
            let items: Vec<Value> = raw
                .split(sep)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| Value::String(s.to_string()))
                .collect();
            Some(Value::Array(items))
        }
        SettingControlKind::RecordMap => None,
    }
}

pub(crate) fn schema_is_marked_secret(schema: &Value) -> bool {
    schema.as_object().is_some_and(|o| {
        o.get("x-secret").and_then(Value::as_bool) == Some(true)
            || o.get("x-control").and_then(Value::as_str) == Some("secret")
            || o.get("format").and_then(Value::as_str) == Some("password")
    })
}

pub(crate) fn schema_child_for_key<'a>(schema: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    let obj = schema.and_then(Value::as_object)?;
    obj.get("properties")
        .and_then(Value::as_object)
        .and_then(|p| p.get(key))
        .or_else(|| obj.get("additionalProperties").filter(|v| v.is_object()))
}

pub(crate) fn schema_items(schema: Option<&Value>) -> Option<&Value> {
    schema
        .and_then(Value::as_object)
        .and_then(|o| o.get("items"))
        .filter(|v| v.is_object())
}

pub(crate) fn map_schema_secrets(
    val: &Value,
    schema: Option<&Value>,
    transform_secret: &dyn Fn(&Value) -> Value,
    transform_str: &dyn Fn(&str) -> Value,
) -> Value {
    match val {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let cs = schema_child_for_key(schema, k);
                    let mapped =
                        if is_secret_setting_key(k) || cs.is_some_and(schema_is_marked_secret) {
                            transform_secret(v)
                        } else {
                            map_schema_secrets(v, cs, transform_secret, transform_str)
                        };
                    (k.clone(), mapped)
                })
                .collect(),
        ),
        Value::Array(arr) => {
            let items = schema_items(schema);
            Value::Array(
                arr.iter()
                    .map(|v| map_schema_secrets(v, items, transform_secret, transform_str))
                    .collect(),
            )
        }
        Value::String(s) => transform_str(s),
        other => other.clone(),
    }
}

/// Recursively replaces any secret-named leaf value inside nested objects/arrays with `"[REDACTED]"`.
pub fn scrub_nested_secrets(val: &Value) -> Value {
    scrub_nested_secrets_with_schema(val, None)
}

pub(crate) fn scrub_nested_secrets_with_schema(val: &Value, schema: Option<&Value>) -> Value {
    map_schema_secrets(
        val,
        schema,
        &|v| match v {
            Value::Null => Value::Null,
            Value::String(s) if s.is_empty() => Value::String(String::new()),
            _ => Value::String(REDACTED.into()),
        },
        &|s| Value::String(s.to_string()),
    )
}

fn fingerprint_nested_secrets_with_schema(val: &Value, schema: Option<&Value>) -> Value {
    map_schema_secrets(
        val,
        schema,
        &|v| match v {
            Value::Null => Value::Null,
            Value::String(s) if s.is_empty() => Value::Null,
            Value::String(s) => Value::String(sha256_hex(s.as_bytes())),
            other => Value::String(sha256_hex(other.to_string().as_bytes())),
        },
        &|s| Value::String(s.to_string()),
    )
}

fn is_json_schema_section(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    obj.contains_key("properties")
        || obj.contains_key("x-section")
        || obj.contains_key("x-sections")
        || obj.contains_key("additionalProperties")
        || obj.get("type").and_then(Value::as_str) == Some("object")
}

fn schema_permits_object(obj: &Map<String, Value>) -> bool {
    match obj.get("type") {
        Some(Value::String(s)) => s == "object",
        Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some("object")),
        Some(_) => false,
        None => {
            if let Some(branches) = obj
                .get("anyOf")
                .or_else(|| obj.get("oneOf"))
                .and_then(Value::as_array)
            {
                branches
                    .iter()
                    .any(|b| b.as_object().is_some_and(schema_permits_object))
            } else {
                obj.get("enum").is_none() && obj.get("const").is_none()
            }
        }
    }
}

fn descend_object_schema(schema: &Value, tail: &[String]) -> Option<Value> {
    let mut cur = schema;
    for seg in tail {
        if let Some(b) = cur.as_bool() {
            return Some(Value::Bool(b));
        }
        let Some(obj) = cur.as_object() else {
            return Some(Value::Bool(false));
        };
        if !schema_permits_object(obj) {
            return Some(Value::Bool(false));
        }
        if let Some(prop) = obj
            .get("properties")
            .and_then(Value::as_object)
            .and_then(|p| p.get(seg))
        {
            cur = prop;
        } else {
            let ap = obj.get("additionalProperties")?;
            if ap == &Value::Bool(false) {
                return Some(Value::Bool(false));
            }
            cur = ap;
        }
    }
    Some(cur.clone())
}

fn resolve_dynamic_control(leaf_key: &str, schema: Option<&Value>) -> SettingControlKind {
    if is_secret_setting_key(leaf_key) {
        return SettingControlKind::Secret;
    }
    match schema.and_then(Value::as_object) {
        Some(obj) => infer_control_kind(leaf_key, obj),
        None => SettingControlKind::String,
    }
}

/// One input layer to [`build_config_provenance`].
#[derive(Debug, Clone)]
pub struct SettingsLayerInput {
    pub kind: ProvenanceLayerKind,
    pub loaded: bool,
    pub values: Value,
    /// Optional per-path labels (for example `"ui.port" -> "--ui-port"` or `"store.path" -> "IMP_STORE_PATH"`).
    pub labels: BTreeMap<String, String>,
    /// Optional fallback label for keys in this layer without an explicit entry in `labels`
    /// (for example `"[roles.worker]"` or `"imp.default.toml"`).
    pub default_label: Option<String>,
}

impl SettingsLayerInput {
    pub fn empty(kind: ProvenanceLayerKind) -> Self {
        Self {
            kind,
            loaded: false,
            values: Value::Object(Map::new()),
            labels: BTreeMap::new(),
            default_label: None,
        }
    }

    pub fn new(kind: ProvenanceLayerKind, values: Value) -> Self {
        let loaded = values.as_object().is_some_and(|m| !m.is_empty());
        Self {
            kind,
            loaded,
            values,
            labels: BTreeMap::new(),
            default_label: None,
        }
    }

    pub fn with_default_label(mut self, label: impl Into<String>) -> Self {
        self.default_label = Some(label.into());
        self
    }

    pub fn with_labels(mut self, labels: BTreeMap<String, String>) -> Self {
        self.labels = labels;
        self
    }

    fn label_for(&self, path: &str) -> Option<String> {
        self.labels
            .get(path)
            .cloned()
            .or_else(|| self.default_label.clone())
    }
}

/// Resolved 6-layer provenance for a single setting.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFieldProvenance {
    pub winning_layer: ProvenanceLayerKind,
    pub source: SettingSource,
    pub source_label: Option<String>,
    pub lock_reason: Option<String>,
    pub locked_by_layer: bool,
    pub effective_value: Option<Value>,
    pub user_value: Option<Value>,
    pub bundle_default_value: Option<Value>,
    pub secret_state: Option<SecretState>,
    pub modified: bool,
    /// For secret fields, holds `Some(sha256(value))` when configured (never raw plaintext).
    secret_fingerprint: Option<String>,
}

/// Pre-indexed 6-layer configuration provenance computed by [`build_config_provenance`].
#[derive(Debug, Clone)]
pub struct ConfigProvenance {
    layers: BTreeMap<ProvenanceLayerKind, SettingsLayerInput>,
}

/// Computes the 6-layer configuration provenance stack in strict precedence order:
/// `Default (0) < BundleDefault (1) < User (2) < Role (3) < Env (4) < Cli (5)`.
pub fn build_config_provenance(inputs: Vec<SettingsLayerInput>) -> ConfigProvenance {
    let mut layers = BTreeMap::new();
    for mut input in inputs {
        normalize_plugins_disabled_shorthand(&mut input.values);
        layers.insert(input.kind, input);
    }
    ConfigProvenance { layers }
}

/// Expands `[plugins].disabled = ["g"]` shorthand into `[plugins.g].enabled = false`
/// when `[plugins.g].enabled` is not explicitly set in the same layer, and normalizes
/// `[plugins.g] = true|false` boolean shorthand to `{ enabled: bool }`.
fn normalize_plugins_disabled_shorthand(root: &mut Value) {
    let Some(plugins) = root
        .as_object_mut()
        .and_then(|r| r.get_mut("plugins"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let bool_keys: Vec<(String, bool)> = plugins
        .iter()
        .filter(|(k, _)| !RESERVED_PLUGINS_TABLE_KEYS.contains(&k.as_str()))
        .filter_map(|(k, v)| v.as_bool().map(|b| (k.clone(), b)))
        .collect();
    for (k, b) in bool_keys {
        plugins.insert(k, json!({ "enabled": b }));
    }
    let disabled: Vec<String> = plugins
        .get("disabled")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !RESERVED_PLUGINS_TABLE_KEYS.contains(s))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    for g in disabled {
        let entry = plugins
            .entry(g)
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(obj) = entry.as_object_mut() {
            obj.entry("enabled".to_string())
                .or_insert(Value::Bool(false));
        }
    }
}

const ORDERED_LAYERS: [ProvenanceLayerKind; 6] = [
    ProvenanceLayerKind::Default,
    ProvenanceLayerKind::BundleDefault,
    ProvenanceLayerKind::User,
    ProvenanceLayerKind::Role,
    ProvenanceLayerKind::Env,
    ProvenanceLayerKind::Cli,
];

fn lookup_layer_value<'a>(
    layer: &'a SettingsLayerInput,
    field: &SettingFieldSpec,
) -> Option<&'a Value> {
    if !layer.loaded {
        return None;
    }
    if let Some(v) = lookup_segments(&layer.values, &field.segments) {
        return Some(v);
    }
    // In `[roles.<role>]`, `model = "..."` overrides `[models].default` as well as root `model`,
    // and `[roles.<role>.plugins.<g>]` mirrors `[plugins.<g>]` (already matching `field.segments`).
    if layer.kind == ProvenanceLayerKind::Role && field.path == "models.default" {
        if let Some(v) = layer.values.as_object().and_then(|o| o.get("model")) {
            return Some(v);
        }
    }
    None
}

impl ConfigProvenance {
    pub fn layer(&self, kind: ProvenanceLayerKind) -> Option<&SettingsLayerInput> {
        self.layers.get(&kind).filter(|l| l.loaded)
    }

    /// Returns an immutable lock reason (`Set by --flag` / `Set by ENV_VAR`) when `segments`
    /// is controlled by `Env` or `Cli`.
    pub fn immutable_lock_for_segments(&self, path: &str, segments: &[String]) -> Option<(ProvenanceLayerKind, String, String)> {
        for kind in [ProvenanceLayerKind::Cli, ProvenanceLayerKind::Env] {
            let Some(layer) = self.layer(kind) else {
                continue;
            };
            if lookup_segments(&layer.values, segments).is_some()
                || layer.labels.contains_key(path)
            {
                let label = layer.label_for(path).unwrap_or_else(|| match kind {
                    ProvenanceLayerKind::Cli => "CLI flag".into(),
                    ProvenanceLayerKind::Env => "environment".into(),
                    _ => unreachable!(),
                });
                let reason = format!("Set by {label}");
                return Some((kind, label, reason));
            }
        }
        None
    }

    /// Returns Layer-1 (`state_dir()/*.default.toml`) value for `segments`, if present.
    pub fn bundle_default_for_segments(&self, segments: &[String]) -> Option<&Value> {
        let layer = self.layer(ProvenanceLayerKind::BundleDefault)?;
        lookup_segments(&layer.values, segments)
    }

    /// Resolves effective value, source, lock, and secret-safe state for `field`.
    pub fn resolve_field(&self, field: &SettingFieldSpec) -> ResolvedFieldProvenance {
        if field.control == SettingControlKind::Secret {
            return self.resolve_secret_field(field);
        }

        let mut winning_layer = ProvenanceLayerKind::Default;
        let mut winning_val = field.default_value.clone();
        let mut winning_label: Option<String> = None;
        let mut user_value: Option<Value> = None;
        let mut bundle_default_value: Option<Value> = None;

        for kind in ORDERED_LAYERS {
            let Some(layer) = self.layers.get(&kind).filter(|l| l.loaded) else {
                continue;
            };
            let Some(v) = lookup_layer_value(layer, field) else {
                continue;
            };
            if kind == ProvenanceLayerKind::BundleDefault {
                bundle_default_value = Some(v.clone());
            }
            if kind == ProvenanceLayerKind::User {
                user_value = Some(v.clone());
            }
            if kind != ProvenanceLayerKind::Default {
                winning_layer = kind;
                winning_val = v.clone();
                winning_label = match kind {
                    ProvenanceLayerKind::User => None,
                    _ => layer.label_for(&field.path),
                };
            }
        }

        let locked_by_layer = winning_layer.is_immutable_lock();
        let lock_reason = locked_by_layer.then(|| {
            let lbl = winning_label.clone().unwrap_or_else(|| match winning_layer {
                ProvenanceLayerKind::Cli => "CLI flag".into(),
                ProvenanceLayerKind::Env => "environment".into(),
                _ => String::new(),
            });
            format!("Set by {lbl}")
        });

        ResolvedFieldProvenance {
            winning_layer,
            source: winning_layer.as_setting_source(),
            source_label: winning_label,
            lock_reason,
            locked_by_layer,
            effective_value: Some(winning_val),
            modified: user_value.is_some(),
            user_value,
            bundle_default_value,
            secret_state: None,
            secret_fingerprint: None,
        }
    }

    fn resolve_secret_field(&self, field: &SettingFieldSpec) -> ResolvedFieldProvenance {
        let mut winning_layer = ProvenanceLayerKind::Default;
        let mut winning_label: Option<String> = None;
        let mut secret_fingerprint: Option<String> = None;
        let mut user_configured = false;

        for kind in ORDERED_LAYERS {
            if matches!(kind, ProvenanceLayerKind::Default | ProvenanceLayerKind::BundleDefault) {
                continue;
            }
            let Some(layer) = self.layers.get(&kind).filter(|l| l.loaded) else {
                continue;
            };
            let configured_str = lookup_layer_value(layer, field)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            if let Some(raw_secret) = configured_str {
                if kind == ProvenanceLayerKind::User {
                    user_configured = true;
                }
                winning_layer = kind;
                winning_label = match kind {
                    ProvenanceLayerKind::User => Some("config.toml".into()),
                    _ => layer.label_for(&field.path),
                };
                secret_fingerprint = Some(sha256_hex(raw_secret.as_bytes()));
            }
        }

        let configured = secret_fingerprint.is_some();
        let secret_state = if configured {
            SecretState {
                configured: true,
                source: winning_layer.as_secret_source(),
                source_label: winning_label.clone(),
            }
        } else {
            SecretState::unset()
        };
        let locked_by_layer = winning_layer.is_immutable_lock();
        let source_label = match winning_layer {
            ProvenanceLayerKind::User | ProvenanceLayerKind::Default | ProvenanceLayerKind::BundleDefault => None,
            _ => winning_label,
        };
        let lock_reason = locked_by_layer.then(|| {
            let lbl = source_label.clone().unwrap_or_else(|| match winning_layer {
                ProvenanceLayerKind::Cli => "CLI flag".into(),
                ProvenanceLayerKind::Env => "environment".into(),
                _ => String::new(),
            });
            format!("Set by {lbl}")
        });

        ResolvedFieldProvenance {
            winning_layer,
            source: winning_layer.as_setting_source(),
            source_label,
            lock_reason,
            locked_by_layer,
            effective_value: None,
            user_value: None,
            bundle_default_value: None,
            secret_state: Some(secret_state),
            modified: user_configured,
            secret_fingerprint,
        }
    }

    /// Counts user-modified leaf keys in the raw user `config.toml` layer (Layer 2).
    pub fn user_override_count(&self, raw_user_config: &Value) -> usize {
        count_leaf_overrides(raw_user_config)
    }

    /// Lists user `config.toml` tables not owned by any section in `catalog` (read-only notice).
    pub fn unmodeled_sections(&self, catalog: &SettingsCatalog, raw_user_config: &Value) -> Vec<String> {
        let Some(root) = raw_user_config.as_object() else {
            return Vec::new();
        };
        let mut known_sections: BTreeSet<&str> =
            catalog.sections().iter().map(|s| s.id.as_str()).collect();
        for s in catalog.sections() {
            if let Some(ref ef) = s.enabled_field {
                known_sections.insert(ef.section_id.as_str());
            }
        }
        let known_top: BTreeSet<&str> = catalog
            .sections()
            .iter()
            .filter_map(|s| s.segments.first().map(String::as_str))
            .collect();
        let general_keys: BTreeSet<&str> = catalog
            .section("general")
            .map(|s| s.fields.iter().map(|f| f.key.as_str()).collect())
            .unwrap_or_default();

        let mut out = BTreeSet::new();
        for (k, v) in root {
            if k == "plugins" {
                if let Some(pobj) = v.as_object() {
                    for pk in pobj.keys() {
                        if RESERVED_PLUGINS_TABLE_KEYS.contains(&pk.as_str()) {
                            continue;
                        }
                        let sec = format!("plugins.{}", format_setting_segment(pk));
                        let is_derived_acp = known_sections.contains("plugins.acp")
                            && crate::plugin_setup::is_derived_acp_provider(pk);
                        if !known_sections.contains(sec.as_str()) && !is_derived_acp {
                            out.insert(sec);
                        }
                    }
                }
                continue;
            }
            if k == "ui" {
                if let Some(sp_obj) = v
                    .get("shortcuts")
                    .and_then(|s| s.get("plugins"))
                    .and_then(Value::as_object)
                {
                    if known_sections.contains("ui.shortcuts.plugins") {
                        for (pk, pv) in sp_obj {
                            if pv.as_object().is_some_and(Map::is_empty) {
                                continue;
                            }
                            let path = format!("ui.shortcuts.plugins.{}", format_setting_segment(pk));
                            if !known_sections.contains(path.as_str())
                                && catalog.field(&path).is_none()
                            {
                                out.insert(path);
                            }
                        }
                    }
                }
            }
            if v.is_object() {
                if !known_top.contains(k.as_str()) {
                    out.insert(format_setting_segment(k));
                }
            } else if v.is_array()
                && !known_top.contains(k.as_str())
                && !general_keys.contains(k.as_str())
            {
                out.insert(format_setting_segment(k));
            }
        }
        out.into_iter().collect()
    }
}

fn count_leaf_overrides(val: &Value) -> usize {
    let Some(obj) = val.as_object() else {
        return 0;
    };
    let mut total = 0usize;
    for v in obj.values() {
        match v {
            Value::Object(sub) if !sub.is_empty() => {
                total += count_leaf_overrides(v);
            }
            Value::Object(_) => {}
            _ => total += 1,
        }
    }
    total
}

/// Secret-safe immutable boot-time baseline for declared `reload: "restart"` fields.
///
/// Stores non-secret `Value`s and SHA-256 digests of configured secrets (never raw secrets).
#[derive(Debug, Clone, Default)]
pub struct BootSettingsSnapshot {
    entries: BTreeMap<String, BootFieldBaseline>,
}

#[derive(Debug, Clone, PartialEq)]
enum BootFieldBaseline {
    Value(Value),
    SecretFingerprint(Option<String>),
}

impl BootSettingsSnapshot {
    /// Captures the boot-time baseline of all `reload == Restart` fields in `catalog`.
    pub fn capture(catalog: &SettingsCatalog, provenance: &ConfigProvenance) -> Self {
        let mut snap = Self::default();
        snap.extend_missing(catalog, provenance);
        snap
    }

    /// Records baselines for any `reload == Restart` fields not yet present (e.g. newly discovered
    /// plugins) without overwriting baselines captured at boot.
    pub fn extend_missing(&mut self, catalog: &SettingsCatalog, provenance: &ConfigProvenance) {
        for field in catalog.all_fields() {
            if field.reload != ReloadMode::Restart || self.entries.contains_key(&field.path) {
                continue;
            }
            let resolved = provenance.resolve_field(field);
            let baseline = if field.control == SettingControlKind::Secret {
                BootFieldBaseline::SecretFingerprint(resolved.secret_fingerprint)
            } else {
                let raw = resolved.effective_value.unwrap_or(Value::Null);
                BootFieldBaseline::Value(fingerprint_nested_secrets_with_schema(
                    &raw,
                    Some(&field.schema),
                ))
            };
            self.entries.insert(field.path.clone(), baseline);
        }
    }

    pub fn is_pending_restart(
        &self,
        field: &SettingFieldSpec,
        resolved: &ResolvedFieldProvenance,
    ) -> bool {
        if field.reload != ReloadMode::Restart {
            return false;
        }
        let Some(boot) = self.entries.get(&field.path) else {
            return false;
        };
        match boot {
            BootFieldBaseline::SecretFingerprint(boot_fp) => {
                &resolved.secret_fingerprint != boot_fp
            }
            BootFieldBaseline::Value(boot_val) => {
                resolved.effective_value.as_ref().is_some_and(|cur| {
                    let cur_fp =
                        fingerprint_nested_secrets_with_schema(cur, Some(&field.schema));
                    !canonical_value_eq(&cur_fp, boot_val)
                })
            }
        }
    }
}

/// Inputs to [`build_settings_snapshot`].
pub struct SnapshotBuildParams<'a> {
    pub user_config_path: &'a Path,
    pub exists: bool,
    pub writable: bool,
    pub base_hash: String,
    pub raw_user_config: &'a Value,
    pub allow_restart: bool,
    pub catalog: &'a SettingsCatalog,
    pub provenance: &'a ConfigProvenance,
    pub boot: Option<&'a BootSettingsSnapshot>,
}

fn project_field_view(
    field: &SettingFieldSpec,
    provenance: &ConfigProvenance,
    boot: Option<&BootSettingsSnapshot>,
    writable: bool,
) -> SettingFieldView {
    let resolved = provenance.resolve_field(field);
    let pending_restart = boot.is_some_and(|b| b.is_pending_restart(field, &resolved));
    let pinned_lock = field.is_group_toggle && field.owner.is_pinned();
    let locked = resolved.locked_by_layer || pinned_lock || !writable;
    let lock_reason = if let Some(r) = resolved.lock_reason {
        Some(r)
    } else if pinned_lock {
        Some("Pinned core group".into())
    } else if !writable {
        Some("Config file is not writable".into())
    } else {
        None
    };

    SettingFieldView {
        path: field.path.clone(),
        key: field.key.clone(),
        title: field.title.clone(),
        description: field.description.clone(),
        owner: field.owner.clone(),
        control: field.control,
        schema: field.schema.clone(),
        default_value: scrub_nested_secrets_with_schema(&field.default_value, Some(&field.schema)),
        effective_value: resolved
            .effective_value
            .as_ref()
            .map(|v| scrub_nested_secrets_with_schema(v, Some(&field.schema))),
        user_value: resolved
            .user_value
            .as_ref()
            .map(|v| scrub_nested_secrets_with_schema(v, Some(&field.schema))),
        secret_state: resolved.secret_state,
        source: resolved.source,
        source_label: resolved.source_label,
        lock_reason,
        locked,
        modified: resolved.modified,
        reload: field.reload,
        pending_restart,
        door: field.door,
        advanced: field.advanced.then_some(true),
    }
}

/// Projects a complete, secret-free [`SettingsSnapshot`] from `catalog`, `provenance`, and `boot`.
pub fn build_settings_snapshot(params: SnapshotBuildParams<'_>) -> SettingsSnapshot {
    let mut pending_restart = BTreeSet::new();
    let mut sections = Vec::with_capacity(params.catalog.sections().len());

    for sec in params.catalog.sections() {
        let enabled_field = sec.enabled_field.as_ref().map(|ef| {
            let v = project_field_view(ef, params.provenance, params.boot, params.writable);
            if v.pending_restart {
                pending_restart.insert(v.path.clone());
            }
            v
        });
        let mut fields = Vec::with_capacity(sec.fields.len());
        for f in &sec.fields {
            let v = project_field_view(f, params.provenance, params.boot, params.writable);
            if v.pending_restart {
                pending_restart.insert(v.path.clone());
            }
            fields.push(v);
        }
        let contracts = sec
            .plugin
            .as_deref()
            .and_then(|p| params.catalog.plugin_contracts.get(p))
            .cloned()
            .unwrap_or_default();
        let (contract_group, contract_group_title) = resolve_contract_group(&contracts);
        sections.push(SettingsSectionView {
            id: sec.id.clone(),
            category: sec.category,
            title: sec.title.clone(),
            description: sec.description.clone(),
            order: sec.order,
            plugin: sec.plugin.clone(),
            contract_group,
            contract_group_title,
            contracts,
            enabled_field,
            fields,
        });
    }

    let override_count = params
        .provenance
        .user_override_count(params.raw_user_config);
    let unmodeled_sections = params
        .provenance
        .unmodeled_sections(params.catalog, params.raw_user_config);

    SettingsSnapshot {
        file: SettingsFileView {
            path: params.user_config_path.to_string_lossy().into_owned(),
            exists: params.exists,
            writable: params.writable,
            base_hash: params.base_hash,
            override_count,
        },
        pending_restart_keys: pending_restart.into_iter().collect(),
        allow_restart: params.allow_restart,
        sections,
        unmodeled_sections,
        warnings: Vec::new(),
        inactive_shortcut_overrides: Vec::new(),
    }
}

/// Context extension carrying Layer-5 CLI flag overrides `(path, value, flag_label)` from CLI
/// entrypoints into the UI Settings provenance resolver without coupling `UiWireOpts` to CLI flags.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CliSettingsOverrides(pub Vec<(String, Value, String)>);

impl CliSettingsOverrides {
    pub fn push(&mut self, path: impl Into<String>, value: Value, flag: impl Into<String>) {
        self.0.push((path.into(), value, flag.into()));
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Returns `true` when `key` is a reserved `[plugins.<group>]` host-policy attribute.
pub fn is_plugin_host_policy_key(key: &str) -> bool {
    key != "enabled" && PLUGIN_POLICY_KEYS.contains(&key)
}

#[cfg(test)]
mod m23_policy_overlay_tests {
    use super::*;
    use crate::rbac::{ensure_store_members_table, upsert_store_member, StoreMember, StoreMemberRole, StoreMemberStatus, StoreRoster, TrustedContext};
    use impromptu_store::policy::CompiledPolicyBundle;
    use impromptu_core::state::{Caller, CommitOp, OMITTED_ACTOR, STORE_PRINCIPAL};
    use impromptu_store::in_memory_store;

    const POLICY_OVERLAY_JSON: &str = r#"{"policy:rbac":{"enabled":true,"members_table":"store_members","reject_untrusted_writes":true,"node_id_prefix_rules":{"state:human:":{"min_read_role":"member","min_write_role":"member","self_owned_human_allowed":true},"policy:store.settings":{"min_read_role":"guest","min_write_role":"admin"},"state:store.settings":{"min_read_role":"guest","min_write_role":"admin"}}},"policy:node_rules":{"rules":[{"selector":{"id_prefixes":["state:human:"]},"reject_provenance":["untrusted_data"],"forbid_tags":["kind:policy","role:owner","role:admin"]},{"selector":{"id_prefixes":["policy:store.settings","state:store.settings"]},"human_only_fields":["display_name","description","accent","icon","default_channels","updated_by","updated_at_ms"],"role_gated_fields":{"display_name":"admin","description":"admin","accent":"admin","icon":"admin","default_channels":"admin"},"reject_provenance":["untrusted_data"],"role_gated_tags":{"visibility:owner_only":"owner","kind:policy":"admin"},"forbid_tag_prefixes":["visibility:self","visibility:private"],"immutable_fields_for_non_human":["display_name","description","accent","icon","default_channels","updated_by","updated_at_ms"],"json_schema":{"type":"object","additionalProperties":false,"properties":{"display_name":{"type":"string","minLength":1,"maxLength":128},"description":{"type":"string","minLength":1,"maxLength":1024},"accent":{"type":"string","minLength":1,"maxLength":64},"icon":{"type":"string","minLength":1,"maxLength":64},"default_channels":{"type":"array","maxItems":64,"items":{"type":"string","minLength":1}},"updated_by":{"type":"string","minLength":1},"updated_at_ms":{"type":"integer"}}}}]}}"#;

    #[test]
    fn policy_overlay_settings_scopes_compiles_and_enforces() {
        let embedded: Value = serde_json::from_str(POLICY_OVERLAY_JSON).unwrap();
        let docs: BTreeMap<String, Value> = serde_json::from_value(embedded).unwrap();
        let bundle = CompiledPolicyBundle::from_raw_docs(&docs).expect("overlay must compile on HEAD");
        assert!(bundle.has_any && bundle.rbac.is_some() && bundle.node_rules.len() == 2);

        let store = in_memory_store();
        store.seed_owner("human:alice").unwrap();
        ensure_store_members_table(&store).unwrap();
        let now = store.now_ms();
        let alice_ctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, StoreRoster::new(["human:alice"], BTreeMap::new()));
        for (p, role) in [("human:alice", StoreMemberRole::Owner), ("human:carol", StoreMemberRole::Admin), ("human:bob", StoreMemberRole::Member), ("human:dave", StoreMemberRole::Guest)] {
            upsert_store_member(&store, &alice_ctx, StoreMember::new(p, role, StoreMemberStatus::Active, now), None, now).unwrap();
        }
        let store = store;
        let ops: Vec<CommitOp> = docs.into_iter().map(|(id, body)| CommitOp::PutNode {
            id: Some(id), tags: vec!["kind:policy".into()], owner: OMITTED_ACTOR.into(), body,
        }).collect();
        store.commit_as(&Caller::raw(STORE_PRINCIPAL), &[], &ops).unwrap();

        let (carol, bob, dave, agent) = (Caller::human("carol").unwrap(), Caller::human("bob").unwrap(), Caller::human("dave").unwrap(), Caller::agent("w1").unwrap());
        store.commit_as(&bob, &[], &[CommitOp::PutNode {
            id: Some("state:human:bob:ui.prefs".into()), tags: vec!["state".into(), "visibility:self".into()],
            owner: "human:bob".into(), body: json!({ "theme": "terminal" }),
        }]).expect("member bob writes own ui.prefs");
        for (caller, target) in [(&dave, "state:human:dave:ui.prefs"), (&agent, "state:human:bob:ui.prefs"), (&agent, "state:human:w1:ui.prefs")] {
            assert!(store.commit_as(caller, &[], &[CommitOp::PutNode {
                id: Some(target.into()), tags: vec!["state".into()],
                owner: caller.principal.clone(), body: json!({ "theme": "dark" }),
            }]).is_err());
        }
        assert!(store.commit_as(&bob, &[], &[CommitOp::PutNode {
            id: Some("state:human:alice:ui.prefs".into()), tags: vec!["state".into()], owner: "human:bob".into(), body: json!({ "theme": "dark" }),
        }]).is_err());
        for denied in [&bob, &dave, &agent] {
            assert!(store.commit_as(denied, &[], &[CommitOp::PutNode {
                id: Some("policy:store.settings".into()), tags: vec!["kind:policy".into()], owner: OMITTED_ACTOR.into(), body: json!({ "display_name": "X" }),
            }]).is_err());
            assert!(store.commit_as(denied, &[], &[CommitOp::PutNode {
                id: Some("state:store.settings".into()), tags: vec!["state".into()], owner: OMITTED_ACTOR.into(), body: json!({ "display_name": "X" }),
            }]).is_err());
        }
        store.commit_as(&carol, &[], &[CommitOp::PutNode {
            id: Some("policy:store.settings".into()), tags: vec!["kind:policy".into()], owner: OMITTED_ACTOR.into(), body: json!({ "display_name": "Team Space" }),
        }]).expect("admin carol updates policy:store.settings");
        assert!(store.commit_as(&carol, &[], &[CommitOp::PutNode {
            id: Some("policy:store.settings".into()), tags: vec!["kind:policy".into()], owner: OMITTED_ACTOR.into(), body: json!({ "ui.port": 9000 }),
        }]).is_err());
        assert!(store.commit_as(&carol, &[], &[CommitOp::PutNode {
            id: Some("policy:store.settings".into()), tags: vec!["kind:policy".into(), "visibility:owner_only".into()], owner: OMITTED_ACTOR.into(), body: json!({ "display_name": "Lock" }),
        }]).is_err());
    }
}

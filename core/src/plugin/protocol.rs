//! LLM-free wire protocol DTOs, capability grants, and Store bridge contract for plugins.

use crate::Event;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

pub const DEFAULT_TOOL_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_CALLBACK_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_SKILL_READ_TIMEOUT_MS: u64 = 2_000;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub enum Capability {
    #[serde(rename = "tools")]
    Tools,
    #[serde(rename = "events.blocking")]
    EventsBlocking,
    #[serde(rename = "events.async")]
    EventsAsync,
    #[serde(rename = "events.observe")]
    EventsObserve,
    #[serde(rename = "events.emit")]
    EventsEmit,
    #[serde(rename = "skills")]
    Skills,
    #[serde(rename = "widgets")]
    Widgets,
    #[serde(rename = "layouts")]
    Layouts,
    #[serde(rename = "themes")]
    Themes,
    #[serde(rename = "tables")]
    Tables,
    #[serde(rename = "graph.read")]
    GraphRead,
    #[serde(rename = "graph.write")]
    GraphWrite,
    #[serde(rename = "models")]
    Models,
    #[serde(rename = "tools.invoke")]
    ToolsInvoke,
}

impl Capability {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tools" => Ok(Self::Tools),
            "events.blocking" => Ok(Self::EventsBlocking),
            "events.async" => Ok(Self::EventsAsync),
            "events.observe" => Ok(Self::EventsObserve),
            "events.emit" | "emit" => Ok(Self::EventsEmit),
            "skills" => Ok(Self::Skills),
            "widgets" => Ok(Self::Widgets),
            "layouts" => Ok(Self::Layouts),
            "themes" => Ok(Self::Themes),
            "tables" => Ok(Self::Tables),
            "graph.read" => Ok(Self::GraphRead),
            "graph.write" => Ok(Self::GraphWrite),
            "models" => Ok(Self::Models),
            "tools.invoke" => Ok(Self::ToolsInvoke),
            other => Err(format!("unknown plugin capability '{other}'")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tools => "tools",
            Self::EventsBlocking => "events.blocking",
            Self::EventsAsync => "events.async",
            Self::EventsObserve => "events.observe",
            Self::EventsEmit => "events.emit",
            Self::Skills => "skills",
            Self::Widgets => "widgets",
            Self::Layouts => "layouts",
            Self::Themes => "themes",
            Self::Tables => "tables",
            Self::GraphRead => "graph.read",
            Self::GraphWrite => "graph.write",
            Self::Models => "models",
            Self::ToolsInvoke => "tools.invoke",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapabilitySet(pub BTreeSet<Capability>);

impl CapabilitySet {
    pub fn from_strings<'a>(items: impl IntoIterator<Item = &'a str>) -> Result<Self, String> {
        let mut set = BTreeSet::new();
        for raw in items {
            set.insert(Capability::parse(raw)?);
        }
        Ok(Self(set))
    }

    pub fn allows(&self, cap: Capability) -> bool {
        self.0.contains(&cap)
    }

    pub fn as_strings(&self) -> Vec<String> {
        self.0.iter().map(|c| c.as_str().to_string()).collect()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CallbackMode {
    #[default]
    Blocking,
    Async,
    Observe,
}

impl CallbackMode {
    pub fn required_capability(self) -> Capability {
        match self {
            Self::Blocking => Capability::EventsBlocking,
            Self::Async => Capability::EventsAsync,
            Self::Observe => Capability::EventsObserve,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnTimeout {
    #[default]
    FailClosed,
    FailOpen,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CallbackDelivery {
    #[default]
    Default,
    Reliable,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StateView {
    #[default]
    None,
    Meta,
    Delta,
    Own,
    Full,
}


/// Maps a built-in tool name or alias to its canonical UI renderer family.
pub fn canonical_tool_ui_family(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bash" | "shell" | "shell_dry_run" | "run_shell_command" => Some("bash"),
        "read_file" | "read" => Some("read_file"),
        "edit_file" | "write_file" | "edit" => Some("edit_file"),
        "glob" => Some("glob"),
        "grep" => Some("grep"),
        "web_search" => Some("web_search"),
        "fetch" | "web_fetch" => Some("fetch"),
        "spawn" | "spawn_agent" | "send_message" => Some("spawn"),
        _ => None,
    }
}

/// Resolves the effective UI renderer for `name`, walking transitive `ui_renderer` inheritance
/// via `lookup` (failing closed with `None` on cycles or chains exceeding 8 hops) and falling back
/// to built-in aliases or namespaced `mcp__<server>__<tool>` suffixes when `declared` is absent.
pub fn resolve_tool_ui_renderer<'a>(
    name: &str,
    declared: Option<&str>,
    mut lookup: impl FnMut(&str) -> Option<&'a str>,
) -> Option<String> {
    fn clean_non_empty(s: Option<&str>) -> Option<&str> {
        s.map(str::trim).filter(|v| !v.is_empty())
    }
    if let Some(start) = clean_non_empty(declared) {
        let mut cur = start.to_string();
        let mut visited = vec![name.trim().to_string()];
        for _ in 0..8 {
            if let Some(fam) = canonical_tool_ui_family(&cur) {
                return Some(fam.to_string());
            }
            if visited.iter().any(|v| v == &cur) {
                return None;
            }
            visited.push(cur.clone());
            match clean_non_empty(lookup(&cur)) {
                Some(next) => cur = next.to_string(),
                None => return Some(cur),
            }
        }
        return None;
    }

    if let Some(fam) = canonical_tool_ui_family(name) {
        return Some(fam.to_string());
    }
    if let Some(rest) = name.trim().strip_prefix("mcp__") {
        if let Some((_, remote_tool)) = rest.split_once("__") {
            if let Some(fam) = canonical_tool_ui_family(remote_tool) {
                return Some(fam.to_string());
            }
        }
    }
    None
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(default)]
struct CallbackDeclWire {
    pattern: String,
    mode: CallbackMode,
    command: Option<Vec<String>>,
    priority: i32,
    timeout_ms: Option<u64>,
    on_timeout: OnTimeout,
    include_state: bool,
    state: Option<StateView>,
    non_lossy: bool,
    delivery: CallbackDelivery,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(from = "CallbackDeclWire")]
pub struct CallbackDecl {
    pub pattern: String,
    pub mode: CallbackMode,
    pub command: Option<Vec<String>>,
    pub priority: i32,
    pub timeout_ms: Option<u64>,
    pub on_timeout: OnTimeout,
    pub include_state: bool,
    #[serde(default)]
    pub state: StateView,
    pub non_lossy: bool,
    pub delivery: CallbackDelivery,
}

impl From<CallbackDeclWire> for CallbackDecl {
    fn from(raw: CallbackDeclWire) -> Self {
        let non_lossy = raw.non_lossy || raw.delivery == CallbackDelivery::Reliable;
        let delivery =
            if non_lossy { CallbackDelivery::Reliable } else { CallbackDelivery::Default };
        let state = raw
            .state
            .unwrap_or(if raw.include_state { StateView::Full } else { StateView::None });
        let include_state = state != StateView::None;
        Self {
            pattern: raw.pattern,
            mode: raw.mode,
            command: raw.command,
            priority: raw.priority,
            timeout_ms: raw.timeout_ms,
            on_timeout: raw.on_timeout,
            include_state,
            state,
            non_lossy,
            delivery,
        }
    }
}

impl CallbackDecl {
    pub fn is_non_lossy(&self) -> bool {
        self.non_lossy || self.delivery == CallbackDelivery::Reliable
    }
    pub fn effective_state_view(&self) -> StateView {
        if self.state != StateView::None {
            self.state
        } else if self.include_state {
            StateView::Full
        } else {
            StateView::None
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ModelDecl {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schemes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillDecl {
    pub name: String,
    pub description: String,
    pub path: Option<String>,
    pub tags: Vec<String>,
    pub allowed_tools: Vec<String>,
    pub user_invoked: bool,
    pub disable_model_invocation: bool,
    pub body: Option<String>,
    pub lazy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WidgetMode {
    Module,
    Iframe,
    Spec,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct WidgetDecl {
    pub kind: String,
    pub title: String,
    pub mode: Option<WidgetMode>,
    pub entry: Option<String>,
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<Value>,
    pub subscribes: Vec<String>,
    pub tables: Vec<String>,
}

impl WidgetDecl {
    pub fn has_target(&self) -> bool {
        self.entry.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self.url.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self.mode == Some(WidgetMode::Spec)
            || self.spec.is_some()
    }

    pub fn infer_mode(&self) -> WidgetMode {
        self.mode.unwrap_or_else(|| {
            if self.url.is_some()
                || self.entry.as_deref().is_some_and(|e| {
                    std::path::Path::new(e).extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("html") || x.eq_ignore_ascii_case("htm"))
                })
            {
                WidgetMode::Iframe
            } else if self.entry.as_deref().is_some_and(|e| e.ends_with(".js") || e.ends_with(".mjs"))
                || (self.entry.is_some() && self.spec.is_none())
            {
                WidgetMode::Module
            } else {
                WidgetMode::Spec
            }
        })
    }

    pub fn into_descriptor(self, plugin: impl Into<String>) -> WidgetDescriptor {
        let mode = self.infer_mode();
        let title = if self.title.trim().is_empty() { self.kind.clone() } else { self.title };
        WidgetDescriptor {
            plugin: plugin.into(),
            kind: self.kind,
            title,
            mode,
            entry: self.entry,
            url: self.url,
            spec: self.spec,
            subscribes: self.subscribes,
            tables: self.tables,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CommandDecl {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ObjectDecl {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LayoutDecl {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    Light,
    Dark,
    #[default]
    Both,
}

impl ThemeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::Both => "both",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ThemeDecl {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub entry: String,
    #[serde(default)]
    pub mode: ThemeMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThemeDescriptor {
    pub plugin: String,
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub entry: String,
    #[serde(default)]
    pub mode: ThemeMode,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TableAccess {
    #[default]
    Owner,
    Read,
    ReadWrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TableAccessDecl {
    pub name: String,
    pub access: TableAccess,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TableColDecl {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub nullable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TableIndexDecl {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TableDecl {
    pub name: String,
    pub primary_key: String,
    pub versioned: bool,
    pub columns: Vec<TableColDecl>,
    pub indexes: Vec<TableIndexDecl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WidgetDescriptor {
    pub plugin: String,
    pub kind: String,
    pub title: String,
    pub mode: WidgetMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscribes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommandDescriptor {
    pub plugin: String,
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ObjectDescriptor {
    pub plugin: String,
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LayoutDescriptor {
    pub plugin: String,
    pub name: String,
    pub path: String,
}

pub trait PluginStoreBridge: Send + Sync {
    fn ensure_tables(&self, plugin: &str, tables: &[TableDecl]) -> Result<(), String>;
    fn call_rpc(&self, plugin: &str, method: &str, params: Value)
        -> Result<Value, crate::rpc::RpcError>;
    fn publish_descriptors(
        &self,
        plugin: &str,
        widgets: &[WidgetDescriptor],
        layouts: &[LayoutDescriptor],
    ) -> Result<(), String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WidgetActionError {
    Forbidden(String),
    NotFound(String),
    BadRequest(String),
    Upstream(String),
}

impl std::fmt::Display for WidgetActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (tag, msg) = match self {
            Self::Forbidden(m) => ("forbidden", m.as_str()),
            Self::NotFound(m) => ("not found", m.as_str()),
            Self::BadRequest(m) => ("bad request", m.as_str()),
            Self::Upstream(m) => ("upstream", m.as_str()),
        };
        write!(f, "{tag}: {msg}")
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct WidgetActionResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub emit: Vec<Event>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Valid snake_case slugs for [`ToolDecl::door`] matching the JSON-RPC v1 wire contract.
pub const VALID_DOOR_SLUGS: &[&str] = &["read", "two_way", "one_way"];

/// Validates that `slug` is one of [`VALID_DOOR_SLUGS`].
pub fn validate_door_slug(slug: &str) -> Result<&'static str, String> {
    match slug {
        "read" => Ok("read"),
        "two_way" => Ok("two_way"),
        "one_way" => Ok("one_way"),
        other => Err(format!(
            "invalid tool door '{other}' (expected one of: read, two_way, one_way)"
        )),
    }
}

fn deserialize_opt_door<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    match opt {
        None => Ok(None),
        Some(s) => validate_door_slug(&s)
            .map(|canonical| Some(canonical.to_string()))
            .map_err(serde::de::Error::custom),
    }
}

fn opt_door_slug_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "anyOf": [
            { "type": "string", "enum": VALID_DOOR_SLUGS },
            { "type": "null" }
        ]
    })
}

/// LLM-free wire tool declaration (`door` is a validated snake_case slug: `read`, `two_way`,
/// or `one_way`; omitted when `None`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ToolDecl {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub timeout_ms: Option<u64>,
    #[serde(
        default,
        deserialize_with = "deserialize_opt_door",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "opt_door_slug_schema")]
    pub door: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    #[serde(default, alias = "inherits_ui", skip_serializing_if = "Option::is_none")]
    pub ui_renderer: Option<String>,
}

impl ToolDecl {
    pub fn effective_door_slug(&self) -> &str {
        self.door.as_deref().unwrap_or("two_way")
    }

    pub fn effective_ui_renderer(&self) -> Option<&str> {
        self.ui_renderer
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

/// LLM-free `event/emit` wire payload (`parts` carried as raw JSON values).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EmitMsg {
    pub kind: String,
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Value>,
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
}

const META_PARTS_KEY: &str = "parts";

impl EmitMsg {
    pub fn into_event(self) -> Result<Event, String> {
        let kind = self.kind.trim().to_string();
        if kind.is_empty() {
            return Err("emit event 'kind' must not be empty".into());
        }
        let mut ev = Event::new(kind, self.payload).with_priority(self.priority);
        if !self.parts.is_empty() {
            if !ev.meta.is_object() {
                ev.meta = Value::Object(serde_json::Map::new());
            }
            if let Some(obj) = ev.meta.as_object_mut() {
                obj.insert(META_PARTS_KEY.into(), Value::Array(self.parts));
            }
        }
        Ok(ev)
    }
}

impl From<Event> for EmitMsg {
    fn from(mut ev: Event) -> Self {
        let parts = if let Some(obj) = ev.meta.as_object_mut() {
            let p = obj
                .remove(META_PARTS_KEY)
                .and_then(|v| match v {
                    Value::Array(arr) => Some(arr),
                    _ => None,
                })
                .unwrap_or_default();
            if obj.is_empty() {
                ev.meta = Value::Null;
            }
            p
        } else {
            Vec::new()
        };
        Self { kind: ev.kind, payload: ev.payload, parts, priority: ev.priority, targets: Vec::new() }
    }
}

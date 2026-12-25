//! Canonical tool parameter schemas, RPC method constants, `context/compact`
//! wire DTOs, and OpenAPI 3.0 / Gemini-safe JSON Schema helpers for
//! `plugins/computer` (`impromptu-computer`).
//!
//! All enums avoid per-variant doc comments so `schemars` v1 emits plain
//! `{"type": "string", "enum": [...]}` instead of `oneOf` + `const`, and every
//! exported tool schema is additionally validated/normalized by
//! [`sanitize_gemini_schema`] to guarantee zero `const` or `oneOf` keywords.

use crate::backend::{BackendKind, KeyModifier, MouseButton};
use crate::coords::CoordSpace;
use crate::imaging::ImageEncoding;
use impromptu_core::plugin::{
    CallbackDecl, CallbackMode, OnTimeout, StateView, CORE_PLUGIN_RPC_VERSION,
};
use impromptu_turn::{Message, StatePatch};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const COMPUTER_BIN_NAME: &str = "impromptu-computer";

pub const TOOL_COMPUTER_SESSION: &str = "computer_session";
pub const TOOL_COMPUTER_SNAPSHOT: &str = "computer_snapshot";
pub const TOOL_COMPUTER_SCREENSHOT: &str = "computer_screenshot";
pub const TOOL_COMPUTER_ZOOM: &str = "computer_zoom";
pub const TOOL_COMPUTER_ACT: &str = "computer_act";
pub const TOOL_COMPUTER_NAVIGATE: &str = "computer_navigate";

pub const ALL_TOOL_NAMES: &[&str] = &[
    TOOL_COMPUTER_SESSION,
    TOOL_COMPUTER_SNAPSHOT,
    TOOL_COMPUTER_SCREENSHOT,
    TOOL_COMPUTER_ZOOM,
    TOOL_COMPUTER_ACT,
    TOOL_COMPUTER_NAVIGATE,
];

pub const EVENT_TOOL_CALL: &str = "tool.call";
pub const EVENT_TOOL_DONE: &str = "tool.done";
pub const EVENT_STEP_START: &str = "step.start";

/// Escalation RPC invoked by `impromptu_turn` when a blocking `step.start`
/// callback (`state = "meta"`) replies with `compact: true`.
pub const METHOD_CONTEXT_COMPACT: &str = "context/compact";

/// Control-plane RPCs exposed for future Workbench live watch/takeover UI and
/// deterministic session inspection (no domain coupling in `ui/`).
pub const METHOD_COMPUTER_SESSIONS: &str = "computer/sessions";
pub const METHOD_COMPUTER_CONTROL: &str = "computer/control";

/// Structured prefix emitted on unapproved-domain refusals so callers can
/// escalate via `request_tool_access(action="net")`.
pub const NETWORK_BLOCKED_PREFIX: &str = "[computer_policy:network_blocked]";
/// Structured prefix emitted on non-escalatable SSRF / scheme / policy refusals.
pub const POLICY_BLOCKED_PREFIX: &str = "[computer_policy:blocked]";

/// Own-namespace `plugin_state` key stamped by untrusted observations so
/// `step.start` and `context/compact` re-assert monotonic taint even if a
/// `tool.done` callback is skipped or aborted.
pub const STATE_KEY_TAINT_PENDING: &str = "computer.taint_pending";

/// Session lifecycle operations for `computer_session`:
/// `open`, `close`, `list`, `status`, `pause`, `takeover`, `resume`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionAction {
    Open,
    Close,
    List,
    Status,
    Pause,
    Takeover,
    Resume,
}

/// Browser profile / attachment mode for `computer_session(action="open")`:
/// `isolated` (default ephemeral temp dir), `persistent` (named `0700` dir
/// confined under `state_dir`), or `attach` (opt-in external CDP endpoint).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    #[default]
    Isolated,
    Persistent,
    Attach,
}

impl SessionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Isolated => "isolated",
            Self::Persistent => "persistent",
            Self::Attach => "attach",
        }
    }
}

/// Current lifecycle/fencing state of a computer-use session:
/// `active`, `paused`, `takeover`, or `closed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Active,
    Paused,
    Takeover,
    Closed,
}

impl SessionState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Takeover => "takeover",
            Self::Closed => "closed",
        }
    }
}

/// Arguments for `computer_session`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionArgs {
    /// Lifecycle action (`open`, `close`, `list`, `status`, `pause`, `takeover`, `resume`).
    pub action: SessionAction,
    /// Target session ID (required for `close`/`status`/`pause`/`takeover`/`resume`
    /// when more than one session is open; defaults to the sole open session).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Backend kind for `open` (`browser` default; `desktop`/`host` reserved).
    #[serde(default)]
    pub backend: Option<BackendKind>,
    /// Browser mode for `open` (`isolated` default, `persistent`, or `attach`).
    #[serde(default)]
    pub mode: Option<SessionMode>,
    /// Named confined profile slug (`[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}`) for `mode="persistent"`.
    #[serde(default)]
    pub profile: Option<String>,
    /// External CDP `ws://` or `http://` endpoint for `mode="attach"` (requires `allow_attach`).
    #[serde(default)]
    pub cdp_url: Option<String>,
    /// Optional initial URL to navigate to immediately after `open`.
    #[serde(default)]
    pub url: Option<String>,
    /// Optional viewport width override in CSS/logical pixels (`320..=4096`).
    #[serde(default)]
    pub viewport_width: Option<u32>,
    /// Optional viewport height override in CSS/logical pixels (`240..=4096`).
    #[serde(default)]
    pub viewport_height: Option<u32>,
    /// Optional `deviceScaleFactor` override (`0.5..=4.0`, e.g. `1` or `2`).
    #[serde(default)]
    pub device_scale_factor: Option<f64>,
    /// Optional short reason recorded on `pause` or `takeover` (e.g. `"SSO login"`).
    #[serde(default)]
    pub reason: Option<String>,
}

/// Arguments for `computer_snapshot`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SnapshotArgs {
    /// Target session ID (optional when exactly one session is open).
    pub session_id: Option<String>,
    /// Emit only interactive and sensitive elements when `true`.
    pub interactive_only: bool,
    /// Optional cap on emitted accessibility nodes (clamped to configured max).
    pub max_nodes: Option<usize>,
    /// Optional cap on emitted accessibility-tree UTF-8 bytes (clamped to configured max).
    pub max_bytes: Option<usize>,
}

/// Arguments for `computer_screenshot`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ScreenshotArgs {
    /// Target session ID (optional when exactly one session is open).
    pub session_id: Option<String>,
    /// Optional inline encoding override (`png`, `webp`, or `jpeg`).
    pub format: Option<ImageEncoding>,
    /// Optional override for drawing the cursor marker at the last pointer position.
    pub draw_cursor: Option<bool>,
}

/// Arguments for `computer_zoom` (full-resolution crop on the `0..=1000` grid).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ZoomArgs {
    /// Target session ID (optional when exactly one session is open).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Left edge in normalized `0..=1000` full-screen coordinates.
    pub x1: f64,
    /// Top edge in normalized `0..=1000` full-screen coordinates.
    pub y1: f64,
    /// Right edge in normalized `0..=1000` full-screen coordinates (`> x1`).
    pub x2: f64,
    /// Bottom edge in normalized `0..=1000` full-screen coordinates (`> y1`).
    pub y2: f64,
    /// Capture a fresh frame before cropping (defaults to reusing the latest
    /// full-resolution frame when present, or capturing if none exists).
    #[serde(default)]
    pub refresh: bool,
    /// Optional inline encoding override (`png`, `webp`, or `jpeg`).
    #[serde(default)]
    pub format: Option<ImageEncoding>,
    /// Optional override for drawing the cursor marker when inside the crop.
    #[serde(default)]
    pub draw_cursor: Option<bool>,
}

/// Input action kinds for `computer_act`:
/// `click`, `double_click`, `triple_click`, `right_click`, `move`, `drag`,
/// `scroll`, `type`, `key`, `wait`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActKind {
    Click,
    DoubleClick,
    TripleClick,
    RightClick,
    Move,
    Drag,
    Scroll,
    Type,
    Key,
    Wait,
}

impl ActKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::DoubleClick => "double_click",
            Self::TripleClick => "triple_click",
            Self::RightClick => "right_click",
            Self::Move => "move",
            Self::Drag => "drag",
            Self::Scroll => "scroll",
            Self::Type => "type",
            Self::Key => "key",
            Self::Wait => "wait",
        }
    }
}

/// Arguments for `computer_act`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActArgs {
    /// Action to perform (`click`, `double_click`, `triple_click`, `right_click`,
    /// `move`, `drag`, `scroll`, `type`, `key`, `wait`).
    pub action: ActKind,
    /// Target session ID (optional when exactly one session is open).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Optional `@eN` accessibility reference from the latest `computer_snapshot`.
    #[serde(default, rename = "ref")]
    pub target_ref: Option<String>,
    /// Normalized X coordinate (`0..=1000`) in `coord_space`.
    #[serde(default)]
    pub x: Option<f64>,
    /// Normalized Y coordinate (`0..=1000`) in `coord_space`.
    #[serde(default)]
    pub y: Option<f64>,
    /// Drag destination normalized X coordinate (`0..=1000`) in `coord_space`.
    #[serde(default)]
    pub to_x: Option<f64>,
    /// Drag destination normalized Y coordinate (`0..=1000`) in `coord_space`.
    #[serde(default)]
    pub to_y: Option<f64>,
    /// Optional drag destination `@eN` accessibility reference.
    #[serde(default)]
    pub to_ref: Option<String>,
    /// Coordinate space for `(x, y)` / `(to_x, to_y)` (`screen` default or `zoom`).
    #[serde(default)]
    pub coord_space: Option<CoordSpace>,
    /// Optional `zoom_id` returned by `computer_zoom` (implies `coord_space="zoom"`).
    #[serde(default)]
    pub zoom_id: Option<String>,
    /// Mouse button for `click`/`drag` (`left` default, `right`, `middle`).
    #[serde(default)]
    pub button: Option<MouseButton>,
    /// Number of intermediate pointer-move steps for `drag` (`1..=64`, default `8`).
    #[serde(default)]
    pub steps: Option<u32>,
    /// Horizontal scroll delta in logical pixels (positive scrolls right).
    #[serde(default)]
    pub delta_x: Option<f64>,
    /// Vertical scroll delta in logical pixels (positive scrolls down).
    #[serde(default)]
    pub delta_y: Option<f64>,
    /// Literal UTF-8 text to insert for `action="type"`.
    #[serde(default)]
    pub text: Option<String>,
    /// Clear the focused input (select-all + Backspace) before `action="type"`.
    #[serde(default)]
    pub clear_first: bool,
    /// Key name or `+`-joined chord for `action="key"` (e.g. `"Enter"`, `"Control+a"`).
    #[serde(default)]
    pub key: Option<String>,
    /// Modifier keys held during the action (`alt`, `control`, `meta`, `shift`).
    #[serde(default)]
    pub modifiers: Vec<KeyModifier>,
    /// Wait duration in milliseconds for `action="wait"` (`0..=30000`, default `500`).
    #[serde(default)]
    pub wait_ms: Option<u64>,
    /// Optional post-action settle budget override in milliseconds (`0..=5000`).
    #[serde(default)]
    pub settle_ms: Option<u64>,
    /// Attach an inline post-action screenshot (`Part::InlineData`) when `true`.
    #[serde(default)]
    pub screenshot: bool,
}

/// Navigation and tab operations for `computer_navigate`:
/// `goto`, `back`, `forward`, `reload`, `list_tabs`, `new_tab`, `switch_tab`, `close_tab`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NavigateAction {
    Goto,
    Back,
    Forward,
    Reload,
    ListTabs,
    NewTab,
    SwitchTab,
    CloseTab,
}

/// Arguments for `computer_navigate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NavigateArgs {
    /// Navigation action (`goto`, `back`, `forward`, `reload`, `list_tabs`,
    /// `new_tab`, `switch_tab`, `close_tab`).
    pub action: NavigateAction,
    /// Target session ID (optional when exactly one session is open).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Destination `http://` or `https://` URL (required for `goto`, optional for `new_tab`).
    #[serde(default)]
    pub url: Option<String>,
    /// Target tab ID (required for `switch_tab`, optional for `close_tab`).
    #[serde(default)]
    pub tab_id: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// `context/compact` request payload matching `impromptu_turn`'s
/// `maybe_escalate_compact` wire contract.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CompactParams {
    #[schemars(with = "Vec<Value>")]
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tokens_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
}

/// `context/compact` response payload. Always returns `patch: Some(...)` so an
/// unchanged message list is treated as a clean no-op rather than clearing
/// `messages` in `impromptu_turn`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CompactResult {
    #[schemars(with = "Vec<Value>")]
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<StatePatch>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub retry: bool,
}

/// Empty request payload for `computer/sessions`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SessionsListParams {}

/// Control action for `computer/control` (`pause`, `takeover`, `resume`, `close`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    Pause,
    Takeover,
    Resume,
    Close,
}

/// Request payload for `computer/control`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionControlParams {
    pub session_id: String,
    pub action: ControlAction,
    #[serde(default)]
    pub reason: Option<String>,
    /// Caller principal supplied by a trusted host relay (e.g. `"human:owner"`).
    #[serde(default)]
    pub actor: Option<String>,
}

/// Blocking callbacks declared by `computer_policy` (matching `plugin.toml`).
pub fn policy_callbacks() -> Vec<CallbackDecl> {
    vec![
        CallbackDecl {
            pattern: EVENT_TOOL_CALL.to_string(),
            mode: CallbackMode::Blocking,
            priority: -50,
            on_timeout: OnTimeout::FailClosed,
            state: StateView::None,
            ..CallbackDecl::default()
        },
        CallbackDecl {
            pattern: EVENT_TOOL_DONE.to_string(),
            mode: CallbackMode::Blocking,
            priority: -50,
            on_timeout: OnTimeout::FailClosed,
            state: StateView::None,
            ..CallbackDecl::default()
        },
        CallbackDecl {
            pattern: EVENT_STEP_START.to_string(),
            mode: CallbackMode::Blocking,
            priority: -10,
            on_timeout: OnTimeout::FailClosed,
            state: StateView::Meta,
            include_state: false,
            ..CallbackDecl::default()
        },
    ]
}

/// Recursively checks whether a JSON Schema contains any OpenAPI 3.0 / Gemini
/// incompatible `const` or `oneOf` schema keyword (ignoring property-name keys
/// inside `properties` maps).
pub fn find_forbidden_schema_keywords(schema: &Value) -> Vec<String> {
    let mut hits = Vec::new();
    walk_schema(schema, "$", &mut hits);
    hits
}

fn walk_schema(val: &Value, path: &str, hits: &mut Vec<String>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if k == "const" || k == "oneOf" {
                    hits.push(format!("{path}.{k}"));
                }
                if k == "properties" || k == "$defs" || k == "definitions" {
                    if let Some(sub) = v.as_object() {
                        for (pk, pv) in sub {
                            walk_schema(pv, &format!("{path}.{k}.{pk}"), hits);
                        }
                    }
                } else {
                    walk_schema(v, &format!("{path}.{k}"), hits);
                }
            }
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                walk_schema(item, &format!("{path}[{i}]"), hits);
            }
        }
        _ => {}
    }
}

/// Rewrites `const` -> single-element `enum` and `oneOf` -> `anyOf` recursively.
pub fn sanitize_gemini_schema(val: &mut Value) {
    match val {
        Value::Object(map) => {
            let mut next = Map::with_capacity(map.len());
            for (k, mut v) in std::mem::take(map) {
                if k == "properties" || k == "$defs" || k == "definitions" {
                    if let Some(sub) = v.as_object_mut() {
                        for pv in sub.values_mut() {
                            sanitize_gemini_schema(pv);
                        }
                    }
                    next.insert(k, v);
                } else if k == "const" {
                    next.insert("enum".to_string(), Value::Array(vec![v]));
                } else if k == "oneOf" {
                    sanitize_gemini_schema(&mut v);
                    next.insert("anyOf".to_string(), v);
                } else {
                    sanitize_gemini_schema(&mut v);
                    next.insert(k, v);
                }
            }
            *map = next;
        }
        Value::Array(arr) => {
            for item in arr {
                sanitize_gemini_schema(item);
            }
        }
        _ => {}
    }
}

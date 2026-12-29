//! Canonical tool parameter schemas, RPC method constants, `context/compact`
//! wire DTOs, and OpenAPI 3.0 / Gemini-safe JSON Schema helpers for
//! `packages/computer` (`impromptu-computer`).
//!
//! All enums avoid per-variant doc comments so `schemars` v1 emits plain
//! `{"type": "string", "enum": [...]}` instead of `oneOf` + `const`, and every
//! exported tool schema is additionally validated/normalized by
//! [`sanitize_gemini_schema`] to guarantee zero `const` or `oneOf` keywords.

use crate::backend::{BackendKind, KeyModifier, MouseButton};
use crate::coords::CoordSpace;
use crate::imaging::ImageEncoding;
use impromptu_core::agent::Message;
use impromptu_core::plugin::{
    CallbackDecl, CallbackMode, OnTimeout, StateView, CORE_PLUGIN_RPC_VERSION,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const COMPUTER_BIN_NAME: &str = "impromptu-computer";

pub const TOOL_COMPUTER_SESSION: &str = "computer_session";
pub const TOOL_COMPUTER_SNAPSHOT: &str = "computer_snapshot";
pub const TOOL_COMPUTER_SCREENSHOT: &str = "computer_screenshot";
pub const TOOL_COMPUTER_ZOOM: &str = "computer_zoom";
pub const TOOL_COMPUTER_ACT: &str = "computer_act";
pub const TOOL_COMPUTER_NAVIGATE: &str = "computer_navigate";
pub const TOOL_COMPUTER_HOST_OPEN: &str = "computer_host_open";

/// Six canonical tools owned by the `computer` capability group.
pub const COMPUTER_TOOL_NAMES: &[&str] = &[
    TOOL_COMPUTER_SESSION,
    TOOL_COMPUTER_SNAPSHOT,
    TOOL_COMPUTER_SCREENSHOT,
    TOOL_COMPUTER_ZOOM,
    TOOL_COMPUTER_ACT,
    TOOL_COMPUTER_NAVIGATE,
];

/// All tools declared in `packages/computer/plugin.toml` (`computer` +
/// separately gated `computer_host`).
pub const ALL_TOOL_NAMES: &[&str] = &[
    TOOL_COMPUTER_SESSION,
    TOOL_COMPUTER_SNAPSHOT,
    TOOL_COMPUTER_SCREENSHOT,
    TOOL_COMPUTER_ZOOM,
    TOOL_COMPUTER_ACT,
    TOOL_COMPUTER_NAVIGATE,
    TOOL_COMPUTER_HOST_OPEN,
];

pub const EVENT_TOOL_CALL: &str = "tool.call";
pub const EVENT_TOOL_DONE: &str = "tool.done";
pub const EVENT_STEP_START: &str = "step.start";

/// Escalation RPC invoked by `impromptu_turn` when a blocking `step.start`
/// callback (`state = "meta"`) replies with `compact: true`.
pub const METHOD_CONTEXT_COMPACT: &str = "context/compact";

/// Control-plane RPCs exposed for Workbench live watch/takeover UI,
/// declarative `[setup]` readiness probing, emergency host stop/revoke, and
/// deterministic session inspection (no domain coupling in `ui/`).
pub const METHOD_COMPUTER_SESSIONS: &str = "computer/sessions";
pub const METHOD_COMPUTER_CONTROL: &str = "computer/control";
pub const METHOD_COMPUTER_FRAME: &str = "computer/frame";
pub const METHOD_COMPUTER_A11Y: &str = "computer/a11y";
pub const METHOD_COMPUTER_TAKEOVER_INPUT: &str = "computer/takeover_input";
pub const METHOD_COMPUTER_SETUP_PROBE: &str = "computer/setup_probe";
pub const METHOD_COMPUTER_HOST_STOP: &str = "computer/host_stop";

/// Structured prefix emitted on unapproved-domain refusals so callers can
/// escalate via `request_tool_access(action="net")`.
pub const NETWORK_BLOCKED_PREFIX: &str = "[computer_policy:network_blocked]";
/// Structured prefix emitted on non-escalatable SSRF / scheme / policy refusals.
pub const POLICY_BLOCKED_PREFIX: &str = "[computer_policy:blocked]";
/// Error code prefix when a requested backend, driver, or OS runtime is absent.
pub const ERR_BACKEND_UNAVAILABLE: &str = "E_BACKEND_UNAVAILABLE";
/// Error code when macOS TCC or Linux host display access is not granted.
pub const ERR_OS_PERMISSION_DENIED: &str = "E_OS_PERMISSION_DENIED";
/// Error code when frontmost app/window, bounds, or Secure Event Input violates scope.
pub const ERR_SCOPE_MISMATCH: &str = "E_SCOPE_MISMATCH";
/// Error code when a `proc://` or `inproc://` subagent invokes `computer_host`.
pub const ERR_SUBAGENT_FORBIDDEN: &str = "E_SUBAGENT_FORBIDDEN";
/// Error code when an action requires explicit single-use human approval.
pub const ERR_APPROVAL_REQUIRED: &str = "E_APPROVAL_REQUIRED";
/// Error code when physical human input, `Mod+Period`, or emergency stop yields a host session.
pub const ERR_HUMAN_TAKEOVER: &str = "E_HUMAN_TAKEOVER";
/// Error code when an agent invokes a session paused by human takeover/yield.
pub const ERR_PAUSED_TAKEOVER: &str = "E_PAUSED_TAKEOVER";
/// Error code when a non-human caller attempts a human-only state transition.
pub const ERR_HUMAN_ONLY: &str = "E_HUMAN_ONLY";
/// Error code when a zoom crop's geometry no longer matches live display/window bounds.
pub const ERR_STALE_FRAME: &str = "E_STALE_FRAME";
/// Error code when `computer_policy` is disabled.
pub const ERR_POLICY_DISABLED: &str = "E_POLICY_DISABLED";

/// Own-namespace `plugin_state` key stamped by untrusted observations so
/// `step.start` and `context/compact` re-assert monotonic taint even if a
/// `tool.done` callback is skipped or aborted.
pub const STATE_KEY_TAINT_PENDING: &str = "computer.taint_pending";

/// Session lifecycle operations for `computer_session`:
/// `open`, `close`, `list`, `status`, `pause`, `takeover`, `resume`,
/// `list_windows`, `focus_window`.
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
    ListWindows,
    FocusWindow,
}

/// Display driver for `backend = "desktop"`:
/// `x11` (managed `Xvfb` or attached X11), `wayland` (managed headless Wayland
/// compositor or attached Wayland socket), or `container` (attach to a
/// pre-isolated container/VM display endpoint).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DesktopDriver {
    #[default]
    X11,
    Wayland,
    Container,
}

impl DesktopDriver {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X11 => "x11",
            Self::Wayland => "wayland",
            Self::Container => "container",
        }
    }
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

/// Native display driver for `computer_host` (`backend = "host"`):
/// `macos`, `x11`, or `wayland`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostDriver {
    Macos,
    X11,
    Wayland,
}

impl HostDriver {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Macos => "macos",
            Self::X11 => "x11",
            Self::Wayland => "wayland",
        }
    }
}

/// Capture and input scope for a `computer_host` session:
/// `window` (default, pinned to one focused window), `display` (one monitor),
/// or `all_displays` (one selected monitor per capture across all displays).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HostScope {
    #[default]
    Window,
    Display,
    AllDisplays,
}

impl HostScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Display => "display",
            Self::AllDisplays => "all_displays",
        }
    }
}

/// Current lifecycle/fencing state of a computer-use session:
/// `active`, `paused`, `paused_by_user`, `takeover`, or `closed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Active,
    Paused,
    PausedByUser,
    Takeover,
    Closed,
}

impl SessionState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::PausedByUser => "paused_by_user",
            Self::Takeover => "takeover",
            Self::Closed => "closed",
        }
    }
}

/// Arguments for the `DoorClass::OneWay` `computer_host_open` tool owned by the
/// default-off `computer_host` capability group.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HostOpenArgs {
    /// Requested host scope (`window` default, `display`, or `all_displays`).
    pub scope: Option<HostScope>,
    /// Optional native host driver override (`macos`, `x11`, or `wayland`).
    pub driver: Option<HostDriver>,
    /// Allowed bundle IDs / desktop app classes (must be a subset of
    /// `plugins.computer_host.allow_apps`; empty uses the configured list).
    pub allowed_apps: Vec<String>,
    /// Optional target display ID (defaults to primary or the focused window's display).
    pub display_id: Option<String>,
    /// Optional target window ID to pin under `scope="window"`.
    pub window_id: Option<String>,
    /// Single-use human-resolved Store `decision_request` node ID matching the
    /// `E_APPROVAL_REQUIRED` challenge (required for non-human callers).
    pub approval_id: Option<String>,
    /// Optional short human-readable justification shown on the approval prompt.
    pub reason: Option<String>,
}

/// Model-emitted safety decision metadata (`specs/computer-use.md` §§5.2, 6.2).
/// Whenever `decision == "require_confirmation"`, `computer_policy` fails closed
/// behind an explicit single-use human Store `decision_request` approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SafetyDecision {
    /// Decision token (e.g. `"require_confirmation"` or `"regular"`).
    pub decision: String,
    /// Optional model-provided explanation shown inside the canonical approval prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
}

impl SafetyDecision {
    pub fn requires_confirmation(&self) -> bool {
        self.decision
            .trim()
            .eq_ignore_ascii_case("require_confirmation")
    }

    pub fn is_regular(&self) -> bool {
        self.decision.trim().eq_ignore_ascii_case("regular")
    }
}

/// Compact agent-only action receipt recorded for the Workbench watch log.
/// Human takeover inputs are NEVER recorded here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ActionLogEntry {
    pub seq: u64,
    pub ts_ms: i64,
    pub kind: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_norm: Option<crate::coords::NormPoint>,
    pub ok: bool,
}

/// Arguments for `computer_session`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionArgs {
    /// Lifecycle or window action (`open`, `close`, `list`, `status`, `pause`,
    /// `takeover`, `resume`, `list_windows`, `focus_window`).
    pub action: SessionAction,
    /// Target session ID (required when more than one session is open; defaults
    /// to the sole open session).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Backend kind for `open` (`browser` default, `desktop` on Linux, `host` reserved).
    #[serde(default)]
    pub backend: Option<BackendKind>,
    /// Session mode for `open` (`isolated` default, `persistent` for browser, or `attach`).
    #[serde(default)]
    pub mode: Option<SessionMode>,
    /// Desktop display driver for `backend="desktop"` (`x11`, `wayland`, or `container`).
    #[serde(default)]
    pub driver: Option<DesktopDriver>,
    /// Named confined profile slug (`[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}`) for `mode="persistent"`.
    #[serde(default)]
    pub profile: Option<String>,
    /// External CDP `ws://` or `http://` endpoint for browser `mode="attach"` (requires `allow_attach`).
    #[serde(default)]
    pub cdp_url: Option<String>,
    /// Pre-isolated container/VM display endpoint for desktop `mode="attach"`
    /// (`x11+unix:///abs/path`, `wayland+unix:///abs/path`, or `x11://host:port`; requires `allow_attach`).
    #[serde(default)]
    pub container_endpoint: Option<String>,
    /// Optional explicit confined `Xauthority` file path for attached X11 desktop endpoints
    /// (never falls back to ambient `XAUTHORITY` or `~/.Xauthority`).
    #[serde(default)]
    pub xauthority_path: Option<String>,
    /// Optional initial GUI application argv to spawn inside a managed isolated
    /// `desktop` session (direct argv, no shell wrappers; gated by `allow_desktop_apps`).
    #[serde(default)]
    pub app_cmd: Vec<String>,
    /// Target window ID for `action="focus_window"` (from `action="list_windows"`).
    #[serde(default)]
    pub window_id: Option<String>,
    /// Optional initial URL to navigate to immediately after browser `open`.
    #[serde(default)]
    pub url: Option<String>,
    /// Optional viewport width override in CSS/logical pixels (`320..=4096`).
    #[serde(default)]
    pub viewport_width: Option<u32>,
    /// Optional viewport height override in CSS/logical pixels (`240..=4096`).
    #[serde(default)]
    pub viewport_height: Option<u32>,
    /// Optional `deviceScaleFactor` override (`0.5..=4.0`, e.g. `1`, `1.5`, or `2`).
    #[serde(default)]
    pub device_scale_factor: Option<f64>,
    /// Optional short reason recorded on `pause` or `takeover` (e.g. `"SSO login"`).
    #[serde(default)]
    pub reason: Option<String>,
    /// Optional model-native function name preserved by the Gemini `computer_use` wire adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _native_fn: Option<String>,
    /// Optional model-emitted `safety_decision` gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_decision: Option<SafetyDecision>,
    /// Single-use human-resolved Store `decision_request` node ID matching an `E_APPROVAL_REQUIRED` challenge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
}

impl SessionArgs {
    /// Constructs a blank [`SessionArgs`] for `action`.
    pub fn default_for(action: SessionAction) -> Self {
        Self {
            action,
            session_id: None,
            backend: None,
            mode: None,
            driver: None,
            profile: None,
            cdp_url: None,
            container_endpoint: None,
            xauthority_path: None,
            app_cmd: Vec::new(),
            window_id: None,
            url: None,
            viewport_width: None,
            viewport_height: None,
            device_scale_factor: None,
            reason: None,
            _native_fn: None,
            safety_decision: None,
            approval_id: None,
        }
    }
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
    /// Optional target display ID for `host` sessions (switches active display
    /// under `scope="all_displays"`; each capture targets one display).
    pub display_id: Option<String>,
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
    /// Press `Enter` immediately after inserting text for `action="type"`.
    #[serde(default)]
    pub press_enter: bool,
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
    /// Optional model-native function name preserved by the Gemini `computer_use` wire adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _native_fn: Option<String>,
    /// Optional model-emitted `safety_decision` gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_decision: Option<SafetyDecision>,
    /// Single-use human-resolved Store `decision_request` node ID matching an `E_APPROVAL_REQUIRED` challenge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
}

impl ActArgs {
    /// Constructs a blank [`ActArgs`] for `action`.
    pub fn default_for(action: ActKind) -> Self {
        Self {
            action,
            session_id: None,
            target_ref: None,
            x: None,
            y: None,
            to_x: None,
            to_y: None,
            to_ref: None,
            coord_space: None,
            zoom_id: None,
            button: None,
            steps: None,
            delta_x: None,
            delta_y: None,
            text: None,
            clear_first: false,
            press_enter: false,
            key: None,
            modifiers: Vec::new(),
            wait_ms: None,
            settle_ms: None,
            screenshot: false,
            _native_fn: None,
            safety_decision: None,
            approval_id: None,
        }
    }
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
    /// Optional model-native function name preserved by the Gemini `computer_use` wire adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _native_fn: Option<String>,
    /// Optional model-emitted `safety_decision` gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_decision: Option<SafetyDecision>,
    /// Single-use human-resolved Store `decision_request` node ID matching an `E_APPROVAL_REQUIRED` challenge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
}

impl NavigateArgs {
    /// Constructs a blank [`NavigateArgs`] for `action`.
    pub fn default_for(action: NavigateAction) -> Self {
        Self {
            action,
            session_id: None,
            url: None,
            tab_id: None,
            _native_fn: None,
            safety_decision: None,
            approval_id: None,
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Wire-compatible turn state patch emitted in `event/handle` and `context/compact`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StatePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub append_system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepend_system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny_tools: Option<Vec<String>>,
    /// Sets turn taint monotonically (`Some(true)` clamps to `Read`; `Some(false)` cannot untaint).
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

/// Control action for `computer/control` (`pause`, `takeover`, `resume`, `close`, `revoke`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    Pause,
    Takeover,
    Resume,
    Close,
    Revoke,
}

/// Request payload for `computer/host_stop` (emergency stop or revoke of one or
/// all active `computer_host` sessions, releasing all held synthetic inputs).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct HostStopParams {
    /// Optional single host session ID (omitted stops/revokes all host sessions).
    pub session_id: Option<String>,
    /// When `true`, permanently revokes/closes targeted host sessions and clears
    /// pending approval challenges; when `false`, transitions to `paused_by_user`.
    pub revoke: bool,
    pub reason: Option<String>,
    pub actor: Option<String>,
}

/// Response payload for `computer/host_stop`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostStopResult {
    pub stopped: Vec<String>,
    pub revoked: bool,
    pub pending_approvals_cleared: bool,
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

/// Request payload for `computer/frame` (ephemeral human-only watch capture;
/// never advances model `frame_count` or touches disk).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LiveFrameParams {
    pub session_id: String,
    /// Optional image encoding (`png` or `webp`; `jpeg` falls back to `png`; defaults to `png`).
    pub format: Option<ImageEncoding>,
    /// Optional max width override (`160..=4096`).
    pub max_width: Option<u32>,
    /// Optional max height override (`120..=4096`).
    pub max_height: Option<u32>,
    /// Authenticated human principal supplied by the trusted UI relay.
    pub actor: Option<String>,
}

/// Response payload for `computer/frame`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LiveFrameResult {
    pub session_id: String,
    pub frame_seq: u64,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub state: SessionState,
    pub backend: BackendKind,
    pub tainted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor_norm: Option<crate::coords::NormPoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<crate::backend::TargetInfo>,
    pub data_base64: String,
}

/// Request payload for `computer/a11y` (bounded `@eN` tree + compact action log
/// for the Workbench inspector drawer).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LiveA11yParams {
    pub session_id: String,
    pub interactive_only: bool,
    pub max_nodes: Option<usize>,
    pub actor: Option<String>,
}

/// Response payload for `computer/a11y`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LiveA11yResult {
    pub session_id: String,
    pub available: bool,
    pub node_count: usize,
    pub truncated: bool,
    pub tree_text: String,
    pub action_log: Vec<ActionLogEntry>,
}

/// Interactive human takeover input kind (`browser` and `desktop` only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TakeoverInputKind {
    PointerMove,
    PointerDown,
    PointerUp,
    Click,
    DoubleClick,
    Scroll,
    KeyDown,
    KeyUp,
    Key,
    Type,
}

/// Request payload for `computer/takeover_input`. `Debug` redacts `key` and `text`
/// so human takeover keystrokes or passwords can never leak into logs or traces.
#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TakeoverInputParams {
    pub session_id: String,
    pub kind: TakeoverInputKind,
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    #[serde(default)]
    pub button: Option<MouseButton>,
    #[serde(default)]
    pub delta_x: Option<f64>,
    #[serde(default)]
    pub delta_y: Option<f64>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub modifiers: Vec<KeyModifier>,
    /// Verified `human:*` principal supplied by the trusted UI relay.
    #[serde(default)]
    pub actor: Option<String>,
}

impl TakeoverInputParams {
    /// Zeroizes and clears any keystroke or typed text in place.
    pub fn scrub_secrets(&mut self) {
        use zeroize::Zeroize;
        if let Some(ref mut k) = self.key {
            k.zeroize();
        }
        if let Some(ref mut t) = self.text {
            t.zeroize();
        }
        self.key = None;
        self.text = None;
    }
}

impl Drop for TakeoverInputParams {
    fn drop(&mut self) {
        self.scrub_secrets();
    }
}

impl std::fmt::Debug for TakeoverInputParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TakeoverInputParams")
            .field("session_id", &self.session_id)
            .field("kind", &self.kind)
            .field("x", &self.x)
            .field("y", &self.y)
            .field("button", &self.button)
            .field("delta_x", &self.delta_x)
            .field("delta_y", &self.delta_y)
            .field("key", &self.key.as_ref().map(|_| "[REDACTED]"))
            .field("text", &self.text.as_ref().map(|_| "[REDACTED]"))
            .field("modifiers", &self.modifiers.len())
            .field("actor", &self.actor)
            .finish()
    }
}

/// Response payload for `computer/takeover_input`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TakeoverInputResult {
    pub ok: bool,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor_norm: Option<crate::coords::NormPoint>,
}

/// Empty request payload for `computer/setup_probe`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SetupProbeParams {}

/// Readiness report for the CDP `browser` backend.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BrowserProbeStatus {
    pub available: bool,
    pub binary: Option<String>,
}

/// Readiness report for the isolated Linux virtual `desktop` backend.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DesktopProbeStatus {
    pub supported: bool,
    pub available: bool,
    pub driver: Option<DesktopDriver>,
    pub x11_available: bool,
    pub wayland_available: bool,
    pub xvfb: Option<String>,
    pub wayland_compositor: Option<String>,
    pub grim: Option<String>,
    pub wtype: Option<String>,
    pub atspi_available: bool,
    pub network_namespace_available: bool,
    pub namespace_backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

/// Readiness report for the separate default-off `computer_host` backend.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostProbeStatus {
    pub enabled: bool,
    pub supported: bool,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver: Option<HostDriver>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_recording: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accessibility: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_input_tap: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub atspi_available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portal_screencast: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portal_remote_desktop: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portal_global_shortcuts: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_permissions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

/// Non-interactive readiness payload returned by `computer/setup_probe`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupProbeResult {
    pub ready: bool,
    pub attach_enabled: bool,
    pub browser: BrowserProbeStatus,
    pub desktop: DesktopProbeStatus,
    pub host: HostProbeStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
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

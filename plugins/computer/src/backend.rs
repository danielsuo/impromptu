//! Backend-agnostic `DisplayBackend`, optional `AccessibilityBackend`, and
//! optional `NavigationBackend` traits shared across `browser` (CDP), isolated
//! Linux `desktop`, and opt-in `host` drivers.
//!
//! Also provides [`HeldInputTracker`] so pointer buttons and keyboard modifiers
//! pressed during a drag or key chord are always released in reverse order on
//! error, timeout, cancellation, pause/takeover, or session close.

use crate::config::ComputerHostConfig;
use crate::contract::HostScope;
use crate::coords::{DisplayGeometry, LogicalPoint, NormPoint, NormRect};
use crate::host::contention::YieldEvent;
use crate::host::coords::HostDisplayInfo;
use async_trait::async_trait;
use image::RgbaImage;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Supported computer-use backend kinds (`browser` in CU-2; `desktop` and `host`
/// plug into the same traits in follow-up slices).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    #[default]
    Browser,
    Desktop,
    Host,
}

impl BackendKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Desktop => "desktop",
            Self::Host => "host",
        }
    }
}

/// Mouse button used by pointer actions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

impl MouseButton {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
        }
    }
}

/// Keyboard modifier held during clicks, drags, scrolls, or key chords.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum KeyModifier {
    Alt,
    Control,
    Meta,
    Shift,
}

impl KeyModifier {
    /// Parses common modifier aliases (`ctrl`, `control`, `cmd`, `meta`,
    /// `super`, `alt`, `option`, `shift`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "alt" | "option" | "opt" => Some(Self::Alt),
            "ctrl" | "control" => Some(Self::Control),
            "meta" | "cmd" | "command" | "super" | "win" => Some(Self::Meta),
            "shift" => Some(Self::Shift),
            _ => None,
        }
    }

    pub const fn key_name(self) -> &'static str {
        match self {
            Self::Alt => "Alt",
            Self::Control => "Control",
            Self::Meta => "Meta",
            Self::Shift => "Shift",
        }
    }
}

/// Capabilities reported by a live [`DisplayBackend`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BackendCapabilities {
    pub accessibility: bool,
    pub navigation: bool,
    pub tabs: bool,
    pub windows: bool,
    pub attached: bool,
    pub managed_process: bool,
}

/// Sensitivity classification for an element targeted by an action (used by
/// `computer_policy` to gate password/credential fields and file uploads).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TargetSensitivity {
    #[default]
    Normal,
    Credential,
    FileUpload,
    Download,
}

impl TargetSensitivity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Credential => "credential",
            Self::FileUpload => "file_upload",
            Self::Download => "download",
        }
    }
}

/// Metadata describing the currently focused/active target (URL, title, or
/// window/app label) and whether observing it exposes untrusted external data.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TargetInfo {
    /// Scrubbed URL (browser) or display/window identifier (desktop/host).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Sanitized title (never contains raw credentials or control bytes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Active tab or window identifier, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    /// Active application identifier (reserved for `desktop` / `host` scoping).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// `true` when the target holds external/untrusted content (everything
    /// except a freshly opened empty `about:blank` page in an isolated browser).
    pub untrusted: bool,
}

/// Full-resolution decoded frame returned by [`DisplayBackend::capture`].
#[derive(Debug, Clone)]
pub struct RawCapture {
    pub image: RgbaImage,
    pub geometry: DisplayGeometry,
    pub target: TargetInfo,
}

/// Resolved input target from an `@eN` accessibility reference.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedRef {
    pub ref_id: String,
    pub role: String,
    pub center: LogicalPoint,
    pub bounds_norm: Option<NormRect>,
    pub sensitivity: TargetSensitivity,
}

/// Compact accessibility node summary emitted inside [`A11ySnapshot`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct A11yNodeSummary {
    pub ref_id: String,
    pub role: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    pub sensitivity: TargetSensitivity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub center_norm: Option<NormPoint>,
}

/// Bounded accessibility snapshot produced by [`AccessibilityBackend::snapshot`].
#[derive(Debug, Clone, PartialEq)]
pub struct A11ySnapshot {
    pub target: TargetInfo,
    pub geometry: DisplayGeometry,
    /// Compact human/model-readable tree lines (unframed; the session/tool layer
    /// always wraps this in CSPRNG-nonced `<untrusted_computer>` delimiters).
    pub tree_text: String,
    pub node_count: usize,
    pub ref_count: usize,
    pub truncated: bool,
}

/// Parameters bounding an accessibility snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotOptions {
    pub max_nodes: usize,
    pub max_bytes: usize,
    pub interactive_only: bool,
}

/// Summary of a browser tab (or navigable document surface).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TabInfo {
    pub tab_id: String,
    pub url: String,
    pub title: String,
    pub active: bool,
}

/// Result of a navigation or tab operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NavigationOutcome {
    pub target: TargetInfo,
    pub tabs: Vec<TabInfo>,
}

/// Summary of a top-level mapped desktop window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WindowInfo {
    pub window_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub focused: bool,
}

/// Low-level pointer/keyboard input and capture contract implemented by every
/// computer-use backend (`browser`, `desktop`, `host`).
#[async_trait]
pub trait DisplayBackend: Send + Sync {
    fn kind(&self) -> BackendKind;
    fn capabilities(&self) -> BackendCapabilities;

    /// Returns the managed child process group leader PID, if this backend owns
    /// a spawned process (`None` for attached sessions).
    fn managed_pid(&self) -> Option<u32> {
        None
    }

    /// Returns the current display/viewport geometry.
    async fn geometry(&self) -> Result<DisplayGeometry, String>;

    /// Returns metadata about the active page/window/display.
    async fn target_info(&self) -> Result<TargetInfo, String>;

    /// Captures a full-resolution frame at native physical pixel density.
    async fn capture(&self, cancel: &CancellationToken) -> Result<RawCapture, String>;

    /// Moves the pointer to `point` in logical coordinates.
    async fn pointer_move(
        &self,
        point: LogicalPoint,
        held_buttons: &[MouseButton],
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String>;

    /// Presses `button` at `point` with the given click count (`1`, `2`, `3`).
    async fn pointer_down(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        click_count: u32,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String>;

    /// Releases `button` at `point`.
    async fn pointer_up(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        click_count: u32,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String>;

    /// Scrolls at `point` by `(delta_x, delta_y)` in logical pixels.
    async fn scroll(
        &self,
        point: LogicalPoint,
        delta_x: f64,
        delta_y: f64,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String>;

    /// Presses a single modifier or named key down.
    async fn key_down(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String>;

    /// Releases a single modifier or named key.
    async fn key_up(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String>;

    /// Inserts literal UTF-8 text into the currently focused control.
    async fn insert_text(&self, text: &str, cancel: &CancellationToken) -> Result<(), String>;

    /// Waits briefly for post-action UI/DOM/frame stability up to `budget`.
    async fn wait_settle(&self, budget: Duration, cancel: &CancellationToken) -> Result<(), String>;

    /// Updates download permission dynamically after a hot `config/reload`.
    async fn set_downloads_allowed(&self, _allowed: bool) -> Result<(), String> {
        Ok(())
    }

    /// Releases any backend-internal transient input state (e.g. a key or wheel
    /// button left pressed if `insert_text` or `scroll` was dropped mid-flight).
    async fn release_transient_inputs(&self) {}

    /// Optional accessibility extension (`@eN` snapshots + target sensitivity).
    fn accessibility(&self) -> Option<&dyn AccessibilityBackend> {
        None
    }

    /// Optional browser navigation/tab extension.
    fn navigation(&self) -> Option<&dyn NavigationBackend> {
        None
    }

    /// Primary modifier used for `clear_first` select-all (`Control` on
    /// Linux/browser, `Meta` on native macOS host sessions).
    fn select_all_modifier(&self) -> KeyModifier {
        KeyModifier::Control
    }

    /// Optional desktop window listing and focus extension.
    fn windows(&self) -> Option<&dyn WindowBackend> {
        None
    }

    /// Optional native host-desktop scoping, contention, and emergency-stop facet.
    fn host_control(&self) -> Option<&dyn HostControl> {
        None
    }

    /// Tears down the session: managed backends kill/reap their full PGID and
    /// remove ephemeral temp dirs; attached backends detach cleanly without
    /// terminating the external process.
    async fn close(&self) -> Result<(), String>;
}

/// Optional accessibility-tree and element-sensitivity contract (CDP AXTree,
/// AT-SPI on Linux, `AXUIElement` on macOS).
#[async_trait]
pub trait AccessibilityBackend: Send + Sync {
    async fn snapshot(
        &self,
        opts: SnapshotOptions,
        cancel: &CancellationToken,
    ) -> Result<A11ySnapshot, String>;

    async fn resolve_ref(
        &self,
        ref_id: &str,
        cancel: &CancellationToken,
    ) -> Result<ResolvedRef, String>;

    /// Inspects the element at `point` (or the currently focused element when
    /// `point` is `None`) to classify credential/file-upload/download targets.
    async fn inspect_sensitivity(
        &self,
        point: Option<LogicalPoint>,
        cancel: &CancellationToken,
    ) -> Result<TargetSensitivity, String>;
}

/// Optional browser navigation and tab-management contract.
#[async_trait]
pub trait NavigationBackend: Send + Sync {
    async fn navigate_url(
        &self,
        url: &str,
        cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String>;

    async fn go_back(&self, cancel: &CancellationToken) -> Result<NavigationOutcome, String>;
    async fn go_forward(&self, cancel: &CancellationToken) -> Result<NavigationOutcome, String>;
    async fn reload(&self, cancel: &CancellationToken) -> Result<NavigationOutcome, String>;
    async fn list_tabs(&self, cancel: &CancellationToken) -> Result<NavigationOutcome, String>;
    async fn new_tab(
        &self,
        url: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String>;
    async fn switch_tab(
        &self,
        tab_id: &str,
        cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String>;
    async fn close_tab(
        &self,
        tab_id: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String>;
}

/// Optional desktop window listing and focus contract (`desktop` / `host`).
#[async_trait]
pub trait WindowBackend: Send + Sync {
    async fn list_windows(&self, cancel: &CancellationToken) -> Result<Vec<WindowInfo>, String>;
    async fn focus_window(
        &self,
        window_id: &str,
        cancel: &CancellationToken,
    ) -> Result<TargetInfo, String>;
}

/// Optional host-desktop safety facet exposed by `computer_host` backends for
/// physical-input yield, multi-monitor selection, hot-reload scope narrowing,
/// and emergency stop/revoke.
#[async_trait]
pub trait HostControl: Send + Sync {
    fn contention_token(&self) -> CancellationToken;
    fn yielded(&self) -> Option<YieldEvent>;
    fn is_revoked(&self) -> bool;
    fn scope(&self) -> HostScope;
    fn allowed_apps(&self) -> Vec<String>;
    fn active_display_id(&self) -> Option<String>;
    fn displays(&self) -> Vec<HostDisplayInfo>;
    fn select_display(&self, display_id: &str) -> Result<HostDisplayInfo, String>;
    /// Narrows active host scope against hot-reloaded config, returning `true`
    /// when the effective scope policy changed (so cached frames are dropped).
    fn apply_host_config(&self, cfg: &ComputerHostConfig) -> Result<bool, String>;
    async fn verify_focus_for_observation(&self, cancel: &CancellationToken) -> Result<(), String>;
    async fn emergency_stop(&self, reason: &str, revoke: bool) -> YieldEvent;
    /// Validates the input tap and, when `allow_clear_yield` is `true` (human
    /// callers only), clears a non-terminal yield and re-seeds the pointer anchor.
    async fn rearm_after_resume(&self, allow_clear_yield: bool) -> Result<(), String>;
    async fn release_all_synthetic(&self);
}

/// Tracks currently pressed mouse buttons, modifiers, and non-modifier keys so
/// [`Self::release_all`] always unwinds them in reverse order (even after an
/// action error, timeout, or cancellation).
#[derive(Debug, Default, Clone)]
pub struct HeldInputTracker {
    buttons: Vec<MouseButton>,
    modifiers: Vec<KeyModifier>,
    keys: Vec<String>,
    last_point: Option<LogicalPoint>,
}

impl HeldInputTracker {
    pub fn set_point(&mut self, pt: LogicalPoint) {
        self.last_point = Some(pt);
    }

    pub fn last_point(&self) -> LogicalPoint {
        self.last_point.unwrap_or(LogicalPoint { x: 0.0, y: 0.0 })
    }

    pub fn buttons(&self) -> &[MouseButton] {
        &self.buttons
    }

    pub fn modifiers(&self) -> &[KeyModifier] {
        &self.modifiers
    }

    pub fn keys(&self) -> &[String] {
        &self.keys
    }

    pub fn is_empty(&self) -> bool {
        self.buttons.is_empty() && self.modifiers.is_empty() && self.keys.is_empty()
    }

    pub fn record_button_down(&mut self, btn: MouseButton, pt: LogicalPoint) {
        self.last_point = Some(pt);
        if !self.buttons.contains(&btn) {
            self.buttons.push(btn);
        }
    }

    pub fn record_button_up(&mut self, btn: MouseButton) {
        self.buttons.retain(|b| *b != btn);
    }

    pub fn record_modifier_down(&mut self, m: KeyModifier) {
        if !self.modifiers.contains(&m) {
            self.modifiers.push(m);
        }
    }

    pub fn record_modifier_up(&mut self, m: KeyModifier) {
        self.modifiers.retain(|x| *x != m);
    }

    pub fn record_key_down(&mut self, key: &str) {
        if !self.keys.iter().any(|k| k == key) {
            self.keys.push(key.to_string());
        }
    }

    pub fn record_key_up(&mut self, key: &str) {
        self.keys.retain(|k| k != key);
    }

    /// Releases every tracked key, mouse button, and modifier in LIFO order
    /// using a fresh uncancelled token bounded by `per_step_timeout`.
    pub async fn release_all(
        &mut self,
        backend: &dyn DisplayBackend,
        per_step_timeout: Duration,
    ) -> Vec<String> {
        let mut errors = Vec::new();
        let cleanup_cancel = CancellationToken::new();
        let pt = self.last_point();
        let _ = tokio::time::timeout(per_step_timeout, backend.release_transient_inputs()).await;

        while let Some(key) = self.keys.pop() {
            let mods = self.modifiers.clone();
            let res = tokio::time::timeout(
                per_step_timeout,
                backend.key_up(&key, &mods, &cleanup_cancel),
            )
            .await;
            match res {
                Ok(Ok(())) => {}
                Ok(Err(e)) => errors.push(format!("release key '{key}': {e}")),
                Err(_) => errors.push(format!("release key '{key}': timed out")),
            }
        }

        while let Some(btn) = self.buttons.pop() {
            let mods = self.modifiers.clone();
            let res = tokio::time::timeout(
                per_step_timeout,
                backend.pointer_up(pt, btn, 1, &mods, &cleanup_cancel),
            )
            .await;
            match res {
                Ok(Ok(())) => {}
                Ok(Err(e)) => errors.push(format!("release button '{}': {e}", btn.as_str())),
                Err(_) => errors.push(format!("release button '{}': timed out", btn.as_str())),
            }
        }

        while let Some(m) = self.modifiers.pop() {
            let remaining = self.modifiers.clone();
            let res = tokio::time::timeout(
                per_step_timeout,
                backend.key_up(m.key_name(), &remaining, &cleanup_cancel),
            )
            .await;
            match res {
                Ok(Ok(())) => {}
                Ok(Err(e)) => errors.push(format!("release modifier '{}': {e}", m.key_name())),
                Err(_) => errors.push(format!("release modifier '{}': timed out", m.key_name())),
            }
        }

        errors
    }
}

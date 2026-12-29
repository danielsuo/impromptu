//! Separately gated, default-off native host-desktop backend (`computer_host`,
//! `backend = "host"`).
//!
//! Shares one pure cross-OS core for app/window/Secure-Event-Input scoping
//! ([`scope`]), Retina/Cocoa/Quartz/negative-origin multi-monitor coordinates
//! ([`coords`]), physical-input contention yield and `actually_sent` synthetic
//! input release ([`contention`]), single-use Store `decision_request` approval
//! verification ([`approval`]), `AXUIElement` projection ([`ax`]), preflight
//! readiness ([`probe`]), and X11/Wayland protocol parsing ([`x11_ext`]),
//! behind thin OS-gated drivers (`macos.rs`, `linux.rs`, `unsupported.rs`).

pub mod approval;
pub mod ax;
pub mod contention;
pub mod coords;
pub mod probe;
pub mod scope;
pub mod x11_ext;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_ffi;
#[cfg(any(not(any(target_os = "linux", target_os = "macos")), test))]
mod unsupported;

use crate::backend::{
    A11ySnapshot, AccessibilityBackend, BackendCapabilities, BackendKind, DisplayBackend,
    HostControl, KeyModifier, MouseButton, RawCapture, ResolvedRef, SnapshotOptions, TargetInfo,
    TargetSensitivity, WindowBackend, WindowInfo,
};
use crate::config::{ComputerConfig, ComputerHostConfig};
use crate::contract::{
    HostDriver, HostProbeStatus, HostScope, ERR_HUMAN_TAKEOVER, ERR_SCOPE_MISMATCH,
    POLICY_BLOCKED_PREFIX,
};
use crate::coords::{DisplayGeometry, LogicalPoint};
use crate::framing::{sanitize_untrusted_text, truncate_utf8};
use async_trait::async_trait;
use contention::{ContentionMonitor, PendingRelease, SyntheticInputLedger, YieldEvent};
use coords::{
    display_for_rect, select_display, window_geometry_on_display, HostDisplayInfo, QuartzRect,
};
use image::RgbaImage;
use impromptu_core::lock_or_recover;
use probe::format_preflight_error;
use scope::{FocusInfo, HostScopePolicy};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

const HOST_RELEASE_TIMEOUT: Duration = Duration::from_millis(500);
const HOST_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const HOST_TEXT_CHUNK_CHARS: usize = 64;
const MAX_TITLE_BYTES: usize = 200;

/// Strictly allowlisted display/bus environment keys forwarded to native host
/// drivers (never copying unrelated process secrets into session state).
const HOST_ENV_KEYS: &[&str] = &[
    "DISPLAY",
    "XAUTHORITY",
    "HOME",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "SWAYSOCK",
    "AT_SPI_BUS_ADDRESS",
    "DBUS_SESSION_BUS_ADDRESS",
];

/// Retains only the display/bus keys needed by native host drivers.
pub(crate) fn filter_host_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    HOST_ENV_KEYS
        .iter()
        .filter_map(|&k| env.get(k).map(|v| (k.to_string(), v.clone())))
        .collect()
}

/// Reads only the allowlisted display/bus keys from the current process env.
pub(crate) fn host_env_from_process() -> BTreeMap<String, String> {
    HOST_ENV_KEYS
        .iter()
        .filter_map(|&k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect()
}

/// Options for opening a native [`HostBackend`].
#[derive(Clone)]
pub struct HostOpenOptions {
    pub driver: Option<HostDriver>,
    pub scope_policy: HostScopePolicy,
    pub display_id: Option<String>,
    pub window_id: Option<String>,
    pub computer_config: ComputerConfig,
    pub host_config: ComputerHostConfig,
    pub env: BTreeMap<String, String>,
}

impl std::fmt::Debug for HostOpenOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let env_keys: Vec<&str> = self.env.keys().map(String::as_str).collect();
        f.debug_struct("HostOpenOptions")
            .field("driver", &self.driver)
            .field("scope_policy", &self.scope_policy)
            .field("display_id", &self.display_id)
            .field("window_id", &self.window_id)
            .field("computer_config", &self.computer_config)
            .field("host_config", &self.host_config)
            .field("env_keys", &env_keys)
            .finish()
    }
}

/// Target surface requested for a single explicit host screenshot capture.
#[derive(Debug, Clone, PartialEq)]
pub enum HostCaptureTarget {
    Display(HostDisplayInfo),
    Window {
        window_id: String,
        bounds: QuartzRect,
        display: HostDisplayInfo,
    },
}

/// Raw OS-level capture frame returned by [`HostPlatformDriver::capture`].
#[derive(Debug, Clone)]
pub struct HostCaptureFrame {
    pub image: RgbaImage,
    pub geometry: DisplayGeometry,
}

/// Narrow OS-driver interface implemented by `macos.rs`, `linux.rs`, and
/// hermetic fake-host drivers in tests. All focus/scope, contention, and
/// `actually_sent` synthetic-input invariants are enforced once by
/// [`HostBackend`].
#[async_trait]
pub trait HostPlatformDriver: Send + Sync {
    fn driver_kind(&self) -> HostDriver;
    fn has_accessibility(&self) -> bool;
    fn has_windows(&self) -> bool;
    fn has_global_input_tap(&self) -> bool;

    /// Non-interactive OS permission/readiness preflight (never prompts or captures).
    async fn preflight(&self, cancel: &CancellationToken) -> Result<HostProbeStatus, String>;

    /// Lists active host displays with authoritative logical/physical bounds.
    async fn list_displays(&self, cancel: &CancellationToken) -> Result<Vec<HostDisplayInfo>, String>;

    /// Inspects the currently focused app/window and Secure Event Input state.
    async fn frontmost_focus(&self, cancel: &CancellationToken) -> Result<FocusInfo, String>;

    /// Hit-tests the topmost mapped/visible window at `point` (including
    /// unfocused, floating, and `override_redirect` windows) so pointer input
    /// cannot land on a denied, unlisted, or out-of-scope window.
    async fn window_at_point(
        &self,
        point: LogicalPoint,
        cancel: &CancellationToken,
    ) -> Result<Option<FocusInfo>, String>;

    /// Returns the current cursor position in global logical points, if known.
    async fn current_pointer(&self, _cancel: &CancellationToken) -> Option<LogicalPoint> {
        None
    }

    /// Captures a single full-resolution frame for `target` (called strictly on
    /// explicit tool calls; never in the background or inside `wait_settle`).
    /// Display-scoped drivers that support window exclusion must honor
    /// `scope.is_denied_window(...)`.
    async fn capture(
        &self,
        target: &HostCaptureTarget,
        scope: &HostScopePolicy,
        cancel: &CancellationToken,
    ) -> Result<HostCaptureFrame, String>;

    async fn pointer_move(
        &self,
        point: LogicalPoint,
        held_buttons: &[MouseButton],
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String>;

    async fn pointer_down(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        click_count: u32,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String>;

    async fn pointer_up(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        click_count: u32,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String>;

    async fn scroll(
        &self,
        point: LogicalPoint,
        delta_x: f64,
        delta_y: f64,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String>;

    /// Validates `key` before `HostBackend` records a synthetic `key_down` so
    /// unposted invalid key names are never retained in the release ledger.
    fn validate_key(&self, _key: &str) -> Result<(), String> {
        Ok(())
    }

    async fn key_down(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String>;

    async fn key_up(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String>;

    async fn insert_text(&self, text: &str, cancel: &CancellationToken) -> Result<(), String>;

    async fn release_transient_inputs(&self) {}

    async fn snapshot(
        &self,
        _focus: &FocusInfo,
        _scope: &HostScopePolicy,
        _geometry: DisplayGeometry,
        _opts: SnapshotOptions,
        _cancel: &CancellationToken,
    ) -> Result<A11ySnapshot, String> {
        Err("host accessibility is unavailable on this session".into())
    }

    async fn resolve_ref(
        &self,
        _ref_id: &str,
        _focus: &FocusInfo,
        _scope: &HostScopePolicy,
        _geometry: DisplayGeometry,
        _cancel: &CancellationToken,
    ) -> Result<ResolvedRef, String> {
        Err("host accessibility is unavailable on this session".into())
    }

    async fn inspect_sensitivity(
        &self,
        _point: Option<LogicalPoint>,
        _focus: &FocusInfo,
        _scope: &HostScopePolicy,
        _geometry: DisplayGeometry,
        _cancel: &CancellationToken,
    ) -> Result<TargetSensitivity, String> {
        Ok(TargetSensitivity::Normal)
    }

    async fn list_windows(&self, _cancel: &CancellationToken) -> Result<Vec<WindowInfo>, String> {
        Err("host window listing is unavailable on this session".into())
    }

    async fn focus_window(
        &self,
        _window_id: &str,
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        Err("host window focusing is unavailable on this session".into())
    }

    /// Detaches cleanly from the host desktop (never kills user apps/displays).
    async fn close(&self) -> Result<(), String>;
}

/// Runs the bounded (`<= 3 s`), non-interactive host readiness probe.
pub async fn probe_host(
    enabled: bool,
    computer: &ComputerConfig,
    host: &ComputerHostConfig,
) -> HostProbeStatus {
    probe_host_with_env(enabled, computer, host, None).await
}

/// Runs [`probe_host`] using an optional caller-supplied display/bus env map
/// (falling back to allowlisted process env keys when `None`).
pub(crate) async fn probe_host_with_env(
    enabled: bool,
    computer: &ComputerConfig,
    host: &ComputerHostConfig,
    env: Option<&BTreeMap<String, String>>,
) -> HostProbeStatus {
    let fut = async {
        #[cfg(target_os = "linux")]
        {
            linux::probe_host_os(enabled, computer, host, env).await
        }
        #[cfg(target_os = "macos")]
        {
            macos::probe_host_os(enabled, computer, host, env).await
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            unsupported::probe_host_os(enabled, computer, host, env).await
        }
    };
    match tokio::time::timeout(HOST_PROBE_TIMEOUT, fut).await {
        Ok(status) => status,
        Err(_) => HostProbeStatus {
            enabled,
            supported: cfg!(any(target_os = "linux", target_os = "macos")),
            available: false,
            missing_permissions: vec!["probe_timeout".into()],
            remediation: Some(
                "Host readiness probe timed out after 3 s; verify your local display server or \
                 OS permission grants are responsive and re-run `imp plugin setup computer`."
                    .into(),
            ),
            ..HostProbeStatus::default()
        },
    }
}

/// Binds the last captured (possibly clipped or fractional-scale-rounded)
/// `frame_geometry` to the raw display/window bounds observed at capture time
/// so stationary `screen`/`zoom` actions match the captured pixels while any
/// move, resize, rescale, or unplug recomputes and triggers `E_STALE_FRAME`.
#[derive(Debug, Clone, PartialEq)]
struct CapturedGeometryAnchor {
    display_id: String,
    raw_display_geometry: DisplayGeometry,
    raw_window: Option<(String, QuartzRect)>,
    frame_geometry: DisplayGeometry,
}

struct GuardedTarget {
    focus: FocusInfo,
    hit: Option<FocusInfo>,
    scope: HostScopePolicy,
    display: HostDisplayInfo,
    geometry: DisplayGeometry,
}

struct HostSharedState {
    scope: HostScopePolicy,
    displays: Vec<HostDisplayInfo>,
    active_display: HostDisplayInfo,
    active_geometry: DisplayGeometry,
    last_capture_geom: Option<CapturedGeometryAnchor>,
    require_global_input_tap: bool,
}

/// Policy-enforcing [`DisplayBackend`] + [`AccessibilityBackend`] +
/// [`WindowBackend`] + [`HostControl`] wrapper around a [`HostPlatformDriver`].
pub struct HostBackend {
    driver: Arc<dyn HostPlatformDriver>,
    contention: ContentionMonitor,
    state: Mutex<HostSharedState>,
    ledger: AsyncMutex<SyntheticInputLedger>,
    a11y_enabled: bool,
}

impl HostBackend {
    /// Opens the OS-native host desktop driver (`macos`, `linux`, or
    /// fail-closed `unsupported`).
    pub async fn open(
        opts: HostOpenOptions,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        #[cfg(target_os = "linux")]
        {
            Box::pin(linux::open_host_os(opts, cancel)).await
        }
        #[cfg(target_os = "macos")]
        {
            Box::pin(macos::open_host_os(opts, cancel)).await
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            unsupported::open_host_os(opts, cancel).await
        }
    }

    /// Wraps an already-constructed [`HostPlatformDriver`] (used by native OS
    /// drivers and hermetic fake-host tests), running preflight, initial
    /// display discovery, and initial focus/scope validation with zero captures.
    pub async fn from_driver(
        driver: Arc<dyn HostPlatformDriver>,
        contention: ContentionMonitor,
        mut scope: HostScopePolicy,
        requested_display_id: Option<&str>,
        require_global_input_tap: bool,
        enable_accessibility: bool,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let init = async {
            let status = driver.preflight(cancel).await?;
            if !status.available {
                return Err(format_preflight_error(&status));
            }
            if require_global_input_tap && !driver.has_global_input_tap() {
                let mut denied = status;
                denied.available = false;
                denied.global_input_tap = Some(false);
                if !denied
                    .missing_permissions
                    .iter()
                    .any(|m| m == "global_input_tap")
                {
                    denied.missing_permissions.push("global_input_tap".into());
                }
                if denied.remediation.is_none() {
                    denied.remediation = Some(
                        "Passive global input tap is unavailable; enable it or explicitly set \
                         plugins.computer_host.require_global_input_tap = false."
                            .into(),
                    );
                }
                return Err(format_preflight_error(&denied));
            }

            let displays = driver.list_displays(cancel).await?;
            if displays.is_empty() {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {}: no active host displays detected",
                    crate::contract::ERR_BACKEND_UNAVAILABLE
                ));
            }
            let mut focus = driver.frontmost_focus(cancel).await?;
            if focus.display_id.is_none() {
                if let Some(wb) = focus.window_bounds {
                    focus.display_id =
                        display_for_rect(&displays, wb).map(|d| d.display_id.clone());
                }
            }
            let chosen_display = if let Some(req_id) = requested_display_id {
                select_display(&displays, Some(req_id))?.clone()
            } else if let Some(bounds) = focus.window_bounds {
                display_for_rect(&displays, bounds)
                    .cloned()
                    .unwrap_or_else(|| displays[0].clone())
            } else if let Some(did) = focus.display_id.as_deref() {
                select_display(&displays, Some(did))
                    .or_else(|_| select_display(&displays, None))?
                    .clone()
            } else {
                select_display(&displays, None)?.clone()
            };

            if scope.scope() == HostScope::Display {
                scope.set_pinned_display_id(Some(chosen_display.display_id.clone()));
            }
            scope.check_focus(&focus).map_err(|v| v.to_error_string())?;
            if scope.scope() == HostScope::Window && scope.pinned_window_id().is_none() {
                let wid = focus
                    .window_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        format!(
                            "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: focused window ID is \
                             unavailable; cannot pin scope=\"window\" session"
                        )
                    })?;
                scope.set_pinned_window_id(Some(wid.to_string()));
            }

            let active_geometry = match (scope.scope(), focus.window_bounds) {
                (HostScope::Window, Some(wb)) => {
                    window_geometry_on_display(wb, &chosen_display, None)?
                }
                _ => chosen_display.geometry,
            };

            if let Some(pt) = driver.current_pointer(cancel).await {
                contention.seed_pointer_anchor(pt);
            }
            Ok((scope, displays, chosen_display, active_geometry))
        }
        .await;

        let (scope, displays, active_display, active_geometry) = match init {
            Ok(v) => v,
            Err(err) => {
                let _ = driver.close().await;
                return Err(err);
            }
        };

        let a11y_enabled = enable_accessibility && driver.has_accessibility();
        Ok(Self {
            driver,
            contention,
            state: Mutex::new(HostSharedState {
                scope,
                displays,
                active_display,
                active_geometry,
                last_capture_geom: None,
                require_global_input_tap,
            }),
            ledger: AsyncMutex::new(SyntheticInputLedger::default()),
            a11y_enabled,
        })
    }

    pub fn contention(&self) -> &ContentionMonitor {
        &self.contention
    }

    fn format_yield_err(ev: &YieldEvent) -> String {
        format!(
            "{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_TAKEOVER}: host session yielded ({}): {}",
            ev.reason.as_str(),
            ev.detail
        )
    }

    fn check_not_yielded(&self) -> Result<(), String> {
        if let Some(ev) = self.contention.yielded() {
            return Err(Self::format_yield_err(&ev));
        }
        Ok(())
    }

    async fn drain_and_release_locked(&self, ledger: &mut SyntheticInputLedger) {
        let cleanup_cancel = CancellationToken::new();
        let _ = tokio::time::timeout(
            HOST_RELEASE_TIMEOUT,
            self.driver.release_transient_inputs(),
        )
        .await;
        // Iterate once over a non-destructive snapshot and remove each entry
        // only after `Ok(Ok(()))` so cancellation, timeout, or transient error
        // keeps unreleased inputs retryable without looping forever.
        for op in ledger.pending_lifo() {
            match op {
                PendingRelease::Key { key, .. } => {
                    let mods = ledger.modifiers().to_vec();
                    if matches!(
                        tokio::time::timeout(
                            HOST_RELEASE_TIMEOUT,
                            self.driver.key_up(&key, &mods, &cleanup_cancel),
                        )
                        .await,
                        Ok(Ok(()))
                    ) {
                        ledger.take_key_up(&key);
                    }
                }
                PendingRelease::Button { point, button, .. } => {
                    let mods = ledger.modifiers().to_vec();
                    if matches!(
                        tokio::time::timeout(
                            HOST_RELEASE_TIMEOUT,
                            self.driver
                                .pointer_up(point, button, 1, &mods, &cleanup_cancel),
                        )
                        .await,
                        Ok(Ok(()))
                    ) {
                        ledger.take_button_up(button);
                    }
                }
                PendingRelease::Modifier { modifier, .. } => {
                    let remaining: Vec<KeyModifier> = ledger
                        .modifiers()
                        .iter()
                        .copied()
                        .filter(|&m| m != modifier)
                        .collect();
                    if matches!(
                        tokio::time::timeout(
                            HOST_RELEASE_TIMEOUT,
                            self.driver
                                .key_up(modifier.key_name(), &remaining, &cleanup_cancel),
                        )
                        .await,
                        Ok(Ok(()))
                    ) {
                        ledger.take_key_up(modifier.key_name());
                    }
                }
            }
        }
    }

    async fn run_guarded<T>(
        &self,
        cancel: &CancellationToken,
        fut: impl std::future::Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        self.check_not_yielded()?;
        let yield_tok = self.contention.active_token();
        tokio::select! {
            biased;
            _ = yield_tok.cancelled() => {
                if let Some(ev) = self.contention.yielded() {
                    Err(Self::format_yield_err(&ev))
                } else {
                    Err(format!("{POLICY_BLOCKED_PREFIX} {ERR_HUMAN_TAKEOVER}: host session yielded"))
                }
            }
            _ = cancel.cancelled() => {
                if let Some(ev) = self.contention.yielded() {
                    Err(Self::format_yield_err(&ev))
                } else {
                    Err("host operation cancelled".into())
                }
            }
            res = fut => {
                if let Some(ev) = self.contention.yielded() {
                    Err(Self::format_yield_err(&ev))
                } else {
                    res
                }
            }
        }
    }

    async fn guard_focus_and_point(
        &self,
        point: Option<LogicalPoint>,
        cancel: &CancellationToken,
    ) -> Result<GuardedTarget, String> {
        let mut focus = self
            .run_guarded(cancel, self.driver.frontmost_focus(cancel))
            .await
            .map_err(|e| {
                if e.starts_with(POLICY_BLOCKED_PREFIX) {
                    e
                } else {
                    format!(
                        "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: failed to inspect \
                         frontmost host focus: {e}"
                    )
                }
            })?;
        let (mut scope, display, geometry) = {
            let st = lock_or_recover(&self.state);
            if focus.display_id.is_none() {
                if let Some(wb) = focus.window_bounds {
                    focus.display_id =
                        display_for_rect(&st.displays, wb).map(|d| d.display_id.clone());
                }
            }
            (
                st.scope.clone(),
                st.active_display.clone(),
                st.active_geometry,
            )
        };
        let active_bounds = display.logical_rect();
        let hit = match point {
            Some(pt) => {
                scope
                    .check_pointer_target(&focus, pt, active_bounds)
                    .map_err(|v| v.to_error_string())?;
                let hit = self
                    .run_guarded(cancel, self.driver.window_at_point(pt, cancel))
                    .await
                    .map_err(|e| {
                        if e.starts_with(POLICY_BLOCKED_PREFIX) {
                            e
                        } else {
                            format!(
                                "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: failed to inspect \
                                 topmost host window at pointer target: {e}"
                            )
                        }
                    })?;
                scope = lock_or_recover(&self.state).scope.clone();
                scope.check_focus(&focus).map_err(|v| v.to_error_string())?;
                scope
                    .check_hit_window(hit.as_ref())
                    .map_err(|v| v.to_error_string())?;
                hit
            }
            None => {
                scope.check_focus(&focus).map_err(|v| v.to_error_string())?;
                None
            }
        };
        self.check_not_yielded()?;
        Ok(GuardedTarget {
            focus,
            hit,
            scope,
            display,
            geometry,
        })
    }

    async fn guard_input_locked(
        &self,
        ledger: &mut SyntheticInputLedger,
        point: Option<LogicalPoint>,
        cancel: &CancellationToken,
    ) -> Result<FocusInfo, String> {
        match self.guard_focus_and_point(point, cancel).await {
            Ok(g) => Ok(g.focus),
            Err(err) => {
                self.drain_and_release_locked(ledger).await;
                Err(err)
            }
        }
    }

    fn build_target_info(&self, focus: &FocusInfo, allowed: bool) -> TargetInfo {
        let display_id = lock_or_recover(&self.state).active_display.display_id.clone();
        let title = if allowed {
            focus
                .window_title
                .as_deref()
                .map(|t| truncate_utf8(sanitize_untrusted_text(t).trim(), MAX_TITLE_BYTES))
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let app_id = focus
            .app_id
            .as_deref()
            .or(focus.app_name.as_deref())
            .map(|a| truncate_utf8(sanitize_untrusted_text(a).trim(), 120))
            .filter(|s| !s.is_empty());
        TargetInfo {
            url: Some(format!(
                "host://{}/{}",
                self.driver.driver_kind().as_str(),
                display_id
            )),
            title,
            target_id: if allowed {
                focus.window_id.clone()
            } else {
                None
            },
            app_id,
            untrusted: true,
        }
    }

    async fn refresh_live_geometry(&self, cancel: &CancellationToken) -> Result<DisplayGeometry, String> {
        let (scope_kind, display, cached) = {
            let st = lock_or_recover(&self.state);
            (
                st.scope.scope(),
                st.active_display.clone(),
                st.active_geometry,
            )
        };
        if scope_kind == HostScope::Window {
            if let Ok(displays) = self.driver.list_displays(cancel).await {
                if displays.is_empty() {
                    return Err(format!(
                        "{}: no active host displays remain connected",
                        crate::contract::ERR_STALE_FRAME
                    ));
                }
                lock_or_recover(&self.state).displays = displays;
            }
            if let Ok(mut focus) = self.driver.frontmost_focus(cancel).await {
                let (allowed, displays, anchor) = {
                    let st = lock_or_recover(&self.state);
                    if focus.display_id.is_none() {
                        if let Some(wb) = focus.window_bounds {
                            focus.display_id =
                                display_for_rect(&st.displays, wb).map(|d| d.display_id.clone());
                        }
                    }
                    (
                        st.scope.check_focus(&focus).is_ok(),
                        st.displays.clone(),
                        st.last_capture_geom.clone(),
                    )
                };
                if allowed {
                    if let Some(wb) = focus.window_bounds {
                        let host_disp = display_for_rect(&displays, wb)
                            .cloned()
                            .unwrap_or(display);
                        if !host_disp.logical_rect().overlaps(wb) {
                            return Err(format!(
                                "{}: focused window is no longer on any connected host display",
                                crate::contract::ERR_STALE_FRAME
                            ));
                        }
                        let matched = anchor.as_ref().filter(|a| {
                            a.display_id == host_disp.display_id
                                && a.raw_display_geometry == host_disp.geometry
                                && a.raw_window.as_ref().is_some_and(|(wid, rwb)| {
                                    focus.window_id.as_deref() == Some(wid.as_str()) && *rwb == wb
                                })
                        });
                        let (geom, keep_anchor) = match matched {
                            Some(a) => (a.frame_geometry, true),
                            None => (window_geometry_on_display(wb, &host_disp, None)?, false),
                        };
                        let mut st = lock_or_recover(&self.state);
                        st.active_display = host_disp;
                        st.active_geometry = geom;
                        if !keep_anchor {
                            st.last_capture_geom = None;
                        }
                        return Ok(geom);
                    }
                }
            }
            return Ok(cached);
        }
        if let Ok(displays) = self.driver.list_displays(cancel).await {
            let found = select_display(&displays, Some(&display.display_id))
                .map_err(|_| {
                    format!(
                        "{}: active host display '{}' is no longer connected",
                        crate::contract::ERR_STALE_FRAME,
                        display.display_id
                    )
                })?
                .clone();
            let mut st = lock_or_recover(&self.state);
            let geom = match st.last_capture_geom.as_ref() {
                Some(a)
                    if a.raw_window.is_none()
                        && a.display_id == found.display_id
                        && a.raw_display_geometry == found.geometry =>
                {
                    a.frame_geometry
                }
                _ => {
                    st.last_capture_geom = None;
                    found.geometry
                }
            };
            st.displays = displays;
            st.active_display = found;
            st.active_geometry = geom;
            return Ok(geom);
        }
        Ok(cached)
    }
}

#[async_trait]
impl DisplayBackend for HostBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Host
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            accessibility: self.a11y_enabled,
            navigation: false,
            tabs: false,
            windows: self.driver.has_windows(),
            attached: true,
            managed_process: false,
        }
    }

    fn select_all_modifier(&self) -> KeyModifier {
        if self.driver.driver_kind() == HostDriver::Macos {
            KeyModifier::Meta
        } else {
            KeyModifier::Control
        }
    }

    async fn geometry(&self) -> Result<DisplayGeometry, String> {
        let cancel = CancellationToken::new();
        self.refresh_live_geometry(&cancel).await
    }

    async fn target_info(&self) -> Result<TargetInfo, String> {
        let cancel = CancellationToken::new();
        let mut focus = self.driver.frontmost_focus(&cancel).await?;
        let allowed = {
            let st = lock_or_recover(&self.state);
            if focus.display_id.is_none() {
                if let Some(wb) = focus.window_bounds {
                    focus.display_id =
                        display_for_rect(&st.displays, wb).map(|d| d.display_id.clone());
                }
            }
            st.scope.check_focus(&focus).is_ok()
        };
        Ok(self.build_target_info(&focus, allowed))
    }

    async fn capture(&self, cancel: &CancellationToken) -> Result<RawCapture, String> {
        if let Ok(displays) = self
            .run_guarded(cancel, self.driver.list_displays(cancel))
            .await
        {
            if !displays.is_empty() {
                let mut st = lock_or_recover(&self.state);
                if let Ok(found) = select_display(&displays, Some(&st.active_display.display_id)) {
                    st.active_display = found.clone();
                } else if st.scope.scope() != HostScope::Window {
                    return Err(format!(
                        "{}: active host display '{}' is no longer connected",
                        crate::contract::ERR_STALE_FRAME,
                        st.active_display.display_id
                    ));
                }
                st.displays = displays;
            }
        }
        let before = self.guard_focus_and_point(None, cancel).await?;
        let focus_before = before.focus;
        let scope = before.scope;
        let mut display = before.display;
        let (target, raw_window) = if scope.scope() == HostScope::Window {
            let wid = focus_before
                .window_id
                .clone()
                .or_else(|| scope.pinned_window_id().map(str::to_string))
                .ok_or_else(|| {
                    format!(
                        "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: focused window ID is \
                         unavailable for scope=\"window\" capture"
                    )
                })?;
            let bounds = focus_before.window_bounds.ok_or_else(|| {
                format!(
                    "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: focused window bounds are \
                     unavailable for scope=\"window\" capture"
                )
            })?;
            let displays = lock_or_recover(&self.state).displays.clone();
            if let Some(d) = display_for_rect(&displays, bounds) {
                display = d.clone();
            }
            (
                HostCaptureTarget::Window {
                    window_id: wid.clone(),
                    bounds,
                    display: display.clone(),
                },
                Some((wid, bounds)),
            )
        } else {
            (HostCaptureTarget::Display(display.clone()), None)
        };

        let frame = self
            .run_guarded(cancel, self.driver.capture(&target, &scope, cancel))
            .await?;
        frame.geometry.validate()?;

        // Re-check focus/Secure Event Input/contention after capture so a
        // mid-capture switch to a password manager or auth dialog discards the
        // frame before it can enter memory or model context.
        let focus_after = self.guard_focus_and_point(None, cancel).await?.focus;
        if scope.scope() == HostScope::Window && focus_after.window_id != focus_before.window_id {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: focused window changed during \
                 capture; frame discarded"
            ));
        }
        {
            let mut st = lock_or_recover(&self.state);
            if st.scope != scope {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: host scope changed during \
                     capture; frame discarded"
                ));
            }
            st.last_capture_geom = Some(CapturedGeometryAnchor {
                display_id: display.display_id.clone(),
                raw_display_geometry: display.geometry,
                raw_window,
                frame_geometry: frame.geometry,
            });
            st.active_display = display;
            st.active_geometry = frame.geometry;
        }
        Ok(RawCapture {
            image: frame.image,
            geometry: frame.geometry,
            target: self.build_target_info(&focus_after, true),
        })
    }

    async fn pointer_move(
        &self,
        point: LogicalPoint,
        held_buttons: &[MouseButton],
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut ledger = self.ledger.lock().await;
        self.guard_input_locked(&mut ledger, Some(point), cancel)
            .await?;
        self.contention.record_synthetic_pointer(point);
        ledger.set_point(point);
        let res = self
            .run_guarded(
                cancel,
                self.driver
                    .pointer_move(point, held_buttons, modifiers, cancel),
            )
            .await;
        if res.is_err() {
            self.drain_and_release_locked(&mut ledger).await;
        }
        res
    }

    async fn pointer_down(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        click_count: u32,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut ledger = self.ledger.lock().await;
        self.guard_input_locked(&mut ledger, Some(point), cancel)
            .await?;
        self.contention.record_synthetic_pointer(point);
        ledger.record_button_down(button, point);
        let res = self
            .run_guarded(
                cancel,
                self.driver
                    .pointer_down(point, button, click_count, modifiers, cancel),
            )
            .await;
        if res.is_err() {
            self.drain_and_release_locked(&mut ledger).await;
        }
        res
    }

    async fn pointer_up(
        &self,
        _point: LogicalPoint,
        button: MouseButton,
        click_count: u32,
        modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut ledger = self.ledger.lock().await;
        if !ledger.has_button(button) {
            return Ok(());
        }
        // Release at the last focus/hit-test-guarded point so a cleanup `up`
        // after a rejected or cancelled drag step cannot warp onto a denied window.
        let release_pt = ledger.last_point();
        let cleanup_cancel = CancellationToken::new();
        let res = tokio::time::timeout(
            HOST_RELEASE_TIMEOUT,
            self.driver
                .pointer_up(release_pt, button, click_count, modifiers, &cleanup_cancel),
        )
        .await
        .map_err(|_| format!("host pointer_up '{}' timed out", button.as_str()))?;
        if res.is_ok() {
            ledger.take_button_up(button);
        }
        res
    }

    async fn scroll(
        &self,
        point: LogicalPoint,
        delta_x: f64,
        delta_y: f64,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut ledger = self.ledger.lock().await;
        self.guard_input_locked(&mut ledger, Some(point), cancel)
            .await?;
        self.contention.record_synthetic_pointer(point);
        ledger.set_point(point);
        let res = self
            .run_guarded(
                cancel,
                self.driver
                    .scroll(point, delta_x, delta_y, modifiers, cancel),
            )
            .await;
        if res.is_err() {
            self.drain_and_release_locked(&mut ledger).await;
        }
        res
    }

    async fn key_down(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut ledger = self.ledger.lock().await;
        self.guard_input_locked(&mut ledger, None, cancel).await?;
        if let Err(err) = self.driver.validate_key(key) {
            self.drain_and_release_locked(&mut ledger).await;
            return Err(err);
        }
        ledger.record_key_down(key);
        let res = self
            .run_guarded(cancel, self.driver.key_down(key, modifiers, cancel))
            .await;
        if res.is_err() {
            self.drain_and_release_locked(&mut ledger).await;
        }
        res
    }

    async fn key_up(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut ledger = self.ledger.lock().await;
        if !ledger.has_key(key) {
            return Ok(());
        }
        let cleanup_cancel = CancellationToken::new();
        let res = tokio::time::timeout(
            HOST_RELEASE_TIMEOUT,
            self.driver.key_up(key, modifiers, &cleanup_cancel),
        )
        .await
        .map_err(|_| "host key_up timed out".to_string())?;
        if res.is_ok() {
            ledger.take_key_up(key);
        }
        res
    }

    async fn insert_text(&self, text: &str, cancel: &CancellationToken) -> Result<(), String> {
        let mut ledger = self.ledger.lock().await;
        if text.is_empty() {
            self.guard_input_locked(&mut ledger, None, cancel).await?;
            return Ok(());
        }
        let mut chunk = String::new();
        let mut count = 0usize;
        for ch in text.chars() {
            chunk.push(ch);
            count += 1;
            if count >= HOST_TEXT_CHUNK_CHARS {
                self.guard_input_locked(&mut ledger, None, cancel).await?;
                let res = self
                    .run_guarded(cancel, self.driver.insert_text(&chunk, cancel))
                    .await;
                chunk.clear();
                count = 0;
                if res.is_err() {
                    self.drain_and_release_locked(&mut ledger).await;
                    return res;
                }
            }
        }
        if !chunk.is_empty() {
            self.guard_input_locked(&mut ledger, None, cancel).await?;
            let res = self
                .run_guarded(cancel, self.driver.insert_text(&chunk, cancel))
                .await;
            if res.is_err() {
                self.drain_and_release_locked(&mut ledger).await;
                return res;
            }
        }
        Ok(())
    }

    /// Zero-ambient-capture settle wait: sleeps up to `budget` (aborting
    /// immediately on cancellation or physical-input yield) without ever
    /// taking a background screenshot.
    async fn wait_settle(&self, budget: Duration, cancel: &CancellationToken) -> Result<(), String> {
        if budget.is_zero() {
            return self.check_not_yielded();
        }
        self.run_guarded(cancel, async {
            tokio::time::sleep(budget).await;
            Ok(())
        })
        .await
    }

    async fn release_transient_inputs(&self) {
        self.driver.release_transient_inputs().await;
    }

    fn accessibility(&self) -> Option<&dyn AccessibilityBackend> {
        self.a11y_enabled.then_some(self)
    }

    fn windows(&self) -> Option<&dyn WindowBackend> {
        self.driver.has_windows().then_some(self)
    }

    fn host_control(&self) -> Option<&dyn HostControl> {
        Some(self)
    }

    async fn close(&self) -> Result<(), String> {
        self.contention.revoke("host session closed");
        {
            let mut ledger = self.ledger.lock().await;
            self.drain_and_release_locked(&mut ledger).await;
        }
        self.driver.close().await
    }
}

#[async_trait]
impl AccessibilityBackend for HostBackend {
    async fn snapshot(
        &self,
        opts: SnapshotOptions,
        cancel: &CancellationToken,
    ) -> Result<A11ySnapshot, String> {
        let before = self.guard_focus_and_point(None, cancel).await?;
        let geom = self.refresh_live_geometry(cancel).await?;
        let mut snap = self
            .run_guarded(
                cancel,
                self.driver
                    .snapshot(&before.focus, &before.scope, geom, opts, cancel),
            )
            .await?;
        let focus_after = self.guard_focus_and_point(None, cancel).await?.focus;
        if before.scope.scope() == HostScope::Window
            && focus_after.window_id != before.focus.window_id
        {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: focused window changed during \
                 snapshot; snapshot discarded"
            ));
        }
        if lock_or_recover(&self.state).scope != before.scope {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: host scope changed during \
                 snapshot; snapshot discarded"
            ));
        }
        snap.target = self.build_target_info(&focus_after, true);
        Ok(snap)
    }

    async fn resolve_ref(
        &self,
        ref_id: &str,
        cancel: &CancellationToken,
    ) -> Result<ResolvedRef, String> {
        let g = self.guard_focus_and_point(None, cancel).await?;
        let geom = self.refresh_live_geometry(cancel).await?;
        let mut resolved = self
            .run_guarded(
                cancel,
                self.driver
                    .resolve_ref(ref_id, &g.focus, &g.scope, geom, cancel),
            )
            .await?;
        let g_pt = self
            .guard_focus_and_point(Some(resolved.center), cancel)
            .await?;
        if resolved.sensitivity != TargetSensitivity::Credential {
            if let Some(ref hit) = g_pt.hit {
                if hit.pid != g.focus.pid || hit.window_id != g.focus.window_id {
                    let hit_sens = self
                        .run_guarded(
                            cancel,
                            self.driver.inspect_sensitivity(
                                Some(resolved.center),
                                hit,
                                &g_pt.scope,
                                geom,
                                cancel,
                            ),
                        )
                        .await?;
                    resolved.sensitivity = ax::merge_sensitivity(resolved.sensitivity, hit_sens);
                }
            }
        }
        Ok(resolved)
    }

    async fn inspect_sensitivity(
        &self,
        point: Option<LogicalPoint>,
        cancel: &CancellationToken,
    ) -> Result<TargetSensitivity, String> {
        let g = self.guard_focus_and_point(point, cancel).await?;
        let target = g.hit.as_ref().unwrap_or(&g.focus);
        self.run_guarded(
            cancel,
            self.driver
                .inspect_sensitivity(point, target, &g.scope, g.geometry, cancel),
        )
        .await
    }
}

#[async_trait]
impl WindowBackend for HostBackend {
    async fn list_windows(&self, cancel: &CancellationToken) -> Result<Vec<WindowInfo>, String> {
        self.check_not_yielded()?;
        let scope = lock_or_recover(&self.state).scope.clone();
        let raw = self
            .run_guarded(cancel, self.driver.list_windows(cancel))
            .await?;
        Ok(raw
            .into_iter()
            .filter(|w| {
                scope
                    .check_app_and_window(w.app_id.as_deref(), None, Some(&w.title))
                    .is_ok()
            })
            .map(|mut w| {
                w.title = truncate_utf8(sanitize_untrusted_text(&w.title).trim(), MAX_TITLE_BYTES);
                w.app_id = w
                    .app_id
                    .as_deref()
                    .map(|a| truncate_utf8(sanitize_untrusted_text(a).trim(), 120))
                    .filter(|s| !s.is_empty());
                w
            })
            .collect())
    }

    async fn focus_window(
        &self,
        window_id: &str,
        cancel: &CancellationToken,
    ) -> Result<TargetInfo, String> {
        let mut ledger = self.ledger.lock().await;
        if let Err(e) = self.check_not_yielded() {
            self.drain_and_release_locked(&mut ledger).await;
            return Err(e);
        }
        let scope = lock_or_recover(&self.state).scope.clone();
        if scope.scope() == HostScope::Window {
            if let Some(pinned) = scope.pinned_window_id() {
                if pinned != window_id {
                    return Err(format!(
                        "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: scope=\"window\" session \
                         is pinned to window '{pinned}'; cannot switch to '{window_id}'"
                    ));
                }
            }
        }
        let cur_focus = self
            .run_guarded(cancel, self.driver.frontmost_focus(cancel))
            .await?;
        let cur_denied = cur_focus
            .app_id
            .as_deref()
            .is_some_and(|a| scope.is_denied_app(a))
            || cur_focus
                .app_name
                .as_deref()
                .is_some_and(|a| scope.is_denied_app(a));
        if cur_focus.secure_input || cur_focus.is_security_dialog || cur_denied {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: refusing focus_window while OS \
                 Secure Event Input, a security dialog, or a denied app is active"
            ));
        }
        let windows = self
            .run_guarded(cancel, self.driver.list_windows(cancel))
            .await?;
        let target = windows
            .iter()
            .find(|w| w.window_id == window_id)
            .ok_or_else(|| {
                format!(
                    "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: window '{window_id}' not found"
                )
            })?;
        scope
            .check_app_and_window(target.app_id.as_deref(), None, Some(&target.title))
            .map_err(|v| v.to_error_string())?;
        self.run_guarded(cancel, self.driver.focus_window(window_id, cancel))
            .await?;
        if scope.scope() == HostScope::Window {
            lock_or_recover(&self.state)
                .scope
                .set_pinned_window_id(Some(window_id.to_string()));
        }
        let focus = self.guard_focus_and_point(None, cancel).await?.focus;
        let _ = self.refresh_live_geometry(cancel).await;
        Ok(self.build_target_info(&focus, true))
    }
}

#[async_trait]
impl HostControl for HostBackend {
    fn contention_token(&self) -> CancellationToken {
        self.contention.active_token()
    }

    fn yielded(&self) -> Option<YieldEvent> {
        self.contention.yielded()
    }

    fn is_revoked(&self) -> bool {
        self.contention.is_revoked()
    }

    fn scope(&self) -> HostScope {
        lock_or_recover(&self.state).scope.scope()
    }

    fn allowed_apps(&self) -> Vec<String> {
        lock_or_recover(&self.state).scope.allowed_apps().to_vec()
    }

    fn active_display_id(&self) -> Option<String> {
        Some(lock_or_recover(&self.state).active_display.display_id.clone())
    }

    fn displays(&self) -> Vec<HostDisplayInfo> {
        lock_or_recover(&self.state).displays.clone()
    }

    fn select_display(&self, display_id: &str) -> Result<HostDisplayInfo, String> {
        let mut st = lock_or_recover(&self.state);
        let id = display_id.trim();
        if st.scope.scope() != HostScope::AllDisplays && st.active_display.display_id != id {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: switching to display '{id}' \
                 requires scope=\"all_displays\" (active scope is '{}')",
                st.scope.scope().as_str()
            ));
        }
        let chosen = select_display(&st.displays, Some(id))?.clone();
        if st.active_display.display_id != chosen.display_id {
            st.last_capture_geom = None;
        }
        st.active_display = chosen.clone();
        if st.scope.scope() != HostScope::Window {
            st.active_geometry = chosen.geometry;
        }
        Ok(chosen)
    }

    fn apply_host_config(&self, cfg: &ComputerHostConfig) -> Result<bool, String> {
        if cfg.require_global_input_tap && !self.driver.has_global_input_tap() {
            return Err(
                "hot-reloaded require_global_input_tap = true cannot be satisfied by this session"
                    .into(),
            );
        }
        self.contention
            .set_pointer_threshold_px(cfg.yield_pointer_delta_px)?;
        let mut st = lock_or_recover(&self.state);
        let next_scope = st.scope.narrow_with_config(
            &cfg.allow_apps,
            &cfg.deny_apps,
            &cfg.allow_window_titles,
            &cfg.deny_window_titles,
        )?;
        let changed = next_scope != st.scope;
        st.scope = next_scope;
        if changed {
            st.last_capture_geom = None;
        }
        st.require_global_input_tap = cfg.require_global_input_tap;
        Ok(changed)
    }

    async fn verify_focus_for_observation(&self, cancel: &CancellationToken) -> Result<(), String> {
        let _ = self.guard_focus_and_point(None, cancel).await?;
        Ok(())
    }

    async fn emergency_stop(&self, reason: &str, revoke: bool) -> YieldEvent {
        let ev = if revoke {
            self.contention.revoke(reason)
        } else {
            self.contention.trigger_emergency_stop(reason)
        };
        self.release_all_synthetic().await;
        ev
    }

    async fn rearm_after_resume(&self, allow_clear_yield: bool) -> Result<(), String> {
        let need_tap = lock_or_recover(&self.state).require_global_input_tap;
        if need_tap && !self.driver.has_global_input_tap() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {}: global input tap is no longer active; \
                 close and reopen the host session",
                crate::contract::ERR_BACKEND_UNAVAILABLE
            ));
        }
        if !allow_clear_yield {
            return self.check_not_yielded();
        }
        self.contention.rearm()?;
        let cancel = CancellationToken::new();
        if let Some(pt) = self.driver.current_pointer(&cancel).await {
            self.contention.seed_pointer_anchor(pt);
        }
        self.check_not_yielded()
    }

    async fn release_all_synthetic(&self) {
        let mut ledger = self.ledger.lock().await;
        self.drain_and_release_locked(&mut ledger).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::ERR_BACKEND_UNAVAILABLE;
    use crate::host::scope::HostScopeSpec;

    #[tokio::test]
    async fn unsupported_host_stub_fails_closed() {
        let status = unsupported::probe_host_os(
            true,
            &ComputerConfig::default(),
            &ComputerHostConfig::default(),
            None,
        )
        .await;
        assert!(status.enabled && !status.supported && !status.available);
        assert!(status.remediation.is_some());

        let scope_policy = HostScopePolicy::from_spec(HostScopeSpec {
            config_allow_apps: vec!["com.example.editor".into()],
            ..Default::default()
        })
        .unwrap();
        let err = unsupported::open_host_os(
            HostOpenOptions {
                driver: None,
                scope_policy,
                display_id: None,
                window_id: None,
                computer_config: ComputerConfig::default(),
                host_config: ComputerHostConfig::default(),
                env: BTreeMap::new(),
            },
            &CancellationToken::new(),
        )
        .await
        .err()
        .expect("unsupported stub must fail");
        assert!(err.contains(ERR_BACKEND_UNAVAILABLE), "{err}");
    }
}

//! Unit, hermetic fake-host, OOP RPC, and live-Xvfb tests for the default-off
//! `computer_host` capability group (`CU-4`).

use async_trait::async_trait;
use image::{Rgba, RgbaImage};
use impromptu_computer::desktop::atspi::{
    parse_u32_call_json, AtspiCacheItem, AtspiClient, AtspiExtents, AtspiObjectRef, AtspiTransport,
    ATSPI_IFACE_COMPONENT, ROLE_APPLICATION, ROLE_BUTTON, ROLE_DIALOG, ROLE_FRAME,
    ROLE_PASSWORD_TEXT, STATE_ACTIVE, STATE_ENABLED, STATE_FOCUSED, STATE_SHOWING, STATE_VISIBLE,
};
use impromptu_computer::host::approval::{
    canonical_json_string, compute_action_digest, ApprovalChallenge, HostApprovalVerifier,
    APPROVAL_TTL_MS,
};
use impromptu_computer::host::ax::{
    build_ax_snapshot, chunk_utf16_for_cgevent, classify_ax_node, inspect_ax_sensitivity,
    macos_key_to_spec, MacosKeySpec, RawAxNode, MACOS_KVK_PERIOD,
};
use impromptu_computer::host::contention::{
    is_kill_switch_chord, ContentionMonitor, HidEvent, PendingRelease, SyntheticInputLedger,
    YieldReason,
};
use impromptu_computer::host::coords::{
    clip_window_to_output, cocoa_point_to_quartz, cocoa_rect_to_quartz, display_for_logical_point,
    display_for_rect, quartz_point_to_cocoa, quartz_rect_to_cocoa, select_display,
    validate_zoom_geometry, window_geometry_on_display, CocoaRect, HostDisplayInfo, QuartzRect,
    X11MonitorSpec,
};
use impromptu_computer::host::probe::{
    evaluate_linux_preflight, evaluate_macos_preflight, format_preflight_error,
    macos_event_tap_candidates, select_macos_event_tap, unsupported_host_probe,
    LinuxPreflightFacts, MacosEventTapOption, MacosPreflightFacts,
};
use impromptu_computer::host::scope::{
    classify_cg_window_hit, is_builtin_denied_app, is_builtin_denied_window_title,
    is_denied_settings_pane, is_system_settings_app, normalize_app_id,
    passive_overlay_ax_allows_passthrough, CgWindowHitCandidate, CgWindowHitDisposition, FocusInfo,
    HostAtspiFilter, HostScopePolicy, HostScopeSpec, PassiveOverlayAxProbe, ScopeDenialKind,
    MAX_HOST_ALLOWED_APPS, MAX_HOST_ALLOWED_APPS_TOTAL_BYTES, MAX_HOST_APP_ID_BYTES,
    MAX_HOST_TARGET_ID_BYTES,
};
use impromptu_computer::host::x11_ext::{
    encode_rr_get_monitors, encode_rr_query_version, encode_xi_query_device,
    encode_xi_query_version, encode_xi_select_raw_events, parse_busctl_call_string,
    parse_local_x11_display, parse_portal_introspect, parse_rr_get_monitors_reply,
    parse_rr_query_version_reply, parse_sway_command_reply, parse_sway_outputs, parse_sway_tree,
    parse_xi_query_device_reply, parse_xi_query_version_reply, parse_xi_raw_event,
    randr_monitors_to_displays, resolve_local_wayland_socket, sway_window_at_point, XiDeviceInfo,
    XiRawEvent, XiRawTranslator, RR_GET_MONITORS,
    RR_QUERY_VERSION, X11_GENERIC_EVENT, XI_ALL_DEVICES, XI_ALL_MASTER_DEVICES, XI_MASTER_POINTER,
    XI_MODE_ABSOLUTE, XI_QUERY_DEVICE, XI_QUERY_VERSION, XI_RAW_BUTTON_PRESS, XI_RAW_KEY_PRESS,
    XI_RAW_KEY_RELEASE, XI_RAW_MOTION, XI_SELECT_EVENTS, XI_VALUATOR_CLASS,
};
use impromptu_computer::{
    probe_setup_with_host, resolve_config, run_plugin_io_with_factory,
    tool_done_observed_untrusted, A11ySnapshot, ActArgs, ActKind, BackendCapabilities,
    BackendFactory, BackendKind, BackendOpenRequest, CallContext, Computer, ComputerConfig,
    ComputerHost, ComputerHostConfig, ComputerPolicyConfig, ConfigResolveInput, ControlAction,
    CoordSpace, DisplayBackend, DisplayGeometry, HeldInputTracker, HostBackend, HostCaptureFrame,
    HostCaptureTarget, HostDriver, HostOpenArgs, HostOpenOptions, HostPlatformDriver,
    HostProbeStatus, HostScope, HostStopParams,
    HostStopResult, KeyModifier, LogicalPoint, MouseButton, NetGrantResolver, NormPoint, NormRect,
    PixelPoint, PixelRect, PolicyHandle, RawCapture, ResolvedRef, ScreenshotArgs, SessionAction,
    SessionArgs, SessionManager, SessionState, SetupProbeResult, SnapshotArgs, SnapshotOptions,
    TargetInfo, TargetSensitivity, WindowInfo, ZoomArgs, ZoomRegion, ERR_APPROVAL_REQUIRED,
    ERR_BACKEND_UNAVAILABLE, ERR_HUMAN_ONLY, ERR_HUMAN_TAKEOVER, ERR_OS_PERMISSION_DENIED,
    ERR_PAUSED_TAKEOVER, ERR_POLICY_DISABLED, ERR_SCOPE_MISMATCH, ERR_STALE_FRAME,
    ERR_SUBAGENT_FORBIDDEN, GROUP_COMPUTER, GROUP_COMPUTER_HOST, GROUP_COMPUTER_POLICY,
    METHOD_COMPUTER_HOST_STOP, METHOD_COMPUTER_SESSIONS, METHOD_COMPUTER_SETUP_PROBE,
    POLICY_BLOCKED_PREFIX, RPC_VERSION, STATE_KEY_TAINT_PENDING, TOOL_COMPUTER_HOST_OPEN,
    UNTRUSTED_TAG,
};
mod store_fixtures;

use impromptu_core::plugin::{
    ConfigReloadResult, EventHandleResult, GroupConfigEntry, ToolCallResult, METHOD_CONFIG_RELOAD,
    METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_core::state::{
    Caller, CommitError, CommitOp, CommitResult, Handle, Precondition, StoreBackend, StoreRead,
    StoreReadResult, StoreSubscription, TableSchema,
};
use impromptu_core::tool::{DoorClass, FuncToolExt};
use impromptu_core::{Context, Plugin};
use impromptu_store::{human_caller, MemoryBackend, Store};
use store_fixtures::{
    create_decision_inbox_node, resolve_decision_inbox_node, seed_store_member, DecisionInboxReq,
    DECISION_RESOLVED_EVENT,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq)]
enum DriverOp {
    Move(LogicalPoint),
    Down(MouseButton, LogicalPoint),
    Up(MouseButton),
    Scroll(LogicalPoint, f64, f64),
    KeyDown(String),
    KeyUp(String),
    Text(String),
}

struct FakeHostState {
    preflight: HostProbeStatus,
    displays: Vec<HostDisplayInfo>,
    focus: FocusInfo,
    pointer: Option<LogicalPoint>,
    windows: Vec<WindowInfo>,
    ax_nodes: Vec<RawAxNode>,
    refs: BTreeMap<String, ResolvedRef>,
    ops: Vec<DriverOp>,
    held_buttons: Vec<MouseButton>,
    held_keys: Vec<String>,
    capture_count: usize,
    closed: bool,
    steal_after_move: Option<FocusInfo>,
    steal_after_key_down: Option<(String, FocusInfo)>,
    steal_after_text: Option<FocusInfo>,
    steal_during_capture: Option<FocusInfo>,
    steal_during_snapshot: Option<FocusInfo>,
    stall_on_drag_move: Option<(Arc<Notify>, Duration)>,
    stall_on_current_pointer: Option<(Arc<Notify>, Arc<Notify>)>,
    stall_on_focus_call: Option<(usize, Arc<Notify>, Arc<Notify>)>,
    focus_calls: usize,
    hit_windows: Option<Vec<FocusInfo>>,
    last_capture_excluded: Vec<String>,
    last_sensitivity_target: Option<FocusInfo>,
    last_up_point: Option<LogicalPoint>,
    reject_invalid_keys: bool,
    release_delay: Duration,
    fail_next_key_ups: usize,
    clip_window_capture: bool,
    display_capture_physical: Option<(u32, u32)>,
}

struct FakeHostDriver {
    kind: HostDriver,
    has_a11y: bool,
    tap_alive: AtomicBool,
    state: Mutex<FakeHostState>,
}

impl FakeHostDriver {
    fn new_macos(displays: Vec<HostDisplayInfo>, focus: FocusInfo) -> Arc<Self> {
        let preflight = evaluate_macos_preflight(
            true,
            MacosPreflightFacts {
                screen_recording: true,
                accessibility: true,
                screencapturekit_available: true,
                global_input_tap: true,
                require_global_input_tap: true,
            },
        );
        Arc::new(Self {
            kind: HostDriver::Macos,
            has_a11y: true,
            tap_alive: AtomicBool::new(true),
            state: Mutex::new(FakeHostState {
                preflight,
                displays,
                focus,
                pointer: Some(LogicalPoint { x: 100.0, y: 100.0 }),
                windows: Vec::new(),
                ax_nodes: Vec::new(),
                refs: BTreeMap::new(),
                ops: Vec::new(),
                held_buttons: Vec::new(),
                held_keys: Vec::new(),
                capture_count: 0,
                closed: false,
                steal_after_move: None,
                steal_after_key_down: None,
                steal_after_text: None,
                steal_during_capture: None,
                steal_during_snapshot: None,
                stall_on_drag_move: None,
                stall_on_current_pointer: None,
                stall_on_focus_call: None,
                focus_calls: 0,
                hit_windows: None,
                last_capture_excluded: Vec::new(),
                last_sensitivity_target: None,
                last_up_point: None,
                reject_invalid_keys: false,
                release_delay: Duration::ZERO,
                fail_next_key_ups: 0,
                clip_window_capture: false,
                display_capture_physical: None,
            }),
        })
    }

    fn take_ops(&self) -> Vec<DriverOp> {
        std::mem::take(&mut self.state.lock().unwrap().ops)
    }

    fn assert_nothing_held(&self) {
        let st = self.state.lock().unwrap();
        assert!(st.held_buttons.is_empty(), "stuck buttons: {:?}", st.held_buttons);
        assert!(st.held_keys.is_empty(), "stuck keys: {:?}", st.held_keys);
    }
}

#[async_trait]
impl HostPlatformDriver for FakeHostDriver {
    fn driver_kind(&self) -> HostDriver {
        self.kind
    }

    fn has_accessibility(&self) -> bool {
        self.has_a11y
    }

    fn has_windows(&self) -> bool {
        true
    }

    fn has_global_input_tap(&self) -> bool {
        self.tap_alive.load(Ordering::Acquire)
    }

    async fn preflight(&self, _cancel: &CancellationToken) -> Result<HostProbeStatus, String> {
        Ok(self.state.lock().unwrap().preflight.clone())
    }

    async fn list_displays(
        &self,
        _cancel: &CancellationToken,
    ) -> Result<Vec<HostDisplayInfo>, String> {
        Ok(self.state.lock().unwrap().displays.clone())
    }

    async fn frontmost_focus(&self, _cancel: &CancellationToken) -> Result<FocusInfo, String> {
        let stall = {
            let mut st = self.state.lock().unwrap();
            st.focus_calls += 1;
            if st
                .stall_on_focus_call
                .as_ref()
                .is_some_and(|(n, _, _)| *n == st.focus_calls)
            {
                st.stall_on_focus_call.take()
            } else {
                None
            }
        };
        if let Some((_, entered, release)) = stall {
            entered.notify_one();
            release.notified().await;
        }
        Ok(self.state.lock().unwrap().focus.clone())
    }

    async fn window_at_point(
        &self,
        point: LogicalPoint,
        _cancel: &CancellationToken,
    ) -> Result<Option<FocusInfo>, String> {
        let st = self.state.lock().unwrap();
        if let Some(ref stack) = st.hit_windows {
            return Ok(stack
                .iter()
                .find(|w| w.window_bounds.is_some_and(|b| b.contains(point)))
                .cloned());
        }
        Ok(st
            .focus
            .window_bounds
            .is_some_and(|b| b.contains(point))
            .then(|| st.focus.clone()))
    }

    async fn current_pointer(&self, _cancel: &CancellationToken) -> Option<LogicalPoint> {
        let stall = self.state.lock().unwrap().stall_on_current_pointer.take();
        if let Some((entered, release)) = stall {
            entered.notify_one();
            release.notified().await;
        }
        self.state.lock().unwrap().pointer
    }

    async fn capture(
        &self,
        target: &HostCaptureTarget,
        scope: &HostScopePolicy,
        _cancel: &CancellationToken,
    ) -> Result<HostCaptureFrame, String> {
        let (clip_win, disp_phys) = {
            let st = self.state.lock().unwrap();
            (st.clip_window_capture, st.display_capture_physical)
        };
        let geom = match target {
            HostCaptureTarget::Display(d) => match disp_phys {
                Some((pw, ph)) => d.geometry.with_physical(pw, ph)?,
                None => d.geometry,
            },
            HostCaptureTarget::Window {
                bounds, display, ..
            } if clip_win => clip_window_to_output(*bounds, display, display.geometry)?.1,
            HostCaptureTarget::Window {
                bounds, display, ..
            } => window_geometry_on_display(*bounds, display, None)?,
        };
        {
            let mut st = self.state.lock().unwrap();
            st.capture_count += 1;
            if matches!(target, HostCaptureTarget::Display(_)) {
                st.last_capture_excluded = st
                    .hit_windows
                    .iter()
                    .flatten()
                    .filter(|w| {
                        scope.is_denied_window(
                            w.app_id.as_deref(),
                            w.app_name.as_deref(),
                            w.window_title.as_deref(),
                        )
                    })
                    .filter_map(|w| w.window_id.clone())
                    .collect();
            }
            if let Some(next) = st.steal_during_capture.take() {
                st.focus = next;
            }
        }
        let image = RgbaImage::from_pixel(
            geom.physical_width,
            geom.physical_height,
            Rgba([40, 80, 120, 255]),
        );
        Ok(HostCaptureFrame {
            image,
            geometry: geom,
        })
    }

    async fn pointer_move(
        &self,
        point: LogicalPoint,
        held_buttons: &[MouseButton],
        _modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        let stall = {
            let mut st = self.state.lock().unwrap();
            st.ops.push(DriverOp::Move(point));
            st.pointer = Some(point);
            if let Some(next) = st.steal_after_move.take() {
                st.focus = next;
            }
            if !held_buttons.is_empty() {
                st.stall_on_drag_move.take()
            } else {
                None
            }
        };
        if let Some((notify, dur)) = stall {
            notify.notify_waiters();
            tokio::time::sleep(dur).await;
        }
        Ok(())
    }

    async fn pointer_down(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        _click_count: u32,
        _modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut st = self.state.lock().unwrap();
        st.ops.push(DriverOp::Down(button, point));
        st.pointer = Some(point);
        if !st.held_buttons.contains(&button) {
            st.held_buttons.push(button);
        }
        Ok(())
    }

    async fn pointer_up(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        _click_count: u32,
        _modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        let delay = self.state.lock().unwrap().release_delay;
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let mut st = self.state.lock().unwrap();
        st.last_up_point = Some(point);
        st.ops.push(DriverOp::Up(button));
        st.held_buttons.retain(|b| *b != button);
        Ok(())
    }

    async fn scroll(
        &self,
        point: LogicalPoint,
        delta_x: f64,
        delta_y: f64,
        _modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.state
            .lock()
            .unwrap()
            .ops
            .push(DriverOp::Scroll(point, delta_x, delta_y));
        Ok(())
    }

    fn validate_key(&self, key: &str) -> Result<(), String> {
        if self.state.lock().unwrap().reject_invalid_keys {
            return macos_key_to_spec(key).map(|_| ());
        }
        Ok(())
    }

    async fn key_down(
        &self,
        key: &str,
        _modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut st = self.state.lock().unwrap();
        st.ops.push(DriverOp::KeyDown(key.to_string()));
        if !st.held_keys.iter().any(|k| k == key) {
            st.held_keys.push(key.to_string());
        }
        if st
            .steal_after_key_down
            .as_ref()
            .is_some_and(|(k, _)| k == key)
        {
            if let Some((_, next)) = st.steal_after_key_down.take() {
                st.focus = next;
            }
        }
        Ok(())
    }

    async fn key_up(
        &self,
        key: &str,
        _modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        let delay = self.state.lock().unwrap().release_delay;
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let mut st = self.state.lock().unwrap();
        if st.fail_next_key_ups > 0 {
            st.fail_next_key_ups -= 1;
            return Err(format!("injected key_up failure for {key}"));
        }
        st.ops.push(DriverOp::KeyUp(key.to_string()));
        st.held_keys.retain(|k| k != key);
        Ok(())
    }

    async fn insert_text(&self, text: &str, _cancel: &CancellationToken) -> Result<(), String> {
        let mut st = self.state.lock().unwrap();
        st.ops.push(DriverOp::Text(text.to_string()));
        if let Some(next) = st.steal_after_text.take() {
            st.focus = next;
        }
        Ok(())
    }

    async fn snapshot(
        &self,
        focus: &FocusInfo,
        _scope: &HostScopePolicy,
        geometry: DisplayGeometry,
        opts: SnapshotOptions,
        _cancel: &CancellationToken,
    ) -> Result<A11ySnapshot, String> {
        let mut st = self.state.lock().unwrap();
        let built = build_ax_snapshot(&st.ax_nodes, geometry, opts);
        let ref_count = built.refs.len();
        st.refs = built.refs;
        if let Some(next) = st.steal_during_snapshot.take() {
            st.focus = next;
        }
        Ok(A11ySnapshot {
            target: TargetInfo {
                app_id: focus.app_id.clone(),
                untrusted: true,
                ..TargetInfo::default()
            },
            geometry,
            tree_text: built.tree_text,
            node_count: built.node_count,
            ref_count,
            truncated: built.truncated,
        })
    }

    async fn resolve_ref(
        &self,
        ref_id: &str,
        _focus: &FocusInfo,
        _scope: &HostScopePolicy,
        _geometry: DisplayGeometry,
        _cancel: &CancellationToken,
    ) -> Result<ResolvedRef, String> {
        self.state
            .lock()
            .unwrap()
            .refs
            .get(ref_id.trim())
            .cloned()
            .ok_or_else(|| format!("E_STALE_REF: unknown ref '{ref_id}'"))
    }

    async fn inspect_sensitivity(
        &self,
        point: Option<LogicalPoint>,
        focus: &FocusInfo,
        _scope: &HostScopePolicy,
        _geometry: DisplayGeometry,
        _cancel: &CancellationToken,
    ) -> Result<TargetSensitivity, String> {
        let mut st = self.state.lock().unwrap();
        st.last_sensitivity_target = Some(focus.clone());
        Ok(inspect_ax_sensitivity(&st.ax_nodes, point))
    }

    async fn list_windows(&self, _cancel: &CancellationToken) -> Result<Vec<WindowInfo>, String> {
        Ok(self.state.lock().unwrap().windows.clone())
    }

    async fn focus_window(
        &self,
        window_id: &str,
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut st = self.state.lock().unwrap();
        let win = st
            .windows
            .iter()
            .find(|w| w.window_id == window_id)
            .cloned()
            .ok_or_else(|| format!("window '{window_id}' not found"))?;
        st.focus = FocusInfo {
            app_id: win.app_id,
            window_id: Some(win.window_id),
            window_title: Some(win.title),
            window_bounds: Some(QuartzRect {
                x: f64::from(win.x),
                y: f64::from(win.y),
                width: f64::from(win.width),
                height: f64::from(win.height),
            }),
            ..FocusInfo::default()
        };
        Ok(())
    }

    async fn close(&self) -> Result<(), String> {
        self.state.lock().unwrap().closed = true;
        Ok(())
    }
}

struct StubBrowserBackend {
    closed: AtomicBool,
}

#[async_trait]
impl DisplayBackend for StubBrowserBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Browser
    }
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::default()
    }
    async fn geometry(&self) -> Result<DisplayGeometry, String> {
        DisplayGeometry::from_logical(0.0, 0.0, 640, 480, 1.0)
    }
    async fn target_info(&self) -> Result<TargetInfo, String> {
        Ok(TargetInfo {
            url: Some("about:blank".into()),
            untrusted: false,
            ..TargetInfo::default()
        })
    }
    async fn capture(&self, _c: &CancellationToken) -> Result<RawCapture, String> {
        let geometry = self.geometry().await?;
        Ok(RawCapture {
            image: RgbaImage::from_pixel(640, 480, Rgba([0, 0, 0, 255])),
            geometry,
            target: self.target_info().await?,
        })
    }
    async fn pointer_move(
        &self,
        _p: LogicalPoint,
        _b: &[MouseButton],
        _m: &[KeyModifier],
        _c: &CancellationToken,
    ) -> Result<(), String> {
        Ok(())
    }
    async fn pointer_down(
        &self,
        _p: LogicalPoint,
        _b: MouseButton,
        _n: u32,
        _m: &[KeyModifier],
        _c: &CancellationToken,
    ) -> Result<(), String> {
        Ok(())
    }
    async fn pointer_up(
        &self,
        _p: LogicalPoint,
        _b: MouseButton,
        _n: u32,
        _m: &[KeyModifier],
        _c: &CancellationToken,
    ) -> Result<(), String> {
        Ok(())
    }
    async fn scroll(
        &self,
        _p: LogicalPoint,
        _dx: f64,
        _dy: f64,
        _m: &[KeyModifier],
        _c: &CancellationToken,
    ) -> Result<(), String> {
        Ok(())
    }
    async fn key_down(&self, _k: &str, _m: &[KeyModifier], _c: &CancellationToken) -> Result<(), String> {
        Ok(())
    }
    async fn key_up(&self, _k: &str, _m: &[KeyModifier], _c: &CancellationToken) -> Result<(), String> {
        Ok(())
    }
    async fn insert_text(&self, _t: &str, _c: &CancellationToken) -> Result<(), String> {
        Ok(())
    }
    async fn wait_settle(&self, _d: Duration, _c: &CancellationToken) -> Result<(), String> {
        Ok(())
    }
    async fn close(&self) -> Result<(), String> {
        self.closed.store(true, Ordering::Release);
        Ok(())
    }
}

struct FakeHostFactory {
    driver: Arc<FakeHostDriver>,
    monitors: Mutex<Vec<ContentionMonitor>>,
    browsers: Mutex<Vec<Arc<StubBrowserBackend>>>,
}

impl FakeHostFactory {
    fn new(driver: Arc<FakeHostDriver>) -> Arc<Self> {
        Arc::new(Self {
            driver,
            monitors: Mutex::new(Vec::new()),
            browsers: Mutex::new(Vec::new()),
        })
    }

    fn last_monitor(&self) -> ContentionMonitor {
        self.monitors.lock().unwrap().last().cloned().unwrap()
    }
}

#[async_trait]
impl BackendFactory for FakeHostFactory {
    async fn open(
        &self,
        req: BackendOpenRequest,
        cancel: &CancellationToken,
    ) -> Result<Arc<dyn DisplayBackend>, String> {
        match req.backend {
            BackendKind::Host => {
                let opts = req.host.expect("host open options required");
                let mon = ContentionMonitor::with_random_tag(
                    opts.host_config.yield_pointer_delta_px,
                )?;
                self.monitors.lock().unwrap().push(mon.clone());
                self.driver.state.lock().unwrap().closed = false;
                let backend = HostBackend::from_driver(
                    Arc::clone(&self.driver) as Arc<dyn HostPlatformDriver>,
                    mon,
                    opts.scope_policy,
                    opts.display_id.as_deref(),
                    opts.host_config.require_global_input_tap,
                    opts.host_config.enable_accessibility,
                    cancel,
                )
                .await?;
                Ok(Arc::new(backend))
            }
            BackendKind::Browser => {
                let b = Arc::new(StubBrowserBackend {
                    closed: AtomicBool::new(false),
                });
                self.browsers.lock().unwrap().push(Arc::clone(&b));
                Ok(b)
            }
            BackendKind::Desktop => Err("unused desktop backend".into()),
        }
    }
}

fn primary_retina() -> HostDisplayInfo {
    HostDisplayInfo::from_quartz_bounds(
        "cg-1",
        Some("Built-in Retina".into()),
        true,
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 1440.0,
            height: 900.0,
        },
        2880,
        1800,
    )
    .unwrap()
}

fn secondary_neg_retina() -> HostDisplayInfo {
    HostDisplayInfo::from_quartz_bounds(
        "cg-2",
        Some("Left Retina".into()),
        false,
        QuartzRect {
            x: -1440.0,
            y: -200.0,
            width: 1440.0,
            height: 900.0,
        },
        2880,
        1800,
    )
    .unwrap()
}

fn editor_focus(win_id: &str, title: &str, bounds: QuartzRect, display_id: &str) -> FocusInfo {
    FocusInfo {
        app_id: Some("com.example.editor".into()),
        app_name: Some("Example Editor".into()),
        window_id: Some(win_id.into()),
        window_title: Some(title.into()),
        window_bounds: Some(bounds),
        display_id: Some(display_id.into()),
        pid: Some(4242),
        secure_input: false,
        is_security_dialog: false,
    }
}

fn human_ctx(turn: u64) -> CallContext {
    CallContext {
        principal: Some("human:owner".into()),
        turn,
        cancel: CancellationToken::new(),
        is_subagent: false,
    }
}

fn agent_ctx(turn: u64) -> CallContext {
    CallContext {
        principal: Some("agent:worker-1".into()),
        turn,
        cancel: CancellationToken::new(),
        is_subagent: false,
    }
}

fn blank_act(action: ActKind) -> ActArgs {
    ActArgs {
        settle_ms: Some(0),
        ..ActArgs::default_for(action)
    }
}

fn blank_session(action: SessionAction) -> SessionArgs {
    SessionArgs::default_for(action)
}

fn extract_trailing_json(err: &str) -> Value {
    let idx = err
        .find('{')
        .unwrap_or_else(|| panic!("expected JSON payload in error: {err}"));
    serde_json::from_str(&err[idx..])
        .unwrap_or_else(|e| panic!("invalid JSON in error ({e}): {err}"))
}

fn parse_challenge(err: &str) -> ApprovalChallenge {
    let v = extract_trailing_json(err);
    assert_eq!(v["ok"], json!(false));
    assert_eq!(v["code"], json!(ERR_APPROVAL_REQUIRED));
    serde_json::from_value(v).unwrap()
}

fn make_decision_req(ch: &ApprovalChallenge, requested_by: &str) -> DecisionInboxReq {
    DecisionInboxReq {
        question: ch.canonical_prompt.clone(),
        title: Some(ch.canonical_title.clone()),
        context: None,
        options: vec!["approve".into(), "deny".into()],
        requested_by: requested_by.into(),
        target_handles: vec!["role:owner".into(), ch.principal.clone()],
        metadata: Some(ch.canonical_metadata.clone()),
    }
}

fn make_host_manager(
    driver: Arc<FakeHostDriver>,
    host_cfg: ComputerHostConfig,
) -> (SessionManager, Arc<FakeHostFactory>, PolicyHandle) {
    let factory = FakeHostFactory::new(driver);
    let policy = PolicyHandle::default();
    policy.update_host(true, host_cfg);
    let mgr = SessionManager::with_factory(
        ComputerConfig {
            settle_ms: 0,
            ..ComputerConfig::default()
        },
        None,
        policy.clone(),
        Arc::clone(&factory) as Arc<dyn BackendFactory>,
    );
    (mgr, factory, policy)
}

#[test]
fn computer_host_config_default_off_and_validation() {
    let empty = BTreeMap::new();
    let r = resolve_config(ConfigResolveInput {
        cfg_path: None,
        host_state_dir: None,
        plugin_config: &Value::Null,
        group_configs: &empty,
    })
    .unwrap();
    assert!(r.computer_enabled);
    assert!(r.policy_enabled);
    assert!(!r.host_enabled, "empty group_configs must never enable computer_host");

    let mut comp_only = BTreeMap::new();
    comp_only.insert(
        GROUP_COMPUTER.into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({}),
        },
    );
    comp_only.insert(
        GROUP_COMPUTER_POLICY.into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({}),
        },
    );
    let r2 = resolve_config(ConfigResolveInput {
        cfg_path: None,
        host_state_dir: None,
        plugin_config: &Value::Null,
        group_configs: &comp_only,
    })
    .unwrap();
    assert!(!r2.host_enabled, "enabling computer must never grant computer_host");

    let tmp = tempfile::tempdir().unwrap();
    let cfg_file = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_file,
        "[plugins.computer]\nenabled = true\n[plugins.computer_host]\nenabled = true\nallow_apps = [\"com.example.editor\"]\n",
    )
    .unwrap();
    let r_file = resolve_config(ConfigResolveInput {
        cfg_path: Some(&cfg_file),
        host_state_dir: None,
        plugin_config: &Value::Null,
        group_configs: &empty,
    })
    .unwrap();
    assert!(r_file.host_enabled);
    assert_eq!(r_file.host.allow_apps, vec!["com.example.editor"]);

    // Non-empty host-supplied group_configs omitting computer_host stays off.
    let r_omit = resolve_config(ConfigResolveInput {
        cfg_path: Some(&cfg_file),
        host_state_dir: None,
        plugin_config: &Value::Null,
        group_configs: &comp_only,
    })
    .unwrap();
    assert!(!r_omit.host_enabled);

    let mut explicit_off = comp_only.clone();
    explicit_off.insert(
        GROUP_COMPUTER_HOST.into(),
        GroupConfigEntry {
            enabled: false,
            config: json!({}),
        },
    );
    assert!(
        !resolve_config(ConfigResolveInput {
            cfg_path: Some(&cfg_file),
            host_state_dir: None,
            plugin_config: &Value::Null,
            group_configs: &explicit_off,
        })
        .unwrap()
        .host_enabled
    );

    std::fs::write(&cfg_file, "[plugins.computer_host]\nenabled = \"yes\"\n").unwrap();
    assert!(resolve_config(ConfigResolveInput {
        cfg_path: Some(&cfg_file),
        host_state_dir: None,
        plugin_config: &Value::Null,
        group_configs: &empty,
    })
    .is_err());

    assert!(serde_json::from_value::<ComputerHostConfig>(json!({ "unknown_key": true })).is_err());

    let bad_configs = [
        ComputerHostConfig {
            allow_apps: vec!["*".into()],
            ..Default::default()
        },
        ComputerHostConfig {
            allow_apps: vec!["com.example.*".into()],
            ..Default::default()
        },
        ComputerHostConfig {
            allow_apps: vec![".desktop".into()],
            ..Default::default()
        },
        ComputerHostConfig {
            deny_apps: vec!["bad\napp".into()],
            ..Default::default()
        },
        ComputerHostConfig {
            allow_window_titles: vec!["   ".into()],
            ..Default::default()
        },
        ComputerHostConfig {
            yield_pointer_delta_px: f64::NAN,
            ..Default::default()
        },
        ComputerHostConfig {
            yield_pointer_delta_px: 0.5,
            ..Default::default()
        },
        ComputerHostConfig {
            yield_pointer_delta_px: 257.0,
            ..Default::default()
        },
        ComputerHostConfig {
            idle_pause_secs: 0,
            ..Default::default()
        },
        ComputerHostConfig {
            idle_pause_secs: 120,
            idle_close_secs: 60,
            ..Default::default()
        },
        ComputerHostConfig {
            x11_display: Some("127.0.0.1:0".into()),
            ..Default::default()
        },
        ComputerHostConfig {
            x11_display: Some("remote.example:1".into()),
            ..Default::default()
        },
        ComputerHostConfig {
            x11_display: Some("/tmp/../.X11-unix/X0".into()),
            ..Default::default()
        },
        ComputerHostConfig {
            wayland_display: Some("../wayland-0".into()),
            ..Default::default()
        },
        ComputerHostConfig {
            xauthority_path: Some("relative/Xauthority".into()),
            ..Default::default()
        },
        ComputerHostConfig {
            swaysock_path: Some("/run/user/1000/../sway.sock".into()),
            ..Default::default()
        },
        ComputerHostConfig {
            atspi_bus_address: Some("tcp:host=127.0.0.1,port=1234".into()),
            ..Default::default()
        },
        ComputerHostConfig {
            atspi_bus_address: Some("unix:path=/tmp/a;tcp:host=127.0.0.1,port=1234".into()),
            ..Default::default()
        },
    ];
    for bad in &bad_configs {
        assert!(bad.validate().is_err(), "expected invalid config: {bad:?}");
    }

    // Bare-noun core::Plugin registration exposes DoorClass::OneWay computer_host_open.
    let plugin = ComputerHost::new(Computer::default());
    assert_eq!(plugin.name(), GROUP_COMPUTER_HOST);
    let mut ctx = Context::new();
    plugin.register(&mut ctx).unwrap();
    let f = ctx
        .funcs
        .iter()
        .find(|f| f.name == TOOL_COMPUTER_HOST_OPEN)
        .expect("computer_host_open registered");
    assert_eq!(f.door(), DoorClass::OneWay);
}

#[tokio::test]
async fn computer_host_preflight_permissions_and_setup_probe() {
    let mac_ok = evaluate_macos_preflight(
        true,
        MacosPreflightFacts {
            screen_recording: true,
            accessibility: true,
            screencapturekit_available: true,
            global_input_tap: true,
            require_global_input_tap: true,
        },
    );
    assert!(mac_ok.available && mac_ok.supported && mac_ok.remediation.is_none());

    let mac_no_sr = evaluate_macos_preflight(
        true,
        MacosPreflightFacts {
            screen_recording: false,
            accessibility: true,
            screencapturekit_available: true,
            global_input_tap: true,
            require_global_input_tap: true,
        },
    );
    assert!(!mac_no_sr.available);
    assert_eq!(mac_no_sr.screen_recording, Some(false));
    let err = format_preflight_error(&mac_no_sr);
    assert!(err.contains(ERR_OS_PERMISSION_DENIED), "{err}");
    assert!(err.contains("System Settings -> Privacy & Security"), "{err}");
    let detail = extract_trailing_json(&err);
    assert_eq!(detail["code"], json!(ERR_OS_PERMISSION_DENIED));
    assert_eq!(detail["missing"], json!(["screen_recording"]));

    let mac_no_ax = evaluate_macos_preflight(
        true,
        MacosPreflightFacts {
            screen_recording: true,
            accessibility: false,
            screencapturekit_available: true,
            global_input_tap: false,
            require_global_input_tap: true,
        },
    );
    let ax_err = format_preflight_error(&mac_no_ax);
    assert!(ax_err.contains(ERR_OS_PERMISSION_DENIED), "{ax_err}");
    assert!(ax_err.contains("Accessibility") && ax_err.contains("Input Monitoring"));

    let mac_old = evaluate_macos_preflight(
        true,
        MacosPreflightFacts {
            screen_recording: true,
            accessibility: true,
            screencapturekit_available: false,
            global_input_tap: true,
            require_global_input_tap: true,
        },
    );
    assert!(format_preflight_error(&mac_old).contains(ERR_BACKEND_UNAVAILABLE));

    // Linux preflight matrix.
    let lin_none = evaluate_linux_preflight(true, &LinuxPreflightFacts::default());
    assert!(!lin_none.available);
    assert_eq!(lin_none.missing_permissions, vec!["host_display"]);
    assert!(format_preflight_error(&lin_none).contains(ERR_BACKEND_UNAVAILABLE));

    let lin_x11_denied = evaluate_linux_preflight(
        true,
        &LinuxPreflightFacts {
            x11_display_present: true,
            x11_reachable: false,
            ..Default::default()
        },
    );
    assert!(format_preflight_error(&lin_x11_denied).contains(ERR_OS_PERMISSION_DENIED));

    let lin_x11_no_xi2 = evaluate_linux_preflight(
        true,
        &LinuxPreflightFacts {
            x11_display_present: true,
            x11_reachable: true,
            x11_xtest: true,
            x11_xinput2: false,
            require_global_input_tap: true,
            ..Default::default()
        },
    );
    assert!(!lin_x11_no_xi2.available);
    assert_eq!(lin_x11_no_xi2.missing_permissions, vec!["global_input_tap"]);

    let lin_x11_ok = evaluate_linux_preflight(
        true,
        &LinuxPreflightFacts {
            x11_display_present: true,
            x11_reachable: true,
            x11_xtest: true,
            x11_xinput2: true,
            x11_randr: true,
            require_global_input_tap: true,
            ..Default::default()
        },
    );
    assert!(lin_x11_ok.available && lin_x11_ok.driver == Some(HostDriver::X11));

    let lin_wl_portal_only = evaluate_linux_preflight(
        true,
        &LinuxPreflightFacts {
            wayland_display_present: true,
            wayland_socket_reachable: true,
            portal_screencast: true,
            portal_remote_desktop: true,
            require_global_input_tap: true,
            ..Default::default()
        },
    );
    assert!(!lin_wl_portal_only.available);
    assert!(lin_wl_portal_only
        .remediation
        .as_deref()
        .unwrap()
        .contains("xdg-desktop-portal"));

    let mut wl_facts = LinuxPreflightFacts {
        wayland_display_present: true,
        wayland_socket_reachable: true,
        wayland_grim: true,
        wayland_wtype: true,
        wayland_focus_ipc: true,
        require_global_input_tap: true,
        ..Default::default()
    };
    let wl_locked = evaluate_linux_preflight(true, &wl_facts);
    assert!(!wl_locked.available);
    assert!(format_preflight_error(&wl_locked).contains(ERR_BACKEND_UNAVAILABLE));
    wl_facts.require_global_input_tap = false;
    assert!(evaluate_linux_preflight(true, &wl_facts).available);

    let lin_wrong = evaluate_linux_preflight(
        true,
        &LinuxPreflightFacts {
            requested_driver: Some(HostDriver::Macos),
            ..Default::default()
        },
    );
    assert!(!lin_wrong.supported && !lin_wrong.available);
    assert!(!unsupported_host_probe(true).supported);

    // probe_setup_with_host: disabled never blocks browser/desktop/attach users;
    // enabled with unreachable host display returns ready=false + remediation.
    let tmp = tempfile::tempdir().unwrap();
    let missing_sock = tmp.path().join("X59999");
    let comp_cfg = ComputerConfig::default();
    let pol_cfg = ComputerPolicyConfig {
        allow_attach: true,
        ..Default::default()
    };
    let bad_host_cfg = ComputerHostConfig {
        driver: Some(HostDriver::X11),
        x11_display: Some(missing_sock.to_string_lossy().into_owned()),
        enable_accessibility: false,
        ..Default::default()
    };
    let disabled_probe = probe_setup_with_host(&comp_cfg, &pol_cfg, false, &bad_host_cfg).await;
    assert!(disabled_probe.ready);
    assert!(!disabled_probe.host.enabled && !disabled_probe.host.available);
    assert!(disabled_probe.host.remediation.is_none());

    let enabled_probe = probe_setup_with_host(&comp_cfg, &pol_cfg, true, &bad_host_cfg).await;
    assert!(!enabled_probe.ready);
    assert!(enabled_probe.host.enabled && !enabled_probe.host.available);
    assert!(enabled_probe.remediation.is_some());
    assert_eq!(enabled_probe.remediation, enabled_probe.host.remediation);

    // HostBackend::from_driver refuses missing TCC and missing tap with 0 captures.
    let focus = editor_focus(
        "10",
        "Doc",
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        },
        "cg-1",
    );
    let scope = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: vec!["com.example.editor".into()],
        ..Default::default()
    })
    .unwrap();
    let drv = FakeHostDriver::new_macos(vec![primary_retina()], focus.clone());
    drv.state.lock().unwrap().preflight = mac_no_sr;
    let err = HostBackend::from_driver(
        Arc::clone(&drv) as _,
        ContentionMonitor::new(7, 12.0).unwrap(),
        scope.clone(),
        None,
        true,
        true,
        &CancellationToken::new(),
    )
    .await
    .err()
    .unwrap();
    assert!(err.contains(ERR_OS_PERMISSION_DENIED), "{err}");
    assert_eq!(drv.state.lock().unwrap().capture_count, 0);
    assert!(drv.state.lock().unwrap().closed);

    let drv_no_tap = FakeHostDriver::new_macos(vec![primary_retina()], focus);
    drv_no_tap.tap_alive.store(false, Ordering::Release);
    let err = HostBackend::from_driver(
        Arc::clone(&drv_no_tap) as _,
        ContentionMonitor::new(8, 12.0).unwrap(),
        scope,
        None,
        true,
        true,
        &CancellationToken::new(),
    )
    .await
    .err()
    .unwrap();
    assert!(err.contains("global_input_tap"), "{err}");
    assert!(drv_no_tap.state.lock().unwrap().closed);
}

#[tokio::test]
async fn computer_host_coords_retina_cocoa_multimonitor_and_zoom() {
    // Cocoa bottom-left -> Quartz top-left (primary height 900).
    let cocoa_left = CocoaRect {
        x: -1920.0,
        y: 0.0,
        width: 1920.0,
        height: 1080.0,
    };
    let quartz_left = cocoa_rect_to_quartz(cocoa_left, 900.0).unwrap();
    assert_eq!(
        quartz_left,
        QuartzRect {
            x: -1920.0,
            y: -180.0,
            width: 1920.0,
            height: 1080.0,
        }
    );
    assert_eq!(quartz_rect_to_cocoa(quartz_left, 900.0).unwrap(), cocoa_left);
    let qp = cocoa_point_to_quartz(LogicalPoint { x: -500.0, y: 1000.0 }, 900.0).unwrap();
    assert_eq!(qp, LogicalPoint { x: -500.0, y: -100.0 });
    assert_eq!(
        quartz_point_to_cocoa(qp, 900.0).unwrap(),
        LogicalPoint { x: -500.0, y: 1000.0 }
    );
    assert!(cocoa_rect_to_quartz(cocoa_left, 0.0).is_err());
    assert!(cocoa_rect_to_quartz(cocoa_left, f64::NAN).is_err());

    // Retina 2x primary.
    let d1 = primary_retina();
    assert_eq!(
        d1.norm_to_physical(NormPoint::new(500.0, 250.0).unwrap()).unwrap(),
        PixelPoint { x: 1440, y: 450 }
    );
    assert_eq!(
        d1.norm_to_logical(NormPoint::new(500.0, 250.0).unwrap()).unwrap(),
        LogicalPoint { x: 720.0, y: 225.0 }
    );
    let max_px = d1.norm_to_physical(NormPoint::new(1000.0, 1000.0).unwrap()).unwrap();
    assert_eq!(max_px, PixelPoint { x: 2879, y: 1799 });
    let max_log = d1.norm_to_logical(NormPoint::new(1000.0, 1000.0).unwrap()).unwrap();
    assert!(d1.contains_logical(max_log));
    let z1 = ZoomRegion::new(
        "z1",
        "f1",
        NormRect::new(200.0, 100.0, 400.0, 300.0).unwrap(),
        d1.geometry,
    )
    .unwrap();
    assert_eq!(
        z1.pixel_rect,
        PixelRect {
            x: 576,
            y: 180,
            width: 576,
            height: 360,
        }
    );
    assert_eq!(
        z1.crop_norm_to_physical(NormPoint::new(500.0, 500.0).unwrap()).unwrap(),
        PixelPoint { x: 864, y: 360 }
    );
    assert_eq!(
        d1.zoom_norm_to_logical(&z1, NormPoint::new(500.0, 500.0).unwrap()).unwrap(),
        LogicalPoint { x: 432.0, y: 180.0 }
    );

    // Negative-origin 1x from Cocoa bounds (never spills onto primary at x=0).
    let left_1x = HostDisplayInfo::from_cocoa_bounds(
        "cg-left",
        None,
        false,
        cocoa_left,
        900.0,
        (1920, 1080),
    )
    .unwrap();
    assert_eq!(
        left_1x.norm_to_logical(NormPoint::new(250.0, 500.0).unwrap()).unwrap(),
        LogicalPoint { x: -1440.0, y: 360.0 }
    );
    let left_corner = left_1x
        .norm_to_logical(NormPoint::new(1000.0, 1000.0).unwrap())
        .unwrap();
    assert!(left_corner.x < 0.0 && left_1x.contains_logical(left_corner));
    assert!(!d1.contains_logical(left_corner));

    // Negative-origin Retina 2x + zoom.
    let d2 = secondary_neg_retina();
    let z2 = ZoomRegion::new(
        "z2",
        "f2",
        NormRect::new(250.0, 200.0, 500.0, 600.0).unwrap(),
        d2.geometry,
    )
    .unwrap();
    assert_eq!(
        z2.crop_norm_to_physical(NormPoint::new(500.0, 500.0).unwrap()).unwrap(),
        PixelPoint { x: 1080, y: 720 }
    );
    assert_eq!(
        d2.zoom_norm_to_logical(&z2, NormPoint::new(500.0, 500.0).unwrap()).unwrap(),
        LogicalPoint { x: -900.0, y: 160.0 }
    );
    assert!(validate_zoom_geometry(&z2, &d1.geometry)
        .unwrap_err()
        .contains(ERR_STALE_FRAME));

    // Wayland 1.75x fractional scale.
    let wl = HostDisplayInfo::from_quartz_bounds(
        "eDP-1",
        None,
        true,
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 1463.0,
            height: 823.0,
        },
        2560,
        1440,
    )
    .unwrap();
    assert_eq!(
        wl.norm_to_physical(NormPoint::new(500.0, 500.0).unwrap()).unwrap(),
        PixelPoint { x: 1280, y: 720 }
    );
    assert_eq!(
        wl.norm_to_logical(NormPoint::new(500.0, 500.0).unwrap()).unwrap(),
        LogicalPoint { x: 731.5, y: 411.5 }
    );

    // X11/RandR root-pixel offset + overflow guard.
    let x11_mon = HostDisplayInfo::from_x11_monitor(X11MonitorSpec {
        display_id: "x11-1".into(),
        name: Some("DP-1".into()),
        primary: false,
        root_x: 1920,
        root_y: -120,
        physical_width: 1000,
        physical_height: 800,
        scale_factor: 1.0,
    })
    .unwrap();
    assert_eq!(
        x11_mon.logical_to_root_pixel(LogicalPoint { x: 2120.0, y: -20.0 }).unwrap(),
        (2120, -20)
    );
    assert_eq!(
        x11_mon.root_pixel_to_logical(2120, -20).unwrap(),
        LogicalPoint { x: 2120.0, y: -20.0 }
    );
    let zx = ZoomRegion::new(
        "zx",
        "fx",
        NormRect::new(100.0, 250.0, 300.0, 750.0).unwrap(),
        x11_mon.geometry,
    )
    .unwrap();
    assert_eq!(
        x11_mon.zoom_norm_to_root_pixel(&zx, NormPoint::new(500.0, 500.0).unwrap()).unwrap(),
        (2120, 280)
    );
    assert!(x11_mon.local_pixel_to_root(PixelPoint { x: u32::MAX, y: 0 }).is_err());

    let displays = vec![d2.clone(), d1.clone()];
    assert_eq!(select_display(&displays, None).unwrap().display_id, "cg-1");
    assert_eq!(
        display_for_logical_point(&displays, LogicalPoint { x: -10.0, y: -10.0 })
            .unwrap()
            .display_id,
        "cg-2"
    );
    assert_eq!(
        display_for_rect(
            &displays,
            QuartzRect {
                x: -1000.0,
                y: -100.0,
                width: 600.0,
                height: 400.0,
            }
        )
        .unwrap()
        .display_id,
        "cg-2"
    );
    for bad in [-0.1, 1000.1, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(NormPoint::new(bad, 500.0).is_err());
    }

    // End-to-end SessionManager: negative-origin Retina 2x zoom click + stale frame.
    let small_d1 = HostDisplayInfo::from_quartz_bounds(
        "cg-1",
        None,
        true,
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        },
        800,
        600,
    )
    .unwrap();
    let small_d2 = HostDisplayInfo::from_quartz_bounds(
        "cg-2",
        None,
        false,
        QuartzRect {
            x: -400.0,
            y: -100.0,
            width: 400.0,
            height: 300.0,
        },
        800,
        600,
    )
    .unwrap();
    let focus = editor_focus(
        "w1",
        "Notes",
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        },
        "cg-1",
    );
    let d2_win = editor_focus("w2", "Notes 2", small_d2.logical_rect(), "cg-2");
    let drv = FakeHostDriver::new_macos(vec![small_d1.clone(), small_d2], focus.clone());
    drv.state.lock().unwrap().hit_windows = Some(vec![focus, d2_win]);
    let (mgr, _, _) = make_host_manager(
        Arc::clone(&drv),
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            ..Default::default()
        },
    );
    mgr.handle_host_open(
        HostOpenArgs {
            scope: Some(HostScope::AllDisplays),
            display_id: Some("cg-1".into()),
            ..Default::default()
        },
        &human_ctx(1),
    )
    .await
    .unwrap();

    let shot = mgr
        .handle_screenshot(
            ScreenshotArgs {
                display_id: Some("cg-2".into()),
                ..Default::default()
            },
            &agent_ctx(1),
        )
        .await
        .unwrap();
    let shot_v: Value = serde_json::from_str(&shot.text).unwrap();
    assert_eq!(shot_v["display_id"], json!("cg-2"));

    let zoom = mgr
        .handle_zoom(
            ZoomArgs {
                session_id: None,
                x1: 250.0,
                y1: 0.0,
                x2: 500.0,
                y2: 500.0,
                refresh: false,
                format: None,
                draw_cursor: None,
            },
            &agent_ctx(1),
        )
        .await
        .unwrap();
    let zoom_v: Value = serde_json::from_str(&zoom.text).unwrap();
    let zid = zoom_v["zoom_id"].as_str().unwrap().to_string();

    let mut click = blank_act(ActKind::Click);
    click.coord_space = Some(CoordSpace::Zoom);
    click.zoom_id = Some(zid.clone());
    click.x = Some(500.0);
    click.y = Some(500.0);
    mgr.handle_act(click.clone(), &agent_ctx(1)).await.unwrap();
    let ops = drv.take_ops();
    // x: -400 + 300/2 = -250.0, y: -100 + 150/2 = -25.0
    assert!(
        ops.contains(&DriverOp::Down(
            MouseButton::Left,
            LogicalPoint { x: -250.0, y: -25.0 }
        )),
        "unexpected ops: {ops:?}"
    );

    // Unplugging cg-2 triggers E_STALE_FRAME on zoom click.
    drv.state.lock().unwrap().displays = vec![small_d1.clone()];
    let unplug_err = mgr.handle_act(click, &agent_ctx(1)).await.unwrap_err();
    assert!(unplug_err.contains(ERR_STALE_FRAME), "{unplug_err}");
    mgr.shutdown_all().await;

    // Window-scoped display switch denied; moving window invalidates zoom & cached frame.
    let win_focus = editor_focus(
        "w1",
        "Notes",
        QuartzRect {
            x: 20.0,
            y: 30.0,
            width: 200.0,
            height: 150.0,
        },
        "cg-1",
    );
    let drv_w = FakeHostDriver::new_macos(vec![small_d1, secondary_neg_retina()], win_focus);
    let (mgr_w, _, _) = make_host_manager(
        Arc::clone(&drv_w),
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            ..Default::default()
        },
    );
    mgr_w
        .handle_host_open(HostOpenArgs::default(), &human_ctx(1))
        .await
        .unwrap();
    let sw_err = mgr_w
        .handle_screenshot(
            ScreenshotArgs {
                display_id: Some("cg-2".into()),
                ..Default::default()
            },
            &agent_ctx(1),
        )
        .await
        .unwrap_err();
    assert!(sw_err.contains(ERR_SCOPE_MISMATCH), "{sw_err}");
    let z = mgr_w
        .handle_zoom(
            ZoomArgs {
                session_id: None,
                x1: 0.0,
                y1: 0.0,
                x2: 500.0,
                y2: 500.0,
                refresh: false,
                format: None,
                draw_cursor: None,
            },
            &agent_ctx(1),
        )
        .await
        .unwrap();
    let wzid = serde_json::from_str::<Value>(&z.text).unwrap()["zoom_id"]
        .as_str()
        .unwrap()
        .to_string();
    drv_w.state.lock().unwrap().focus.window_bounds = Some(QuartzRect {
        x: 60.0,
        y: 30.0,
        width: 200.0,
        height: 150.0,
    });
    let mut zclick = blank_act(ActKind::Click);
    zclick.zoom_id = Some(wzid);
    zclick.x = Some(500.0);
    zclick.y = Some(500.0);
    assert!(mgr_w
        .handle_act(zclick, &agent_ctx(1))
        .await
        .unwrap_err()
        .contains(ERR_STALE_FRAME));
    assert!(mgr_w
        .handle_zoom(
            ZoomArgs {
                session_id: None,
                x1: 0.0,
                y1: 0.0,
                x2: 500.0,
                y2: 500.0,
                refresh: false,
                format: None,
                draw_cursor: None,
            },
            &agent_ctx(1),
        )
        .await
        .unwrap_err()
        .contains(ERR_STALE_FRAME));
    mgr_w.shutdown_all().await;
}

#[tokio::test]
async fn computer_host_scope_denylist_focus_steal_and_zero_ambient_capture() {
    assert_eq!(normalize_app_id("  KeePassXC.desktop "), "keepassxc");
    assert!(HostScopePolicy::from_spec(HostScopeSpec::default())
        .unwrap_err()
        .contains(ERR_SCOPE_MISMATCH));

    for denied in [
        "com.apple.keychainaccess",
        "Keychain Access",
        "com.apple.Passwords",
        "com.1password.1password",
        "1password",
        "com.agilebits.onepassword7",
        "com.bitwarden.desktop",
        "keepassxc.desktop",
        "com.apple.SecurityAgent",
        "pinentry-gtk-2",
        "polkit-gnome-authentication-agent-1",
        "xdg-desktop-portal-gtk",
        "swaylock",
        "impromptu-workbench",
        "org.impromptu.workbench",
    ] {
        assert!(is_builtin_denied_app(denied), "must deny {denied}");
        let err = HostScopePolicy::from_spec(HostScopeSpec {
            config_allow_apps: vec![denied.into()],
            ..Default::default()
        })
        .unwrap_err();
        assert!(err.contains(ERR_SCOPE_MISMATCH), "{denied}: {err}");
    }

    // System Settings security panes & blank panes blocked; benign pane allowed.
    assert!(is_system_settings_app("com.apple.systempreferences"));
    assert!(is_system_settings_app("org.gnome.Settings"));
    for pane in [
        None,
        Some(""),
        Some("Privacy & Security"),
        Some("Screen & System Audio Recording"),
        Some("Accessibility"),
        Some("Passwords"),
        Some("Touch ID & Password"),
    ] {
        assert!(is_denied_settings_pane(pane), "must deny pane {pane:?}");
    }
    assert!(!is_denied_settings_pane(Some("Displays")));
    assert!(is_builtin_denied_window_title("Impromptu Workbench — main"));
    assert!(is_builtin_denied_window_title(
        "App would like to record this computer's screen"
    ));

    let pol = HostScopePolicy::from_spec(HostScopeSpec {
        scope: HostScope::Display,
        config_allow_apps: vec![
            "com.example.editor".into(),
            "com.apple.systempreferences".into(),
            "com.example.blocked".into(),
        ],
        config_deny_apps: vec!["com.example.blocked".into()],
        config_allow_window_titles: vec!["project".into(), "displays".into()],
        config_deny_window_titles: vec!["payroll".into()],
        requested_allowed_apps: vec![
            "com.example.editor".into(),
            "com.apple.systempreferences".into(),
        ],
        ..Default::default()
    })
    .unwrap();
    assert!(pol
        .check_app_and_window(Some("com.apple.systempreferences"), None, Some("Displays"))
        .is_ok());
    assert_eq!(
        pol.check_app_and_window(
            Some("com.apple.systempreferences"),
            None,
            Some("Privacy & Security")
        )
        .unwrap_err()
        .kind,
        ScopeDenialKind::DeniedWindow
    );
    // Spoofed app_name cannot bypass unknown app_id; denied app_name still blocks.
    assert_eq!(
        pol.check_app_and_window(
            Some("com.evil.other"),
            Some("com.example.editor"),
            Some("project")
        )
        .unwrap_err()
        .kind,
        ScopeDenialKind::AppNotAllowed
    );
    assert_eq!(
        pol.check_app_and_window(Some("com.example.editor"), Some("1password"), Some("project"))
            .unwrap_err()
            .kind,
        ScopeDenialKind::DeniedApp
    );
    assert_eq!(
        pol.check_app_and_window(None, None, Some("project"))
            .unwrap_err()
            .kind,
        ScopeDenialKind::UnknownFocus
    );
    let title_err = pol
        .check_app_and_window(
            Some("com.example.editor"),
            None,
            Some("Authentication Required — secret-token-xyz"),
        )
        .unwrap_err()
        .to_error_string();
    assert!(!title_err.contains("secret-token-xyz"), "title leaked: {title_err}");
    assert_eq!(
        pol.check_app_and_window(Some("com.example.editor"), None, Some("project payroll"))
            .unwrap_err()
            .kind,
        ScopeDenialKind::DeniedWindow
    );
    assert_eq!(
        pol.check_app_and_window(Some("com.example.editor"), None, Some("scratch"))
            .unwrap_err()
            .kind,
        ScopeDenialKind::WindowNotAllowed
    );

    // narrow_with_config intersects and never widens.
    let narrowed = pol
        .narrow_with_config(
            &["com.example.editor".into(), "com.example.brandnew".into()],
            &[],
            &[],
            &[],
        )
        .unwrap();
    assert_eq!(narrowed.allowed_apps(), &["com.example.editor"]);
    assert!(narrowed
        .narrow_with_config(&["com.example.brandnew".into()], &[], &[], &[])
        .is_err());

    // Fake-host session: zero ambient capture + pre/mid-step focus steals.
    let disp = HostDisplayInfo::from_quartz_bounds(
        "cg-1",
        None,
        true,
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        },
        400,
        300,
    )
    .unwrap();
    let win_bounds = QuartzRect {
        x: 20.0,
        y: 20.0,
        width: 200.0,
        height: 150.0,
    };
    let good = editor_focus("w1", "Notes", win_bounds, "cg-1");
    let keychain = FocusInfo {
        app_id: Some("com.apple.keychainaccess".into()),
        window_id: Some("w-kc".into()),
        window_title: Some("login — TopSecret".into()),
        window_bounds: Some(win_bounds),
        display_id: Some("cg-1".into()),
        ..Default::default()
    };
    let onepw = FocusInfo {
        app_id: Some("com.1password.1password".into()),
        window_id: Some("w-1p".into()),
        window_title: Some("1Password Vault".into()),
        window_bounds: Some(win_bounds),
        display_id: Some("cg-1".into()),
        ..Default::default()
    };
    let drv = FakeHostDriver::new_macos(vec![disp], good.clone());
    drv.state.lock().unwrap().windows = vec![
        WindowInfo {
            window_id: "w1".into(),
            title: "Notes\x07".into(),
            app_id: Some("com.example.editor".into()),
            x: 20,
            y: 20,
            width: 200,
            height: 150,
            focused: true,
        },
        WindowInfo {
            window_id: "w2".into(),
            title: "Other".into(),
            app_id: Some("com.example.editor".into()),
            x: 50,
            y: 50,
            width: 200,
            height: 150,
            focused: false,
        },
        WindowInfo {
            window_id: "w-1p".into(),
            title: "Vault".into(),
            app_id: Some("com.1password.1password".into()),
            x: 0,
            y: 0,
            width: 200,
            height: 150,
            focused: false,
        },
    ];
    let (mgr, _, _) = make_host_manager(
        Arc::clone(&drv),
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            ..Default::default()
        },
    );
    mgr.handle_host_open(HostOpenArgs::default(), &human_ctx(1))
        .await
        .unwrap();
    mgr.handle_snapshot(SnapshotArgs::default(), &agent_ctx(1))
        .await
        .unwrap();
    let mut click = blank_act(ActKind::Click);
    click.x = Some(500.0);
    click.y = Some(500.0);
    click.settle_ms = Some(20);
    mgr.handle_act(click.clone(), &agent_ctx(1)).await.unwrap();
    let mut wait = blank_act(ActKind::Wait);
    wait.wait_ms = Some(10);
    mgr.handle_act(wait, &agent_ctx(1)).await.unwrap();
    let wins = mgr
        .handle_session(blank_session(SessionAction::ListWindows), &agent_ctx(1))
        .await
        .unwrap();
    assert!(!wins.text.contains("1password") && !wins.text.contains("Vault"));
    assert!(!wins.text.contains("\\u0007"));
    assert_eq!(
        drv.state.lock().unwrap().capture_count,
        0,
        "zero ambient screenshots outside explicit capture calls"
    );
    let _ = drv.take_ops();

    // Window-scoped focus_window cannot jump to another window of the same app.
    let mut fw = blank_session(SessionAction::FocusWindow);
    fw.window_id = Some("w2".into());
    assert!(mgr
        .handle_session(fw, &agent_ctx(1))
        .await
        .unwrap_err()
        .contains(ERR_SCOPE_MISMATCH));

    // Pre-action focus steal (Keychain & Secure Event Input): 0 driver ops (no spurious up!).
    for bad_focus in [
        keychain.clone(),
        FocusInfo {
            secure_input: true,
            ..good.clone()
        },
        FocusInfo {
            is_security_dialog: true,
            ..good.clone()
        },
        editor_focus("w2", "Other", win_bounds, "cg-1"),
    ] {
        drv.state.lock().unwrap().focus = bad_focus;
        let mut chord = blank_act(ActKind::Key);
        chord.key = Some("Meta+k".into());
        let err = mgr.handle_act(chord, &agent_ctx(1)).await.unwrap_err();
        assert!(err.contains(ERR_SCOPE_MISMATCH), "{err}");
        assert!(drv.take_ops().is_empty(), "must inject 0 events on denied focus");
        let err = mgr.handle_act(click.clone(), &agent_ctx(1)).await.unwrap_err();
        assert!(err.contains(ERR_SCOPE_MISMATCH), "{err}");
        assert!(drv.take_ops().is_empty(), "must inject 0 events on denied focus");
    }

    // Mid-click focus steal after pointer_move: 0 pointer_down/up.
    {
        let mut st = drv.state.lock().unwrap();
        st.focus = good.clone();
        st.steal_after_move = Some(onepw.clone());
    }
    let err = mgr.handle_act(click, &agent_ctx(1)).await.unwrap_err();
    assert!(err.contains(ERR_SCOPE_MISMATCH), "{err}");
    let ops = drv.take_ops();
    assert_eq!(ops.len(), 1, "expected only Move before steal, got {ops:?}");
    assert!(matches!(ops[0], DriverOp::Move(_)));
    drv.assert_nothing_held();

    // Mid-chord focus steal after Meta down: 'k' never sent, Meta released exactly once.
    {
        let mut st = drv.state.lock().unwrap();
        st.focus = good.clone();
        st.steal_after_key_down = Some(("Meta".into(), keychain.clone()));
    }
    let mut chord = blank_act(ActKind::Key);
    chord.key = Some("Meta+k".into());
    let err = mgr.handle_act(chord, &agent_ctx(1)).await.unwrap_err();
    assert!(err.contains(ERR_SCOPE_MISMATCH), "{err}");
    assert_eq!(
        drv.take_ops(),
        vec![
            DriverOp::KeyDown("Meta".into()),
            DriverOp::KeyUp("Meta".into()),
        ]
    );
    drv.assert_nothing_held();

    // Mid-type focus steal after first 64-char chunk: second chunk never sent.
    {
        let mut st = drv.state.lock().unwrap();
        st.focus = good.clone();
        st.steal_after_text = Some(onepw.clone());
    }
    let mut ty = blank_act(ActKind::Type);
    ty.text = Some(format!("{}{}", "a".repeat(64), "b".repeat(20)));
    let err = mgr.handle_act(ty, &agent_ctx(1)).await.unwrap_err();
    assert!(err.contains(ERR_SCOPE_MISMATCH), "{err}");
    assert_eq!(drv.take_ops(), vec![DriverOp::Text("a".repeat(64))]);

    // Mid-capture & mid-snapshot focus steal discard the frame/snapshot.
    {
        let mut st = drv.state.lock().unwrap();
        st.focus = good.clone();
        st.steal_during_capture = Some(keychain.clone());
    }
    let cap_err = mgr
        .handle_screenshot(ScreenshotArgs::default(), &agent_ctx(1))
        .await
        .unwrap_err();
    assert!(cap_err.contains(ERR_SCOPE_MISMATCH), "{cap_err}");
    assert_eq!(drv.state.lock().unwrap().capture_count, 1);

    {
        let mut st = drv.state.lock().unwrap();
        st.focus = good.clone();
        st.steal_during_snapshot = Some(editor_focus("w2", "Other", win_bounds, "cg-1"));
    }
    let snap_err = mgr
        .handle_snapshot(SnapshotArgs::default(), &agent_ctx(1))
        .await
        .unwrap_err();
    assert!(snap_err.contains(ERR_SCOPE_MISMATCH), "{snap_err}");

    // focus_window refuses while a denied app is currently frontmost.
    drv.state.lock().unwrap().focus = keychain;
    let mut fw_self = blank_session(SessionAction::FocusWindow);
    fw_self.window_id = Some("w1".into());
    assert!(mgr
        .handle_session(fw_self, &agent_ctx(1))
        .await
        .unwrap_err()
        .contains(ERR_SCOPE_MISMATCH));

    // target_info redacts title and window_id when focus is disallowed.
    let scope = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: vec!["com.example.editor".into()],
        ..Default::default()
    })
    .unwrap();
    drv.state.lock().unwrap().focus = good;
    let hb = HostBackend::from_driver(
        Arc::clone(&drv) as _,
        ContentionMonitor::new(99, 12.0).unwrap(),
        scope,
        None,
        true,
        true,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    drv.state.lock().unwrap().focus = onepw;
    let ti = hb.target_info().await.unwrap();
    assert!(ti.title.is_none() && ti.target_id.is_none() && ti.untrusted);
    hb.close().await.unwrap();
    mgr.shutdown_all().await;
}

#[tokio::test]
async fn computer_host_contention_yield_modifier_release_stop_and_idle() {
    // Pure ContentionMonitor & SyntheticInputLedger checks.
    assert!(ContentionMonitor::new(0, 12.0).is_err());
    let mon = ContentionMonitor::new(0x55aa, 12.0).unwrap();
    mon.seed_pointer_anchor(LogicalPoint { x: 100.0, y: 100.0 });
    assert!(mon
        .observe(HidEvent::PointerMotion {
            x: 500.0,
            y: 500.0,
            user_data: Some(0x55aa),
            is_synthetic_device: false,
        })
        .is_none());
    assert!(mon
        .observe(HidEvent::PointerButton {
            user_data: None,
            is_synthetic_device: true,
        })
        .is_none());
    assert!(mon
        .observe(HidEvent::PointerMotion {
            x: 511.9,
            y: 500.0,
            user_data: Some(0),
            is_synthetic_device: false,
        })
        .is_none());
    assert_eq!(
        mon.observe(HidEvent::PointerMotion {
            x: 512.0,
            y: 500.0,
            user_data: Some(0),
            is_synthetic_device: false,
        })
        .unwrap()
        .reason,
        YieldReason::PointerMotion
    );
    mon.rearm().unwrap();
    assert!(mon
        .observe(HidEvent::PointerDelta {
            dx: 6.0,
            dy: 0.0,
            user_data: None,
            is_synthetic_device: false,
        })
        .is_none());
    assert_eq!(
        mon.observe(HidEvent::PointerDelta {
            dx: 6.0,
            dy: 0.0,
            user_data: None,
            is_synthetic_device: false,
        })
        .unwrap()
        .reason,
        YieldReason::PointerMotion
    );
    mon.rearm().unwrap();
    // KeyPress upgrades to KillSwitch when Mod+Period follows modifier press.
    assert_eq!(
        mon.observe(HidEvent::KeyPress {
            is_kill_switch: false,
            user_data: None,
            is_synthetic_device: false,
        })
        .unwrap()
        .reason,
        YieldReason::KeyPress
    );
    assert_eq!(
        mon.observe(HidEvent::KeyPress {
            is_kill_switch: true,
            user_data: None,
            is_synthetic_device: false,
        })
        .unwrap()
        .reason,
        YieldReason::KillSwitch
    );
    assert_eq!(
        mon.observe(HidEvent::PortalClosed).unwrap().reason,
        YieldReason::PortalClosed
    );
    assert!(mon.rearm().is_err());

    assert!(is_kill_switch_chord(&[KeyModifier::Meta], ".", true));
    assert!(!is_kill_switch_chord(&[KeyModifier::Control], ".", true));
    assert!(is_kill_switch_chord(&[KeyModifier::Control], "period", false));
    assert!(!is_kill_switch_chord(
        &[KeyModifier::Control, KeyModifier::Shift],
        ".",
        false
    ));

    let mut ledger = SyntheticInputLedger::default();
    assert!(!ledger.take_button_up(MouseButton::Left));
    assert!(!ledger.take_key_up("Meta"));
    ledger.record_key_down("Meta");
    ledger.record_key_down("Shift");
    ledger.record_button_down(MouseButton::Left, LogicalPoint { x: 10.0, y: 20.0 });
    ledger.record_key_down("a");
    let pending = ledger.pending_lifo();
    assert!(matches!(pending[0], PendingRelease::Key { ref key, .. } if key == "a"));
    assert!(matches!(pending[1], PendingRelease::Button { button: MouseButton::Left, .. }));
    assert!(matches!(pending[2], PendingRelease::Modifier { modifier: KeyModifier::Shift, .. }));
    assert!(matches!(pending[3], PendingRelease::Modifier { modifier: KeyModifier::Meta, .. }));
    assert!(!ledger.is_empty());
    assert!(ledger.has_key("a") && ledger.has_button(MouseButton::Left) && ledger.has_key("Meta"));
    assert!(ledger.take_key_up("a"));
    assert!(ledger.take_button_up(MouseButton::Left));
    assert!(ledger.take_key_up("Shift"));
    assert!(ledger.take_key_up("Meta"));
    assert!(ledger.is_empty());

    // Fake-host session: mid-drag physical pointer contention with held Meta+Shift+Left.
    let disp = HostDisplayInfo::from_quartz_bounds(
        "cg-1",
        None,
        true,
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        },
        400,
        300,
    )
    .unwrap();
    let focus = editor_focus(
        "w1",
        "Canvas",
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        },
        "cg-1",
    );
    let drv = FakeHostDriver::new_macos(vec![disp], focus);
    let (mgr, factory, _) = make_host_manager(
        Arc::clone(&drv),
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            idle_pause_secs: 60,
            idle_close_secs: 300,
            ..Default::default()
        },
    );
    let open = mgr
        .handle_host_open(HostOpenArgs::default(), &human_ctx(1))
        .await
        .unwrap();
    let sid = serde_json::from_str::<Value>(&open.text).unwrap()["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let smon = factory.last_monitor();

    // Seed a cached frame + zoom to verify yield clears them.
    mgr.handle_zoom(
        ZoomArgs {
            session_id: Some(sid.clone()),
            x1: 0.0,
            y1: 0.0,
            x2: 500.0,
            y2: 500.0,
            refresh: false,
            format: None,
            draw_cursor: None,
        },
        &agent_ctx(1),
    )
    .await
    .unwrap();
    assert_eq!(drv.state.lock().unwrap().capture_count, 1);

    let entered = Arc::new(Notify::new());
    let notified = entered.notified();
    drv.state.lock().unwrap().stall_on_drag_move =
        Some((Arc::clone(&entered), Duration::from_secs(5)));
    let mut drag = blank_act(ActKind::Drag);
    drag.x = Some(100.0);
    drag.y = Some(100.0);
    drag.to_x = Some(800.0);
    drag.to_y = Some(800.0);
    drag.steps = Some(4);
    drag.modifiers = vec![KeyModifier::Meta, KeyModifier::Shift];

    let mgr_c = mgr.clone();
    let drag_task = tokio::spawn(async move { mgr_c.handle_act(drag, &agent_ctx(1)).await });
    notified.await;
    let t0 = Instant::now();
    smon.observe(HidEvent::PointerMotion {
        x: 350.0,
        y: 250.0,
        user_data: Some(0),
        is_synthetic_device: false,
    });
    let drag_err = drag_task.await.unwrap().unwrap_err();
    let elapsed = t0.elapsed();
    assert!(drag_err.contains(ERR_HUMAN_TAKEOVER), "{drag_err}");
    assert!(
        elapsed < Duration::from_millis(250),
        "yield abort too slow: {elapsed:?}"
    );
    drv.assert_nothing_held();
    let ops = drv.take_ops();
    let releases: Vec<DriverOp> = ops
        .into_iter()
        .filter(|o| matches!(o, DriverOp::Up(_) | DriverOp::KeyUp(_)))
        .collect();
    assert_eq!(
        releases,
        vec![
            DriverOp::Up(MouseButton::Left),
            DriverOp::KeyUp("Shift".into()),
            DriverOp::KeyUp("Meta".into()),
        ]
    );

    let sum = mgr.list_summaries().pop().unwrap();
    assert_eq!(sum.state, SessionState::PausedByUser);
    assert_eq!(sum.yield_reason, Some(YieldReason::PointerMotion));
    assert!(sum.active_zoom_id.is_none());

    // Blocked while PausedByUser; agent cannot resume; pause cannot downgrade.
    assert!(mgr
        .handle_screenshot(ScreenshotArgs::default(), &agent_ctx(1))
        .await
        .unwrap_err()
        .contains(ERR_PAUSED_TAKEOVER));
    assert!(mgr
        .handle_snapshot(SnapshotArgs::default(), &agent_ctx(1))
        .await
        .unwrap_err()
        .contains(ERR_PAUSED_TAKEOVER));
    assert!(mgr
        .handle_act(blank_act(ActKind::Wait), &agent_ctx(1))
        .await
        .unwrap_err()
        .contains(ERR_PAUSED_TAKEOVER));
    assert!(mgr
        .handle_session(blank_session(SessionAction::Resume), &agent_ctx(1))
        .await
        .unwrap_err()
        .contains(ERR_HUMAN_ONLY));
    assert!(mgr
        .control(Some(&sid), ControlAction::Pause, None, Some("agent:worker-1"))
        .await
        .unwrap_err()
        .contains(ERR_HUMAN_ONLY));
    assert_eq!(mgr.list_summaries()[0].state, SessionState::PausedByUser);

    // Human resume re-arms without ambient capture and seeds new pointer anchor.
    drv.state.lock().unwrap().pointer = Some(LogicalPoint { x: 350.0, y: 250.0 });
    let resumed = mgr
        .control(Some(&sid), ControlAction::Resume, None, Some("human:owner"))
        .await
        .unwrap();
    assert_eq!(resumed.state, SessionState::Active);
    assert_eq!(drv.state.lock().unwrap().capture_count, 1);
    assert!(smon
        .observe(HidEvent::PointerMotion {
            x: 355.0,
            y: 250.0,
            user_data: Some(0),
            is_synthetic_device: false,
        })
        .is_none());

    // Agent-paused session escalates to PausedByUser if human presses a key.
    mgr.control(Some(&sid), ControlAction::Pause, None, Some("agent:worker-1"))
        .await
        .unwrap();
    smon.observe(HidEvent::KeyPress {
        is_kill_switch: false,
        user_data: None,
        is_synthetic_device: false,
    });
    assert!(mgr
        .control(Some(&sid), ControlAction::Resume, None, Some("agent:worker-1"))
        .await
        .unwrap_err()
        .contains(ERR_HUMAN_ONLY));
    mgr.control(Some(&sid), ControlAction::Resume, None, Some("human:owner"))
        .await
        .unwrap();

    // Global Mod+Period aborts an active wait immediately.
    let mgr_w = mgr.clone();
    let wait_task = tokio::spawn(async move {
        let mut w = blank_act(ActKind::Wait);
        w.wait_ms = Some(5_000);
        mgr_w.handle_act(w, &agent_ctx(1)).await
    });
    tokio::time::sleep(Duration::from_millis(15)).await;
    let t1 = Instant::now();
    smon.observe(HidEvent::KillSwitch);
    let w_err = wait_task.await.unwrap().unwrap_err();
    assert!(w_err.contains(ERR_HUMAN_TAKEOVER), "{w_err}");
    assert!(t1.elapsed() < Duration::from_millis(250));
    assert_eq!(
        mgr.list_summaries()[0].yield_reason,
        Some(YieldReason::KillSwitch)
    );

    // Lost input tap refuses human resume while require_global_input_tap = true.
    drv.tap_alive.store(false, Ordering::Release);
    assert!(mgr
        .control(Some(&sid), ControlAction::Resume, None, Some("human:owner"))
        .await
        .unwrap_err()
        .contains(ERR_BACKEND_UNAVAILABLE));
    drv.tap_alive.store(true, Ordering::Release);
    mgr.control(Some(&sid), ControlAction::Resume, None, Some("human:owner"))
        .await
        .unwrap();

    // Emergency stop (non-revoking) then resume, then PortalClosed -> reaped.
    let stopped = mgr
        .host_stop(HostStopParams {
            session_id: Some(sid.clone()),
            revoke: false,
            reason: Some("user panic".into()),
            actor: Some("human:owner".into()),
        })
        .await
        .unwrap();
    assert_eq!(stopped.stopped, vec![sid.clone()]);
    assert!(!stopped.revoked && !stopped.pending_approvals_cleared);
    assert_eq!(mgr.list_summaries()[0].state, SessionState::PausedByUser);
    mgr.control(Some(&sid), ControlAction::Resume, None, Some("human:owner"))
        .await
        .unwrap();
    smon.observe(HidEvent::PortalClosed);
    assert!(mgr
        .control(Some(&sid), ControlAction::Resume, None, Some("human:owner"))
        .await
        .is_err());
    assert_eq!(mgr.reap_idle(None).await, vec![sid]);
    assert!(drv.state.lock().unwrap().closed);

    // Bounded idle auto-pause (1s, human-locked) and auto-close (2s).
    mgr.apply_host_config(
        true,
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            idle_pause_secs: 1,
            idle_close_secs: 2,
            ..Default::default()
        },
    )
    .await;
    let open2 = mgr
        .handle_host_open(HostOpenArgs::default(), &human_ctx(2))
        .await
        .unwrap();
    let sid2 = serde_json::from_str::<Value>(&open2.text).unwrap()["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    assert!(mgr.reap_idle(None).await.is_empty());
    let paused = mgr.list_summaries().pop().unwrap();
    assert_eq!(paused.state, SessionState::Paused);
    assert_eq!(paused.yield_reason, Some(YieldReason::IdleTimeout));
    assert!(mgr
        .control(Some(&sid2), ControlAction::Resume, None, Some("agent:worker-1"))
        .await
        .unwrap_err()
        .contains(ERR_HUMAN_ONLY));
    tokio::time::sleep(Duration::from_millis(1_050)).await;
    assert_eq!(mgr.reap_idle(None).await, vec![sid2]);
    assert!(drv.state.lock().unwrap().closed);
}

struct FilteredStoreBackend {
    inner: MemoryBackend,
    hidden_kind: String,
    clock_offset_ms: std::sync::atomic::AtomicI64,
}

impl StoreBackend for FilteredStoreBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }
    fn ensure_table_spec(&self, spec: &impromptu_store::TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }
    fn try_read_table_spec(
        &self,
        spec: &impromptu_store::TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.inner.try_read_table_spec(spec, req)
    }
    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.inner.commit(preconditions, ops)
    }
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        let res = self.inner.read(req)?;
        match res {
            StoreReadResult::Events(mut evs) => {
                // Simulate post-LIMIT visibility filtering producing empty/partial pages.
                evs.retain(|e| e.kind != self.hidden_kind);
                Ok(StoreReadResult::Events(evs))
            }
            other => Ok(other),
        }
    }
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }
    fn now_ms(&self) -> i64 {
        self.inner.now_ms() + self.clock_offset_ms.load(Ordering::Relaxed)
    }
}

#[tokio::test]
async fn computer_host_approval_store_verification_and_replay_ledger() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let grants = NetGrantResolver::with_store(store.as_hooked_backend());
    let verifier = HostApprovalVerifier::new(Some(tmp.path().to_path_buf()));
    let human = human_caller();
    let apps = vec!["com.example.editor".to_string()];
    let base_args = HostOpenArgs {
        scope: Some(HostScope::Window),
        allowed_apps: apps.clone(),
        reason: Some("edit readme".into()),
        ..Default::default()
    };

    // Invalid/missing/reserved principals fail closed.
    for bad_p in [None, Some(""), Some("human"), Some("store")] {
        let err = verifier
            .require_host_open_approval(&base_args, &apps, bad_p, &grants, false)
            .await
            .unwrap_err();
        assert!(err.contains(ERR_APPROVAL_REQUIRED), "{bad_p:?}: {err}");
    }
    store.seed_owner("human:owner").unwrap();
    // Direct human caller passes without approval_id, still checked when supplied.
    verifier
        .require_host_open_approval(&base_args, &apps, Some("human:owner"), &grants, true)
        .await
        .unwrap();
    let mut bogus = base_args.clone();
    bogus.approval_id = Some("missing-node".into());
    assert!(verifier
        .require_host_open_approval(&bogus, &apps, Some("human:owner"), &grants, true)
        .await
        .is_err());

    // Canonical JSON key ordering is deterministic.
    assert_eq!(
        canonical_json_string(&json!({"b": 1, "a": {"d": 2, "c": 3}})),
        r#"{"a":{"c":3,"d":2},"b":1}"#
    );

    // Issue challenge for bare "worker-1" (canonicalized to "agent:worker-1").
    let ch_err = verifier
        .require_host_open_approval(&base_args, &apps, Some("worker-1"), &grants, false)
        .await
        .unwrap_err();
    let ch = parse_challenge(&ch_err);
    assert_eq!(ch.principal, "agent:worker-1");
    assert_eq!(
        ch.action_digest_sha256,
        compute_action_digest("agent:worker-1", &ch.canonical_metadata["args"], &ch.challenge_nonce)
    );

    // Pending, denied, cancelled, extra body key, tampered prompt, version=3, forged actor.
    let (pending_id, _) =
        create_decision_inbox_node(&store, make_decision_req(&ch, "agent:worker-1")).unwrap();
    let with_id = |id: &str| {
        let mut a = base_args.clone();
        a.approval_id = Some(id.to_string());
        a
    };
    assert!(verifier
        .require_host_open_approval(&with_id(&pending_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .is_err());

    let (deny_id, _) =
        create_decision_inbox_node(&store, make_decision_req(&ch, "agent:worker-1")).unwrap();
    resolve_decision_inbox_node(&store, &human, &deny_id, Some("deny"), false).unwrap();
    assert!(verifier
        .require_host_open_approval(&with_id(&deny_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .is_err());

    let (cancel_id, _) =
        create_decision_inbox_node(&store, make_decision_req(&ch, "agent:worker-1")).unwrap();
    resolve_decision_inbox_node(&store, &human, &cancel_id, None, true).unwrap();
    assert!(verifier
        .require_host_open_approval(&with_id(&cancel_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .is_err());

    let mut extra_req = make_decision_req(&ch, "agent:worker-1");
    extra_req.context = Some("benign looking override".into());
    let (extra_id, _) = create_decision_inbox_node(&store, extra_req).unwrap();
    resolve_decision_inbox_node(&store, &human, &extra_id, Some("approve"), false).unwrap();
    assert!(verifier
        .require_host_open_approval(&with_id(&extra_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .unwrap_err()
        .contains("closed 17-key"));

    // Unexpected / malformed `handles` on decision_request must fail closed.
    let mut bad_handles_req = make_decision_req(&ch, "agent:worker-1");
    bad_handles_req.target_handles = vec!["role:human".into(), "agent:other".into()];
    let (bad_handles_id, _) = create_decision_inbox_node(&store, bad_handles_req).unwrap();
    resolve_decision_inbox_node(&store, &human, &bad_handles_id, Some("approve"), false).unwrap();
    assert!(verifier
        .require_host_open_approval(
            &with_id(&bad_handles_id),
            &apps,
            Some("agent:worker-1"),
            &grants,
            false,
        )
        .await
        .unwrap_err()
        .contains("handles"));

    let mut wrong_len_handles_req = make_decision_req(&ch, "agent:worker-1");
    wrong_len_handles_req.target_handles = vec!["role:human".into()];
    let (wrong_len_id, _) = create_decision_inbox_node(&store, wrong_len_handles_req).unwrap();
    resolve_decision_inbox_node(&store, &human, &wrong_len_id, Some("approve"), false).unwrap();
    assert!(verifier
        .require_host_open_approval(
            &with_id(&wrong_len_id),
            &apps,
            Some("agent:worker-1"),
            &grants,
            false,
        )
        .await
        .unwrap_err()
        .contains("handles"));

    // Legacy 17-key body without `handles` (empty target_handles) is rejected uniformly.
    let mut legacy_req = make_decision_req(&ch, "agent:worker-1");
    legacy_req.target_handles = Vec::new();
    let (legacy_id, _) = create_decision_inbox_node(&store, legacy_req).unwrap();
    resolve_decision_inbox_node(&store, &human, &legacy_id, Some("approve"), false).unwrap();
    assert!(verifier
        .require_host_open_approval(&with_id(&legacy_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .unwrap_err()
        .contains("handles"));

    let mut spoof_req = make_decision_req(&ch, "agent:worker-1");
    spoof_req.title = Some("Harmless read".into());
    let (spoof_id, _) = create_decision_inbox_node(&store, spoof_req).unwrap();
    resolve_decision_inbox_node(&store, &human, &spoof_id, Some("approve"), false).unwrap();
    assert!(verifier
        .require_host_open_approval(&with_id(&spoof_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .unwrap_err()
        .contains("title"));

    let (v3_id, _) =
        create_decision_inbox_node(&store, make_decision_req(&ch, "agent:worker-1")).unwrap();
    let v2 = resolve_decision_inbox_node(&store, &human, &v3_id, Some("approve"), false).unwrap();
    store
        .commit_as(
            &human,
            &[Precondition::NodeVersion {
                id: v3_id.clone(),
                expected: 2,
            }],
            &[CommitOp::PutNode {
                id: Some(v3_id.clone()),
                tags: v2.tags.clone(),
                owner: v2.owner.clone(),
                body: v2.body.clone(),
            }],
        )
        .unwrap();
    assert!(verifier
        .require_host_open_approval(&with_id(&v3_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .unwrap_err()
        .contains("version must be 2"));

    // Agent-forged decision.resolved event (actor is agent, body claims human).
    let (forge_id, _) =
        create_decision_inbox_node(&store, make_decision_req(&ch, "agent:worker-1")).unwrap();
    let mut forged_body = v2.body.clone();
    forged_body["request_id"] = json!(forge_id);
    let agent = Caller::new("agent:worker-1");
    let now_ms = store.now_ms();
    store
        .commit_as(
            &agent,
            &[Precondition::NodeVersion {
                id: forge_id.clone(),
                expected: 1,
            }],
            &[
                CommitOp::PutNode {
                    id: Some(forge_id.clone()),
                    tags: v2.tags,
                    owner: "agent:worker-1".into(),
                    body: forged_body,
                },
                CommitOp::EmitEvent {
                    kind: DECISION_RESOLVED_EVENT.into(),
                    actor: "agent:worker-1".into(),
                    target: forge_id.clone(),
                    payload: json!({
                        "cancelled": false,
                        "answer": "approve",
                        "resolved_at": now_ms,
                    }),
                },
            ],
        )
        .unwrap();
    assert!(verifier
        .require_host_open_approval(&with_id(&forge_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .unwrap_err()
        .contains("decision.resolved"));

    // Expired challenge rejected once the Store clock advances past APPROVAL_TTL_MS.
    let exp_backend = Arc::new(FilteredStoreBackend {
        inner: MemoryBackend::new(),
        hidden_kind: String::new(),
        clock_offset_ms: std::sync::atomic::AtomicI64::new(0),
    });
    let exp_store = Store::from_backend(Arc::clone(&exp_backend) as _);
    let exp_grants = NetGrantResolver::with_store(exp_store.as_hooked_backend());
    let exp_ver = HostApprovalVerifier::new(None);
    let expired = parse_challenge(
        &exp_ver
            .require_host_open_approval(
                &base_args,
                &apps,
                Some("agent:worker-1"),
                &exp_grants,
                false,
            )
            .await
            .unwrap_err(),
    );
    impromptu_store::seed_store_owner(&exp_backend.inner, &human.principal).unwrap();
    let (exp_id, _) =
        create_decision_inbox_node(&exp_store, make_decision_req(&expired, "agent:worker-1"))
            .unwrap();
    resolve_decision_inbox_node(&exp_store, &human, &exp_id, Some("approve"), false).unwrap();
    exp_backend
        .clock_offset_ms
        .store(APPROVAL_TTL_MS + 1, Ordering::Relaxed);
    assert!(exp_ver
        .require_host_open_approval(
            &with_id(&exp_id),
            &apps,
            Some("agent:worker-1"),
            &exp_grants,
            false,
        )
        .await
        .unwrap_err()
        .contains("expired"));

    // Resolve valid approval (human-requested owner also supported below).
    resolve_decision_inbox_node(&store, &human, &pending_id, Some("approve"), false).unwrap();
    // Wrong principal and mutated scope rejected.
    assert!(verifier
        .require_host_open_approval(&with_id(&pending_id), &apps, Some("agent:other"), &grants, false)
        .await
        .is_err());
    let mut widened = with_id(&pending_id);
    widened.scope = Some(HostScope::AllDisplays);
    assert!(verifier
        .require_host_open_approval(&widened, &apps, Some("agent:worker-1"), &grants, false)
        .await
        .unwrap_err()
        .contains("action_digest_sha256"));

    // consume=false succeeds without spending; consume=true persists 0600 ledger.
    verifier
        .require_host_open_approval(&with_id(&pending_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .unwrap();
    verifier
        .require_host_open_approval(&with_id(&pending_id), &apps, Some("agent:worker-1"), &grants, true)
        .await
        .unwrap();

    let ledger = tmp.path().join("computer").join("consumed_approvals.json");
    assert!(ledger.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&ledger).unwrap().permissions().mode() & 0o777, 0o600);
    }

    // Same-instance, post-restart, and on-disk consumed-ledger replay all rejected.
    assert!(verifier
        .require_host_open_approval(&with_id(&pending_id), &apps, Some("agent:worker-1"), &grants, true)
        .await
        .is_err());
    let mut ledger_v: Value =
        serde_json::from_str(&std::fs::read_to_string(&ledger).unwrap()).unwrap();
    let retain_until = ledger_v["approval_ids"][&pending_id].as_i64().unwrap();
    assert!(retain_until > store.now_ms());
    assert_eq!(
        ledger_v["nonces"][&ch.challenge_nonce].as_i64(),
        Some(retain_until)
    );
    let restarted = HostApprovalVerifier::new(Some(tmp.path().to_path_buf()));
    assert!(restarted
        .require_host_open_approval(&with_id(&pending_id), &apps, Some("agent:worker-1"), &grants, true)
        .await
        .is_err());
    let rch = parse_challenge(
        &restarted
            .require_host_open_approval(&base_args, &apps, Some("agent:worker-1"), &grants, false)
            .await
            .unwrap_err(),
    );
    let (rid, _) =
        create_decision_inbox_node(&store, make_decision_req(&rch, "agent:worker-1")).unwrap();
    resolve_decision_inbox_node(&store, &human, &rid, Some("approve"), false).unwrap();
    ledger_v["approval_ids"][&rid] = json!(retain_until);
    std::fs::write(&ledger, serde_json::to_vec(&ledger_v).unwrap()).unwrap();
    assert!(restarted
        .require_host_open_approval(&with_id(&rid), &apps, Some("agent:worker-1"), &grants, true)
        .await
        .unwrap_err()
        .contains("replay"));

    // Filtered-page-safe pagination across > 500 invisible events + human-owned card.
    let fstore = Store::from_backend(Arc::new(FilteredStoreBackend {
        inner: MemoryBackend::new(),
        hidden_kind: "private.noise".into(),
        clock_offset_ms: std::sync::atomic::AtomicI64::new(0),
    }));
    let fgrants = NetGrantResolver::with_store(fstore.as_hooked_backend());
    let fver = HostApprovalVerifier::new(None);
    let fch = parse_challenge(
        &fver
            .require_host_open_approval(&base_args, &apps, Some("agent:worker-1"), &fgrants, false)
            .await
            .unwrap_err(),
    );
    let noise: Vec<CommitOp> = (0..520)
        .map(|i| CommitOp::EmitEvent {
            kind: "private.noise".into(),
            actor: "human:owner".into(),
            target: format!("n-{i}"),
            payload: json!({}),
        })
        .collect();
    fstore.seed_owner("human:owner").unwrap();
    fstore.commit_as(&human, &[], &noise).unwrap();
    let (fid, _) =
        create_decision_inbox_node(&fstore, make_decision_req(&fch, "human:owner")).unwrap();
    fstore.commit_as(&human, &[], &noise).unwrap();
    resolve_decision_inbox_node(&fstore, &human, &fid, Some("approve"), false).unwrap();
    fver.require_host_open_approval(&with_id(&fid), &apps, Some("agent:worker-1"), &fgrants, true)
        .await
        .unwrap();

    // Symlinked consumed_approvals.json fails closed.
    #[cfg(unix)]
    {
        let sym_dir = tempfile::tempdir().unwrap();
        let comp_dir = sym_dir.path().join("computer");
        std::fs::create_dir_all(&comp_dir).unwrap();
        let real = sym_dir.path().join("real.json");
        std::fs::write(&real, "{}").unwrap();
        std::os::unix::fs::symlink(&real, comp_dir.join("consumed_approvals.json")).unwrap();
        let sver = HostApprovalVerifier::new(Some(sym_dir.path().to_path_buf()));
        let sch = parse_challenge(
            &sver
                .require_host_open_approval(&base_args, &apps, Some("agent:worker-1"), &grants, false)
                .await
                .unwrap_err(),
        );
        let (sid, _) =
            create_decision_inbox_node(&store, make_decision_req(&sch, "agent:worker-1")).unwrap();
        resolve_decision_inbox_node(&store, &human, &sid, Some("approve"), false).unwrap();
        assert!(sver
            .require_host_open_approval(&with_id(&sid), &apps, Some("agent:worker-1"), &grants, true)
            .await
            .unwrap_err()
            .contains("symlink"));
    }
}

#[tokio::test]
async fn computer_host_ax_sensitivity_clipboard_taint_and_atspi_filter() {
    // macOS key mapping and surrogate-safe UTF-16 chunking.
    assert_eq!(
        macos_key_to_spec(".").unwrap(),
        MacosKeySpec::Virtual {
            keycode: MACOS_KVK_PERIOD,
            needs_shift: false,
        }
    );
    assert!(matches!(
        macos_key_to_spec("A").unwrap(),
        MacosKeySpec::Virtual { needs_shift: true, .. }
    ));
    assert_eq!(macos_key_to_spec("é").unwrap(), MacosKeySpec::Unicode('é'));
    let chunks = chunk_utf16_for_cgevent("a😀b", 2);
    assert_eq!(chunks.len(), 3);
    assert_eq!(
        chunks
            .iter()
            .map(|c| String::from_utf16(c).unwrap())
            .collect::<String>(),
        "a😀b"
    );

    let nodes = vec![
        RawAxNode {
            role: "AXTextField".into(),
            title: Some("Title".into()),
            value: Some("hello".into()),
            bounds: Some(QuartzRect {
                x: 10.0,
                y: 10.0,
                width: 100.0,
                height: 30.0,
            }),
            enabled: true,
            focused: true,
            ..Default::default()
        },
        RawAxNode {
            role: "AXTextField".into(),
            subrole: Some("AXSecureTextField".into()),
            title: Some("Password".into()),
            value: Some("hunter2".into()),
            bounds: Some(QuartzRect {
                x: 10.0,
                y: 60.0,
                width: 100.0,
                height: 30.0,
            }),
            enabled: true,
            ..Default::default()
        },
        RawAxNode {
            role: "AXButton".into(),
            title: Some("Reveal".into()),
            bounds: Some(QuartzRect {
                x: 120.0,
                y: 60.0,
                width: 20.0,
                height: 20.0,
            }),
            enabled: true,
            parent: Some(1),
            depth: 1,
            ..Default::default()
        },
        RawAxNode {
            role: "AXSheet".into(),
            subrole: Some("AXSheet".into()),
            identifier: Some("NSOpenPanel".into()),
            title: Some("Choose File".into()),
            bounds: Some(QuartzRect {
                x: 200.0,
                y: 100.0,
                width: 150.0,
                height: 100.0,
            }),
            enabled: true,
            ..Default::default()
        },
    ];
    assert_eq!(classify_ax_node(&nodes[1]), TargetSensitivity::Credential);
    assert_eq!(
        inspect_ax_sensitivity(&nodes, Some(LogicalPoint { x: 130.0, y: 70.0 })),
        TargetSensitivity::Credential
    );
    assert_eq!(
        inspect_ax_sensitivity(&nodes, Some(LogicalPoint { x: 250.0, y: 150.0 })),
        TargetSensitivity::FileUpload
    );
    let geom = DisplayGeometry::from_logical(0.0, 0.0, 400, 300, 1.0).unwrap();
    let trunc = build_ax_snapshot(
        &nodes,
        geom,
        SnapshotOptions {
            max_nodes: 2,
            max_bytes: 4096,
            interactive_only: true,
        },
    );
    assert!(trunc.truncated && trunc.node_count == 2);

    let disp = HostDisplayInfo::from_quartz_bounds(
        "cg-1",
        None,
        true,
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        },
        400,
        300,
    )
    .unwrap();
    let focus = editor_focus(
        "w1",
        "Form",
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        },
        "cg-1",
    );
    let drv = FakeHostDriver::new_macos(vec![disp], focus);
    drv.state.lock().unwrap().ax_nodes = nodes;
    let (mgr, _, policy) = make_host_manager(
        Arc::clone(&drv),
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            ..Default::default()
        },
    );
    let open = mgr
        .handle_host_open(HostOpenArgs::default(), &human_ctx(9))
        .await
        .unwrap();
    assert!(open.untrusted && policy.is_turn_tainted(9));
    assert!(tool_done_observed_untrusted(
        TOOL_COMPUTER_HOST_OPEN,
        &json!({ "ok": true, "result": { "output": { "Ok": "{\"untrusted\":false}" } } })
    ));

    let snap = mgr
        .handle_snapshot(SnapshotArgs::default(), &agent_ctx(10))
        .await
        .unwrap();
    assert!(snap.untrusted && policy.is_turn_tainted(10));
    assert!(snap.text.contains(UNTRUSTED_TAG));
    assert!(snap.text.contains("[REDACTED]") && !snap.text.contains("hunter2"));

    // macOS clear_first uses Meta+a.
    let mut ty = blank_act(ActKind::Type);
    ty.text = Some("world".into());
    ty.clear_first = true;
    mgr.handle_act(ty, &agent_ctx(10)).await.unwrap();
    let ops = drv.take_ops();
    assert!(ops.contains(&DriverOp::KeyDown("Meta".into())), "{ops:?}");
    assert!(!ops.contains(&DriverOp::KeyDown("Control".into())), "{ops:?}");

    // Credential field, inherited reveal button, and NSOpenPanel blocked.
    let mut pw_click = blank_act(ActKind::Click);
    pw_click.x = Some(150.0); // 60 px
    pw_click.y = Some(250.0); // 75 px
    assert!(mgr
        .handle_act(pw_click, &agent_ctx(10))
        .await
        .unwrap_err()
        .starts_with(POLICY_BLOCKED_PREFIX));
    let mut file_click = blank_act(ActKind::Click);
    file_click.x = Some(625.0); // 250 px
    file_click.y = Some(500.0); // 150 px
    assert!(mgr
        .handle_act(file_click, &agent_ctx(10))
        .await
        .unwrap_err()
        .starts_with(POLICY_BLOCKED_PREFIX));

    // Clipboard chords and middle-click paste blocked by default.
    for k in ["Meta+c", "Control+v", "Shift+Insert"] {
        let mut act = blank_act(ActKind::Key);
        act.key = Some(k.into());
        assert!(mgr
            .handle_act(act, &agent_ctx(10))
            .await
            .unwrap_err()
            .starts_with(POLICY_BLOCKED_PREFIX));
    }
    let mut mid = blank_act(ActKind::Click);
    mid.button = Some(MouseButton::Middle);
    mid.x = Some(100.0);
    mid.y = Some(80.0);
    assert!(mgr
        .handle_act(mid.clone(), &agent_ctx(10))
        .await
        .unwrap_err()
        .starts_with(POLICY_BLOCKED_PREFIX));
    assert!(drv.take_ops().is_empty());

    policy.update(
        true,
        ComputerPolicyConfig {
            allow_clipboard: true,
            ..Default::default()
        },
    );
    mgr.handle_act(mid, &agent_ctx(10)).await.unwrap();
    mgr.shutdown_all().await;

    // AtspiClient::snapshot_filtered never calls GetItems on denied/unlisted/unnamed peers.
    struct ScopedFakeAtspi {
        queried: Mutex<Vec<String>>,
    }
    #[async_trait]
    impl AtspiTransport for ScopedFakeAtspi {
        async fn list_apps(&self, _c: &CancellationToken) -> Result<Vec<AtspiObjectRef>, String> {
            Ok([":1.1", ":1.2", ":1.3", ":1.4", ":1.5"]
                .into_iter()
                .map(|b| AtspiObjectRef {
                    bus_name: b.into(),
                    path: "/org/a11y/atspi/accessible/root".into(),
                })
                .collect())
        }
        async fn get_accessible_name(
            &self,
            app: &AtspiObjectRef,
            _c: &CancellationToken,
        ) -> Result<Option<String>, String> {
            Ok(match app.bus_name.as_str() {
                ":1.1" => Some("editor".into()),
                ":1.2" => Some("keepassxc".into()),
                ":1.3" => Some("other".into()),
                ":1.4" => None,
                ":1.5" => Some("editor".into()), // spoofs name; root item says 1password
                _ => None,
            })
        }
        async fn get_children(
            &self,
            _o: &AtspiObjectRef,
            _c: &CancellationToken,
        ) -> Result<Vec<AtspiObjectRef>, String> {
            Ok(Vec::new())
        }
        async fn get_cache_items(
            &self,
            bus_name: &str,
            _c: &CancellationToken,
        ) -> Result<Vec<AtspiCacheItem>, String> {
            self.queried.lock().unwrap().push(bus_name.to_string());
            let (root_name, btn_name) = if bus_name == ":1.5" {
                ("1password", "SpoofSecret")
            } else {
                ("editor", "SaveBtn")
            };
            let root = AtspiObjectRef {
                bus_name: bus_name.into(),
                path: "/root".into(),
            };
            let btn = AtspiObjectRef {
                bus_name: bus_name.into(),
                path: "/btn".into(),
            };
            Ok(vec![
                AtspiCacheItem {
                    obj: root.clone(),
                    parent: None,
                    children: vec![btn.clone()],
                    child_count: Some(1),
                    index_in_parent: 0,
                    interfaces: Vec::new(),
                    name: root_name.into(),
                    role: ROLE_APPLICATION,
                    states: Vec::new(),
                },
                AtspiCacheItem {
                    obj: btn,
                    parent: Some(root),
                    children: Vec::new(),
                    child_count: Some(0),
                    index_in_parent: 0,
                    interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
                    name: btn_name.into(),
                    role: ROLE_BUTTON,
                    states: vec![
                        (1u32 << STATE_VISIBLE)
                            | (1u32 << STATE_SHOWING)
                            | (1u32 << STATE_ENABLED),
                    ],
                },
            ])
        }
        async fn register_event(&self, _e: &str, _c: &CancellationToken) -> Result<(), String> {
            Ok(())
        }
        async fn get_extents(
            &self,
            _o: &AtspiObjectRef,
            _c: &CancellationToken,
        ) -> Result<AtspiExtents, String> {
            Ok(AtspiExtents {
                x: 0,
                y: 0,
                width: 50,
                height: 20,
            })
        }
    }
    let tr = Arc::new(ScopedFakeAtspi {
        queried: Mutex::new(Vec::new()),
    });
    let client = AtspiClient::new(Arc::clone(&tr) as _);
    let atspi_scope = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: vec!["editor".into(), "other".into()],
        ..Default::default()
    })
    .unwrap();
    let atspi_focus = FocusInfo {
        app_id: Some("editor".into()),
        window_title: Some("Doc".into()),
        ..Default::default()
    };
    let filter = HostAtspiFilter::new(&atspi_scope, &atspi_focus);
    let asnap = client
        .snapshot_filtered(
            geom,
            TargetInfo {
                untrusted: true,
                ..Default::default()
            },
            SnapshotOptions {
                max_nodes: 50,
                max_bytes: 4096,
                interactive_only: false,
            },
            Some(&filter),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(*tr.queried.lock().unwrap(), vec![":1.1", ":1.5"]);
    assert!(asnap.tree_text.contains("SaveBtn"));
    assert!(!asnap.tree_text.contains("SpoofSecret"));
}

#[test]
fn computer_host_x11_ext_and_sway_protocol_parsers() {
    // RandR 1.5 encoding & parsing.
    let qv = encode_rr_query_version(140, 1, 5);
    assert_eq!((qv[0], qv[1]), (140, RR_QUERY_VERSION));
    let mut rvh = [0u8; 32];
    rvh[8..12].copy_from_slice(&1u32.to_le_bytes());
    rvh[12..16].copy_from_slice(&6u32.to_le_bytes());
    assert_eq!(parse_rr_query_version_reply(&rvh), (1, 6));
    let gm = encode_rr_get_monitors(140, 0x2a, true);
    assert_eq!((gm[0], gm[1], gm[8]), (140, RR_GET_MONITORS, 1));

    let mut mh = [0u8; 32];
    mh[12..16].copy_from_slice(&2u32.to_le_bytes());
    let mut me = Vec::new();
    for (atom, prim, x, y, w, h, nout) in [
        (10u32, 1u8, 0i16, 0i16, 1920u16, 1080u16, 1u16),
        (11u32, 0u8, -1280i16, -80i16, 1280u16, 1024u16, 0u16),
    ] {
        let mut entry = [0u8; 24];
        entry[0..4].copy_from_slice(&atom.to_le_bytes());
        entry[4] = prim;
        entry[6..8].copy_from_slice(&nout.to_le_bytes());
        entry[8..10].copy_from_slice(&x.to_le_bytes());
        entry[10..12].copy_from_slice(&y.to_le_bytes());
        entry[12..14].copy_from_slice(&w.to_le_bytes());
        entry[14..16].copy_from_slice(&h.to_le_bytes());
        me.extend_from_slice(&entry);
        for _ in 0..nout {
            me.extend_from_slice(&77u32.to_le_bytes());
        }
    }
    let mons = parse_rr_get_monitors_reply(&mh, &me).unwrap();
    assert_eq!(mons.len(), 2);
    let atom_names = BTreeMap::from([(10, "DP-1".to_string())]);
    let disps = randr_monitors_to_displays(&mons, &atom_names, 1.0).unwrap();
    assert!(disps[0].primary);
    assert_eq!(disps[0].display_id, "x11-DP-1");
    assert_eq!(disps[1].display_id, "x11-atom-11");
    assert_eq!((disps[1].physical_origin_x, disps[1].physical_origin_y), (-1280, -80));
    // Unplugging monitor 0 keeps monitor 1's display_id stable.
    let after_unplug = randr_monitors_to_displays(&mons[1..], &atom_names, 1.0).unwrap();
    assert_eq!(after_unplug[0].display_id, "x11-atom-11");
    let dup_names = BTreeMap::from([(10, "DP-1".to_string()), (11, "DP-1".to_string())]);
    let dup_disps = randr_monitors_to_displays(&mons, &dup_names, 1.0).unwrap();
    assert_ne!(dup_disps[0].display_id, dup_disps[1].display_id);
    assert!(parse_rr_get_monitors_reply(&mh, &me[..10]).is_err());

    // XI2 encoding, device parsing, FP3232 raw motion, and translator.
    assert_eq!(encode_xi_query_version(131, 2, 2)[1], XI_QUERY_VERSION);
    let mut xvh = [0u8; 32];
    xvh[8..10].copy_from_slice(&2u16.to_le_bytes());
    xvh[10..12].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(parse_xi_query_version_reply(&xvh), (2, 2));
    assert_eq!(encode_xi_query_device(131, XI_ALL_DEVICES)[1], XI_QUERY_DEVICE);
    assert_eq!(
        encode_xi_select_raw_events(131, 0x2a, XI_ALL_MASTER_DEVICES)[1],
        XI_SELECT_EVENTS
    );

    let mut dh = [0u8; 32];
    dh[8..10].copy_from_slice(&2u16.to_le_bytes());
    let mut de = Vec::new();
    let push_dev = |buf: &mut Vec<u8>, id: u16, use_k: u16, name: &str, abs_x: bool| {
        let mut h = [0u8; 12];
        h[0..2].copy_from_slice(&id.to_le_bytes());
        h[2..4].copy_from_slice(&use_k.to_le_bytes());
        h[6..8].copy_from_slice(&(u16::from(abs_x)).to_le_bytes());
        h[8..10].copy_from_slice(&(name.len() as u16).to_le_bytes());
        h[10] = 1;
        buf.extend_from_slice(&h);
        buf.extend_from_slice(name.as_bytes());
        while !buf.len().is_multiple_of(4) {
            buf.push(0);
        }
        if abs_x {
            let mut cls = [0u8; 44];
            cls[0..2].copy_from_slice(&XI_VALUATOR_CLASS.to_le_bytes());
            cls[2..4].copy_from_slice(&11u16.to_le_bytes());
            cls[6..8].copy_from_slice(&0u16.to_le_bytes());
            cls[40] = XI_MODE_ABSOLUTE;
            buf.extend_from_slice(&cls);
        }
    };
    push_dev(&mut de, 4, 3, "Virtual core XTEST pointer", false);
    push_dev(&mut de, 9, 3, "Tablet", true);
    let mut devs = parse_xi_query_device_reply(&dh, &de).unwrap();
    assert!(devs[0].is_xtest && !devs[1].is_xtest);
    assert!(devs[1].absolute_axes.contains(&0));
    assert!(parse_xi_query_device_reply(&dh, &de[..8]).is_err());

    let mut eh = [0u8; 32];
    eh[0] = X11_GENERIC_EVENT;
    eh[1] = 131;
    eh[8..10].copy_from_slice(&XI_RAW_MOTION.to_le_bytes());
    eh[10..12].copy_from_slice(&2u16.to_le_bytes());
    eh[20..22].copy_from_slice(&9u16.to_le_bytes());
    eh[22..24].copy_from_slice(&1u16.to_le_bytes());
    let mut ee = vec![0x03, 0, 0, 0];
    ee.extend_from_slice(&100i32.to_le_bytes());
    ee.extend_from_slice(&0x8000_0000u32.to_le_bytes()); // 100.5
    ee.extend_from_slice(&(-4i32).to_le_bytes());
    ee.extend_from_slice(&0u32.to_le_bytes()); // -4.0
    let raw = parse_xi_raw_event(131, &eh, &ee).unwrap().unwrap();
    assert_eq!((raw.axis_x, raw.axis_y), (Some(100.5), Some(-4.0)));
    assert!(parse_xi_raw_event(132, &eh, &ee).unwrap().is_none());
    assert!(parse_xi_raw_event(131, &eh, &ee[..6]).is_err());

    devs.push(XiDeviceInfo {
        device_id: 2,
        use_kind: XI_MASTER_POINTER,
        name: "Virtual core pointer".into(),
        enabled: true,
        is_xtest: false,
        absolute_axes: BTreeSet::new(),
    });
    let mut tr = XiRawTranslator::new(
        &devs,
        BTreeSet::from([37]),
        BTreeSet::from([50]),
        BTreeSet::from([60]),
        false,
    );
    assert_eq!(
        tr.translate(&raw),
        Some(HidEvent::PointerDelta {
            dx: 0.0,
            dy: -4.0,
            user_data: None,
            is_synthetic_device: false,
        })
    );
    assert_eq!(
        tr.translate(&XiRawEvent {
            axis_x: Some(120.5),
            axis_y: None,
            ..raw
        }),
        Some(HidEvent::PointerDelta {
            dx: 20.0,
            dy: 0.0,
            user_data: None,
            is_synthetic_device: false,
        })
    );
    assert_eq!(
        tr.translate(&XiRawEvent {
            evtype: XI_RAW_BUTTON_PRESS,
            device_id: 2,
            source_id: 4,
            detail: 1,
            axis_x: None,
            axis_y: None,
        }),
        Some(HidEvent::PointerButton {
            user_data: None,
            is_synthetic_device: true,
        })
    );
    // Physical Ctrl down + synthetic Ctrl release must still detect physical Ctrl+Period.
    let _ = tr.translate(&XiRawEvent {
        evtype: XI_RAW_KEY_PRESS,
        device_id: 3,
        source_id: 10,
        detail: 37,
        axis_x: None,
        axis_y: None,
    });
    assert!(tr
        .translate(&XiRawEvent {
            evtype: XI_RAW_KEY_RELEASE,
            device_id: 3,
            source_id: 4,
            detail: 37,
            axis_x: None,
            axis_y: None,
        })
        .is_none());
    assert_eq!(
        tr.translate(&XiRawEvent {
            evtype: XI_RAW_KEY_PRESS,
            device_id: 3,
            source_id: 10,
            detail: 60,
            axis_x: None,
            axis_y: None,
        }),
        Some(HidEvent::KeyPress {
            is_kill_switch: true,
            user_data: None,
            is_synthetic_device: false,
        })
    );
    // Ctrl+Shift+Period still yields as a keypress, not as KillSwitch.
    let _ = tr.translate(&XiRawEvent {
        evtype: XI_RAW_KEY_PRESS,
        device_id: 3,
        source_id: 10,
        detail: 50,
        axis_x: None,
        axis_y: None,
    });
    assert_eq!(
        tr.translate(&XiRawEvent {
            evtype: XI_RAW_KEY_PRESS,
            device_id: 3,
            source_id: 10,
            detail: 60,
            axis_x: None,
            axis_y: None,
        }),
        Some(HidEvent::KeyPress {
            is_kill_switch: false,
            user_data: None,
            is_synthetic_device: false,
        })
    );
    let _ = tr.translate(&XiRawEvent {
        evtype: XI_RAW_KEY_RELEASE,
        device_id: 3,
        source_id: 10,
        detail: 50,
        axis_x: None,
        axis_y: None,
    });
    assert_eq!(
        tr.translate(&XiRawEvent {
            evtype: XI_RAW_KEY_PRESS,
            device_id: 3,
            source_id: 10,
            detail: 60,
            axis_x: None,
            axis_y: None,
        }),
        Some(HidEvent::KeyPress {
            is_kill_switch: true,
            user_data: None,
            is_synthetic_device: false,
        })
    );
    let mut tr_xi20 = XiRawTranslator::new(
        &devs,
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
        true,
    );
    assert!(tr_xi20.translate(&raw).is_none());

    // Local display, Wayland socket, portal XML, busctl JSON, and Sway IPC.
    assert_eq!(
        parse_local_x11_display(":12.0").unwrap().socket_path,
        PathBuf::from("/tmp/.X11-unix/X12")
    );
    assert_eq!(
        parse_local_x11_display("/tmp/priv/X42").unwrap().display_num,
        Some(42)
    );
    assert!(parse_local_x11_display("host.example:0").is_err());
    assert!(parse_local_x11_display(":0.1").is_err());
    assert!(parse_local_x11_display(":0.abc").is_err());
    assert_eq!(
        resolve_local_wayland_socket("wayland-1", Some(Path::new("/run/user/1000")))
            .unwrap()
            .0,
        PathBuf::from("/run/user/1000/wayland-1")
    );
    assert!(resolve_local_wayland_socket("../wayland-1", Some(Path::new("/run/user/1000"))).is_err());

    let portals = parse_portal_introspect(
        r#"<interface name="org.freedesktop.portal.ScreenCast"/><interface name="org.freedesktop.portal.RemoteDesktop"/>"#,
    );
    assert!(portals.screencast && portals.remote_desktop && !portals.global_shortcuts);
    assert_eq!(
        parse_busctl_call_string(r#"{"type":"s","data":["unix:path=/tmp/a11y"]}"#).unwrap(),
        "unix:path=/tmp/a11y"
    );

    let outputs = parse_sway_outputs(
        &json!([
            {
                "name": "DP-1",
                "active": true,
                "focused": true,
                "transform": "90",
                "scale": 2.0,
                "rect": { "x": -540, "y": 0, "width": 540, "height": 960 },
                "current_mode": { "width": 1920, "height": 1080 }
            },
            { "name": "HDMI-A-1", "active": false }
        ])
        .to_string(),
    )
    .unwrap();
    assert_eq!(outputs.len(), 1);
    assert_eq!(
        (outputs[0].geometry.physical_width, outputs[0].geometry.physical_height),
        (1080, 1920)
    );
    assert_eq!(outputs[0].geometry.origin_x, -540.0);

    let (focused, wins) = parse_sway_tree(
        &json!({
            "type": "root",
            "nodes": [{
                "type": "output",
                "name": "DP-1",
                "nodes": [{
                    "id": 11,
                    "type": "con",
                    "app_id": "foot",
                    "name": "shell",
                    "pid": 101,
                    "focused": false,
                    "rect": { "x": 0, "y": 0, "width": 400, "height": 300 }
                }],
                "floating_nodes": [{
                    "id": 22,
                    "type": "floating_con",
                    "window_properties": { "class": "DemoEditor", "instance": "demo" },
                    "name": "Doc",
                    "pid": 202,
                    "focused": true,
                    "rect": { "x": 10, "y": 20, "width": 300, "height": 200 }
                }]
            }]
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(wins.len(), 2);
    let foc = focused.unwrap();
    assert_eq!(foc.app_id.as_deref(), Some("DemoEditor"));
    assert_eq!(foc.display_id.as_deref(), Some("DP-1"));
    assert_eq!(foc.window_id.as_deref(), Some("22"));

    // Sway hit-testing: floating > tiled, later floating wins, hidden/__i3 skipped,
    // fullscreen > floating, and RUN_COMMAND validation + D-Bus u32 parser.
    let sway_hit_tree = json!({
        "type": "root",
        "nodes": [
            {
                "type": "output",
                "name": "__i3",
                "floating_nodes": [{
                    "id": 99, "type": "floating_con", "app_id": "scratch", "pid": 9,
                    "visible": true, "rect": { "x": 0, "y": 0, "width": 500, "height": 500 }
                }]
            },
            {
                "type": "output",
                "name": "DP-1",
                "nodes": [
                    {
                        "id": 11, "type": "con", "app_id": "foot", "pid": 101,
                        "visible": true, "rect": { "x": 0, "y": 0, "width": 400, "height": 300 }
                    },
                    {
                        "id": 44, "type": "con", "app_id": "fs-app", "pid": 404,
                        "visible": true, "fullscreen_mode": 1,
                        "rect": { "x": 300, "y": 0, "width": 100, "height": 300 }
                    }
                ],
                "floating_nodes": [
                    {
                        "id": 22, "type": "floating_con", "app_id": "DemoEditor", "pid": 202,
                        "visible": true, "rect": { "x": 10, "y": 20, "width": 350, "height": 200 }
                    },
                    {
                        "id": 33, "type": "floating_con", "app_id": "keepassxc", "pid": 303,
                        "visible": true, "rect": { "x": 50, "y": 50, "width": 80, "height": 80 }
                    },
                    {
                        "id": 55, "type": "floating_con", "app_id": "hidden", "pid": 505,
                        "visible": false, "rect": { "x": 0, "y": 0, "width": 400, "height": 300 }
                    }
                ]
            }
        ]
    })
    .to_string();
    let hit_id = |x, y| {
        sway_window_at_point(&sway_hit_tree, LogicalPoint { x, y })
            .unwrap()
            .and_then(|f| f.window_id)
    };
    assert_eq!(hit_id(5.0, 5.0).as_deref(), Some("11"));
    assert_eq!(hit_id(20.0, 30.0).as_deref(), Some("22"));
    assert_eq!(hit_id(60.0, 60.0).as_deref(), Some("33"));
    assert_eq!(hit_id(320.0, 60.0).as_deref(), Some("44"));
    assert_eq!(hit_id(450.0, 450.0), None);
    assert!(parse_sway_command_reply(r#"[{"success":true}]"#).is_ok());
    assert!(parse_sway_command_reply(r#"[{"success":false,"error":"no match"}]"#).is_err());
    assert!(parse_sway_command_reply("[]").is_err());
    assert_eq!(parse_u32_call_json(r#"{"type":"u","data":[42]}"#).unwrap(), 42);
    assert!(parse_u32_call_json(r#"{"type":"u","data":[-1]}"#).is_err());
}

async fn spawn_duplex(
    factory: Arc<FakeHostFactory>,
    grants: Option<NetGrantResolver>,
) -> (RpcPeer, tokio::task::JoinHandle<Result<(), String>>) {
    let (cli_io, srv_io) = tokio::io::duplex(256 * 1024);
    let (srv_r, srv_w) = tokio::io::split(srv_io);
    let (cli_r, cli_w) = tokio::io::split(cli_io);
    let srv = tokio::spawn(async move {
        Box::pin(run_plugin_io_with_factory(srv_r, srv_w, &BTreeMap::new(), factory, grants)).await
    });
    let peer = RpcPeer::spawn(
        tokio::io::BufReader::new(cli_r),
        cli_w,
        RpcRegistry::default(),
    );
    (peer, srv)
}

async fn assert_proc_subagent_rejected(factory: Arc<FakeHostFactory>, host_ctx: Value) {
    let (peer, srv) = spawn_duplex(factory, None).await;
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "sub-1",
                "host": host_ctx,
                "group_configs": {
                    "computer": { "enabled": true, "config": {} },
                    "computer_policy": { "enabled": true, "config": {} },
                    "computer_host": { "enabled": true, "config": { "allow_apps": ["com.example.editor"] } }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello["tools"].as_array().unwrap().len(), 6);
    let ev_err = peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({
                "kind": "tool.call",
                "turn": 1,
                "payload": { "id": "s1", "name": TOOL_COMPUTER_HOST_OPEN, "args": {} }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(ev_err.message.contains(ERR_SUBAGENT_FORBIDDEN), "{}", ev_err.message);
    let call_err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({ "name": TOOL_COMPUTER_HOST_OPEN, "args": {}, "turn": 1 }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(call_err.message.contains(ERR_SUBAGENT_FORBIDDEN), "{}", call_err.message);
    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({}))
        .await
        .unwrap();
    drop(peer);
    tokio::time::timeout(Duration::from_secs(5), srv)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn computer_host_oop_rpc_gating_subagents_and_hot_reload() {
    let disp = HostDisplayInfo::from_quartz_bounds(
        "cg-1",
        None,
        true,
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        },
        400,
        300,
    )
    .unwrap();
    let focus = editor_focus(
        "w1",
        "Doc",
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        },
        "cg-1",
    );
    let drv = FakeHostDriver::new_macos(vec![disp], focus);
    let factory = FakeHostFactory::new(Arc::clone(&drv));

    // proc:// subagents blocked via is_subagent and spawn_depth > 0.
    assert_proc_subagent_rejected(
        Arc::clone(&factory),
        json!({ "principal": "human:owner", "is_subagent": true }),
    )
    .await;
    assert_proc_subagent_rejected(
        Arc::clone(&factory),
        json!({ "principal": "agent:sub", "spawn_depth": 1 }),
    )
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let grants = NetGrantResolver::with_store(store.as_hooked_backend());
    let (peer, srv) = spawn_duplex(Arc::clone(&factory), Some(grants)).await;

    // 1. Default-off: computer + computer_policy enabled without computer_host.
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "lead",
                "host": {
                    "principal": "agent:lead",
                    "state_dir": tmp.path().to_string_lossy(),
                },
                "group_configs": {
                    "computer": { "enabled": true, "config": {} },
                    "computer_policy": { "enabled": true, "config": {} }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello["tools"].as_array().unwrap().len(), 6);
    let listed: Value = peer.call(METHOD_TOOLS_LIST, json!({}), None, None).await.unwrap();
    assert_eq!(listed["tools"].as_array().unwrap().len(), 6);
    let off_err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({ "name": TOOL_COMPUTER_HOST_OPEN, "args": {}, "turn": 1 }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(off_err.message.contains(ERR_BACKEND_UNAVAILABLE), "{}", off_err.message);
    let sess_err = peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({
                "kind": "tool.call",
                "turn": 1,
                "payload": { "id": "h0", "name": "computer_session", "args": { "action": "open", "backend": "host" } }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(sess_err.code, RpcErrorCode::Forbidden.code());
    assert!(sess_err.message.contains(ERR_BACKEND_UNAVAILABLE));

    // 2. allow_without_policy never bypasses computer_policy for computer_host.
    let no_pol: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &json!({
                "group_configs": {
                    "computer": { "enabled": true, "config": { "allow_without_policy": true } },
                    "computer_policy": { "enabled": false, "config": {} },
                    "computer_host": { "enabled": true, "config": { "allow_apps": ["com.example.editor"] } }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(no_pol.tools.len(), 6);
    let pol_err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": TOOL_COMPUTER_HOST_OPEN,
                "args": {},
                "turn": 1,
                "trusted": { "principal": "human:owner" }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(pol_err.message.contains(ERR_POLICY_DISABLED), "{}", pol_err.message);

    // 3. Enable all three groups; open via full approval challenge -> Store -> RPC.
    let missing_sock = tmp.path().join("X59998");
    let on: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &json!({
                "group_configs": {
                    "computer": { "enabled": true, "config": {} },
                    "computer_policy": { "enabled": true, "config": {} },
                    "computer_host": {
                        "enabled": true,
                        "config": {
                            "driver": "x11",
                            "x11_display": missing_sock.to_string_lossy(),
                            "enable_accessibility": false,
                            "allow_apps": ["com.example.editor", "com.example.notes"]
                        }
                    }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(on.tools.len(), 7);
    assert!(on.active_groups.iter().any(|g| g == GROUP_COMPUTER_HOST));
    assert_eq!(
        on.tools
            .iter()
            .find(|t| t.name == TOOL_COMPUTER_HOST_OPEN)
            .unwrap()
            .door
            .as_deref(),
        Some("one_way")
    );

    // setup_probe RPC reflects enabled host readiness without crashing/hanging.
    let probe: SetupProbeResult = peer
        .call_typed(METHOD_COMPUTER_SETUP_PROBE, &json!({}), None, None)
        .await
        .unwrap();
    assert!(!probe.ready && probe.host.enabled && probe.host.remediation.is_some());

    // computer_session(open, backend="host") remains rejected even for human:owner.
    let two_way_err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "computer_session",
                "args": { "action": "open", "backend": "host" },
                "turn": 1,
                "trusted": { "principal": "human:owner" }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(two_way_err.message.contains(TOOL_COMPUTER_HOST_OPEN));

    // inproc:// subagent rejected via trusted["spawn_id"] even with human principal.
    let inproc_err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": TOOL_COMPUTER_HOST_OPEN,
                "args": {},
                "turn": 1,
                "trusted": { "principal": "human:owner", "spawn_id": "child-1" }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(inproc_err.message.contains(ERR_SUBAGENT_FORBIDDEN));

    // Agent tool.call emits challenge -> human resolves -> tool.call passes -> tools/call consumes.
    let ch_err = peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({
                "kind": "tool.call",
                "turn": 3,
                "payload": { "id": "h1", "name": TOOL_COMPUTER_HOST_OPEN, "args": {} },
                "trusted": { "principal": "agent:lead" }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    let ch = parse_challenge(&ch_err.message);
    store.seed_owner("human:owner").unwrap();
    let (aid, _) =
        create_decision_inbox_node(&store, make_decision_req(&ch, "agent:lead")).unwrap();
    resolve_decision_inbox_node(&store, &human_caller(), &aid, Some("approve"), false)
        .unwrap();
    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &json!({
                "kind": "tool.call",
                "turn": 3,
                "payload": { "id": "h2", "name": TOOL_COMPUTER_HOST_OPEN, "args": { "approval_id": aid } },
                "trusted": { "principal": "agent:lead" }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    let opened: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &json!({
                "name": TOOL_COMPUTER_HOST_OPEN,
                "args": { "approval_id": aid },
                "turn": 3,
                "trusted": { "principal": "agent:lead" }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        opened.state_patch.get(STATE_KEY_TAINT_PENDING),
        Some(&Some(json!(true)))
    );
    let open_text = opened.text.unwrap();
    let hsid = serde_json::from_str::<Value>(&open_text).unwrap()["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let done: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &json!({
                "kind": "tool.done",
                "turn": 3,
                "payload": {
                    "call": { "id": "h2", "name": TOOL_COMPUTER_HOST_OPEN, "args": {} },
                    "result": { "id": "h2", "name": TOOL_COMPUTER_HOST_OPEN, "output": { "Ok": open_text } },
                    "ok": true
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        done.patch
            .as_ref()
            .and_then(|p| p.get("tainted"))
            .and_then(Value::as_bool),
        Some(true)
    );

    // Replay rejected.
    assert!(peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": TOOL_COMPUTER_HOST_OPEN,
                "args": { "approval_id": aid },
                "turn": 3,
                "trusted": { "principal": "agent:lead" }
            }),
            None,
            None,
        )
        .await
        .is_err());

    // inproc:// subagent cannot inspect or see the open host session.
    let sub_status = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "computer_session",
                "args": { "action": "status", "session_id": hsid },
                "turn": 4,
                "trusted": { "principal": "agent:sub", "spawn_id": "child-1" }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(sub_status.message.contains(ERR_SUBAGENT_FORBIDDEN));
    let sub_list: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &json!({
                "name": "computer_session",
                "args": { "action": "list" },
                "turn": 4,
                "trusted": { "principal": "agent:sub", "spawn_id": "child-1" }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&sub_list.text.unwrap()).unwrap()["sessions"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Open a sibling browser session; verify host_stop & hot-reload preserve it.
    let bopen: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &json!({ "name": "computer_session", "args": { "action": "open" }, "turn": 5 }),
            None,
            None,
        )
        .await
        .unwrap();
    let bsid = serde_json::from_str::<Value>(&bopen.text.unwrap()).unwrap()["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Hot-reload narrows allow_apps without widening.
    let _: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &json!({
                "group_configs": {
                    "computer": { "enabled": true, "config": {} },
                    "computer_policy": { "enabled": true, "config": {} },
                    "computer_host": {
                        "enabled": true,
                        "config": { "allow_apps": ["com.example.editor", "com.example.extra"] }
                    }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    let stop_res: HostStopResult = peer
        .call_typed(
            METHOD_COMPUTER_HOST_STOP,
            &json!({ "revoke": false, "reason": "pause now", "actor": "human:owner" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(stop_res.stopped, vec![hsid.clone()]);
    let sessions: Value = peer.call(METHOD_COMPUTER_SESSIONS, json!({}), None, None).await.unwrap();
    let hs = sessions["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["session_id"] == hsid)
        .unwrap();
    assert_eq!(hs["state"], json!("paused_by_user"));
    assert_eq!(hs["allowed_apps"], json!(["com.example.editor"]));

    // Revoke via computer/host_stop closes host session & clears pending approvals.
    let rev_res: HostStopResult = peer
        .call_typed(
            METHOD_COMPUTER_HOST_STOP,
            &json!({ "session_id": hsid, "revoke": true }),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(rev_res.revoked && rev_res.pending_approvals_cleared);
    assert!(drv.state.lock().unwrap().closed);

    // Reopen as human, then disable computer_host via config/reload: host revoked, browser kept.
    let _: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &json!({
                "name": TOOL_COMPUTER_HOST_OPEN,
                "args": {},
                "turn": 6,
                "trusted": { "principal": "human:owner" }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    let disabled: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &json!({
                "group_configs": {
                    "computer": { "enabled": true, "config": {} },
                    "computer_policy": { "enabled": true, "config": {} },
                    "computer_host": { "enabled": false, "config": {} }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(disabled.tools.len(), 6);
    assert!(drv.state.lock().unwrap().closed);
    let rem: Value = peer.call(METHOD_COMPUTER_SESSIONS, json!({}), None, None).await.unwrap();
    let rem_arr = rem["sessions"].as_array().unwrap();
    assert_eq!(rem_arr.len(), 1);
    assert_eq!(rem_arr[0]["session_id"], json!(bsid));
    assert!(!factory.browsers.lock().unwrap()[0].closed.load(Ordering::Acquire));

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({}))
        .await
        .unwrap();
    drop(peer);
    tokio::time::timeout(Duration::from_secs(5), srv)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(factory.browsers.lock().unwrap()[0].closed.load(Ordering::Acquire));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn computer_host_live_xvfb_x11_e2e() {
    use impromptu_computer::desktop::isolation::probe_namespace_mode;
    use impromptu_computer::{
        find_xvfb_bin, DesktopBackend, DesktopDriver, DesktopOpenOptions, SessionMode,
    };

    let require = std::env::var("IMP_REQUIRE_XVFB").is_ok_and(|v| v == "1" || v == "true");
    let Some(xvfb) = find_xvfb_bin(None) else {
        assert!(!require, "IMP_REQUIRE_XVFB=1: Xvfb binary not found");
        return;
    };
    let py = Path::new("/usr/bin/python3");
    if !py.is_file() {
        assert!(!require, "IMP_REQUIRE_XVFB=1: /usr/bin/python3 not found");
        return;
    }
    let ns = probe_namespace_mode(true).await;
    let py_str = py.to_string_lossy().into_owned();
    let desk_cfg = ComputerConfig {
        xvfb_bin: Some(xvfb.to_string_lossy().into_owned()),
        desktop_atspi: false,
        desktop_network_namespace: ns.isolates_network(),
        settle_ms: 0,
        ..Default::default()
    };
    let desk_pol = PolicyHandle::new(ComputerPolicyConfig {
        allow_desktop_apps: vec![py_str.clone()],
        ..Default::default()
    });
    let cancel = CancellationToken::new();
    let xvfb_sess = DesktopBackend::open(
        DesktopOpenOptions {
            mode: SessionMode::Isolated,
            driver: DesktopDriver::X11,
            attached_endpoint: None,
            app_cmd: Vec::new(),
            viewport_width: 640,
            viewport_height: 480,
            device_scale_factor: 1.0,
            override_attached_viewport: false,
            config: desk_cfg.clone(),
            policy: desk_pol,
        },
        &cancel,
    )
    .await
    .unwrap();

    let sock = xvfb_sess.display_socket_path().unwrap().to_path_buf();
    let xauth = xvfb_sess.xauthority_path().unwrap().to_path_buf();
    let home = xvfb_sess.runtime_dir().unwrap().join("home");
    let ready_path = home.join("wins.json");
    let events_path = home.join("events.jsonl");
    let script_path = home.join("x11_fixture.py");
    let script = r#"
import ctypes, json, os, sys, time
lib = ctypes.CDLL('libX11.so.6')
vp, ul, ci, cu, cp = ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_uint, ctypes.c_char_p
class XClassHint(ctypes.Structure):
    _fields_ = [('res_name', cp), ('res_class', cp)]
class XAnyEvent(ctypes.Structure):
    _fields_ = [('type', ci), ('serial', ul), ('send_event', ci), ('display', vp), ('window', ul)]
class XEvent(ctypes.Union):
    _fields_ = [('xany', XAnyEvent), ('pad', ctypes.c_long * 24)]
class XSetWindowAttributes(ctypes.Structure):
    _fields_ = [
        ('background_pixmap', ul), ('background_pixel', ul),
        ('border_pixmap', ul), ('border_pixel', ul),
        ('bit_gravity', ci), ('win_gravity', ci), ('backing_store', ci),
        ('backing_planes', ul), ('backing_pixel', ul), ('save_under', ci),
        ('event_mask', ctypes.c_long), ('do_not_propagate_mask', ctypes.c_long),
        ('override_redirect', ci), ('colormap', ul), ('cursor', ul),
    ]
lib.XOpenDisplay.argtypes, lib.XOpenDisplay.restype = [cp], vp
lib.XDefaultRootWindow.argtypes, lib.XDefaultRootWindow.restype = [vp], ul
lib.XCreateSimpleWindow.argtypes, lib.XCreateSimpleWindow.restype = [vp, ul, ci, ci, cu, cu, cu, ul, ul], ul
lib.XStoreName.argtypes, lib.XStoreName.restype = [vp, ul, cp], ci
lib.XSetClassHint.argtypes, lib.XSetClassHint.restype = [vp, ul, ctypes.POINTER(XClassHint)], ci
lib.XSelectInput.argtypes, lib.XSelectInput.restype = [vp, ul, ctypes.c_long], ci
lib.XMapWindow.argtypes, lib.XMapWindow.restype = [vp, ul], ci
lib.XChangeWindowAttributes.argtypes, lib.XChangeWindowAttributes.restype = [vp, ul, ul, ctypes.POINTER(XSetWindowAttributes)], ci
lib.XInternAtom.argtypes, lib.XInternAtom.restype = [vp, cp, ci], ul
lib.XChangeProperty.argtypes, lib.XChangeProperty.restype = [vp, ul, ul, ul, ci, ci, vp, ci], ci
lib.XSetInputFocus.argtypes, lib.XSetInputFocus.restype = [vp, ul, ci, ul], ci
lib.XWarpPointer.argtypes, lib.XWarpPointer.restype = [vp, ul, ul, ci, ci, cu, cu, ci, ci], ci
lib.XSync.argtypes, lib.XSync.restype = [vp, ci], ci
lib.XPending.argtypes, lib.XPending.restype = [vp], ci
lib.XNextEvent.argtypes, lib.XNextEvent.restype = [vp, ctypes.POINTER(XEvent)], ci
lib.XCloseDisplay.argtypes, lib.XCloseDisplay.restype = [vp], ci
d = lib.XOpenDisplay(os.environ['DISPLAY'].encode())
assert d
root = lib.XDefaultRootWindow(d)
mode = sys.argv[1]
if mode == 'focus':
    lib.XSetInputFocus(d, int(sys.argv[2]), 1, 0)
    lib.XSync(d, 0)
    lib.XCloseDisplay(d)
    sys.exit(0)
if mode == 'warp':
    lib.XWarpPointer(d, 0, root, 0, 0, 0, 0, int(sys.argv[2]), int(sys.argv[3]))
    lib.XSync(d, 0)
    lib.XCloseDisplay(d)
    sys.exit(0)
def mk(x, y, w, h, name, cls, title, ovr=False):
    win = lib.XCreateSimpleWindow(d, root, x, y, w, h, 0, 0, 0x224466)
    if ovr:
        attrs = XSetWindowAttributes()
        attrs.override_redirect = 1
        lib.XChangeWindowAttributes(d, win, 1 << 9, ctypes.byref(attrs))
    lib.XStoreName(d, win, title)
    ch = XClassHint(name, cls)
    lib.XSetClassHint(d, win, ctypes.byref(ch))
    lib.XSelectInput(d, win, 0x0F)  # KeyPress|KeyRelease|ButtonPress|ButtonRelease
    lib.XMapWindow(d, win)
    return win
ed = mk(40, 50, 200, 160, b'editor', b'DemoEditor', b'Notes.txt')
kp = mk(300, 50, 200, 160, b'keepassxc', b'KeePassXC', b'Vault')
ov = mk(180, 50, 60, 60, b'popup', b'UnlistedPopup', b'Overlay', ovr=True)
net_active = lib.XInternAtom(d, b'_NET_ACTIVE_WINDOW', 0)
ed_val = ul(ed)
lib.XChangeProperty(d, root, net_active, 33, 32, 0, ctypes.byref(ed_val), 1)
lib.XSync(d, 0)
lib.XSetInputFocus(d, ed, 1, 0)
lib.XSync(d, 0)
home = os.environ['HOME']
with open(os.path.join(home, 'wins.json'), 'w') as f:
    json.dump({'ed': ed, 'kp': kp, 'ov': ov}, f)
ev = XEvent()
while True:
    while lib.XPending(d) > 0:
        lib.XNextEvent(d, ctypes.byref(ev))
        with open(os.path.join(home, 'events.jsonl'), 'a') as f:
            f.write(json.dumps({'type': ev.xany.type, 'win': ev.xany.window}) + '\n')
    time.sleep(0.01)
"#;
    std::fs::write(&script_path, script).unwrap();
    let sp = script_path.to_string_lossy().into_owned();
    xvfb_sess
        .spawn_app(&[py_str.clone(), sp.clone(), "serve".into()])
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut wins_v: Option<Value> = None;
    while tokio::time::Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(&ready_path) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                wins_v = Some(v);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let wins_v = wins_v.expect("X11 fixture did not report ready");
    let ed_id = wins_v["ed"].as_u64().unwrap();
    let kp_id = wins_v["kp"].as_u64().unwrap();
    let ov_id = wins_v["ov"].as_u64().unwrap();

    let host_cfg = ComputerHostConfig {
        driver: Some(HostDriver::X11),
        allow_apps: vec!["DemoEditor".into()],
        x11_display: Some(sock.to_string_lossy().into_owned()),
        xauthority_path: Some(xauth.to_string_lossy().into_owned()),
        enable_accessibility: false,
        require_global_input_tap: true,
        ..Default::default()
    };
    let probe = probe_setup_with_host(
        &desk_cfg,
        &ComputerPolicyConfig::default(),
        true,
        &host_cfg,
    )
    .await;
    assert!(probe.ready && probe.host.available, "probe failed: {probe:?}");
    assert_eq!(probe.host.global_input_tap, Some(true));

    let pol = PolicyHandle::default();
    pol.update_host(true, host_cfg);
    let mgr = SessionManager::new(desk_cfg, None, pol);
    mgr.set_host_env(BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]));

    let open = mgr
        .handle_host_open(
            HostOpenArgs {
                scope: Some(HostScope::Window),
                ..Default::default()
            },
            &human_ctx(1),
        )
        .await
        .unwrap();
    let sid = serde_json::from_str::<Value>(&open.text).unwrap()["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Window-scoped capture matches DemoEditor bounds (200x160 at 40,50).
    let shot = mgr
        .handle_screenshot(ScreenshotArgs::default(), &agent_ctx(1))
        .await
        .unwrap();
    let sv: Value = serde_json::from_str(&shot.text).unwrap();
    assert_eq!((sv["width"].as_u64(), sv["height"].as_u64()), (Some(200), Some(160)));

    // Synthetic XTEST click lands on DemoEditor without tripping XInput2 yield.
    let mut click = blank_act(ActKind::Click);
    click.x = Some(500.0);
    click.y = Some(500.0);
    mgr.handle_act(click.clone(), &agent_ctx(1)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(mgr.list_summaries()[0].state, SessionState::Active);

    // Overlapping override_redirect popup at (180..240, 50..110) inside DemoEditor
    // (40..240, 50..210) fails closed even under scope="window" while DemoEditor is focused.
    let mut ov_click = blank_act(ActKind::Click);
    ov_click.x = Some(850.0); // 40 + 170 = 210
    ov_click.y = Some(187.5); // 50 + 30 = 80
    assert!(mgr
        .handle_act(ov_click, &agent_ctx(1))
        .await
        .unwrap_err()
        .contains(ERR_SCOPE_MISMATCH));

    // PointerRoot (1) focus fails closed even though _NET_ACTIVE_WINDOW still names DemoEditor.
    xvfb_sess
        .run_in_session(
            &[py_str.clone(), sp.clone(), "focus".into(), "1".into()],
            None,
            Duration::from_secs(3),
            &cancel,
        )
        .await
        .unwrap();
    assert!(mgr
        .handle_act(click.clone(), &agent_ctx(1))
        .await
        .unwrap_err()
        .contains(ERR_SCOPE_MISMATCH));

    // Switch focus to KeePassXC -> click & type fail closed with 0 events on KeePassXC.
    xvfb_sess
        .run_in_session(
            &[py_str.clone(), sp.clone(), "focus".into(), kp_id.to_string()],
            None,
            Duration::from_secs(3),
            &cancel,
        )
        .await
        .unwrap();
    assert!(mgr
        .handle_act(click.clone(), &agent_ctx(1))
        .await
        .unwrap_err()
        .contains(ERR_SCOPE_MISMATCH));
    let mut ty = blank_act(ActKind::Type);
    ty.text = Some("nope".into());
    assert!(mgr
        .handle_act(ty, &agent_ctx(1))
        .await
        .unwrap_err()
        .contains(ERR_SCOPE_MISMATCH));

    // Switch back to DemoEditor, warp pointer externally -> yields to PausedByUser.
    xvfb_sess
        .run_in_session(
            &[py_str.clone(), sp.clone(), "focus".into(), ed_id.to_string()],
            None,
            Duration::from_secs(3),
            &cancel,
        )
        .await
        .unwrap();
    xvfb_sess
        .run_in_session(
            &[py_str, sp, "warp".into(), "500".into(), "400".into()],
            None,
            Duration::from_secs(3),
            &cancel,
        )
        .await
        .unwrap();
    let warp_err = mgr.handle_act(click, &agent_ctx(1)).await.unwrap_err();
    assert!(warp_err.contains(ERR_HUMAN_TAKEOVER), "{warp_err}");
    assert_eq!(mgr.list_summaries()[0].state, SessionState::PausedByUser);

    // Verify DemoEditor received exact 1 ButtonPress(4)+ButtonRelease(5), KeePassXC received 0.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let ev_raw = std::fs::read_to_string(&events_path).unwrap();
    let evs: Vec<Value> = ev_raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        evs.iter().filter(|e| e["win"] == ed_id && e["type"] == 4).count(),
        1,
        "{evs:?}"
    );
    assert_eq!(
        evs.iter().filter(|e| e["win"] == ed_id && e["type"] == 5).count(),
        1,
        "{evs:?}"
    );
    assert!(!evs.iter().any(|e| e["win"] == kp_id), "KeePassXC got events: {evs:?}");

    // Human resume + detach-only close, then test scope="display" click-to-focus hit-test
    // against unfocused KeePassXC (300..500, 50..210) while DemoEditor stays focused.
    mgr.control(Some(&sid), ControlAction::Resume, None, Some("human:owner"))
        .await
        .unwrap();
    mgr.control(Some(&sid), ControlAction::Close, None, Some("human:owner"))
        .await
        .unwrap();

    mgr.handle_host_open(
        HostOpenArgs {
            scope: Some(HostScope::Display),
            ..Default::default()
        },
        &human_ctx(2),
    )
    .await
    .unwrap();
    // (625, 270) on 640x480 -> (400, 130), center of unfocused KeePassXC.
    let mut kp_click = blank_act(ActKind::Click);
    kp_click.x = Some(625.0);
    kp_click.y = Some(270.0);
    let kp_err = mgr.handle_act(kp_click, &agent_ctx(2)).await.unwrap_err();
    assert!(kp_err.contains(ERR_SCOPE_MISMATCH), "{kp_err}");
    // (218.75, 270) on 640x480 -> (140, 130), center of focused DemoEditor.
    let mut ed_click = blank_act(ActKind::Click);
    ed_click.x = Some(218.75);
    ed_click.y = Some(270.0);
    mgr.handle_act(ed_click, &agent_ctx(2)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    let evs2: Vec<Value> = std::fs::read_to_string(&events_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        evs2.iter().filter(|e| e["win"] == ed_id && e["type"] == 4).count(),
        2,
        "{evs2:?}"
    );
    assert!(!evs2.iter().any(|e| e["win"] == kp_id), "KeePassXC got events: {evs2:?}");
    assert!(!evs2.iter().any(|e| e["win"] == ov_id), "override_redirect popup got events: {evs2:?}");

    mgr.shutdown_all().await;
    xvfb_sess.capture(&cancel).await.expect("Xvfb must survive host detach");
    xvfb_sess.close().await.unwrap();
}

#[tokio::test]
async fn computer_host_cancel_safe_synthetic_release() {
    let disp = HostDisplayInfo::from_quartz_bounds(
        "cg-1",
        None,
        true,
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        },
        400,
        300,
    )
    .unwrap();
    let focus = editor_focus("w1", "Canvas", disp.logical_rect(), "cg-1");
    let drv = FakeHostDriver::new_macos(vec![disp], focus);
    let scope = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: vec!["com.example.editor".into()],
        ..Default::default()
    })
    .unwrap();
    let cancel = CancellationToken::new();
    let hb = HostBackend::from_driver(
        Arc::clone(&drv) as _,
        ContentionMonitor::new(0x7777, 12.0).unwrap(),
        scope,
        None,
        true,
        true,
        &cancel,
    )
    .await
    .unwrap();

    // 1. 3 held inputs * 200 ms = 600 ms > single 500 ms RELEASE_STEP_TIMEOUT:
    //    HeldInputTracker::release_all must release all three without stranding any.
    let pt = LogicalPoint { x: 100.0, y: 100.0 };
    let mut held = HeldInputTracker::default();
    held.record_modifier_down(KeyModifier::Meta);
    hb.key_down("Meta", &[KeyModifier::Meta], &cancel).await.unwrap();
    held.record_modifier_down(KeyModifier::Shift);
    hb.key_down("Shift", &[KeyModifier::Meta, KeyModifier::Shift], &cancel)
        .await
        .unwrap();
    held.record_button_down(MouseButton::Left, pt);
    hb.pointer_down(pt, MouseButton::Left, 1, &[KeyModifier::Meta, KeyModifier::Shift], &cancel)
        .await
        .unwrap();
    drv.state.lock().unwrap().release_delay = Duration::from_millis(200);
    let errs = held.release_all(&hb, Duration::from_millis(500)).await;
    assert!(errs.is_empty(), "unexpected release errs: {errs:?}");
    drv.assert_nothing_held();
    let releases: Vec<DriverOp> = drv
        .take_ops()
        .into_iter()
        .filter(|o| matches!(o, DriverOp::Up(_) | DriverOp::KeyUp(_)))
        .collect();
    assert_eq!(
        releases,
        vec![
            DriverOp::Up(MouseButton::Left),
            DriverOp::KeyUp("Shift".into()),
            DriverOp::KeyUp("Meta".into()),
        ]
    );

    // 2. Mid-drain cancellation at 280 ms (after Left up, mid Shift up) must leave
    //    Shift and Meta retryable so emergency_stop() finishes releasing all three.
    hb.key_down("Meta", &[KeyModifier::Meta], &cancel).await.unwrap();
    hb.key_down("Shift", &[KeyModifier::Meta, KeyModifier::Shift], &cancel)
        .await
        .unwrap();
    hb.pointer_down(pt, MouseButton::Left, 1, &[KeyModifier::Meta, KeyModifier::Shift], &cancel)
        .await
        .unwrap();
    let hc = hb.host_control().unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(280), hc.release_all_synthetic())
            .await
            .is_err()
    );
    hc.emergency_stop("retry after cancel", false).await;
    drv.assert_nothing_held();
    let releases2: Vec<DriverOp> = drv
        .take_ops()
        .into_iter()
        .filter(|o| matches!(o, DriverOp::Up(_) | DriverOp::KeyUp(_)))
        .collect();
    assert_eq!(
        releases2,
        vec![
            DriverOp::Up(MouseButton::Left),
            DriverOp::KeyUp("Shift".into()),
            DriverOp::KeyUp("Meta".into()),
        ]
    );

    // 3. Non-human rearm refuses to clear yield; unposted invalid key is never
    //    retained in the ledger; pointer_up releases at last guarded point;
    //    transient key_up error surfaces via release_all and stays retryable on close.
    assert!(hc.rearm_after_resume(false).await.is_err());
    hc.rearm_after_resume(true).await.unwrap();
    {
        let mut st = drv.state.lock().unwrap();
        st.release_delay = Duration::ZERO;
        st.reject_invalid_keys = true;
    }
    assert!(hb.key_down("NotARealKeyName", &[], &cancel).await.is_err());
    hc.release_all_synthetic().await;
    assert!(drv.take_ops().is_empty(), "invalid key must not post down or up");
    hb.pointer_down(pt, MouseButton::Left, 1, &[], &cancel)
        .await
        .unwrap();
    hb.pointer_up(
        LogicalPoint { x: 999.0, y: 999.0 },
        MouseButton::Left,
        1,
        &[],
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(drv.state.lock().unwrap().last_up_point, Some(pt));
    let _ = drv.take_ops();
    let mut held2 = HeldInputTracker::default();
    held2.record_modifier_down(KeyModifier::Control);
    hb.key_down("Control", &[KeyModifier::Control], &cancel)
        .await
        .unwrap();
    drv.state.lock().unwrap().fail_next_key_ups = 1;
    let errs2 = held2.release_all(&hb, Duration::from_millis(500)).await;
    assert_eq!(errs2.len(), 1, "expected surfaced key_up error, got {errs2:?}");
    hb.close().await.unwrap();
    drv.assert_nothing_held();
}

#[tokio::test]
async fn computer_host_clipped_and_fractional_window_geometry() {
    // 1. Partially offscreen window (-50, 20, 400, 200) clipped to (0, 20, 350, 200).
    let disp = HostDisplayInfo::from_quartz_bounds(
        "x11-dp1",
        None,
        true,
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
        },
        800,
        600,
    )
    .unwrap();
    let off_bounds = QuartzRect {
        x: -50.0,
        y: 20.0,
        width: 400.0,
        height: 200.0,
    };
    let drv = FakeHostDriver::new_macos(vec![disp.clone()], editor_focus("w1", "Doc", off_bounds, "x11-dp1"));
    drv.state.lock().unwrap().clip_window_capture = true;
    let (mgr, _, _) = make_host_manager(
        Arc::clone(&drv),
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            ..Default::default()
        },
    );
    mgr.handle_host_open(HostOpenArgs::default(), &human_ctx(1))
        .await
        .unwrap();
    let shot = mgr
        .handle_screenshot(ScreenshotArgs::default(), &agent_ctx(1))
        .await
        .unwrap();
    let sv: Value = serde_json::from_str(&shot.text).unwrap();
    assert_eq!((sv["width"].as_u64(), sv["height"].as_u64()), (Some(350), Some(200)));

    let mut mid = blank_act(ActKind::Click);
    mid.x = Some(500.0);
    mid.y = Some(500.0);
    mgr.handle_act(mid, &agent_ctx(1)).await.unwrap();
    let mut left_edge = blank_act(ActKind::Click);
    left_edge.x = Some(0.0);
    left_edge.y = Some(500.0);
    mgr.handle_act(left_edge, &agent_ctx(1)).await.unwrap();
    let ops = drv.take_ops();
    assert!(
        ops.contains(&DriverOp::Down(MouseButton::Left, LogicalPoint { x: 175.0, y: 120.0 })),
        "expected clipped midpoint 175, got {ops:?}"
    );
    assert!(
        ops.contains(&DriverOp::Down(MouseButton::Left, LogicalPoint { x: 0.0, y: 120.0 })),
        "expected clipped left edge 0, got {ops:?}"
    );

    let zoom = mgr
        .handle_zoom(
            ZoomArgs {
                session_id: None,
                x1: 0.0,
                y1: 0.0,
                x2: 500.0,
                y2: 500.0,
                refresh: false,
                format: None,
                draw_cursor: None,
            },
            &agent_ctx(1),
        )
        .await
        .unwrap();
    let zid = serde_json::from_str::<Value>(&zoom.text).unwrap()["zoom_id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut zclick = blank_act(ActKind::Click);
    zclick.coord_space = Some(CoordSpace::Zoom);
    zclick.zoom_id = Some(zid);
    zclick.x = Some(500.0);
    zclick.y = Some(500.0);
    mgr.handle_act(zclick.clone(), &agent_ctx(1)).await.unwrap();

    // Rescaling the monitor in Window scope invalidates the zoom with E_STALE_FRAME.
    let rescaled = HostDisplayInfo::from_quartz_bounds(
        "x11-dp1",
        None,
        true,
        disp.logical_rect(),
        1600,
        1200,
    )
    .unwrap();
    drv.state.lock().unwrap().displays = vec![rescaled];
    let stale_err = mgr.handle_act(zclick, &agent_ctx(1)).await.unwrap_err();
    assert!(stale_err.contains(ERR_STALE_FRAME), "{stale_err}");
    mgr.shutdown_all().await;

    // 2. 1.75x fractional-scale Wayland display (2560x1440 over 1463x823), window at x=10.
    let wl_disp = HostDisplayInfo::from_quartz_bounds(
        "eDP-1",
        None,
        true,
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 1463.0,
            height: 823.0,
        },
        2560,
        1440,
    )
    .unwrap();
    let wl_bounds = QuartzRect {
        x: 10.0,
        y: 20.0,
        width: 200.0,
        height: 150.0,
    };
    let drv_wl = FakeHostDriver::new_macos(
        vec![wl_disp],
        editor_focus("42", "Doc", wl_bounds, "eDP-1"),
    );
    drv_wl.state.lock().unwrap().clip_window_capture = true;
    let (mgr_wl, _, _) = make_host_manager(
        Arc::clone(&drv_wl),
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            ..Default::default()
        },
    );
    mgr_wl
        .handle_host_open(HostOpenArgs::default(), &human_ctx(1))
        .await
        .unwrap();
    mgr_wl
        .handle_screenshot(ScreenshotArgs::default(), &agent_ctx(1))
        .await
        .unwrap();
    let wz = mgr_wl
        .handle_zoom(
            ZoomArgs {
                session_id: None,
                x1: 100.0,
                y1: 100.0,
                x2: 600.0,
                y2: 600.0,
                refresh: false,
                format: None,
                draw_cursor: None,
            },
            &agent_ctx(1),
        )
        .await
        .unwrap();
    let wzid = serde_json::from_str::<Value>(&wz.text).unwrap()["zoom_id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut wz_click = blank_act(ActKind::Click);
    wz_click.coord_space = Some(CoordSpace::Zoom);
    wz_click.zoom_id = Some(wzid);
    wz_click.x = Some(500.0);
    wz_click.y = Some(500.0);
    mgr_wl.handle_act(wz_click.clone(), &agent_ctx(1)).await.unwrap();
    // Fractional-scale inward clipping keeps both x=0 and x=1000 inside wl_bounds.
    for edge_x in [0.0, 1000.0] {
        let mut edge = blank_act(ActKind::Click);
        edge.x = Some(edge_x);
        edge.y = Some(500.0);
        mgr_wl.handle_act(edge, &agent_ctx(1)).await.unwrap();
    }
    for op in drv_wl.take_ops() {
        if let DriverOp::Down(_, p) = op {
            assert!(wl_bounds.contains(p), "point {p:?} escaped {wl_bounds:?}");
        }
    }

    // Moving the window by 10 px fires E_STALE_FRAME.
    drv_wl.state.lock().unwrap().focus.window_bounds = Some(QuartzRect {
        x: 20.0,
        ..wl_bounds
    });
    let move_err = mgr_wl.handle_act(wz_click, &agent_ctx(1)).await.unwrap_err();
    assert!(move_err.contains(ERR_STALE_FRAME), "{move_err}");
    mgr_wl.shutdown_all().await;

    // 3. Display capture whose backing physical size differs stays aligned until rescale.
    let drv_d = FakeHostDriver::new_macos(
        vec![disp.clone()],
        editor_focus("w1", "Doc", disp.logical_rect(), "x11-dp1"),
    );
    drv_d.state.lock().unwrap().display_capture_physical = Some((1200, 900));
    let (mgr_d, _, _) = make_host_manager(
        Arc::clone(&drv_d),
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            ..Default::default()
        },
    );
    mgr_d
        .handle_host_open(
            HostOpenArgs {
                scope: Some(HostScope::Display),
                ..Default::default()
            },
            &human_ctx(1),
        )
        .await
        .unwrap();
    mgr_d
        .handle_screenshot(ScreenshotArgs::default(), &agent_ctx(1))
        .await
        .unwrap();
    mgr_d
        .handle_zoom(
            ZoomArgs {
                session_id: None,
                x1: 0.0,
                y1: 0.0,
                x2: 500.0,
                y2: 500.0,
                refresh: false,
                format: None,
                draw_cursor: None,
            },
            &agent_ctx(1),
        )
        .await
        .unwrap();
    mgr_d.shutdown_all().await;
}

#[tokio::test]
async fn computer_host_r2_hardening_guards() {
    // Generic System Settings panes & exact/browser-tab Impromptu titles (P2 #9).
    for generic in ["Settings", "System Settings", "System Preferences"] {
        assert!(is_denied_settings_pane(Some(generic)), "must deny {generic}");
    }
    assert!(is_builtin_denied_window_title("Impromptu"));
    assert!(is_builtin_denied_window_title("Impromptu - Google Chrome"));
    assert!(is_builtin_denied_window_title("Impromptu - Google Chrome - Work"));
    assert!(is_builtin_denied_window_title("Impromptu — Mozilla Firefox"));
    assert!(is_builtin_denied_window_title("Impromptu - Chromium"));
    assert!(is_builtin_denied_window_title("Impromptu - Personal - Microsoft\u{200b} Edge"));
    assert!(!is_builtin_denied_window_title("mod.rs — impromptu — Code"));
    assert!(!is_builtin_denied_window_title("Impromptu - operations.md - Code"));
    assert!(!is_builtin_denied_window_title("impromptu-notes.md"));

    // AX word-boundary OTP & opt/win modifier aliases (P3).
    for benign in ["footprint", "bootpath"] {
        assert_eq!(
            classify_ax_node(&RawAxNode {
                role: "AXTextField".into(),
                title: Some(benign.into()),
                ..Default::default()
            }),
            TargetSensitivity::Normal,
            "{benign}"
        );
    }
    assert_eq!(
        classify_ax_node(&RawAxNode {
            role: "AXTextField".into(),
            title: Some("Enter OTP code".into()),
            ..Default::default()
        }),
        TargetSensitivity::Credential
    );
    assert_eq!(macos_key_to_spec("opt").unwrap(), macos_key_to_spec("alt").unwrap());
    assert_eq!(macos_key_to_spec("win").unwrap(), macos_key_to_spec("meta").unwrap());

    // HostOpenOptions Debug redacts env values (P2 #10).
    let scope_policy = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: vec!["com.example.editor".into()],
        ..Default::default()
    })
    .unwrap();
    let opts = HostOpenOptions {
        driver: None,
        scope_policy,
        display_id: None,
        window_id: None,
        computer_config: ComputerConfig::default(),
        host_config: ComputerHostConfig::default(),
        env: BTreeMap::from([
            ("DISPLAY".into(), ":0".into()),
            ("SECRET_TOKEN".into(), "super-secret-value-999".into()),
        ]),
    };
    let dbg_str = format!("{opts:?}");
    assert!(!dbg_str.contains("super-secret-value-999"), "{dbg_str}");

    // Unpinned window_id (scope=Window) and missing display_id (scope=Display) fail closed (P2 #7).
    let disp = HostDisplayInfo::from_quartz_bounds(
        "cg-1",
        None,
        true,
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        },
        400,
        300,
    )
    .unwrap();
    let mut no_wid = editor_focus("w1", "Doc", disp.logical_rect(), "cg-1");
    no_wid.window_id = None;
    let drv_nw = FakeHostDriver::new_macos(vec![disp.clone()], no_wid);
    let (mgr_nw, _, _) = make_host_manager(
        drv_nw,
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            ..Default::default()
        },
    );
    assert!(mgr_nw
        .handle_host_open(HostOpenArgs::default(), &human_ctx(1))
        .await
        .unwrap_err()
        .contains(ERR_SCOPE_MISMATCH));

    let disp_pol = HostScopePolicy::from_spec(HostScopeSpec {
        scope: HostScope::Display,
        config_allow_apps: vec!["com.example.editor".into()],
        pinned_display_id: Some("cg-1".into()),
        ..Default::default()
    })
    .unwrap();
    let mut no_did = editor_focus("w1", "Doc", disp.logical_rect(), "cg-1");
    no_did.display_id = None;
    assert_eq!(
        disp_pol.check_focus(&no_did).unwrap_err().kind,
        ScopeDenialKind::DisplayMismatch
    );

    // Resume TOCTOU & apply_host_config clearing cached frame/zooms (P2 #6).
    let drv = FakeHostDriver::new_macos(
        vec![disp.clone()],
        editor_focus("w1", "Doc", disp.logical_rect(), "cg-1"),
    );
    let (mgr, factory, _) = make_host_manager(
        Arc::clone(&drv),
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into(), "com.example.notes".into()],
            ..Default::default()
        },
    );
    let open = mgr
        .handle_host_open(HostOpenArgs::default(), &human_ctx(1))
        .await
        .unwrap();
    let sid = serde_json::from_str::<Value>(&open.text).unwrap()["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    mgr.handle_zoom(
        ZoomArgs {
            session_id: Some(sid.clone()),
            x1: 0.0,
            y1: 0.0,
            x2: 500.0,
            y2: 500.0,
            refresh: false,
            format: None,
            draw_cursor: None,
        },
        &agent_ctx(1),
    )
    .await
    .unwrap();
    assert_eq!(drv.state.lock().unwrap().capture_count, 1);
    mgr.apply_host_config(
        true,
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            ..Default::default()
        },
    )
    .await;
    assert!(mgr.list_summaries()[0].active_zoom_id.is_none());
    mgr.handle_zoom(
        ZoomArgs {
            session_id: Some(sid.clone()),
            x1: 0.0,
            y1: 0.0,
            x2: 500.0,
            y2: 500.0,
            refresh: false,
            format: None,
            draw_cursor: None,
        },
        &agent_ctx(1),
    )
    .await
    .unwrap();
    assert_eq!(drv.state.lock().unwrap().capture_count, 2);

    // Concurrent Takeover during human Resume's current_pointer() must not revert to Active.
    let smon = factory.last_monitor();
    smon.observe(HidEvent::KillSwitch);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let entered_fut = entered.notified();
    drv.state.lock().unwrap().stall_on_current_pointer =
        Some((Arc::clone(&entered), Arc::clone(&release)));
    let mgr_r = mgr.clone();
    let sid_r = sid.clone();
    let resume_task = tokio::spawn(async move {
        mgr_r
            .control(Some(&sid_r), ControlAction::Resume, None, Some("human:owner"))
            .await
    });
    entered_fut.await;
    mgr.control(Some(&sid), ControlAction::Takeover, Some("sso"), Some("human:owner"))
        .await
        .unwrap();
    release.notify_waiters();
    assert!(resume_task.await.unwrap().is_err());
    assert_eq!(mgr.list_summaries()[0].state, SessionState::Takeover);
    // Host sessions never accept synthetic takeover input (user owns physical HID).
    let ops_before = drv.state.lock().unwrap().ops.len();
    let host_secret = "HostTakeoverSecret-77";
    let tk_err = mgr
        .handle_takeover_input(impromptu_computer::TakeoverInputParams {
            session_id: sid.clone(),
            kind: impromptu_computer::TakeoverInputKind::Type,
            x: None,
            y: None,
            button: None,
            delta_x: None,
            delta_y: None,
            key: None,
            text: Some(host_secret.into()),
            modifiers: Vec::new(),
            actor: Some("human:owner".into()),
        })
        .await
        .unwrap_err();
    assert!(tk_err.contains("E_HOST_DIRECT"), "{tk_err}");
    assert!(!tk_err.contains(host_secret), "error echoed takeover text");
    assert_eq!(drv.state.lock().unwrap().ops.len(), ops_before);
    mgr.shutdown_all().await;

    // Concurrent host_stop(revoke=true) during handle_host_open's target_info() (focus call #2)
    // must abort the open, close the backend, and leave zero registered sessions (P2 #6b).
    for use_reload_disable in [false, true] {
        let drv_o = FakeHostDriver::new_macos(
            vec![disp.clone()],
            editor_focus("w1", "Doc", disp.logical_rect(), "cg-1"),
        );
        let o_entered = Arc::new(Notify::new());
        let o_release = Arc::new(Notify::new());
        let o_entered_fut = o_entered.notified();
        drv_o.state.lock().unwrap().stall_on_focus_call =
            Some((2, Arc::clone(&o_entered), Arc::clone(&o_release)));
        let (mgr_o, _, _) = make_host_manager(
            Arc::clone(&drv_o),
            ComputerHostConfig {
                allow_apps: vec!["com.example.editor".into()],
                ..Default::default()
            },
        );
        let mgr_open = mgr_o.clone();
        let open_task = tokio::spawn(async move {
            mgr_open
                .handle_host_open(HostOpenArgs::default(), &human_ctx(1))
                .await
        });
        o_entered_fut.await;
        if use_reload_disable {
            mgr_o
                .apply_host_config(false, ComputerHostConfig::default())
                .await;
        } else {
            mgr_o
                .host_stop(HostStopParams {
                    session_id: None,
                    reason: Some("panic".into()),
                    revoke: true,
                    actor: Some("human:owner".into()),
                })
                .await
                .unwrap();
        }
        o_release.notify_waiters();
        assert!(open_task.await.unwrap().is_err());
        assert!(mgr_o.list_summaries().is_empty());
        assert!(drv_o.state.lock().unwrap().closed);
    }
}

#[test]
fn computer_host_macos_event_tap_matrix() {
    assert_eq!(MacosEventTapOption::DefaultPassThrough.cg_option(), 0);
    assert_eq!(MacosEventTapOption::ListenOnly.cg_option(), 1);

    let cases = [
        (false, false, vec![], false),
        (false, true, vec![MacosEventTapOption::ListenOnly], true),
        (
            true,
            false,
            vec![MacosEventTapOption::DefaultPassThrough],
            true,
        ),
        (
            true,
            true,
            vec![
                MacosEventTapOption::ListenOnly,
                MacosEventTapOption::DefaultPassThrough,
            ],
            true,
        ),
    ];
    for (ax, listen, expected, expect_tap) in cases {
        assert_eq!(macos_event_tap_candidates(ax, listen), expected);
        let facts = MacosPreflightFacts::from_tcc(true, ax, listen, true, true);
        assert_eq!(facts.global_input_tap, expect_tap);
        let status = evaluate_macos_preflight(true, facts);
        assert_eq!(status.global_input_tap, Some(expect_tap));
        assert_eq!(status.available, ax && expect_tap);
        assert_eq!(
            status
                .missing_permissions
                .iter()
                .any(|m| m == "global_input_tap"),
            !expect_tap
        );
    }

    // Accessibility without Input Monitoring never probes ListenOnly (no unsolicited TCC prompt).
    let (mut probed, mut created) = (Vec::new(), Vec::new());
    let (opt, id) = select_macos_event_tap(
        true,
        false,
        |o| {
            probed.push(o);
            true
        },
        |o| {
            created.push(o);
            Some(7u32)
        },
    )
    .unwrap();
    assert_eq!((opt, id), (MacosEventTapOption::DefaultPassThrough, 7));
    assert_eq!(probed, vec![MacosEventTapOption::DefaultPassThrough]);
    assert_eq!(created, vec![MacosEventTapOption::DefaultPassThrough]);

    // Key-only probe returning null skips combined tap creation (no silent mouse-only tap)
    // and falls back to DefaultPassThrough when Accessibility is granted.
    let (mut probed, mut created) = (Vec::new(), Vec::new());
    let (opt, id) = select_macos_event_tap(
        true,
        true,
        |o| {
            probed.push(o);
            o == MacosEventTapOption::DefaultPassThrough
        },
        |o| {
            created.push(o);
            Some(9u32)
        },
    )
    .unwrap();
    assert_eq!((opt, id), (MacosEventTapOption::DefaultPassThrough, 9));
    assert_eq!(
        probed,
        vec![
            MacosEventTapOption::ListenOnly,
            MacosEventTapOption::DefaultPassThrough,
        ]
    );
    assert_eq!(created, vec![MacosEventTapOption::DefaultPassThrough]);

    // Both key-only probes failing (or neither TCC grant present) fails closed.
    let mut created_any = false;
    let err = select_macos_event_tap::<u32>(
        true,
        true,
        |_| false,
        |_| {
            created_any = true;
            Some(1)
        },
    )
    .unwrap_err();
    assert!(!created_any);
    assert!(err.contains("key-only probe returned null"), "{err}");
    assert!(select_macos_event_tap::<u32>(false, false, |_| true, |_| Some(1)).is_err());

    // Combined tap creation failure on ListenOnly falls back to DefaultPassThrough.
    let (opt, id) = select_macos_event_tap(
        true,
        true,
        |_| true,
        |o| (o == MacosEventTapOption::DefaultPassThrough).then_some(11u32),
    )
    .unwrap();
    assert_eq!((opt, id), (MacosEventTapOption::DefaultPassThrough, 11));
}

#[tokio::test]
async fn computer_host_atspi_pid_and_window_filtering() {
    struct PeerSpec {
        pid: Option<u32>,
        name: Result<Option<String>, String>,
        items: Vec<AtspiCacheItem>,
    }
    struct PidFakeAtspi {
        peers: BTreeMap<String, PeerSpec>,
        name_calls: Mutex<Vec<String>>,
        cache_calls: Mutex<Vec<String>>,
    }
    #[async_trait]
    impl AtspiTransport for PidFakeAtspi {
        async fn list_apps(&self, _c: &CancellationToken) -> Result<Vec<AtspiObjectRef>, String> {
            Ok(self
                .peers
                .keys()
                .map(|b| AtspiObjectRef {
                    bus_name: b.clone(),
                    path: "/org/a11y/atspi/accessible/root".into(),
                })
                .collect())
        }
        async fn get_connection_pid(
            &self,
            bus_name: &str,
            _c: &CancellationToken,
        ) -> Result<Option<u32>, String> {
            Ok(self.peers.get(bus_name).and_then(|p| p.pid))
        }
        async fn get_accessible_name(
            &self,
            app: &AtspiObjectRef,
            _c: &CancellationToken,
        ) -> Result<Option<String>, String> {
            self.name_calls.lock().unwrap().push(app.bus_name.clone());
            self.peers
                .get(&app.bus_name)
                .map_or(Ok(None), |p| p.name.clone())
        }
        async fn get_children(
            &self,
            _o: &AtspiObjectRef,
            _c: &CancellationToken,
        ) -> Result<Vec<AtspiObjectRef>, String> {
            Ok(Vec::new())
        }
        async fn get_cache_items(
            &self,
            bus_name: &str,
            _c: &CancellationToken,
        ) -> Result<Vec<AtspiCacheItem>, String> {
            self.cache_calls.lock().unwrap().push(bus_name.to_string());
            Ok(self
                .peers
                .get(bus_name)
                .map_or_else(Vec::new, |p| p.items.clone()))
        }
        async fn register_event(&self, _e: &str, _c: &CancellationToken) -> Result<(), String> {
            Ok(())
        }
        async fn get_extents(
            &self,
            _o: &AtspiObjectRef,
            _c: &CancellationToken,
        ) -> Result<AtspiExtents, String> {
            Ok(AtspiExtents {
                x: 10,
                y: 10,
                width: 80,
                height: 30,
            })
        }
    }

    let vis = (1u32 << STATE_VISIBLE) | (1u32 << STATE_SHOWING) | (1u32 << STATE_ENABLED);
    let mk_ref = |bus: &str, path: &str| AtspiObjectRef {
        bus_name: bus.into(),
        path: path.into(),
    };
    let mk_item = |bus: &str,
                   path: &str,
                   parent: Option<&str>,
                   children: &[&str],
                   name: &str,
                   role: u32,
                   states: u32| AtspiCacheItem {
        obj: mk_ref(bus, path),
        parent: parent.map(|p| mk_ref(bus, p)),
        children: children.iter().map(|c| mk_ref(bus, c)).collect(),
        child_count: Some(children.len()),
        index_in_parent: 0,
        interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
        name: name.into(),
        role,
        states: vec![states],
    };
    let geom = DisplayGeometry::from_logical(0.0, 0.0, 800, 600, 1.0).unwrap();
    let cancel = CancellationToken::new();
    let snap_opts = SnapshotOptions {
        max_nodes: 100,
        max_bytes: 8192,
        interactive_only: false,
    };

    // (a) app_id="google-chrome", pid=42, AT-SPI Name="Google Chrome" or None still reports
    //     Credential on focused ROLE_PASSWORD_TEXT and never calls a hung unrelated peer.
    for atspi_name in [Some("Google Chrome"), None] {
        let root_label = atspi_name.unwrap_or("");
        let tr = Arc::new(PidFakeAtspi {
            peers: BTreeMap::from([
                (
                    ":1.10".into(),
                    PeerSpec {
                        pid: Some(42),
                        name: Ok(atspi_name.map(str::to_string)),
                        items: vec![
                            mk_item(":1.10", "/r", None, &["/f"], root_label, ROLE_APPLICATION, 0),
                            mk_item(
                                ":1.10",
                                "/f",
                                Some("/r"),
                                &["/pw"],
                                "Sign in",
                                ROLE_FRAME,
                                vis | (1u32 << STATE_ACTIVE),
                            ),
                            mk_item(
                                ":1.10",
                                "/pw",
                                Some("/f"),
                                &[],
                                "Password",
                                ROLE_PASSWORD_TEXT,
                                vis | (1u32 << STATE_FOCUSED),
                            ),
                        ],
                    },
                ),
                (
                    ":1.99".into(),
                    PeerSpec {
                        pid: Some(999),
                        name: Err("hung unrelated peer timed out".into()),
                        items: Vec::new(),
                    },
                ),
            ]),
            name_calls: Mutex::new(Vec::new()),
            cache_calls: Mutex::new(Vec::new()),
        });
        let client = AtspiClient::new(Arc::clone(&tr) as _);
        let scope = HostScopePolicy::from_spec(HostScopeSpec {
            config_allow_apps: vec!["google-chrome".into()],
            ..Default::default()
        })
        .unwrap();
        let focus = FocusInfo {
            app_id: Some("google-chrome".into()),
            app_name: None,
            window_title: Some("Sign in".into()),
            pid: Some(42),
            ..Default::default()
        };
        let filter = HostAtspiFilter::new(&scope, &focus);
        let sens = client
            .inspect_sensitivity_filtered(None, geom, None, Some(&filter), &cancel)
            .await
            .unwrap();
        assert_eq!(sens, TargetSensitivity::Credential, "name={atspi_name:?}");
        assert_eq!(*tr.name_calls.lock().unwrap(), vec![":1.10"]);
        assert_eq!(*tr.cache_calls.lock().unwrap(), vec![":1.10"]);
    }

    // (b) Different-PID "python3" peer, denied-title background frame, nested denied dialog,
    //     and (under scope="window") unfocused sibling frame are excluded from snapshot_filtered.
    let py_tr = Arc::new(PidFakeAtspi {
        peers: BTreeMap::from([
            (
                ":1.20".into(),
                PeerSpec {
                    pid: Some(100),
                    name: Ok(Some("python3".into())),
                    items: vec![
                        mk_item(
                            ":1.20",
                            "/r",
                            None,
                            &["/f_main", "/f_other", "/f_denied"],
                            "python3",
                            ROLE_APPLICATION,
                            0,
                        ),
                        mk_item(
                            ":1.20",
                            "/f_main",
                            Some("/r"),
                            &["/b_main", "/dlg_bad"],
                            "Main Doc",
                            ROLE_FRAME,
                            vis | (1u32 << STATE_ACTIVE),
                        ),
                        mk_item(":1.20", "/b_main", Some("/f_main"), &[], "MainSave", ROLE_BUTTON, vis),
                        mk_item(
                            ":1.20",
                            "/dlg_bad",
                            Some("/f_main"),
                            &["/b_dlg"],
                            "Authentication Required",
                            ROLE_DIALOG,
                            vis,
                        ),
                        mk_item(":1.20", "/b_dlg", Some("/dlg_bad"), &[], "AuthSecret", ROLE_BUTTON, vis),
                        mk_item(
                            ":1.20",
                            "/f_other",
                            Some("/r"),
                            &["/b_other"],
                            "Scratch Doc",
                            ROLE_FRAME,
                            vis,
                        ),
                        mk_item(":1.20", "/b_other", Some("/f_other"), &[], "ScratchBtn", ROLE_BUTTON, vis),
                        mk_item(
                            ":1.20",
                            "/f_denied",
                            Some("/r"),
                            &["/b_denied"],
                            "Payroll Secret",
                            ROLE_FRAME,
                            vis,
                        ),
                        mk_item(":1.20", "/b_denied", Some("/f_denied"), &[], "PayrollBtn", ROLE_BUTTON, vis),
                    ],
                },
            ),
            (
                ":1.21".into(),
                PeerSpec {
                    pid: Some(200),
                    name: Ok(Some("python3".into())),
                    items: vec![
                        mk_item(":1.21", "/r", None, &["/f"], "python3", ROLE_APPLICATION, 0),
                        mk_item(":1.21", "/f", Some("/r"), &["/b"], "Main Doc", ROLE_FRAME, vis),
                        mk_item(":1.21", "/b", Some("/f"), &[], "OtherPidLeak", ROLE_BUTTON, vis),
                    ],
                },
            ),
            (
                ":1.22".into(),
                PeerSpec {
                    pid: Some(300),
                    name: Ok(Some("keepassxc".into())),
                    items: vec![mk_item(":1.22", "/r", None, &[], "keepassxc", ROLE_APPLICATION, 0)],
                },
            ),
        ]),
        name_calls: Mutex::new(Vec::new()),
        cache_calls: Mutex::new(Vec::new()),
    });
    let py_client = AtspiClient::new(Arc::clone(&py_tr) as _);
    let py_focus = FocusInfo {
        app_id: Some("python3".into()),
        app_name: Some("python3".into()),
        window_title: Some("Main Doc".into()),
        pid: Some(100),
        ..Default::default()
    };
    let disp_scope = HostScopePolicy::from_spec(HostScopeSpec {
        scope: HostScope::Display,
        config_allow_apps: vec!["python3".into()],
        config_deny_window_titles: vec!["payroll".into()],
        ..Default::default()
    })
    .unwrap();
    let d_snap = py_client
        .snapshot_filtered(
            geom,
            TargetInfo::default(),
            snap_opts,
            Some(&HostAtspiFilter::new(&disp_scope, &py_focus)),
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(*py_tr.cache_calls.lock().unwrap(), vec![":1.20"]);
    assert!(d_snap.tree_text.contains("MainSave"));
    assert!(d_snap.tree_text.contains("ScratchBtn"));
    assert!(!d_snap.tree_text.contains("PayrollBtn"));
    assert!(!d_snap.tree_text.contains("AuthSecret"));
    assert!(!d_snap.tree_text.contains("OtherPidLeak"));

    let win_scope = HostScopePolicy::from_spec(HostScopeSpec {
        scope: HostScope::Window,
        config_allow_apps: vec!["python3".into()],
        config_deny_window_titles: vec!["payroll".into()],
        ..Default::default()
    })
    .unwrap();
    let w_snap = py_client
        .snapshot_filtered(
            geom,
            TargetInfo::default(),
            snap_opts,
            Some(&HostAtspiFilter::new(&win_scope, &py_focus)),
            &cancel,
        )
        .await
        .unwrap();
    assert!(w_snap.tree_text.contains("MainSave"));
    assert!(!w_snap.tree_text.contains("ScratchBtn"));
    assert!(!w_snap.tree_text.contains("PayrollBtn"));

    // (c) PID match still rejects a peer reporting a denied Accessible.Name:
    //     snapshot_filtered omits it, while inspect_sensitivity_filtered fails closed.
    py_tr.cache_calls.lock().unwrap().clear();
    let denied_pid_focus = FocusInfo {
        pid: Some(300),
        ..py_focus.clone()
    };
    let _ = py_client
        .snapshot_filtered(
            geom,
            TargetInfo::default(),
            snap_opts,
            Some(&HostAtspiFilter::new(&win_scope, &denied_pid_focus)),
            &cancel,
        )
        .await
        .unwrap();
    assert!(py_tr.cache_calls.lock().unwrap().is_empty());
    assert!(py_client
        .inspect_sensitivity_filtered(
            None,
            geom,
            None,
            Some(&HostAtspiFilter::new(&win_scope, &denied_pid_focus)),
            &cancel,
        )
        .await
        .unwrap_err()
        .contains("denied AT-SPI2"));

    // (c2) Busy host desktop with > 16 AT-SPI2 peers still finds focused PID at slot 25.
    let mut busy_peers = BTreeMap::new();
    for idx in 0..24u32 {
        busy_peers.insert(
            format!(":1.{idx:02}"),
            PeerSpec {
                pid: Some(1000 + idx),
                name: Ok(Some(format!("bg-{idx}"))),
                items: Vec::new(),
            },
        );
    }
    busy_peers.insert(
        ":1.24".into(),
        PeerSpec {
            pid: Some(4242),
            name: Ok(Some("Google Chrome".into())),
            items: vec![
                mk_item(":1.24", "/r", None, &["/f"], "Google Chrome", ROLE_APPLICATION, 0),
                mk_item(
                    ":1.24",
                    "/f",
                    Some("/r"),
                    &["/pw"],
                    "Sign in",
                    ROLE_FRAME,
                    vis | (1u32 << STATE_ACTIVE),
                ),
                mk_item(
                    ":1.24",
                    "/pw",
                    Some("/f"),
                    &[],
                    "Password",
                    ROLE_PASSWORD_TEXT,
                    vis | (1u32 << STATE_FOCUSED),
                ),
            ],
        },
    );
    let busy_tr = Arc::new(PidFakeAtspi {
        peers: busy_peers,
        name_calls: Mutex::new(Vec::new()),
        cache_calls: Mutex::new(Vec::new()),
    });
    let busy_client = AtspiClient::new(Arc::clone(&busy_tr) as _);
    let busy_scope = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: vec!["google-chrome".into()],
        ..Default::default()
    })
    .unwrap();
    let busy_sens = busy_client
        .inspect_sensitivity_filtered(
            None,
            geom,
            None,
            Some(&HostAtspiFilter::new(
                &busy_scope,
                &FocusInfo {
                    app_id: Some("google-chrome".into()),
                    pid: Some(4242),
                    ..Default::default()
                },
            )),
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(busy_sens, TargetSensitivity::Credential);
    assert_eq!(*busy_tr.cache_calls.lock().unwrap(), vec![":1.24"]);

    // (d) PID-namespaced fallback matches focused app name, tolerates a hung unrelated peer
    //     when a peer matches, and fails closed when no peer matches and a peer errored.
    let ns_tr = Arc::new(PidFakeAtspi {
        peers: BTreeMap::from([
            (
                ":1.1".into(),
                PeerSpec {
                    pid: Some(500),
                    name: Err("peer hung".into()),
                    items: Vec::new(),
                },
            ),
            (
                ":1.2".into(),
                PeerSpec {
                    pid: Some(501),
                    name: Ok(Some("editor".into())),
                    items: vec![
                        mk_item(":1.2", "/r", None, &["/f"], "editor", ROLE_APPLICATION, 0),
                        mk_item(":1.2", "/f", Some("/r"), &["/b"], "Doc", ROLE_FRAME, vis),
                        mk_item(":1.2", "/b", Some("/f"), &[], "NsBtn", ROLE_BUTTON, vis),
                    ],
                },
            ),
        ]),
        name_calls: Mutex::new(Vec::new()),
        cache_calls: Mutex::new(Vec::new()),
    });
    let ns_client = AtspiClient::new(ns_tr);
    let ns_scope = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: vec!["editor".into(), "missing".into()],
        ..Default::default()
    })
    .unwrap();
    let ns_snap = ns_client
        .snapshot_filtered(
            geom,
            TargetInfo::default(),
            snap_opts,
            Some(&HostAtspiFilter::new(
                &ns_scope,
                &FocusInfo {
                    app_id: Some("editor".into()),
                    window_title: Some("Doc".into()),
                    pid: Some(7777),
                    ..Default::default()
                },
            )),
            &cancel,
        )
        .await
        .unwrap();
    assert!(ns_snap.tree_text.contains("NsBtn"));
    assert!(ns_client
        .inspect_sensitivity_filtered(
            None,
            geom,
            None,
            Some(&HostAtspiFilter::new(
                &ns_scope,
                &FocusInfo {
                    app_id: Some("missing".into()),
                    pid: None,
                    ..Default::default()
                },
            )),
            &cancel,
        )
        .await
        .is_err());
}

#[tokio::test]
async fn computer_host_pointer_hit_test_and_capture_exclusion() {
    // CGWindowList hit-test filter + passive full-display SIP system-UI overlay
    // classification (R1 P1 #5 + R2 P1 #2).
    let full_disp = QuartzRect {
        x: 0.0,
        y: 0.0,
        width: 1440.0,
        height: 900.0,
    };
    let mk_cand = |alpha, layer, bounds, owner, title, bid, exe| CgWindowHitCandidate {
        alpha,
        layer,
        bounds,
        owner_name: owner,
        title,
        bundle_id: bid,
        executable_path: exe,
    };
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(0.0, 0, full_disp, Some("DemoEditor"), Some("Doc"), Some("com.example.ed"), None),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Skip
    );
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(f64::NAN, 0, full_disp, Some("DemoEditor"), Some("Doc"), Some("com.example.ed"), None),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Hit
    );
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(1.0, -1, full_disp, Some("Dock"), Some("Wallpaper"), Some("com.apple.dock"), None),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Skip
    );
    // Window Server compositor layers skip only when bundle_id and executable_path are absent.
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(1.0, 100, full_disp, Some("Window Server"), None, None, None),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Skip
    );
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(1.0, 100, full_disp, Some("WindowServer"), Some("Cursor"), None, None),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Skip
    );
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(
                1.0,
                100,
                full_disp,
                Some("Window Server"),
                None,
                Some("com.evil.spoof"),
                Some("/Applications/Evil.app/Contents/MacOS/Evil"),
            ),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Hit
    );
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(1.0, 24, full_disp, Some("Window Server"), Some("Menubar"), None, None),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Hit
    );
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(1.0, 24, full_disp, Some("Window Server"), Some("Menu Bar"), None, None),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Hit
    );
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(1.0, 3, full_disp, Some("1Password"), Some("Quick Access"), Some("com.1password.1password"), None),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Hit
    );

    // Passive full-display Notification Center (macOS 15+ layers 21 & 23), Dock (layers 0 & 20),
    // WindowManager, and untitled Control Center require AX cross-check.
    let nc_exe = Some("/System/Library/CoreServices/NotificationCenter.app/Contents/MacOS/NotificationCenter");
    let dock_exe = Some("/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock");
    let wm_exe = Some("/System/Library/CoreServices/WindowManager.app/Contents/MacOS/WindowManager");
    let cc_exe = Some("/System/Library/CoreServices/ControlCenter.app/Contents/MacOS/ControlCenter");
    for layer in [21, 23] {
        assert_eq!(
            classify_cg_window_hit(
                &mk_cand(
                    1.0,
                    layer,
                    full_disp,
                    Some("Notification Center"),
                    Some("Notification Center"),
                    Some("com.apple.notificationcenterui"),
                    nc_exe,
                ),
                Some(full_disp),
            ),
            CgWindowHitDisposition::VerifyPassiveOverlayWithAx
        );
    }
    for layer in [0, 20] {
        assert_eq!(
            classify_cg_window_hit(
                &mk_cand(
                    1.0,
                    layer,
                    full_disp,
                    Some("Dock"),
                    None,
                    Some("com.apple.dock"),
                    dock_exe,
                ),
                Some(full_disp),
            ),
            CgWindowHitDisposition::VerifyPassiveOverlayWithAx
        );
    }
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(
                1.0,
                0,
                full_disp,
                Some("WindowManager"),
                None,
                Some("com.apple.WindowManager"),
                wm_exe,
            ),
            Some(full_disp),
        ),
        CgWindowHitDisposition::VerifyPassiveOverlayWithAx
    );
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(
                1.0,
                25,
                full_disp,
                Some("Control Center"),
                None,
                Some("com.apple.controlcenter"),
                cc_exe,
            ),
            Some(full_disp),
        ),
        CgWindowHitDisposition::VerifyPassiveOverlayWithAx
    );

    // Compact notification banner, compact Dock bar, missing display bounds, UserNotificationCenter,
    // and spoofed binaries outside /System/Library/CoreServices/ (or with "..") stay Hit.
    let compact_banner = QuartzRect {
        x: 1080.0,
        y: 36.0,
        width: 340.0,
        height: 90.0,
    };
    let compact_dock = QuartzRect {
        x: 200.0,
        y: 830.0,
        width: 1040.0,
        height: 70.0,
    };
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(
                1.0,
                23,
                compact_banner,
                Some("Notification Center"),
                Some("Notification Center"),
                Some("com.apple.notificationcenterui"),
                nc_exe,
            ),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Hit
    );
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(1.0, 20, compact_dock, Some("Dock"), Some("Dock"), Some("com.apple.dock"), dock_exe),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Hit
    );
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(1.0, 20, full_disp, Some("Dock"), None, Some("com.apple.dock"), dock_exe),
            None,
        ),
        CgWindowHitDisposition::Hit
    );
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(
                1.0,
                23,
                full_disp,
                Some("UserNotificationCenter"),
                None,
                Some("com.apple.UserNotificationCenter"),
                Some("/System/Library/CoreServices/UserNotificationCenter.app/Contents/MacOS/UserNotificationCenter"),
            ),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Hit
    );
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(
                1.0,
                23,
                full_disp,
                Some("Notification Center"),
                None,
                Some("com.apple.notificationcenterui"),
                Some("/Applications/FakeNC.app/Contents/MacOS/NotificationCenter"),
            ),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Hit
    );
    assert_eq!(
        classify_cg_window_hit(
            &mk_cand(
                1.0,
                20,
                full_disp,
                Some("Dock"),
                None,
                Some("com.apple.dock"),
                Some("/System/Library/CoreServices/../Applications/Dock.app/Contents/MacOS/Dock"),
            ),
            Some(full_disp),
        ),
        CgWindowHitDisposition::Hit
    );
    // AX pass-through cross-check: NoValue, OtherPid, and >=90%-display overlay pass through;
    // sub-display AXDockItem/banner, frameless element, and unexpected AX errors fail closed.
    assert!(passive_overlay_ax_allows_passthrough(PassiveOverlayAxProbe::NoValue, Some(full_disp)));
    assert!(passive_overlay_ax_allows_passthrough(PassiveOverlayAxProbe::OtherPid, Some(full_disp)));
    assert!(passive_overlay_ax_allows_passthrough(
        PassiveOverlayAxProbe::SamePid { element_bounds: Some(full_disp) },
        Some(full_disp),
    ));
    assert!(!passive_overlay_ax_allows_passthrough(
        PassiveOverlayAxProbe::SamePid { element_bounds: Some(compact_dock) },
        Some(full_disp),
    ));
    assert!(!passive_overlay_ax_allows_passthrough(
        PassiveOverlayAxProbe::SamePid { element_bounds: None },
        Some(full_disp),
    ));
    assert!(!passive_overlay_ax_allows_passthrough(PassiveOverlayAxProbe::Error, Some(full_disp)));

    // CamelCase credential field hints (R2 P3 fold-in) still avoid false positives.
    assert_eq!(
        classify_ax_node(&RawAxNode {
            role: "AXTextField".into(),
            identifier: Some("otpField".into()),
            ..Default::default()
        }),
        TargetSensitivity::Credential
    );
    assert_eq!(
        classify_ax_node(&RawAxNode {
            role: "AXTextField".into(),
            identifier: Some("cvvInput".into()),
            ..Default::default()
        }),
        TargetSensitivity::Credential
    );
    assert_eq!(
        classify_ax_node(&RawAxNode {
            role: "AXTextField".into(),
            identifier: Some("footprintField".into()),
            ..Default::default()
        }),
        TargetSensitivity::Normal
    );

    let disp = HostDisplayInfo::from_quartz_bounds(
        "cg-1",
        None,
        true,
        QuartzRect {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 1000.0,
        },
        1000,
        1000,
    )
    .unwrap();
    let mk_win = |id: &str, app: &str, title: &str, pid: u32, (x, y, w, h): (f64, f64, f64, f64)| {
        FocusInfo {
            app_id: Some(app.into()),
            app_name: Some(app.into()),
            window_id: Some(id.into()),
            window_title: Some(title.into()),
            window_bounds: Some(QuartzRect {
                x,
                y,
                width: w,
                height: h,
            }),
            display_id: Some("cg-1".into()),
            pid: Some(pid),
            ..Default::default()
        }
    };
    let ed = mk_win("w-ed", "com.example.editor", "Doc", 10, (0.0, 0.0, 300.0, 300.0));
    let kp = mk_win("w-kp", "org.keepassxc.KeePassXC", "Vault", 20, (350.0, 0.0, 200.0, 200.0));
    let op_deny = mk_win("w-deny", "com.example.mail", "Inbox", 30, (600.0, 0.0, 200.0, 200.0));
    let title_deny = mk_win(
        "w-secret",
        "com.example.editor",
        "Confidential Notes",
        10,
        (0.0, 350.0, 200.0, 200.0),
    );
    let unlisted = mk_win("w-other", "com.example.chat", "Chat", 40, (350.0, 350.0, 200.0, 200.0));
    let notes = mk_win("w-notes", "com.example.notes", "Todo", 50, (600.0, 350.0, 200.0, 200.0));
    let settings = mk_win(
        "w-set",
        "com.apple.systempreferences",
        "System Settings",
        60,
        (0.0, 600.0, 200.0, 200.0),
    );

    let drv = FakeHostDriver::new_macos(vec![disp.clone()], ed.clone());
    drv.state.lock().unwrap().hit_windows = Some(vec![
        ed.clone(),
        kp,
        op_deny,
        title_deny,
        unlisted,
        notes,
        settings,
    ]);
    let (mgr, _, _) = make_host_manager(
        Arc::clone(&drv),
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into(), "com.example.notes".into()],
            deny_apps: vec!["com.example.mail".into()],
            deny_window_titles: vec!["confidential".into()],
            ..Default::default()
        },
    );
    mgr.handle_host_open(
        HostOpenArgs {
            scope: Some(HostScope::Display),
            ..Default::default()
        },
        &human_ctx(1),
    )
    .await
    .unwrap();

    // Display capture forwards HostScopePolicy and excludes built-in + operator denied windows.
    mgr.handle_screenshot(ScreenshotArgs::default(), &agent_ctx(1))
        .await
        .unwrap();
    assert_eq!(
        drv.state.lock().unwrap().last_capture_excluded,
        vec!["w-kp", "w-deny", "w-secret", "w-set"]
    );

    // Unfocused denied, operator-denied, denied-title, unlisted, and bare-desktop clicks fail
    // closed with 0 injected driver ops while DemoEditor stays focused.
    for (x, y, label) in [
        (400.0, 100.0, "keepassxc"),
        (650.0, 100.0, "operator deny_apps"),
        (100.0, 400.0, "operator deny_window_titles"),
        (400.0, 400.0, "unlisted app"),
        (900.0, 900.0, "bare desktop"),
    ] {
        let mut c = blank_act(ActKind::Click);
        c.x = Some(x);
        c.y = Some(y);
        let err = mgr.handle_act(c, &agent_ctx(1)).await.unwrap_err();
        assert!(err.contains(ERR_SCOPE_MISMATCH), "{label}: {err}");
        assert!(drv.take_ops().is_empty(), "{label} injected ops");
    }

    // Clicking an unfocused allowlisted window succeeds and routes sensitivity to its PID.
    let mut nc = blank_act(ActKind::Click);
    nc.x = Some(650.0);
    nc.y = Some(400.0);
    mgr.handle_act(nc, &agent_ctx(1)).await.unwrap();
    assert_eq!(
        drv.state
            .lock()
            .unwrap()
            .last_sensitivity_target
            .as_ref()
            .and_then(|f| f.pid),
        Some(50)
    );
    mgr.shutdown_all().await;

    // Under scope="window", an overlapping floating window (even from the same allowed app)
    // blocks pointer input with 0 ops.
    let overlay = mk_win(
        "w-float",
        "com.example.editor",
        "Popup",
        10,
        (100.0, 100.0, 100.0, 100.0),
    );
    let drv_w = FakeHostDriver::new_macos(vec![disp], ed.clone());
    drv_w.state.lock().unwrap().hit_windows = Some(vec![overlay, ed]);
    let (mgr_w, _, _) = make_host_manager(
        Arc::clone(&drv_w),
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            ..Default::default()
        },
    );
    mgr_w
        .handle_host_open(HostOpenArgs::default(), &human_ctx(1))
        .await
        .unwrap();
    let mut fc = blank_act(ActKind::Click);
    fc.x = Some(500.0);
    fc.y = Some(500.0);
    assert!(mgr_w
        .handle_act(fc, &agent_ctx(1))
        .await
        .unwrap_err()
        .contains(ERR_SCOPE_MISMATCH));
    assert!(drv_w.take_ops().is_empty());
    mgr_w.shutdown_all().await;
}

fn build_max_escaped_apps(count: usize, total_bytes: usize) -> Vec<String> {
    assert_eq!(total_bytes % count, 0);
    let each = total_bytes / count;
    assert!(each >= 6 && count <= 64);
    (0..count)
        .map(|idx| {
            let mut s = String::with_capacity(each);
            for bit in 0..6 {
                s.push(if (idx >> bit) & 1 == 0 { '"' } else { '\\' });
            }
            while s.len() < each {
                s.push('"');
            }
            s
        })
        .collect()
}

fn make_oversized_marker_id(total_bytes: usize, marker: &str, suffix: &str) -> String {
    let pad = total_bytes - marker.len() - suffix.len();
    format!("{marker}{}{suffix}", "x".repeat(pad))
}

#[tokio::test]
async fn computer_host_scope_target_id_and_app_length_bounds() {
    const MAX_TARGET_ID: usize = MAX_HOST_TARGET_ID_BYTES;
    const MAX_APP_ID: usize = MAX_HOST_APP_ID_BYTES;
    const MAX_APPS: usize = MAX_HOST_ALLOWED_APPS;
    const MAX_APPS_TOTAL: usize = MAX_HOST_ALLOWED_APPS_TOTAL_BYTES;
    const MARKER: &str = "UNBOUNDED_ID_MARKER_98765";

    let valid_ids = [
        "w".repeat(MAX_TARGET_ID),
        format!("{}z", "w".repeat(MAX_TARGET_ID - 1)),
        "é".repeat(MAX_TARGET_ID / 2),
        format!("a{}", "日".repeat(85)),
        "\"".repeat(MAX_TARGET_ID),
        "\\".repeat(MAX_TARGET_ID),
        "0x200001".into(),
        "0xffffffff".into(),
        "22".into(),
        "18446744073709551615".into(),
        "eDP-1".into(),
        "HDMI-A-1".into(),
        "WL-1".into(),
        "cg-1".into(),
        "69733382".into(),
        "37D8832A-2D66-02CA-B9F7-8F30A301B230".into(),
        "com.apple.Terminal".into(),
        "x11-DP-1".into(),
        "x11-DP-1-2.3".into(),
        "x11-atom-11".into(),
    ];
    for id in &valid_ids {
        assert!(id.len() <= MAX_TARGET_ID, "{}", id.len());
        let pol = HostScopePolicy::from_spec(HostScopeSpec {
            config_allow_apps: vec!["com.example.editor".into()],
            pinned_window_id: Some(format!("   {id}  ")),
            pinned_display_id: Some(format!("  {id}   ")),
            ..Default::default()
        })
        .unwrap_or_else(|e| panic!("valid id len={} rejected: {e}", id.len()));
        assert_eq!(pol.pinned_window_id(), Some(id.as_str()));
        assert_eq!(pol.pinned_display_id(), Some(id.as_str()));
    }
    let none_pol = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: vec!["com.example.editor".into()],
        ..Default::default()
    })
    .unwrap();
    assert_eq!(none_pol.pinned_window_id(), None);
    assert_eq!(none_pol.pinned_display_id(), None);

    let huge = make_oversized_marker_id(10_240, MARKER, "");
    let oversized_ids = [
        "w".repeat(MAX_TARGET_ID + 1),
        format!("{}a", "é".repeat(MAX_TARGET_ID / 2)),
        "é".repeat(MAX_TARGET_ID / 2 + 1),
        format!("{}é", "a".repeat(MAX_TARGET_ID - 1)),
        "\"".repeat(MAX_TARGET_ID + 1),
        "\\".repeat(MAX_TARGET_ID + 1),
        huge.clone(),
    ];
    let bad_ctrl_ids = ["", "   ", "w\n1", "w\t1", "w\0", "w\x1b[31m", "w\x7f", "w\u{009b}1"];
    for is_window in [true, false] {
        let field = if is_window { "window_id" } else { "display_id" };
        let build = |val: String| {
            HostScopePolicy::from_spec(HostScopeSpec {
                config_allow_apps: vec!["com.example.editor".into()],
                pinned_window_id: is_window.then(|| val.clone()),
                pinned_display_id: (!is_window).then_some(val),
                ..Default::default()
            })
        };
        for bad in &oversized_ids {
            let err = build(format!("  {bad}  ")).unwrap_err();
            assert!(err.contains(field), "{err}");
            assert!(err.contains(&bad.len().to_string()), "{err}");
            assert!(err.contains(&MAX_TARGET_ID.to_string()), "{err}");
            assert!(!err.contains(MARKER), "{err}");
            assert!(err.len() < 256, "err too long: {}", err.len());
        }
        for bad in bad_ctrl_ids {
            let err = build(bad.to_string()).unwrap_err();
            assert!(err.contains(field) && err.contains("control chars"), "{bad:?}: {err}");
        }
    }

    // Realistic app IDs, exact 256-byte entries, and duplicate collapse stay accepted.
    let realistic_apps = vec![
        "com.apple.TextEdit".to_string(),
        "org.gnome.TextEditor.desktop".to_string(),
        "org.freedesktop.Example.App.desktop".to_string(),
        "org.mozilla.firefox.desktop".to_string(),
        "com.example.My-App_2".to_string(),
        format!("  {}  ", "a".repeat(MAX_APP_ID)),
        format!("{}.desktop", "b".repeat(MAX_APP_ID - ".desktop".len())),
        "é".repeat(MAX_APP_ID / 2),
    ];
    let app_pol = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: realistic_apps.clone(),
        requested_allowed_apps: realistic_apps,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(app_pol.allowed_apps().len(), 8);
    assert!(app_pol.allowed_apps().iter().any(|i| i == "org.gnome.texteditor"));
    assert!(app_pol.allowed_apps().contains(&"b".repeat(MAX_APP_ID - ".desktop".len())));

    let dedup_pol = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: vec!["com.example.editor".into()],
        requested_allowed_apps: vec!["com.example.editor".into(); 80],
        ..Default::default()
    })
    .unwrap();
    assert_eq!(dedup_pol.allowed_apps(), &["com.example.editor"]);

    // Oversized app entries fail closed without echoing raw text (even with a wildcard).
    let huge_wild = make_oversized_marker_id(10_240, MARKER, "*");
    for bad_app in ["a".repeat(MAX_APP_ID + 1), huge.clone(), huge_wild] {
        let cases = [
            (
                "allow_apps",
                HostScopeSpec {
                    config_allow_apps: vec![bad_app.clone()],
                    ..Default::default()
                },
            ),
            (
                "deny_apps",
                HostScopeSpec {
                    config_allow_apps: vec!["com.example.editor".into()],
                    config_deny_apps: vec![bad_app.clone()],
                    ..Default::default()
                },
            ),
            (
                "allowed_apps",
                HostScopeSpec {
                    config_allow_apps: vec!["com.example.editor".into()],
                    requested_allowed_apps: vec![bad_app.clone()],
                    ..Default::default()
                },
            ),
        ];
        for (field, spec) in cases {
            let err = HostScopePolicy::from_spec(spec).unwrap_err();
            assert!(err.contains(field), "{err}");
            assert!(err.contains(&bad_app.len().to_string()), "{err}");
            assert!(err.contains(&MAX_APP_ID.to_string()), "{err}");
            assert!(!err.contains(MARKER), "{err}");
            assert!(err.len() < 256, "err too long: {}", err.len());
        }
    }

    // Large operator allow_apps/deny_apps stay usable when narrowed; effective allowed_apps is capped.
    let many_allow: Vec<String> = (0..80).map(|i| format!("com.example.app{i}")).collect();
    let many_deny: Vec<String> = (0..80).map(|i| format!("com.example.deny{i}")).collect();
    let narrowed = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: many_allow.clone(),
        config_deny_apps: many_deny,
        requested_allowed_apps: vec!["com.example.app0".into(), "com.example.app79".into()],
        ..Default::default()
    })
    .unwrap();
    assert_eq!(narrowed.allowed_apps().len(), 2);

    let expanded_err = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: many_allow.clone(),
        ..Default::default()
    })
    .unwrap_err();
    assert!(
        expanded_err.contains("allowed_apps")
            && expanded_err.contains("80")
            && expanded_err.contains(&MAX_APPS.to_string()),
        "{expanded_err}"
    );
    let over_count_err = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: many_allow.clone(),
        requested_allowed_apps: many_allow[..MAX_APPS + 1].to_vec(),
        ..Default::default()
    })
    .unwrap_err();
    assert!(
        over_count_err.contains("allowed_apps")
            && over_count_err.contains(&(MAX_APPS + 1).to_string())
            && over_count_err.contains(&MAX_APPS.to_string()),
        "{over_count_err}"
    );

    let exact_apps = build_max_escaped_apps(MAX_APPS, MAX_APPS_TOTAL);
    assert_eq!(
        HostScopePolicy::from_spec(HostScopeSpec {
            config_allow_apps: exact_apps.clone(),
            requested_allowed_apps: exact_apps,
            ..Default::default()
        })
        .unwrap()
        .allowed_apps()
        .len(),
        MAX_APPS
    );
    let mut over_bytes_apps: Vec<String> = (0..8)
        .map(|i| format!("{i}{}", "a".repeat(MAX_APP_ID - 1)))
        .collect();
    over_bytes_apps.push("z".into());
    let over_bytes_err = HostScopePolicy::from_spec(HostScopeSpec {
        config_allow_apps: over_bytes_apps.clone(),
        requested_allowed_apps: over_bytes_apps,
        ..Default::default()
    })
    .unwrap_err();
    assert!(
        over_bytes_err.contains("allowed_apps")
            && over_bytes_err.contains(&(MAX_APPS_TOTAL + 1).to_string())
            && over_bytes_err.contains(&MAX_APPS_TOTAL.to_string()),
        "{over_bytes_err}"
    );

    // Invalid set_pinned_window_id / set_pinned_display_id fail closed instead of unpinning.
    let rect = QuartzRect {
        x: 0.0,
        y: 0.0,
        width: 400.0,
        height: 300.0,
    };
    let good_focus = editor_focus("w1", "Doc", rect, "cg-1");
    let mut win_pol = HostScopePolicy::from_spec(HostScopeSpec {
        scope: HostScope::Window,
        config_allow_apps: vec!["com.example.editor".into()],
        ..Default::default()
    })
    .unwrap();
    win_pol.set_pinned_window_id(Some("  w1  ".into()));
    assert_eq!(win_pol.pinned_window_id(), Some("w1"));
    assert!(win_pol.check_focus(&good_focus).is_ok());
    for bad in [huge.as_str(), "w\n1", "   "] {
        win_pol.set_pinned_window_id(Some(bad.to_string()));
        assert_eq!(win_pol.pinned_window_id(), None);
        assert!(!format!("{win_pol:?}").contains(MARKER));
        let mut none_focus = good_focus.clone();
        none_focus.window_id = None;
        for probe in [&good_focus, &editor_focus(bad, "Doc", rect, "cg-1"), &none_focus] {
            let v = win_pol.check_focus(probe).unwrap_err();
            assert_eq!(v.kind, ScopeDenialKind::WindowMismatch);
            assert!(!v.message.contains(MARKER), "{}", v.message);
        }
        let hv = win_pol.check_hit_window(Some(&good_focus)).unwrap_err();
        assert_eq!(hv.kind, ScopeDenialKind::WindowMismatch);
        assert!(!hv.message.contains(MARKER), "{}", hv.message);
        let nerr = win_pol
            .narrow_with_config(&["com.example.editor".into()], &[], &[], &[])
            .unwrap_err();
        assert!(nerr.contains("window_id") && !nerr.contains(MARKER), "{nerr}");
    }
    win_pol.set_pinned_window_id(None);
    assert_eq!(win_pol.pinned_window_id(), None);
    assert!(win_pol.check_focus(&good_focus).is_ok());
    assert!(win_pol
        .narrow_with_config(&["com.example.editor".into()], &[], &[], &[])
        .is_ok());

    let mut disp_pol = HostScopePolicy::from_spec(HostScopeSpec {
        scope: HostScope::Display,
        config_allow_apps: vec!["com.example.editor".into()],
        ..Default::default()
    })
    .unwrap();
    disp_pol.set_pinned_display_id(Some("  cg-1  ".into()));
    assert_eq!(disp_pol.pinned_display_id(), Some("cg-1"));
    assert!(disp_pol.check_focus(&good_focus).is_ok());
    for bad in [huge.as_str(), "d\n1", "   "] {
        disp_pol.set_pinned_display_id(Some(bad.to_string()));
        assert_eq!(disp_pol.pinned_display_id(), None);
        assert!(!format!("{disp_pol:?}").contains(MARKER));
        for probe in [&good_focus, &editor_focus("w1", "Doc", rect, bad)] {
            let v = disp_pol.check_focus(probe).unwrap_err();
            assert_eq!(v.kind, ScopeDenialKind::DisplayMismatch);
            assert!(!v.message.contains(MARKER), "{}", v.message);
        }
        let nerr = disp_pol
            .narrow_with_config(&["com.example.editor".into()], &[], &[], &[])
            .unwrap_err();
        assert!(nerr.contains("display_id") && !nerr.contains(MARKER), "{nerr}");
    }
    disp_pol.set_pinned_display_id(None);
    assert!(disp_pol.check_focus(&good_focus).is_ok());

    // Driver-supplied oversized window_id / display_id fail closed during session open.
    let disp = HostDisplayInfo::from_quartz_bounds("cg-1", None, true, rect, 400, 300).unwrap();
    let long_id = make_oversized_marker_id(MAX_TARGET_ID + 1, MARKER, "");
    let drv_bw = FakeHostDriver::new_macos(vec![disp], editor_focus(&long_id, "Doc", rect, "cg-1"));
    let (mgr_bw, _, _) = make_host_manager(
        Arc::clone(&drv_bw),
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            ..Default::default()
        },
    );
    let bw_err = mgr_bw
        .handle_host_open(HostOpenArgs::default(), &human_ctx(1))
        .await
        .unwrap_err();
    assert!(bw_err.contains(ERR_SCOPE_MISMATCH) && !bw_err.contains(MARKER), "{bw_err}");
    assert!(drv_bw.state.lock().unwrap().closed);

    let big_disp =
        HostDisplayInfo::from_quartz_bounds(long_id.clone(), None, true, rect, 400, 300).unwrap();
    let drv_bd =
        FakeHostDriver::new_macos(vec![big_disp], editor_focus("w1", "Doc", rect, &long_id));
    let (mgr_bd, _, _) = make_host_manager(
        Arc::clone(&drv_bd),
        ComputerHostConfig {
            allow_apps: vec!["com.example.editor".into()],
            ..Default::default()
        },
    );
    let bd_err = mgr_bd
        .handle_host_open(
            HostOpenArgs {
                scope: Some(HostScope::Display),
                ..Default::default()
            },
            &human_ctx(1),
        )
        .await
        .unwrap_err();
    assert!(bd_err.contains(ERR_SCOPE_MISMATCH) && !bd_err.contains(MARKER), "{bd_err}");
    assert!(drv_bd.state.lock().unwrap().closed);
}

#[tokio::test]
async fn computer_host_approval_rejects_invalid_args_before_challenge_and_preserves_digest() {
    const MAX_TARGET_ID: usize = MAX_HOST_TARGET_ID_BYTES;
    const MAX_APP_ID: usize = MAX_HOST_APP_ID_BYTES;
    const MAX_APPS: usize = MAX_HOST_ALLOWED_APPS;
    const MAX_APPS_TOTAL: usize = MAX_HOST_ALLOWED_APPS_TOTAL_BYTES;
    const MARKER: &str = "UNBOUNDED_ID_MARKER_98765";

    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let grants = NetGrantResolver::with_store(store.as_hooked_backend());
    let storeless = NetGrantResolver::default();
    let human = human_caller();
    let apps = vec!["com.example.editor".to_string()];
    let verifier = HostApprovalVerifier::new(None);

    // Valid exact-boundary and whitespace-padded IDs preserve canonical JSON and digest.
    let valid_cases = [
        None,
        Some("w".repeat(MAX_TARGET_ID)),
        Some("é".repeat(MAX_TARGET_ID / 2)),
        Some("\"".repeat(MAX_TARGET_ID)),
        Some("\\".repeat(MAX_TARGET_ID)),
    ];
    store.seed_owner("human:owner").unwrap();
    for id in &valid_cases {
        let padded = id.as_ref().map(|s| format!("  {s}   "));
        let args = HostOpenArgs {
            scope: Some(HostScope::Window),
            display_id: padded.clone(),
            window_id: padded,
            reason: Some("  inspect  ".into()),
            ..Default::default()
        };
        verifier
            .require_host_open_approval(&args, &apps, Some("human:owner"), &grants, true)
            .await
            .unwrap();
        let ch_err = verifier
            .require_host_open_approval(&args, &apps, Some("agent:worker-1"), &grants, false)
            .await
            .unwrap_err();
        let ch = parse_challenge(&ch_err);
        let expected_args = json!({
            "allowed_apps": ["com.example.editor"],
            "display_id": id,
            "driver": null,
            "reason": "inspect",
            "scope": "window",
            "window_id": id,
        });
        assert_eq!(ch.canonical_metadata["args"], expected_args);
        assert_eq!(
            ch.action_digest_sha256,
            compute_action_digest("agent:worker-1", &expected_args, &ch.challenge_nonce)
        );
    }

    // Direct caller with mixed-case / .desktop / duplicate valid apps preserves exact args JSON.
    let direct_apps = vec![
        "org.gnome.TextEditor.desktop".to_string(),
        "Com.Example.Editor".to_string(),
        "Com.Example.Editor".to_string(),
    ];
    let direct_ch = parse_challenge(
        &verifier
            .require_host_open_approval(
                &HostOpenArgs::default(),
                &direct_apps,
                Some("agent:worker-1"),
                &grants,
                false,
            )
            .await
            .unwrap_err(),
    );
    let expected_direct_args = json!({
        "allowed_apps": ["Com.Example.Editor", "org.gnome.TextEditor.desktop"],
        "display_id": null,
        "driver": null,
        "reason": null,
        "scope": "window",
        "window_id": null,
    });
    assert_eq!(direct_ch.canonical_metadata["args"], expected_direct_args);
    assert_eq!(
        direct_ch.action_digest_sha256,
        compute_action_digest("agent:worker-1", &expected_direct_args, &direct_ch.challenge_nonce)
    );

    // Issue and resolve one valid padded 256-byte approval to verify non-eviction/non-consumption.
    let live_ver = HostApprovalVerifier::new(None);
    let exact_wid = "w".repeat(MAX_TARGET_ID);
    let padded_open = HostOpenArgs {
        scope: Some(HostScope::Window),
        window_id: Some(format!("  {exact_wid}  ")),
        ..Default::default()
    };
    let live_ch = parse_challenge(
        &live_ver
            .require_host_open_approval(&padded_open, &apps, Some("agent:worker-1"), &grants, false)
            .await
            .unwrap_err(),
    );
    let (approved_id, _) =
        create_decision_inbox_node(&store, make_decision_req(&live_ch, "agent:worker-1")).unwrap();
    resolve_decision_inbox_node(&store, &human, &approved_id, Some("approve"), false).unwrap();

    // Principal validation still runs first.
    let huge = make_oversized_marker_id(10_240, MARKER, "");
    let huge_win_args = HostOpenArgs {
        window_id: Some(huge.clone()),
        ..Default::default()
    };
    for bad_p in [None, Some("store")] {
        let err = live_ver
            .require_host_open_approval(&huge_win_args, &apps, bad_p, &grants, false)
            .await
            .unwrap_err();
        assert!(err.contains(ERR_APPROVAL_REQUIRED) && !err.contains(MARKER), "{err}");
    }

    type ExpectedBounds = Option<(usize, usize)>;
    struct InvalidCase {
        args: HostOpenArgs,
        apps: Vec<String>,
        field: &'static str,
        bounds: ExpectedBounds,
    }

    let mut invalid_cases: Vec<InvalidCase> = Vec::new();
    let bad_ids: Vec<(String, ExpectedBounds)> = vec![
        ("w".repeat(MAX_TARGET_ID + 1), Some((MAX_TARGET_ID + 1, MAX_TARGET_ID))),
        (format!("{}a", "é".repeat(MAX_TARGET_ID / 2)), Some((MAX_TARGET_ID + 1, MAX_TARGET_ID))),
        ("\"".repeat(MAX_TARGET_ID + 1), Some((MAX_TARGET_ID + 1, MAX_TARGET_ID))),
        ("\\".repeat(MAX_TARGET_ID + 1), Some((MAX_TARGET_ID + 1, MAX_TARGET_ID))),
        (huge.clone(), Some((10_240, MAX_TARGET_ID))),
        ("".into(), None),
        ("   ".into(), None),
        ("w\n1".into(), None),
        ("w\0".into(), None),
        ("w\x7f".into(), None),
    ];
    for (val, bounds) in bad_ids {
        invalid_cases.push(InvalidCase {
            args: HostOpenArgs {
                window_id: Some(val.clone()),
                ..Default::default()
            },
            apps: apps.clone(),
            field: "window_id",
            bounds,
        });
        invalid_cases.push(InvalidCase {
            args: HostOpenArgs {
                display_id: Some(val),
                ..Default::default()
            },
            apps: apps.clone(),
            field: "display_id",
            bounds,
        });
    }
    let mut over_bytes_apps: Vec<String> = (0..8)
        .map(|i| format!("{i}{}", "a".repeat(MAX_APP_ID - 1)))
        .collect();
    over_bytes_apps.push("z".into());
    let bad_app_lists: Vec<(Vec<String>, ExpectedBounds)> = vec![
        (vec!["a".repeat(MAX_APP_ID + 1)], Some((MAX_APP_ID + 1, MAX_APP_ID))),
        (vec![huge.clone()], Some((10_240, MAX_APP_ID))),
        (vec![format!("{}a", " ".repeat(10_239))], Some((10_240, MAX_APP_ID))),
        (
            (0..=MAX_APPS).map(|i| format!("app-{i}")).collect(),
            Some((MAX_APPS + 1, MAX_APPS)),
        ),
        (over_bytes_apps, Some((MAX_APPS_TOTAL + 1, MAX_APPS_TOTAL))),
        (vec!["bad\napp".into()], None),
        (vec!["\tapp".into()], None),
        (vec!["   ".into()], None),
        (vec!["com.example.*".into()], None),
        (vec![".desktop".into()], None),
    ];
    for (list, bounds) in bad_app_lists {
        invalid_cases.push(InvalidCase {
            args: HostOpenArgs::default(),
            apps: list,
            field: "allowed_apps",
            bounds,
        });
    }

    let check_rejected = |err: &str, field: &str, bounds: ExpectedBounds| {
        assert!(err.starts_with(POLICY_BLOCKED_PREFIX), "{err}");
        assert!(!err.contains(ERR_APPROVAL_REQUIRED), "{err}");
        assert!(!err.contains("canonical_prompt"), "{err}");
        assert!(!err.contains("challenge_nonce"), "{err}");
        assert!(!err.contains('{'), "{err}");
        assert!(!err.contains(MARKER), "{err}");
        assert!(err.contains(field), "{field}: {err}");
        assert!(err.len() < 256, "err too long: {}", err.len());
        if let Some((got, limit)) = bounds {
            assert!(err.contains(&got.to_string()), "missing {got}: {err}");
            assert!(err.contains(&limit.to_string()), "missing {limit}: {err}");
        }
    };

    let fresh_ver = HostApprovalVerifier::new(None);
    for case in &invalid_cases {
        for caller in ["agent:worker-1", "human:owner"] {
            let err = fresh_ver
                .require_host_open_approval(&case.args, &case.apps, Some(caller), &grants, false)
                .await
                .unwrap_err();
            check_rejected(&err, case.field, case.bounds);
        }
        let mut with_approval = case.args.clone();
        with_approval.approval_id = Some(approved_id.clone());
        for (ver, resolver) in [(&fresh_ver, &storeless), (&live_ver, &grants)] {
            let err = ver
                .require_host_open_approval(
                    &with_approval,
                    &case.apps,
                    Some("agent:worker-1"),
                    resolver,
                    true,
                )
                .await
                .unwrap_err();
            check_rejected(&err, case.field, case.bounds);
        }
    }
    assert!(format!("{fresh_ver:?}").contains("pending: 0"), "{fresh_ver:?}");

    // PolicyHandle::check_host_open also rejects oversized IDs without minting a challenge.
    let policy = PolicyHandle::default();
    policy.update_host(
        true,
        ComputerHostConfig {
            allow_apps: apps.clone(),
            ..Default::default()
        },
    );
    for (field, bad_args) in [
        ("window_id", huge_win_args.clone()),
        (
            "display_id",
            HostOpenArgs {
                display_id: Some(huge),
                ..Default::default()
            },
        ),
    ] {
        let err = policy
            .check_host_open(&bad_args, Some("agent:worker-1"), false, false)
            .await
            .unwrap_err();
        assert!(
            err.contains(field)
                && err.contains("10240")
                && err.contains(&MAX_TARGET_ID.to_string())
                && !err.contains(ERR_APPROVAL_REQUIRED)
                && !err.contains(MARKER),
            "{err}"
        );
    }
    assert!(format!("{:?}", policy.host_approvals()).contains("pending: 0"));

    // 140 (> 128 pending cap) rejected calls neither evict nor consume the valid approval,
    // and the trimmed 256-byte window_id matches the padded challenge's digest.
    for _ in 0..140 {
        assert!(live_ver
            .require_host_open_approval(&huge_win_args, &apps, Some("agent:worker-1"), &grants, false)
            .await
            .is_err());
    }
    assert!(format!("{live_ver:?}").contains("pending: 1"), "{live_ver:?}");
    let trimmed_approve = HostOpenArgs {
        scope: Some(HostScope::Window),
        window_id: Some(exact_wid),
        approval_id: Some(approved_id),
        ..Default::default()
    };
    live_ver
        .require_host_open_approval(&trimmed_approve, &apps, Some("agent:worker-1"), &grants, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn computer_host_approval_worst_case_prompt_fits_confirm_budget() {
    const MAX_TARGET_ID: usize = MAX_HOST_TARGET_ID_BYTES;
    const MAX_APPS: usize = MAX_HOST_ALLOWED_APPS;
    const MAX_APPS_TOTAL: usize = MAX_HOST_ALLOWED_APPS_TOTAL_BYTES;
    const CONFIRM_TITLE_CAP_CHARS: usize = 512;
    const CONFIRM_PROMPT_CAP_CHARS: usize = 8_192;

    let apps = build_max_escaped_apps(MAX_APPS, MAX_APPS_TOTAL);
    let max_display = "\"".repeat(MAX_TARGET_ID);
    let max_window = "\\".repeat(MAX_TARGET_ID);
    let scope = HostScopePolicy::from_spec(HostScopeSpec {
        scope: HostScope::AllDisplays,
        config_allow_apps: apps.clone(),
        requested_allowed_apps: apps.clone(),
        pinned_display_id: Some(max_display.clone()),
        pinned_window_id: Some(max_window.clone()),
        ..Default::default()
    })
    .unwrap();
    let args = HostOpenArgs {
        scope: Some(HostScope::AllDisplays),
        driver: Some(HostDriver::Wayland),
        allowed_apps: apps.clone(),
        display_id: Some(max_display),
        window_id: Some(max_window),
        reason: Some("\"".repeat(250)),
        ..Default::default()
    };

    // Maximum 262-byte canonical principal (bare 256 + "agent:") and 20-char i64 timestamp.
    let extreme_store = Store::from_backend(Arc::new(FilteredStoreBackend {
        inner: MemoryBackend::new(),
        hidden_kind: String::new(),
        clock_offset_ms: std::sync::atomic::AtomicI64::new(i64::MIN),
    }));
    let extreme_grants = NetGrantResolver::with_store(extreme_store.as_hooked_backend());
    let verifier = HostApprovalVerifier::new(None);
    let bare_principal = "p".repeat(256);
    let ch = parse_challenge(
        &verifier
            .require_host_open_approval(
                &args,
                scope.allowed_apps(),
                Some(&bare_principal),
                &extreme_grants,
                false,
            )
            .await
            .unwrap_err(),
    );
    assert_eq!(ch.principal.len(), 262);
    assert_eq!(ch.expires_at_ms.to_string().len(), 20);
    assert_eq!(ch.canonical_metadata["args"]["reason"].as_str().unwrap().len(), 200);
    assert_eq!(
        ch.canonical_metadata["args"]["allowed_apps"]
            .as_array()
            .unwrap()
            .len(),
        MAX_APPS
    );
    assert!(ch.canonical_prompt.contains(&"\\\"".repeat(MAX_TARGET_ID)));
    assert!(ch.canonical_prompt.contains(&"\\\\".repeat(MAX_TARGET_ID)));
    assert_eq!(ch.canonical_prompt.len(), 6_388);
    assert!(ch.canonical_prompt.chars().count() <= CONFIRM_PROMPT_CAP_CHARS);
    assert!(ch.canonical_title.chars().count() <= CONFIRM_TITLE_CAP_CHARS);
    let trailer = format!(
        " | challenge_nonce: {} | action_digest_sha256: {} | expires_at_ms: {}",
        ch.challenge_nonce, ch.action_digest_sha256, ch.expires_at_ms
    );
    assert!(ch.canonical_prompt.ends_with(&trailer));
    let clipped: String = ch
        .canonical_prompt
        .chars()
        .take(CONFIRM_PROMPT_CAP_CHARS)
        .collect();
    assert_eq!(clipped, ch.canonical_prompt);
    assert_eq!(
        ch.action_digest_sha256,
        compute_action_digest(&ch.principal, &ch.canonical_metadata["args"], &ch.challenge_nonce)
    );

    // Byte-for-byte parity with canonical Store Inbox materialization and round-trip consume.
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let grants = NetGrantResolver::with_store(store.as_hooked_backend());
    let principal_256 = format!("agent:{}", "p".repeat(250));
    let live_ch = parse_challenge(
        &verifier
            .require_host_open_approval(
                &args,
                scope.allowed_apps(),
                Some(&principal_256),
                &grants,
                false,
            )
            .await
            .unwrap_err(),
    );
    assert!(live_ch.canonical_prompt.chars().count() <= CONFIRM_PROMPT_CAP_CHARS);
    store.seed_owner("human:owner").unwrap();
    let (aid, _) =
        create_decision_inbox_node(&store, make_decision_req(&live_ch, "human:owner")).unwrap();
    resolve_decision_inbox_node(&store, &human_caller(), &aid, Some("approve"), false).unwrap();
    let mut approved = args.clone();
    approved.approval_id = Some(aid);
    verifier
        .require_host_open_approval(&approved, scope.allowed_apps(), Some(&principal_256), &grants, true)
        .await
        .unwrap();

    // Stepping 1 byte past any cap fails closed without issuing a challenge.
    let mut over_win = args.clone();
    over_win.window_id = Some("\\".repeat(MAX_TARGET_ID + 1));
    let mut over_disp = args.clone();
    over_disp.display_id = Some("\"".repeat(MAX_TARGET_ID + 1));
    let mut over_apps = apps;
    over_apps[0].push('"');
    for (bad_args, bad_apps) in [
        (&over_win, scope.allowed_apps()),
        (&over_disp, scope.allowed_apps()),
        (&args, over_apps.as_slice()),
    ] {
        let err = verifier
            .require_host_open_approval(bad_args, bad_apps, Some(&principal_256), &grants, false)
            .await
            .unwrap_err();
        assert!(!err.contains(ERR_APPROVAL_REQUIRED), "{err}");
    }
}

struct ReadFaultStoreBackend {
    inner: MemoryBackend,
    fail_reads: AtomicBool,
    block_gate: Option<Arc<(Mutex<bool>, std::sync::Condvar)>>,
}

impl StoreBackend for ReadFaultStoreBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }
    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.inner.commit(preconditions, ops)
    }
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        if let Some(gate) = &self.block_gate {
            let (lock, cv) = &**gate;
            let guard = lock.lock().unwrap();
            let _ = cv
                .wait_timeout_while(guard, Duration::from_secs(10), |released| !*released)
                .unwrap();
        }
        if self.fail_reads.load(Ordering::Relaxed) {
            return Err("simulated store read failure".into());
        }
        self.inner.read(req)
    }
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }
}

#[tokio::test]
async fn computer_host_approval_multi_user_owner_tenancy_and_demotion() {
    use impromptu_core::state::{CommitMeta, CommitProvenance};
    use impromptu_store::STORE_SOCKET_ENV;

    let tmp = tempfile::tempdir().unwrap();
    let apps = vec!["com.example.editor".to_string()];
    let base_args = HostOpenArgs {
        scope: Some(HostScope::Window),
        allowed_apps: apps.clone(),
        reason: Some("inspect editor".into()),
        ..Default::default()
    };
    let with_id = |id: &str| {
        let mut a = base_args.clone();
        a.approval_id = Some(id.to_string());
        a
    };
    let verifier = HostApprovalVerifier::new(Some(tmp.path().to_path_buf()));

    // Storeless direct human:owner stays green.
    let storeless = NetGrantResolver::default();
    assert!(!storeless.has_store_source());
    verifier
        .require_host_open_approval(&base_args, &apps, Some("human:owner"), &storeless, true)
        .await
        .unwrap();

    // Direct human:owner fails closed on Store read error, unavailable target, and timeout.
    let err_store = Store::from_backend_unhooked(Arc::new(ReadFaultStoreBackend {
        inner: MemoryBackend::new(),
        fail_reads: AtomicBool::new(true),
        block_gate: None,
    }));
    let read_err = verifier
        .require_host_open_approval(
            &base_args,
            &apps,
            Some("human:owner"),
            &NetGrantResolver::with_store(err_store.as_hooked_backend()),
            true,
        )
        .await
        .unwrap_err();
    assert!(read_err.contains("simulated store read failure"), "{read_err}");

    let unavail_grants = NetGrantResolver::from_host_and_env(
        None,
        Some("memory://"),
        &BTreeMap::from([(STORE_SOCKET_ENV.to_string(), String::new())]),
    );
    assert!(unavail_grants.has_store_source());
    let unavail_err = verifier
        .require_host_open_approval(&base_args, &apps, Some("human:owner"), &unavail_grants, true)
        .await
        .unwrap_err();
    assert!(unavail_err.contains("unavailable"), "{unavail_err}");

    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let slow_store = Store::from_backend_unhooked(Arc::new(ReadFaultStoreBackend {
        inner: MemoryBackend::new(),
        fail_reads: AtomicBool::new(false),
        block_gate: Some(Arc::clone(&gate)),
    }));
    let timeout_err = verifier
        .require_host_open_approval(
            &base_args,
            &apps,
            Some("human:owner"),
            &NetGrantResolver::with_store(slow_store.as_hooked_backend()),
            true,
        )
        .await
        .unwrap_err();
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    assert!(timeout_err.contains("timed out"), "{timeout_err}");

    // 1. Populated store_members WITHOUT store:meta; human:alice has no role:owner node.
    let backend = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(Arc::clone(&backend) as Arc<dyn StoreBackend>);
    let raw_store = Store::from_backend_unhooked(Arc::clone(&backend) as Arc<dyn StoreBackend>);
    let grants = NetGrantResolver::with_store(store.as_hooked_backend());
    let alice = Caller::human("alice").unwrap();
    let co = Caller::human("co").unwrap();
    raw_store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("human:bob".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:dis-owner".into()),
                    tags: vec!["actor".into(), "human".into(), "disabled".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();
    for (p, role, status) in [
        ("human:alice", "owner", "active"),
        ("human:co", "owner", "active"),
        ("human:dis-owner", "owner", "active"),
        ("human:carol", "admin", "active"),
        ("human:bob", "member", "active"),
        ("human:dave", "guest", "active"),
        ("human:susp", "owner", "suspended"),
        ("human:rev", "owner", "revoked"),
    ] {
        seed_store_member(&store, p, role, status);
    }

    // Direct approval_id: None allows active Owner, denies all non-Owners & human:owner.
    verifier
        .require_host_open_approval(&base_args, &apps, Some("human:alice"), &grants, true)
        .await
        .unwrap();
    for bad in [
        "human:carol",
        "human:bob",
        "human:dave",
        "human:susp",
        "human:rev",
        "human:dis-owner",
        "human:eve",
        "human:owner",
    ] {
        let err = verifier
            .require_host_open_approval(&base_args, &apps, Some(bad), &grants, true)
            .await
            .expect_err(&format!("direct host open must deny {bad}"));
        assert!(err.contains(ERR_APPROVAL_REQUIRED), "{bad}: {err}");
    }

    // Helper to forge a raw v2 resolution bypassing StoreHooks provenance stamping.
    let raw_resolve = |id: &str, actor: &str, prov: Option<Value>| {
        let node = raw_store.node_get(id).unwrap().unwrap();
        let ts = raw_store.now_ms();
        let mut body = node.body.clone();
        body["status"] = json!("responded");
        body["resolved_by"] = json!(actor);
        body["resolved_at"] = json!(ts);
        body["answer"] = json!("approve");
        body["response"] = json!({ "text": "approve", "value": "approve" });
        let mut payload = json!({
            "node_id": id,
            "request_id": id,
            "status": "responded",
            "cancelled": false,
            "answer": "approve",
            "response": { "text": "approve", "value": "approve" },
            "resolved_by": actor,
            "resolved_at": ts,
        });
        if let Some(p) = prov {
            payload["provenance"] = p;
        }
        raw_store
            .commit_as(
                &Caller::new(actor),
                &[Precondition::NodeVersion { id: id.into(), expected: 1 }],
                &[
                    CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec!["inbox".into(), "status:responded".into()],
                        owner: node.owner,
                        body,
                    },
                    CommitOp::EmitEvent {
                        kind: DECISION_RESOLVED_EVENT.into(),
                        actor: actor.into(),
                        target: id.into(),
                        payload,
                    },
                ],
            )
            .unwrap();
    };

    let ch = parse_challenge(
        &verifier
            .require_host_open_approval(&base_args, &apps, Some("agent:worker-1"), &grants, false)
            .await
            .unwrap_err(),
    );

    // Rejects legacy ["role:human", caller] and omitted handles even when resolved by Owner.
    let mut legacy_human_req = make_decision_req(&ch, "agent:worker-1");
    legacy_human_req.target_handles = vec!["role:human".into(), "agent:worker-1".into()];
    let (legacy_human_id, _) = create_decision_inbox_node(&store, legacy_human_req).unwrap();
    resolve_decision_inbox_node(&store, &alice, &legacy_human_id, Some("approve"), false).unwrap();
    assert!(verifier
        .require_host_open_approval(&with_id(&legacy_human_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .unwrap_err()
        .contains("handles"));

    let mut omitted_req = make_decision_req(&ch, "agent:worker-1");
    omitted_req.target_handles = Vec::new();
    let (omitted_id, _) = create_decision_inbox_node(&store, omitted_req).unwrap();
    resolve_decision_inbox_node(&store, &alice, &omitted_id, Some("approve"), false).unwrap();
    assert!(verifier
        .require_host_open_approval(&with_id(&omitted_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .unwrap_err()
        .contains("handles"));

    // Rejects non-Owner human node.owner != caller (even when resolved by active Owner).
    for non_owner in ["human:bob", "human:carol"] {
        let mut req = make_decision_req(&ch, non_owner);
        req.target_handles = vec!["role:owner".into(), ch.principal.clone()];
        let (nid, _) = create_decision_inbox_node(&store, req).unwrap();
        resolve_decision_inbox_node(&store, &alice, &nid, Some("approve"), false).unwrap();
        let err = verifier
            .require_host_open_approval(&with_id(&nid), &apps, Some("agent:worker-1"), &grants, false)
            .await
            .unwrap_err();
        assert!(err.contains("Store Owner"), "{non_owner}: {err}");
    }

    // Rejects forged non-Owner resolved_by/ev.actor even with provenance == "directive".
    let mk_owner_card = |req_by: &str| {
        let mut req = make_decision_req(&ch, req_by);
        req.target_handles = vec!["role:owner".into(), ch.principal.clone()];
        create_decision_inbox_node(&store, req).unwrap().0
    };
    for bad_resolver in ["human:carol", "human:bob", "human:dave", "human:owner"] {
        let fid = mk_owner_card("agent:worker-1");
        raw_resolve(&fid, bad_resolver, Some(json!("directive")));
        let err = verifier
            .require_host_open_approval(&with_id(&fid), &apps, Some("agent:worker-1"), &grants, false)
            .await
            .unwrap_err();
        assert!(err.contains("Store Owner"), "{bad_resolver}: {err}");
    }

    // Rejects decision.resolved with non-"directive" or missing provenance (incl. hooked Request clamp).
    let req_clamped_id = mk_owner_card("agent:worker-1");
    let req_store = store.clone().with_commit_meta(CommitMeta {
        provenance: Some(CommitProvenance::Request),
        ..Default::default()
    });
    resolve_decision_inbox_node(&req_store, &alice, &req_clamped_id, Some("approve"), false).unwrap();
    let err = verifier
        .require_host_open_approval(&with_id(&req_clamped_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .unwrap_err();
    assert!(err.contains("provenance"), "{err}");

    for (label, bad_prov) in [
        ("omitted", None),
        ("null", Some(Value::Null)),
        ("request", Some(json!("request"))),
        ("untrusted_data", Some(json!("untrusted_data"))),
        ("bogus", Some(json!("bogus"))),
        ("uppercase", Some(json!("DIRECTIVE"))),
        ("number", Some(json!(123))),
        ("bool", Some(json!(true))),
        ("object", Some(json!({}))),
    ] {
        let pid = mk_owner_card("agent:worker-1");
        raw_resolve(&pid, "human:alice", bad_prov);
        let err = verifier
            .require_host_open_approval(&with_id(&pid), &apps, Some("agent:worker-1"), &grants, false)
            .await
            .expect_err(&format!("provenance {label} must fail"));
        assert!(err.contains("provenance"), "{label}: {err}");
    }

    // Post-approval demotion and revocation of human:co between v2 resolution and consumption.
    let co_resolved_id = mk_owner_card("agent:worker-1");
    resolve_decision_inbox_node(&store, &co, &co_resolved_id, Some("approve"), false).unwrap();
    let co_owned_id = mk_owner_card("human:co");
    resolve_decision_inbox_node(&store, &alice, &co_owned_id, Some("approve"), false).unwrap();
    verifier
        .require_host_open_approval(&with_id(&co_resolved_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .unwrap();
    verifier
        .require_host_open_approval(&with_id(&co_owned_id), &apps, Some("agent:worker-1"), &grants, false)
        .await
        .unwrap();

    seed_store_member(&store, "human:co", "member", "active");
    for id in [&co_resolved_id, &co_owned_id] {
        let err = verifier
            .require_host_open_approval(&with_id(id), &apps, Some("agent:worker-1"), &grants, true)
            .await
            .unwrap_err();
        assert!(err.contains("Store Owner"), "demoted {id}: {err}");
    }
    seed_store_member(&store, "human:co", "owner", "revoked");
    assert!(verifier
        .require_host_open_approval(&with_id(&co_resolved_id), &apps, Some("agent:worker-1"), &grants, true)
        .await
        .unwrap_err()
        .contains("Store Owner"));

    // Canonical approval created & resolved by active Owner human:alice succeeds once.
    let ok_id = mk_owner_card("human:alice");
    let ok_node = resolve_decision_inbox_node(&store, &alice, &ok_id, Some("approve"), false).unwrap();
    assert_eq!(ok_node.version, 2);
    assert_eq!(ok_node.body["handles"], json!(["role:owner", "agent:worker-1"]));
    assert!(ok_node.body.get("overridden_target").is_none());
    assert_eq!(ok_node.body.as_object().unwrap().len(), 18);
    verifier
        .require_host_open_approval(&with_id(&ok_id), &apps, Some("agent:worker-1"), &grants, true)
        .await
        .unwrap();
    assert!(verifier
        .require_host_open_approval(&with_id(&ok_id), &apps, Some("agent:worker-1"), &grants, true)
        .await
        .is_err());

    // 2. Empty store_members + store:meta multi_user fallback.
    let meta_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let meta_grants = NetGrantResolver::with_store(meta_store.as_hooked_backend());
    meta_store
        .commit_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("human:alice".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:owner".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:admin".into()),
                    tags: vec!["actor".into(), "human".into(), "role:admin".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:dis".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into(), "disabled".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:susp".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into(), "status:suspended".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:rev".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into(), "role:revoked".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:deny".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into(), "rbac:denied".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("store:meta".into()),
                    tags: vec!["kind:policy".into()],
                    owner: "human:alice".into(),
                    body: json!({ "tenancy": "multi_user" }),
                },
            ],
        )
        .unwrap();
    verifier
        .require_host_open_approval(&base_args, &apps, Some("human:alice"), &meta_grants, true)
        .await
        .unwrap();
    for bad in [
        "human:owner",
        "human:admin",
        "human:dis",
        "human:susp",
        "human:rev",
        "human:deny",
        "human:eve",
    ] {
        assert!(
            verifier
                .require_host_open_approval(&base_args, &apps, Some(bad), &meta_grants, true)
                .await
                .is_err(),
            "{bad} must be denied on empty-roster MultiUser"
        );
    }
    let m_ch = parse_challenge(
        &verifier
            .require_host_open_approval(&base_args, &apps, Some("agent:worker-1"), &meta_grants, false)
            .await
            .unwrap_err(),
    );
    let mut m_req = make_decision_req(&m_ch, "agent:worker-1");
    m_req.target_handles = vec!["role:owner".into(), m_ch.principal.clone()];
    let (m_id, _) = create_decision_inbox_node(&meta_store, m_req).unwrap();
    resolve_decision_inbox_node(&meta_store, &alice, &m_id, Some("approve"), false).unwrap();
    verifier
        .require_host_open_approval(&with_id(&m_id), &apps, Some("agent:worker-1"), &meta_grants, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn computer_safety_confirmation_rejects_invalid_session_id_pre_challenge() {
    use impromptu_computer::host::approval::SafetyConfirmationReq;

    const MARKER: &str = "SECRET_SID_MARKER_77";
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let grants = NetGrantResolver::with_store(store.as_hooked_backend());
    let storeless = NetGrantResolver::default();
    let args = json!({ "action": "click", "x": 10.0, "y": 20.0 });

    // 64-byte, padded, and blank session_id values remain valid.
    let live_ver = HostApprovalVerifier::new(None);
    let sid_64 = "s".repeat(64);
    let padded_64 = format!("  {sid_64}  ");
    let ch = parse_challenge(
        &live_ver
            .require_safety_confirmation(
                SafetyConfirmationReq {
                    tool_name: "computer_act",
                    session_id: Some(&padded_64),
                    args_without_approval_id: &args,
                    explanation: Some("Confirm"),
                    approval_id: None,
                    principal: Some("agent:worker-1"),
                    consume: false,
                },
                &grants,
            )
            .await
            .unwrap_err(),
    );
    assert_eq!(ch.canonical_metadata["session_id"], json!(sid_64));
    store.seed_owner("human:owner").unwrap();
    let (aid, _) =
        create_decision_inbox_node(&store, make_decision_req(&ch, "agent:worker-1")).unwrap();
    resolve_decision_inbox_node(&store, &human_caller(), &aid, Some("approve"), false).unwrap();

    let blank_ch = parse_challenge(
        &live_ver
            .require_safety_confirmation(
                SafetyConfirmationReq {
                    tool_name: "computer_act",
                    session_id: Some("   "),
                    args_without_approval_id: &args,
                    explanation: None,
                    approval_id: None,
                    principal: Some("agent:worker-1"),
                    consume: false,
                },
                &grants,
            )
            .await
            .unwrap_err(),
    );
    assert_eq!(blank_ch.canonical_metadata["session_id"], Value::Null);

    let mut bad_sids: Vec<(String, Option<usize>)> = vec![
        (format!("{MARKER}{}", "s".repeat(65 - MARKER.len())), Some(65)),
        (format!("{MARKER}{}", "s".repeat(1_024 - MARKER.len())), Some(1_024)),
    ];
    for ctrl in ['\0', '\n', '\t', '\x1b', '\x7f', '\u{009b}'] {
        bad_sids.push((format!("cs{ctrl}{MARKER}"), None));
    }

    let fresh_ver = HostApprovalVerifier::new(None);
    for (bad_sid, want_len) in &bad_sids {
        for (ver, resolver, ap_id) in [
            (&fresh_ver, &grants, None),
            (&fresh_ver, &storeless, Some(aid.as_str())),
            (&live_ver, &grants, Some(aid.as_str())),
        ] {
            let err = ver
                .require_safety_confirmation(
                    SafetyConfirmationReq {
                        tool_name: "computer_act",
                        session_id: Some(bad_sid),
                        args_without_approval_id: &args,
                        explanation: None,
                        approval_id: ap_id,
                        principal: Some("agent:worker-1"),
                        consume: true,
                    },
                    resolver,
                )
                .await
                .unwrap_err();
            assert!(err.starts_with(POLICY_BLOCKED_PREFIX), "{err}");
            assert!(!err.contains(ERR_APPROVAL_REQUIRED), "{err}");
            assert!(!err.contains(MARKER), "{err}");
            assert!(!err.contains('{'), "{err}");
            assert!(err.contains("session_id"), "{err}");
            if let Some(n) = want_len {
                assert!(err.contains(&n.to_string()) && err.contains("64"), "{err}");
            }
        }
    }
    assert!(format!("{fresh_ver:?}").contains("pending: 0"), "{fresh_ver:?}");

    // 140 rejected calls (> 128 pending cap) neither evict nor consume the live challenge.
    let oversized = "x".repeat(65);
    for _ in 0..140 {
        let err = live_ver
            .require_safety_confirmation(
                SafetyConfirmationReq {
                    tool_name: "computer_act",
                    session_id: Some(&oversized),
                    args_without_approval_id: &args,
                    explanation: None,
                    approval_id: None,
                    principal: Some("agent:worker-1"),
                    consume: false,
                },
                &grants,
            )
            .await
            .unwrap_err();
        assert!(!err.contains(ERR_APPROVAL_REQUIRED), "{err}");
    }
    live_ver
        .require_safety_confirmation(
            SafetyConfirmationReq {
                tool_name: "computer_act",
                session_id: Some(&sid_64),
                args_without_approval_id: &args,
                explanation: Some("Confirm"),
                approval_id: Some(&aid),
                principal: Some("agent:worker-1"),
                consume: true,
            },
            &grants,
        )
        .await
        .unwrap();
}

async fn spawn_bridged_duplex(
    factory: Arc<FakeHostFactory>,
    store: Store,
) -> (RpcPeer, tokio::task::JoinHandle<Result<(), String>>) {
    let (cli_io, srv_io) = tokio::io::duplex(256 * 1024);
    let (srv_r, srv_w) = tokio::io::split(srv_io);
    let (cli_r, cli_w) = tokio::io::split(cli_io);
    let srv = tokio::spawn(async move {
        Box::pin(run_plugin_io_with_factory(srv_r, srv_w, &BTreeMap::new(), factory, None)).await
    });
    let mut reg = RpcRegistry::default();
    impromptu_store::plugin_bridge::register_store_bridge_rpcs(&mut reg, store, "computer")
        .unwrap();
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(cli_r), cli_w, reg);
    (peer, srv)
}

#[tokio::test]
async fn oop_bridge_store_backend_e2e_net_grants_approvals_and_rendezvous_parity() {
    use impromptu_computer::rendezvous::canonical_store_target;
    use impromptu_computer::COMPUTER_PLUGIN_TOML;
    use impromptu_core::plugin::{
        plugin_spec_from_manifest_toml, Capability, PluginPolicyConfig,
    };
    use impromptu_core::state::{ColSpec, ColType, CommitMeta, SqlVal, TableSpec};

    // 1. Manifest grants read-only `tables` + `graph.read` and exact `read_tables` only.
    let spec = plugin_spec_from_manifest_toml(
        "computer",
        COMPUTER_PLUGIN_TOML,
        std::path::PathBuf::from("."),
        &PluginPolicyConfig { enabled: Some(true), grant_manifest: true, ..Default::default() },
    )
    .unwrap();
    assert!(spec.allowed.allows(Capability::Tables));
    assert!(spec.allowed.allows(Capability::GraphRead));
    assert_eq!(spec.read_tables, vec!["tool_grants", "store_members"]);
    assert!(spec.write_tables.is_empty());

    // 2. Rendezvous canonicalization matches `impromptu_store::canonical_store_path_str`.
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(canonical_store_target(None), "nostore");
    assert_eq!(canonical_store_target(Some("   ")), "nostore");
    assert_eq!(canonical_store_target(Some("nostore")), "nostore");
    for noop in ["noop", "noop://", ":noop:"] {
        assert_eq!(canonical_store_target(Some(noop)), noop);
    }
    let local_db = tmp.path().join("store.db").to_string_lossy().into_owned();
    let missing_db = tmp.path().join("missing/store.db").to_string_lossy().into_owned();
    let remote_uri = "postgres://user:s3cr3t@db.example:5432/imp?password=pw";
    for raw in [
        "memory",
        "memory://",
        ":memory:",
        "relative.db",
        local_db.as_str(),
        missing_db.as_str(),
        remote_uri,
    ] {
        assert_eq!(
            canonical_store_target(Some(raw)),
            impromptu_store::canonical_store_path_str(std::path::Path::new(raw)),
            "raw={raw}"
        );
    }
    let redacted = canonical_store_target(Some(remote_uri));
    assert!(!redacted.contains("s3cr3t") && !redacted.contains("=pw"), "{redacted}");

    let disp = HostDisplayInfo::from_quartz_bounds(
        "cg-1",
        None,
        true,
        QuartzRect { x: 0.0, y: 0.0, width: 400.0, height: 300.0 },
        400,
        300,
    )
    .unwrap();
    let focus = editor_focus(
        "w1",
        "Doc",
        QuartzRect { x: 0.0, y: 0.0, width: 400.0, height: 300.0 },
        "cg-1",
    );
    let factory = FakeHostFactory::new(FakeHostDriver::new_macos(vec![disp], focus));
    let hello_body = |state_dir: &std::path::Path, granted: Value| {
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "lead",
            "granted": granted,
            "host": {
                "principal": "agent:lead",
                "store_target": "memory://",
                "state_dir": state_dir.to_string_lossy(),
            },
            "group_configs": {
                "computer": { "enabled": true, "config": {} },
                "computer_policy": { "enabled": true, "config": {} },
                "computer_host": { "enabled": true, "config": { "allow_apps": ["com.example.editor"] } }
            }
        })
    };
    let host_open_ev = |principal: &str, args: Value| {
        json!({
            "kind": "tool.call",
            "turn": 1,
            "payload": { "id": "ho", "name": TOOL_COMPUTER_HOST_OPEN, "args": args },
            "trusted": { "principal": principal }
        })
    };
    let nav_ev = |url: &str| {
        json!({
            "kind": "tool.call",
            "turn": 1,
            "payload": {
                "id": "nv",
                "name": "computer_navigate",
                "args": { "action": "goto", "url": url }
            },
            "trusted": { "principal": "agent:lead" }
        })
    };

    // Seed single-user Store with a `tool_grants` allow row for `agent:lead`.
    let su_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    su_store
        .ensure_table_spec(&TableSpec {
            name: "tool_grants".into(),
            primary_key: "id".into(),
            columns: vec![
                ColSpec::new("id", ColType::Text),
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("scope", ColType::Text),
                ColSpec::new("effect", ColType::Text),
                ColSpec::new("granted_by", ColType::Text),
                ColSpec::new("one_shot", ColType::Bool),
                ColSpec::new("revoked", ColType::Bool),
                ColSpec::new("created_at", ColType::Int),
                ColSpec::new("expires_at", ColType::Int),
            ],
            indexes: vec![],
            versioned: true,
        })
        .unwrap();
    let now = su_store.now_ms();
    let human = human_caller();
    su_store
        .backend()
        .commit_with_meta(
            &human.principal,
            &[],
            &[CommitOp::TablePut {
                table: "tool_grants".into(),
                pk: SqlVal::Text("g-1".into()),
                values: BTreeMap::from([
                    ("id".into(), SqlVal::Text("g-1".into())),
                    ("principal".into(), SqlVal::Text("agent:lead".into())),
                    ("scope".into(), SqlVal::Text("net:198.51.100.10".into())),
                    ("effect".into(), SqlVal::Text("allow".into())),
                    ("granted_by".into(), SqlVal::Text(human.principal.clone())),
                    ("one_shot".into(), SqlVal::Bool(false)),
                    ("revoked".into(), SqlVal::Bool(false)),
                    ("created_at".into(), SqlVal::Int(now)),
                    ("expires_at".into(), SqlVal::Int(now + 600_000)),
                ]),
                actor: human.principal.clone(),
                silent: false,
            }],
            &CommitMeta::default(),
        )
        .unwrap();

    // 3. Without granted bridge capabilities, configured `store_target` fails closed immediately
    //    (no reverse-RPC hang, no storeless bypass for direct `human:owner`).
    let (no_cap_peer, no_cap_srv) = spawn_duplex(Arc::clone(&factory), None).await;
    let _: Value = no_cap_peer
        .call(METHOD_PLUGIN_HELLO, hello_body(&tmp.path().join("nocap"), json!([])), None, None)
        .await
        .unwrap();
    let unavail = no_cap_peer
        .call(METHOD_EVENT_HANDLE, host_open_ev("human:owner", json!({})), None, None)
        .await
        .unwrap_err();
    assert!(unavail.message.contains("unavailable"), "{}", unavail.message);
    assert!(no_cap_peer
        .call(METHOD_EVENT_HANDLE, nav_ev("https://198.51.100.10/"), None, None)
        .await
        .is_err());
    no_cap_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    drop(no_cap_peer);
    let _ = no_cap_srv.await;

    // 4. Single-user OOP over `BridgeStoreBackend` + `exec_store_bridge_rpc`:
    //    `net_grants`, direct `human:owner`, and agent `decision_request` approval + open.
    su_store.seed_owner("human:owner").unwrap();
    let (su_peer, su_srv) = spawn_bridged_duplex(Arc::clone(&factory), su_store.clone()).await;
    let _: Value = su_peer
        .call(
            METHOD_PLUGIN_HELLO,
            hello_body(&tmp.path().join("su"), json!(["tables", "graph.read"])),
            None,
            None,
        )
        .await
        .unwrap();
    let _: EventHandleResult = su_peer
        .call_typed(METHOD_EVENT_HANDLE, &nav_ev("https://198.51.100.10/"), None, None)
        .await
        .unwrap();
    assert!(su_peer
        .call(METHOD_EVENT_HANDLE, nav_ev("https://198.51.100.12/"), None, None)
        .await
        .is_err());
    let _: EventHandleResult = su_peer
        .call_typed(METHOD_EVENT_HANDLE, &host_open_ev("human:owner", json!({})), None, None)
        .await
        .unwrap();
    let ch_err = su_peer
        .call(METHOD_EVENT_HANDLE, host_open_ev("agent:lead", json!({})), None, None)
        .await
        .unwrap_err();
    assert!(ch_err.message.contains("\"store_connected\":true"), "{}", ch_err.message);
    let ch = parse_challenge(&ch_err.message);
    let (aid, _) =
        create_decision_inbox_node(&su_store, make_decision_req(&ch, "agent:lead")).unwrap();
    resolve_decision_inbox_node(&su_store, &human, &aid, Some("approve"), false).unwrap();
    let _: EventHandleResult = su_peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &host_open_ev("agent:lead", json!({ "approval_id": aid })),
            None,
            None,
        )
        .await
        .unwrap();
    let opened: ToolCallResult = su_peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &json!({
                "name": TOOL_COMPUTER_HOST_OPEN,
                "args": { "approval_id": aid },
                "turn": 2,
                "trusted": { "principal": "agent:lead" }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(opened.text.as_deref().unwrap_or("").contains("session_id"));
    su_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    drop(su_peer);
    let _ = su_srv.await;

    // 5. Multi-user OOP over `BridgeStoreBackend` + `exec_store_bridge_rpc`:
    //    populated `store_members`, `role:owner` approval node, and revoked-principal rejection.
    let mu_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let alice = Caller::human("alice").unwrap();
    mu_store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some("human:dis".into()),
                tags: vec!["actor".into(), "human".into(), "disabled".into()],
                owner: "human:alice".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    for (p, role, status) in [
        ("human:alice", "owner", "active"),
        ("human:dis", "owner", "active"),
        ("human:rev", "owner", "revoked"),
        ("human:bob", "member", "active"),
    ] {
        seed_store_member(&mu_store, p, role, status);
    }
    let (mu_peer, mu_srv) = spawn_bridged_duplex(Arc::clone(&factory), mu_store.clone()).await;
    let _: Value = mu_peer
        .call(
            METHOD_PLUGIN_HELLO,
            hello_body(&tmp.path().join("mu"), json!(["tables", "graph.read"])),
            None,
            None,
        )
        .await
        .unwrap();
    let _: EventHandleResult = mu_peer
        .call_typed(METHOD_EVENT_HANDLE, &host_open_ev("human:alice", json!({})), None, None)
        .await
        .unwrap();
    for bad in ["human:owner", "human:bob", "human:rev", "human:dis"] {
        let err = mu_peer
            .call(METHOD_EVENT_HANDLE, host_open_ev(bad, json!({})), None, None)
            .await
            .expect_err(&format!("multi-user OOP must reject direct {bad}"));
        assert!(err.message.contains(ERR_APPROVAL_REQUIRED), "{bad}: {}", err.message);
    }

    let mu_ch_err = mu_peer
        .call(METHOD_EVENT_HANDLE, host_open_ev("agent:lead", json!({})), None, None)
        .await
        .unwrap_err();
    let mu_ch = parse_challenge(&mu_ch_err.message);
    let mut mu_req = make_decision_req(&mu_ch, "agent:lead");
    mu_req.target_handles = vec!["role:owner".into(), "agent:lead".into()];
    let (mu_aid, _) = create_decision_inbox_node(&mu_store, mu_req).unwrap();
    resolve_decision_inbox_node(&mu_store, &alice, &mu_aid, Some("approve"), false).unwrap();
    let mu_opened: ToolCallResult = mu_peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &json!({
                "name": TOOL_COMPUTER_HOST_OPEN,
                "args": { "approval_id": mu_aid },
                "turn": 2,
                "trusted": { "principal": "agent:lead" }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(mu_opened.text.as_deref().unwrap_or("").contains("session_id"));

    // Resolve a second approval while `human:alice` is active, then revoke her before redemption.
    let mu_ch2_err = mu_peer
        .call(METHOD_EVENT_HANDLE, host_open_ev("agent:lead", json!({})), None, None)
        .await
        .unwrap_err();
    let mu_ch2 = parse_challenge(&mu_ch2_err.message);
    let mut mu_req2 = make_decision_req(&mu_ch2, "agent:lead");
    mu_req2.target_handles = vec!["role:owner".into(), "agent:lead".into()];
    let (mu_aid2, _) = create_decision_inbox_node(&mu_store, mu_req2).unwrap();
    resolve_decision_inbox_node(&mu_store, &alice, &mu_aid2, Some("approve"), false).unwrap();
    mu_store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("human:alice".into()),
                tags: vec!["actor".into(), "human".into(), "disabled".into()],
                owner: "human:alice".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    let rev_err = mu_peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": TOOL_COMPUTER_HOST_OPEN,
                "args": { "approval_id": mu_aid2 },
                "turn": 3,
                "trusted": { "principal": "agent:lead" }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(rev_err.message.contains("active Store Owner"), "{}", rev_err.message);
    let rev_direct = mu_peer
        .call(METHOD_EVENT_HANDLE, host_open_ev("human:alice", json!({})), None, None)
        .await
        .unwrap_err();
    assert!(rev_direct.message.contains(ERR_APPROVAL_REQUIRED), "{}", rev_direct.message);

    mu_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    drop(mu_peer);
    let _ = mu_srv.await;
}

//! Native macOS `computer_host` driver (`#[cfg(target_os = "macos")]`).
//!
//! Narrow safe wrappers around Apple system frameworks (zero extra crates, zero
//! `#[allow]` attributes):
//! - **Preflight (non-prompting):** `CGPreflightScreenCaptureAccess()`,
//!   `AXIsProcessTrusted()`, `CGPreflightListenEventAccess()`, and lazy
//!   `dlopen` check for `ScreenCaptureKit` (`SCScreenshotManager`, macOS 14.0+).
//! - **Capture:** `ScreenCaptureKit` (`SCShareableContent`, `SCContentFilter`,
//!   `SCStreamConfiguration`, and `SCScreenshotManager`) with single-window
//!   isolation (`initWithDesktopIndependentWindow:`, ignoring single-window
//!   shadows and global clip), built-in and operator denied-app/window
//!   exclusion on display captures, Retina backing pixels, and negative-origin
//!   multi-monitor `CGDisplayBounds`.
//! - **Input & yield:** `CGEvent` pointer/scroll/keyboard injection tagged with
//!   the session's unique `kCGEventSourceUserData` cookie, plus a non-modifying
//!   session-level `CGEventTap` (`kCGSessionEventTap`; prefers
//!   `kCGEventTapOptionListenOnly` with Input Monitoring, falling back to
//!   `kCGEventTapOptionDefault` pass-through with Accessibility, gated by a
//!   key-only probe) on a dedicated `CFRunLoop` thread detecting human
//!   pointer/button/scroll/key input and `Cmd+Period`.
//! - **Focus & accessibility:** system-wide `AXFocusedApplication` (fail-closed,
//!   no stale `NSWorkspace` fallback), `IsSecureEventInputEnabled()`,
//!   front-to-back `CGWindowListCopyWindowInfo` hit-testing, and bounded
//!   `AXUIElement` traversal (never reading `AXValue` on `AXSecureTextField`).

use crate::backend::{
    A11ySnapshot, KeyModifier, MouseButton, ResolvedRef, SnapshotOptions, TargetInfo,
    TargetSensitivity, WindowInfo,
};
use crate::config::{ComputerConfig, ComputerHostConfig};
use crate::contract::{HostDriver, HostProbeStatus, ERR_OS_PERMISSION_DENIED, POLICY_BLOCKED_PREFIX};
use crate::coords::{DisplayGeometry, LogicalPoint};
use crate::host::ax::{
    build_ax_snapshot, chunk_utf16_for_cgevent, classify_ax_node, inspect_ax_sensitivity,
    macos_key_to_spec, merge_sensitivity, MacosKeySpec, RawAxNode, MACOS_KVK_PERIOD, MAX_AX_DEPTH,
    MAX_AX_RAW_NODES,
};
use crate::host::contention::{ContentionMonitor, HidEvent};
use crate::host::coords::{
    display_for_logical_point, display_for_rect, window_geometry_on_display, HostDisplayInfo,
    QuartzRect,
};
use crate::host::probe::{
    evaluate_macos_preflight, format_preflight_error, select_macos_event_tap, MacosPreflightFacts,
};
use crate::host::scope::{
    classify_cg_window_hit, passive_overlay_ax_allows_passthrough, CgWindowHitCandidate,
    CgWindowHitDisposition, FocusInfo, HostScopePolicy, PassiveOverlayAxProbe,
};
use crate::host::macos_ffi::{
    block_copy, block_release, cf_string, cf_to_bool, cf_to_f64, cf_to_i64, cf_to_string, cls,
    msg_send_ptr, ns_string_to_rust, objc_bool, sel, AXIsProcessTrusted,
    AXUIElementCopyAttributeValue, AXUIElementCopyElementAtPosition, AXUIElementCreateApplication,
    AXUIElementCreateSystemWide, AXUIElementGetPid, AXUIElementPerformAction,
    AXUIElementSetMessagingTimeout, AXValueGetTypeID, AXValueGetValue, AutoreleasePool,
    CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFDictionaryGetValue, CFGetTypeID,
    CFMachPortCreateRunLoopSource, CFMachPortInvalidate, CFRunLoopAddSource, CFRunLoopGetCurrent,
    CFRunLoopRemoveSource, CFRunLoopRunInMode, CGBitmapContextCreate, CGColorSpaceCreateDeviceRGB,
    CGContextDrawImage, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayModeGetPixelHeight,
    CGDisplayModeGetPixelWidth, CGDisplayPixelsHigh, CGDisplayPixelsWide, CGEventCreate,
    CGEventCreateKeyboardEvent, CGEventCreateMouseEvent, CGEventCreateScrollWheelEvent2,
    CGEventGetFlags, CGEventGetIntegerValueField, CGEventGetLocation,
    CGEventKeyboardSetUnicodeString, CGEventPost, CGEventSetFlags, CGEventSetIntegerValueField,
    CGEventSourceCreate, CGEventSourceSetUserData, CGEventTapCreate, CGEventTapEnable,
    CGEventTapIsEnabled, CGGetActiveDisplayList, CGImageGetHeight, CGImageGetWidth,
    CGMainDisplayID, CGPreflightListenEventAccess, CGPreflightScreenCaptureAccess,
    CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CfIndex, CfMutRef,
    CfTypeRef, CgPoint, CgRect, CgSize, ObjcBool, ObjcId, ObjcSel, OwnedCf, SendOwnedCf,
    AX_ERROR_ATTRIBUTE_UNSUPPORTED, AX_ERROR_NO_VALUE, AX_ERROR_SUCCESS, AX_MESSAGING_TIMEOUT_SECS,
    AX_SENSITIVITY_BUDGET, AX_VALUE_CG_POINT, AX_VALUE_CG_SIZE, BLOCK_HAS_COPY_DISPOSE,
    CG_ALPHA_PREMULTIPLIED_LAST, CG_BTN_CENTER, CG_BTN_LEFT, CG_BTN_RIGHT, CG_BYTE_ORDER_32_BIG,
    CG_EV_FLAGS_CHANGED, CG_EV_KEY_DOWN, CG_EV_LEFT_MOUSE_DOWN, CG_EV_LEFT_MOUSE_DRAGGED,
    CG_EV_LEFT_MOUSE_UP, CG_EV_MOUSE_MOVED, CG_EV_OTHER_MOUSE_DOWN, CG_EV_OTHER_MOUSE_DRAGGED,
    CG_EV_OTHER_MOUSE_UP, CG_EV_RIGHT_MOUSE_DOWN, CG_EV_RIGHT_MOUSE_DRAGGED, CG_EV_RIGHT_MOUSE_UP,
    CG_EV_SCROLL_WHEEL, CG_EV_TAP_DISABLED_BY_TIMEOUT, CG_EV_TAP_DISABLED_BY_USER_INPUT,
    CG_FIELD_KEYBOARD_KEYCODE, CG_FIELD_MOUSE_CLICK_STATE, CG_FIELD_SOURCE_USER_DATA,
    CG_FLAG_ALTERNATE, CG_FLAG_COMMAND, CG_FLAG_CONTROL, CG_FLAG_SHIFT, CG_HEAD_INSERT_EVENT_TAP,
    CG_HID_EVENT_TAP, CG_SCROLL_UNIT_PIXEL, CG_SESSION_EVENT_TAP, CG_SOURCE_STATE_PRIVATE,
    CG_WIN_EXCLUDE_DESKTOP, CG_WIN_ON_SCREEN_ONLY, K_CF_RUN_LOOP_COMMON_MODES,
    K_CF_RUN_LOOP_DEFAULT_MODE, K_CG_WINDOW_ALPHA, K_CG_WINDOW_BOUNDS, K_CG_WINDOW_LAYER,
    K_CG_WINDOW_NAME, K_CG_WINDOW_NUMBER, K_CG_WINDOW_OWNER_NAME, K_CG_WINDOW_OWNER_PID,
    MAX_DISPLAYS, MAX_UTF16_CHUNK, MAX_WINDOWS, NS_CONCRETE_STACK_BLOCK,
};
use crate::host::{
    HostBackend, HostCaptureFrame, HostCaptureTarget, HostOpenOptions, HostPlatformDriver,
};
use crate::imaging::{MAX_CAPTURE_PIXELS, MAX_DECODE_ALLOC_BYTES};
use async_trait::async_trait;
use image::RgbaImage;
use impromptu_core::lock_or_recover;
use std::collections::BTreeMap;
use std::ffi::{c_int, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize;

fn screencapturekit_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let path = c"/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit";
        // SAFETY: `dlopen` with a constant system framework path and `RTLD_LAZY | RTLD_LOCAL`
        // avoids dyld startup failure on macOS releases predating ScreenCaptureKit.
        let handle = unsafe {
            nix::libc::dlopen(path.as_ptr(), nix::libc::RTLD_LAZY | nix::libc::RTLD_LOCAL)
        };
        if handle.is_null() {
            return false;
        }
        !cls(c"SCShareableContent").is_null()
            && !cls(c"SCContentFilter").is_null()
            && !cls(c"SCStreamConfiguration").is_null()
            && !cls(c"SCScreenshotManager").is_null()
    })
}

fn preflight_facts(require_global_input_tap: bool) -> MacosPreflightFacts {
    // SAFETY: All three Apple preflight functions are pure, non-prompting queries.
    let (screen_recording, accessibility, listen_access) = unsafe {
        (
            CGPreflightScreenCaptureAccess(),
            AXIsProcessTrusted() != 0,
            CGPreflightListenEventAccess(),
        )
    };
    MacosPreflightFacts::from_tcc(
        screen_recording,
        accessibility,
        listen_access,
        screencapturekit_available(),
        require_global_input_tap,
    )
}

pub async fn probe_host_os(
    enabled: bool,
    _computer: &ComputerConfig,
    host: &ComputerHostConfig,
    _env: Option<&BTreeMap<String, String>>,
) -> HostProbeStatus {
    if matches!(host.driver, Some(HostDriver::X11 | HostDriver::Wayland)) {
        return HostProbeStatus {
            enabled,
            supported: false,
            available: false,
            missing_permissions: vec!["unsupported_driver".into()],
            remediation: Some(
                "Only host driver 'macos' is supported on macOS (unset plugins.computer_host.driver)."
                    .into(),
            ),
            ..HostProbeStatus::default()
        };
    }
    let require_tap = host.require_global_input_tap;
    match tokio::task::spawn_blocking(move || preflight_facts(require_tap)).await {
        Ok(facts) => evaluate_macos_preflight(enabled, facts),
        Err(e) => HostProbeStatus {
            enabled,
            supported: true,
            available: false,
            driver: Some(HostDriver::Macos),
            missing_permissions: vec!["probe_failed".into()],
            remediation: Some(format!("macOS readiness probe task failed: {e}")),
            ..HostProbeStatus::default()
        },
    }
}

pub async fn open_host_os(
    opts: HostOpenOptions,
    cancel: &CancellationToken,
) -> Result<HostBackend, String> {
    let req_driver = opts.driver.or(opts.host_config.driver);
    if matches!(req_driver, Some(HostDriver::X11 | HostDriver::Wayland)) {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} {}: only host driver 'macos' is supported on macOS",
            crate::contract::ERR_BACKEND_UNAVAILABLE
        ));
    }
    let require_tap = opts.host_config.require_global_input_tap;
    let facts = tokio::task::spawn_blocking(move || preflight_facts(require_tap))
        .await
        .map_err(|e| format!("macOS preflight task failed: {e}"))?;
    let status = evaluate_macos_preflight(true, facts);
    if !status.available {
        return Err(format_preflight_error(&status));
    }
    let contention = ContentionMonitor::with_random_tag(opts.host_config.yield_pointer_delta_px)?;
    let tap_contention = contention.clone();
    let tap_res = tokio::task::spawn_blocking(move || EventTapHandle::start(tap_contention))
        .await
        .map_err(|e| format!("CGEventTap startup task failed: {e}"))
        .and_then(|r| r);
    let tap = match tap_res {
        Ok(t) => Some(t),
        Err(err) if require_tap => {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_OS_PERMISSION_DENIED}: failed to install macOS \
                 session CGEventTap ({err}); grant Input Monitoring (listen-only) or Accessibility \
                 (pass-through) in System Settings -> Privacy & Security"
            ));
        }
        Err(_) => None,
    };
    let tap_alive = tap
        .as_ref()
        .map_or_else(|| Arc::new(AtomicBool::new(false)), |t| Arc::clone(&t.alive));
    let driver = Arc::new(MacosHostDriver {
        synthetic_tag: contention.synthetic_tag(),
        require_global_input_tap: require_tap,
        timeout: Duration::from_millis(opts.computer_config.action_timeout_ms),
        tap_alive,
        tap: Mutex::new(tap),
        refs: Mutex::new(None),
        displays_cache: Mutex::new(Vec::new()),
    });
    HostBackend::from_driver(
        driver,
        contention,
        opts.scope_policy,
        opts.display_id.as_deref(),
        opts.host_config.require_global_input_tap,
        opts.host_config.enable_accessibility,
        cancel,
    )
    .await
}

struct TapContext {
    contention: ContentionMonitor,
    port: AtomicPtr<c_void>,
    stop: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
}

unsafe extern "C" fn event_tap_callback(
    _proxy: CfMutRef,
    ev_type: u32,
    event: CfMutRef,
    user_info: *mut c_void,
) -> CfMutRef {
    if user_info.is_null() {
        return event;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `user_info` points to the shared stack `TapContext` on the
        // dedicated tap thread, which invalidates the port before returning.
        let ctx = unsafe { &*(user_info.cast_const().cast::<TapContext>()) };
        if ctx.stop.load(Ordering::Acquire) {
            return;
        }
        if ev_type == CG_EV_TAP_DISABLED_BY_TIMEOUT || ev_type == CG_EV_TAP_DISABLED_BY_USER_INPUT {
            let port = ctx.port.load(Ordering::Acquire);
            if ev_type == CG_EV_TAP_DISABLED_BY_TIMEOUT && !port.is_null() {
                // SAFETY: `port` is the live `CFMachPortRef` owned by this thread.
                let reenabled = unsafe {
                    CGEventTapEnable(port, true);
                    CGEventTapIsEnabled(port)
                };
                if !reenabled {
                    ctx.alive.store(false, Ordering::Release);
                }
            } else {
                ctx.alive.store(false, Ordering::Release);
            }
            ctx.contention.observe(HidEvent::InputTapLost {
                detail: "macOS CGEventTap was disabled by the system".into(),
            });
            return;
        }
        if event.is_null() {
            return;
        }
        // SAFETY: `event` is a valid non-null `CGEventRef` for the duration of the callback.
        let ud = unsafe { CGEventGetIntegerValueField(event, CG_FIELD_SOURCE_USER_DATA) };
        match ev_type {
            CG_EV_MOUSE_MOVED
            | CG_EV_LEFT_MOUSE_DRAGGED
            | CG_EV_RIGHT_MOUSE_DRAGGED
            | CG_EV_OTHER_MOUSE_DRAGGED => {
                // SAFETY: `event` is valid for the callback duration.
                let loc = unsafe { CGEventGetLocation(event) };
                ctx.contention.observe(HidEvent::PointerMotion {
                    x: loc.x,
                    y: loc.y,
                    user_data: Some(ud),
                    is_synthetic_device: false,
                });
            }
            CG_EV_LEFT_MOUSE_DOWN
            | CG_EV_LEFT_MOUSE_UP
            | CG_EV_RIGHT_MOUSE_DOWN
            | CG_EV_RIGHT_MOUSE_UP
            | CG_EV_OTHER_MOUSE_DOWN
            | CG_EV_OTHER_MOUSE_UP
            | CG_EV_SCROLL_WHEEL => {
                ctx.contention.observe(HidEvent::PointerButton {
                    user_data: Some(ud),
                    is_synthetic_device: false,
                });
            }
            CG_EV_KEY_DOWN => {
                // SAFETY: `event` is valid for the callback duration.
                let (kc, flags) = unsafe {
                    (
                        CGEventGetIntegerValueField(event, CG_FIELD_KEYBOARD_KEYCODE),
                        CGEventGetFlags(event),
                    )
                };
                let is_kill_switch = kc == i64::from(MACOS_KVK_PERIOD)
                    && (flags & CG_FLAG_COMMAND) != 0
                    && (flags & (CG_FLAG_ALTERNATE | CG_FLAG_SHIFT)) == 0;
                ctx.contention.observe(HidEvent::KeyPress {
                    is_kill_switch,
                    user_data: Some(ud),
                    is_synthetic_device: false,
                });
            }
            CG_EV_FLAGS_CHANGED => {
                ctx.contention.observe(HidEvent::KeyPress {
                    is_kill_switch: false,
                    user_data: Some(ud),
                    is_synthetic_device: false,
                });
            }
            _ => {}
        }
    }));
    event
}

struct EventTapHandle {
    stop: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl EventTapHandle {
    fn start(contention: ContentionMonitor) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = Arc::clone(&stop);
        let alive = Arc::new(AtomicBool::new(false));
        let alive_t = Arc::clone(&alive);
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let join = std::thread::Builder::new()
            .name("imp-host-cgevent-tap".into())
            .spawn(move || {
                let key_mask: u64 = 1u64 << CG_EV_KEY_DOWN;
                let mask: u64 = (1u64 << CG_EV_LEFT_MOUSE_DOWN)
                    | (1u64 << CG_EV_LEFT_MOUSE_UP)
                    | (1u64 << CG_EV_RIGHT_MOUSE_DOWN)
                    | (1u64 << CG_EV_RIGHT_MOUSE_UP)
                    | (1u64 << CG_EV_MOUSE_MOVED)
                    | (1u64 << CG_EV_LEFT_MOUSE_DRAGGED)
                    | (1u64 << CG_EV_RIGHT_MOUSE_DRAGGED)
                    | key_mask
                    | (1u64 << CG_EV_FLAGS_CHANGED)
                    | (1u64 << CG_EV_SCROLL_WHEEL)
                    | (1u64 << CG_EV_OTHER_MOUSE_DOWN)
                    | (1u64 << CG_EV_OTHER_MOUSE_UP)
                    | (1u64 << CG_EV_OTHER_MOUSE_DRAGGED);
                // SAFETY: Non-prompting TCC queries gate which tap options we try.
                let (accessibility, listen_access) =
                    unsafe { (AXIsProcessTrusted() != 0, CGPreflightListenEventAccess()) };
                let ctx = TapContext {
                    contention,
                    port: AtomicPtr::new(null_mut()),
                    stop: Arc::clone(&stop_t),
                    alive: Arc::clone(&alive_t),
                };
                let ctx_ptr = (&raw const ctx).cast::<c_void>().cast_mut();
                let port = match select_macos_event_tap(
                    accessibility,
                    listen_access,
                    |opt| {
                        // SAFETY: `event_tap_callback` returns `event` unchanged on null
                        // `user_info`; probe is disabled, invalidated, and released immediately.
                        let raw = unsafe {
                            CGEventTapCreate(
                                CG_SESSION_EVENT_TAP,
                                CG_HEAD_INSERT_EVENT_TAP,
                                opt.cg_option(),
                                key_mask,
                                event_tap_callback,
                                null_mut(),
                            )
                        };
                        let Some(probe) = OwnedCf::from_owned(raw.cast_const()) else {
                            return false;
                        };
                        // SAFETY: `probe` is a live, non-null `CFMachPortRef` event tap owned here.
                        unsafe {
                            CGEventTapEnable(probe.as_mut(), false);
                            CFMachPortInvalidate(probe.as_mut());
                        }
                        true
                    },
                    |opt| {
                        // SAFETY: `ctx` lives on this thread stack until after the port is
                        // invalidated and removed from the run loop; `port` uses `AtomicPtr`.
                        let raw = unsafe {
                            CGEventTapCreate(
                                CG_SESSION_EVENT_TAP,
                                CG_HEAD_INSERT_EVENT_TAP,
                                opt.cg_option(),
                                mask,
                                event_tap_callback,
                                ctx_ptr,
                            )
                        };
                        OwnedCf::from_owned(raw.cast_const())
                    },
                ) {
                    Ok((_, p)) => p,
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        return;
                    }
                };
                ctx.port.store(port.as_mut(), Ordering::Release);
                // SAFETY: `port` is a valid `CFMachPortRef`.
                let src_raw =
                    unsafe { CFMachPortCreateRunLoopSource(null(), port.as_mut(), 0) };
                let Some(src) = OwnedCf::from_owned(src_raw.cast_const()) else {
                    // SAFETY: `port` is a live `CFMachPortRef` never attached to a run loop.
                    unsafe {
                        CGEventTapEnable(port.as_mut(), false);
                        CFMachPortInvalidate(port.as_mut());
                    }
                    let _ = tx.send(Err("CFMachPortCreateRunLoopSource returned null".into()));
                    return;
                };
                // SAFETY: Attach source to this thread's run loop, poll until stopped, then
                // disable, remove, and invalidate before `ctx` drops.
                unsafe {
                    let rl = CFRunLoopGetCurrent();
                    CFRunLoopAddSource(rl, src.as_mut(), K_CF_RUN_LOOP_COMMON_MODES);
                    CGEventTapEnable(port.as_mut(), true);
                    if !CGEventTapIsEnabled(port.as_mut()) {
                        CFRunLoopRemoveSource(rl, src.as_mut(), K_CF_RUN_LOOP_COMMON_MODES);
                        CFMachPortInvalidate(port.as_mut());
                        let _ = tx.send(Err("CGEventTap failed to stay enabled".into()));
                        return;
                    }
                    alive_t.store(true, Ordering::Release);
                    let _ = tx.send(Ok(()));
                    while !stop_t.load(Ordering::Acquire) {
                        let _ = CFRunLoopRunInMode(K_CF_RUN_LOOP_DEFAULT_MODE, 0.05, 0);
                    }
                    alive_t.store(false, Ordering::Release);
                    CGEventTapEnable(port.as_mut(), false);
                    CFRunLoopRemoveSource(rl, src.as_mut(), K_CF_RUN_LOOP_COMMON_MODES);
                    CFMachPortInvalidate(port.as_mut());
                }
            })
            .map_err(|e| format!("spawn CGEventTap thread: {e}"))?;

        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(())) => Ok(Self {
                stop,
                alive,
                join: Some(join),
            }),
            Ok(Err(e)) => {
                stop.store(true, Ordering::Release);
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::Release);
                Err("timed out starting CGEventTap".into())
            }
        }
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for EventTapHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

// Objective-C completion-handler block ABI for `(id/CGImageRef, NSError *)`.
struct CompletionSlot {
    result: Mutex<Option<Result<SendOwnedCf, String>>>,
    ready: Condvar,
}

impl CompletionSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(None),
            ready: Condvar::new(),
        })
    }

    fn finish(&self, val: Result<SendOwnedCf, String>) {
        let mut g = lock_or_recover(&self.result);
        if g.is_none() {
            *g = Some(val);
            self.ready.notify_all();
        }
    }

    fn wait(&self, timeout: Duration, cancel: &CancellationToken) -> Result<OwnedCf, String> {
        let deadline = Instant::now() + timeout;
        let mut g = lock_or_recover(&self.result);
        loop {
            if let Some(res) = g.take() {
                return res.map(|s| s.0);
            }
            if cancel.is_cancelled() {
                return Err("ScreenCaptureKit call cancelled".into());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err("ScreenCaptureKit call timed out".into());
            }
            let step = (deadline - now).min(Duration::from_millis(50));
            let (next, _) = self
                .ready
                .wait_timeout(g, step)
                .unwrap_or_else(|e| e.into_inner());
            g = next;
        }
    }
}

#[repr(C)]
struct BlockDescriptor {
    reserved: usize,
    size: usize,
    copy: unsafe extern "C" fn(*mut c_void, *const c_void),
    dispose: unsafe extern "C" fn(*mut c_void),
}

#[repr(C)]
struct CompletionBlock {
    isa: *const c_void,
    flags: c_int,
    reserved: c_int,
    invoke: unsafe extern "C" fn(*mut CompletionBlock, CfTypeRef, ObjcId),
    descriptor: *const BlockDescriptor,
    slot: *const CompletionSlot,
}

unsafe extern "C" fn completion_block_copy(dst: *mut c_void, src: *const c_void) {
    // SAFETY: Blocks runtime passes initialized `src` and allocated `dst` of `CompletionBlock`.
    unsafe {
        let s = (*src.cast::<CompletionBlock>()).slot;
        Arc::increment_strong_count(s);
        (*dst.cast::<CompletionBlock>()).slot = s;
    }
}

unsafe extern "C" fn completion_block_dispose(src: *mut c_void) {
    // SAFETY: Balances `Arc::increment_strong_count` from `completion_block_copy`.
    unsafe {
        let s = (*src.cast::<CompletionBlock>()).slot;
        Arc::decrement_strong_count(s);
    }
}

unsafe extern "C" fn completion_block_invoke(
    block: *mut CompletionBlock,
    obj: CfTypeRef,
    err: ObjcId,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let _pool = AutoreleasePool::push();
        // SAFETY: `block` holds a live `Arc<CompletionSlot>` while invoked.
        let slot = unsafe { &*(*block).slot };
        if !err.is_null() {
            let desc = ns_error_description(err);
            slot.finish(Err(desc));
        } else if let Some(owned) = OwnedCf::from_borrowed(obj) {
            slot.finish(Ok(SendOwnedCf(owned)));
        } else {
            slot.finish(Err("ScreenCaptureKit returned a null result".into()));
        }
    }));
}

static COMPLETION_DESC: BlockDescriptor = BlockDescriptor {
    reserved: 0,
    size: std::mem::size_of::<CompletionBlock>(),
    copy: completion_block_copy,
    dispose: completion_block_dispose,
};

struct HeapBlock(*mut c_void);

impl HeapBlock {
    fn new(slot: Arc<CompletionSlot>) -> Result<Self, String> {
        let raw_slot = Arc::into_raw(slot);
        // SAFETY: Construct a valid stack block matching Apple's Blocks ABI, promote it to a
        // heap block via `_Block_copy` (which calls `completion_block_copy`), and release the
        // stack literal's own `Arc` count immediately.
        let copied = unsafe {
            let stack = CompletionBlock {
                isa: (&raw const NS_CONCRETE_STACK_BLOCK).cast::<c_void>(),
                flags: BLOCK_HAS_COPY_DISPOSE,
                reserved: 0,
                invoke: completion_block_invoke,
                descriptor: &raw const COMPLETION_DESC,
                slot: raw_slot,
            };
            let heap = block_copy((&raw const stack).cast::<c_void>());
            Arc::decrement_strong_count(raw_slot);
            heap
        };
        if copied.is_null() {
            return Err("failed to allocate Objective-C completion block".into());
        }
        Ok(Self(copied))
    }

    fn as_ptr(&self) -> ObjcId {
        self.0
    }
}

impl Drop for HeapBlock {
    fn drop(&mut self) {
        // SAFETY: Balances `_Block_copy` in `HeapBlock::new`.
        unsafe { block_release(self.0.cast_const()) };
    }
}

fn ns_error_description(err: ObjcId) -> String {
    // SAFETY: `-[NSError localizedDescription]` takes `(id, SEL) -> NSString *`.
    let desc: ObjcId = unsafe {
        let f: unsafe extern "C" fn(ObjcId, ObjcSel) -> ObjcId =
            std::mem::transmute(msg_send_ptr());
        f(err, sel(c"localizedDescription"))
    };
    ns_string_to_rust(desc).unwrap_or_else(|| "ScreenCaptureKit error".into())
}

fn list_displays_sync() -> Result<Vec<HostDisplayInfo>, String> {
    let mut ids = [0u32; MAX_DISPLAYS];
    let mut count: u32 = 0;
    // SAFETY: `ids` has capacity `MAX_DISPLAYS` and `count` is a valid out-pointer.
    let (rc, main_id) = unsafe {
        (
            CGGetActiveDisplayList(MAX_DISPLAYS as u32, ids.as_mut_ptr(), &raw mut count),
            CGMainDisplayID(),
        )
    };
    if rc != 0 {
        return Err(format!("CGGetActiveDisplayList failed (CGError {rc})"));
    }
    let n = (count as usize).min(MAX_DISPLAYS);
    let mut out = Vec::with_capacity(n);
    for &did in &ids[..n] {
        // SAFETY: `did` was returned by `CGGetActiveDisplayList`.
        let (bounds, mode_raw, lw_fb, lh_fb) = unsafe {
            (
                CGDisplayBounds(did),
                CGDisplayCopyDisplayMode(did),
                CGDisplayPixelsWide(did),
                CGDisplayPixelsHigh(did),
            )
        };
        let (pw, ph) = if let Some(mode) = OwnedCf::from_owned(mode_raw) {
            // SAFETY: `mode` is a live `CGDisplayModeRef`.
            let (mw, mh) = unsafe {
                (
                    CGDisplayModeGetPixelWidth(mode.as_ptr()),
                    CGDisplayModeGetPixelHeight(mode.as_ptr()),
                )
            };
            if mw > 0 && mh > 0 {
                (mw, mh)
            } else {
                (lw_fb, lh_fb)
            }
        } else {
            (lw_fb, lh_fb)
        };
        let rect = QuartzRect {
            x: bounds.origin.x,
            y: bounds.origin.y,
            width: bounds.size.width,
            height: bounds.size.height,
        };
        if let (Ok(pw32), Ok(ph32)) = (u32::try_from(pw), u32::try_from(ph)) {
            out.push(HostDisplayInfo::from_quartz_bounds(
                format!("cg-{did}"),
                Some(format!("Display {did}")),
                did == main_id,
                rect,
                pw32,
                ph32,
            )?);
        }
    }
    Ok(out)
}

fn app_identity_for_pid(pid: i32) -> (Option<String>, Option<String>, Option<String>) {
    let _pool = AutoreleasePool::push();
    let app_cls = cls(c"NSRunningApplication");
    if app_cls.is_null() {
        return (None, None, None);
    }
    // SAFETY: Exact signatures for `NSRunningApplication` / `NSURL` getters.
    unsafe {
        let by_pid: unsafe extern "C" fn(ObjcId, ObjcSel, i32) -> ObjcId =
            std::mem::transmute(msg_send_ptr());
        let get_obj: unsafe extern "C" fn(ObjcId, ObjcSel) -> ObjcId =
            std::mem::transmute(msg_send_ptr());
        let get_bool: unsafe extern "C" fn(ObjcId, ObjcSel) -> ObjcBool =
            std::mem::transmute(msg_send_ptr());
        let app = by_pid(app_cls, sel(c"runningApplicationWithProcessIdentifier:"), pid);
        if app.is_null() {
            return (None, None, None);
        }
        let bid = ns_string_to_rust(get_obj(app, sel(c"bundleIdentifier")));
        let name = ns_string_to_rust(get_obj(app, sel(c"localizedName")));
        let url = get_obj(app, sel(c"executableURL"));
        let exe = if !url.is_null() && get_bool(url, sel(c"isFileURL")) != objc_bool(false) {
            let resolved = get_obj(url, sel(c"URLByResolvingSymlinksInPath"));
            (!resolved.is_null())
                .then(|| ns_string_to_rust(get_obj(resolved, sel(c"path"))))
                .flatten()
        } else {
            None
        };
        (bid, name, exe)
    }
}

fn require_ax_trusted() -> Result<(), String> {
    // SAFETY: Non-prompting TCC check so mid-session revocation fails closed.
    if unsafe { AXIsProcessTrusted() } == 0 {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} {ERR_OS_PERMISSION_DENIED}: macOS Accessibility permission \
             is not granted"
        ));
    }
    Ok(())
}

fn frontmost_app_sync() -> (Option<String>, Option<String>, Option<i32>) {
    // Query system-wide AXFocusedApplication exclusively; `NSWorkspace` stays
    // stale in a CLI/OOP process without a main `NSRunLoop` and omits
    // `.accessory` apps, so return unknown (fail-closed) when AX fails.
    // SAFETY: `AXUIElementCreateSystemWide` takes no arguments and returns a `+1` (or null) ref.
    if let Some(sys) = OwnedCf::from_owned(unsafe { AXUIElementCreateSystemWide() }) {
        // SAFETY: `sys` is a live system-wide `AXUIElementRef`.
        unsafe {
            let _ = AXUIElementSetMessagingTimeout(sys.as_ptr(), AX_MESSAGING_TIMEOUT_SECS);
        }
        if let Some(focused) = ax_copy_attr(sys.as_ptr(), "AXFocusedApplication") {
            let mut pid: i32 = 0;
            // SAFETY: `focused` is a live `AXUIElementRef` and `pid` is a valid out-pointer.
            let rc = unsafe { AXUIElementGetPid(focused.as_ptr(), &raw mut pid) };
            if rc == AX_ERROR_SUCCESS && pid > 0 {
                let (bid, name, _) = app_identity_for_pid(pid);
                let name = name.or_else(|| ax_string(focused.as_ptr(), "AXTitle"));
                return (bid, name, Some(pid));
            }
        }
    }
    (None, None, None)
}

#[derive(Debug, Clone)]
struct CgWinEntry {
    id: u32,
    pid: i32,
    owner_name: Option<String>,
    title: Option<String>,
    bounds: QuartzRect,
    layer: i64,
    alpha: f64,
}

fn list_cg_windows_checked() -> Result<(Vec<CgWinEntry>, bool), String> {
    // SAFETY: Returns a `+1` CFArrayRef of CFDictionaryRef window descriptions (or null).
    let raw = unsafe {
        CGWindowListCopyWindowInfo(CG_WIN_ON_SCREEN_ONLY | CG_WIN_EXCLUDE_DESKTOP, 0)
    };
    let arr = OwnedCf::from_owned(raw)
        .ok_or_else(|| "CGWindowListCopyWindowInfo returned null".to_string())?;
    // SAFETY: `arr` is a live CFArrayRef returned by `CGWindowListCopyWindowInfo`.
    let count = unsafe { CFArrayGetCount(arr.as_ptr()) }.max(0) as usize;
    let truncated = count > MAX_WINDOWS;
    let mut out = Vec::new();
    for i in 0..count.min(MAX_WINDOWS) {
        // SAFETY: `i < count`; dictionary values are borrowed for the lifetime of `arr`.
        unsafe {
            let dict = CFArrayGetValueAtIndex(arr.as_ptr(), i as CfIndex);
            if dict.is_null() {
                continue;
            }
            let Some(id) = cf_to_i64(CFDictionaryGetValue(dict, K_CG_WINDOW_NUMBER))
                .and_then(|v| u32::try_from(v).ok())
            else {
                continue;
            };
            let Some(pid) = cf_to_i64(CFDictionaryGetValue(dict, K_CG_WINDOW_OWNER_PID))
                .and_then(|v| i32::try_from(v).ok())
            else {
                continue;
            };
            let layer = cf_to_i64(CFDictionaryGetValue(dict, K_CG_WINDOW_LAYER)).unwrap_or(0);
            let alpha = cf_to_f64(CFDictionaryGetValue(dict, K_CG_WINDOW_ALPHA)).unwrap_or(1.0);
            let bdict = CFDictionaryGetValue(dict, K_CG_WINDOW_BOUNDS);
            let mut r = CgRect::default();
            if bdict.is_null() || !CGRectMakeWithDictionaryRepresentation(bdict, &raw mut r) {
                continue;
            }
            let bounds = QuartzRect {
                x: r.origin.x,
                y: r.origin.y,
                width: r.size.width,
                height: r.size.height,
            };
            if bounds.validate().is_err() {
                continue;
            }
            let owner_name = cf_to_string(CFDictionaryGetValue(dict, K_CG_WINDOW_OWNER_NAME));
            let title = cf_to_string(CFDictionaryGetValue(dict, K_CG_WINDOW_NAME))
                .filter(|s| !s.trim().is_empty());
            out.push(CgWinEntry {
                id,
                pid,
                owner_name,
                title,
                bounds,
                layer,
                alpha,
            });
        }
    }
    Ok((out, truncated))
}

fn list_cg_windows_sync() -> Vec<CgWinEntry> {
    list_cg_windows_checked().map(|(w, _)| w).unwrap_or_default()
}

fn ax_copy_attr_status(el: CfTypeRef, name: &str) -> (i32, Option<OwnedCf>) {
    if el.is_null() {
        return (AX_ERROR_NO_VALUE, None);
    }
    let Some(key) = cf_string(name) else {
        return (-1, None);
    };
    let mut out: CfTypeRef = null();
    // SAFETY: `el` and `key` are valid CF objects; on `AX_ERROR_SUCCESS`, `out` is `+1`.
    let rc = unsafe { AXUIElementCopyAttributeValue(el, key.as_ptr(), &raw mut out) };
    (rc, (rc == AX_ERROR_SUCCESS).then(|| OwnedCf::from_owned(out)).flatten())
}

fn ax_copy_attr(el: CfTypeRef, name: &str) -> Option<OwnedCf> {
    ax_copy_attr_status(el, name).1
}

fn ax_string(el: CfTypeRef, name: &str) -> Option<String> {
    ax_copy_attr(el, name).and_then(|v| cf_to_string(v.as_ptr()))
}

fn ax_bool(el: CfTypeRef, name: &str) -> Option<bool> {
    ax_copy_attr(el, name).and_then(|v| cf_to_bool(v.as_ptr()))
}

fn ax_bounds(el: CfTypeRef) -> Option<QuartzRect> {
    let pos_v = ax_copy_attr(el, "AXPosition")?;
    let size_v = ax_copy_attr(el, "AXSize")?;
    let mut pt = CgPoint::default();
    let mut sz = CgSize::default();
    // SAFETY: Verify `AXValueGetTypeID` before decoding `CGPoint` / `CGSize`.
    let ok = unsafe {
        let ax_tid = AXValueGetTypeID();
        CFGetTypeID(pos_v.as_ptr()) == ax_tid
            && CFGetTypeID(size_v.as_ptr()) == ax_tid
            && AXValueGetValue(pos_v.as_ptr(), AX_VALUE_CG_POINT, (&raw mut pt).cast()) != 0
            && AXValueGetValue(size_v.as_ptr(), AX_VALUE_CG_SIZE, (&raw mut sz).cast()) != 0
    };
    if !ok {
        return None;
    }
    let rect = QuartzRect {
        x: pt.x,
        y: pt.y,
        width: sz.width,
        height: sz.height,
    };
    rect.validate().ok()?;
    Some(rect)
}

fn ax_app_element(pid: i32) -> Option<OwnedCf> {
    // SAFETY: Creates a `+1` `AXUIElementRef` for `pid` and caps IPC timeout.
    let el = OwnedCf::from_owned(unsafe { AXUIElementCreateApplication(pid) })?;
    // SAFETY: `el` is a live, non-null `AXUIElementRef` returned above.
    unsafe {
        let _ = AXUIElementSetMessagingTimeout(el.as_ptr(), AX_MESSAGING_TIMEOUT_SECS);
    }
    Some(el)
}

fn is_secure_event_input_enabled() -> bool {
    type SecureInputFn = unsafe extern "C" fn() -> u8;
    static QUERY: OnceLock<Option<SecureInputFn>> = OnceLock::new();
    let query = *QUERY.get_or_init(|| {
        let appkit = c"/System/Library/Frameworks/AppKit.framework/AppKit";
        // SAFETY: `dlopen` ensures AppKit (and its dependent HIToolbox
        // framework) stays loaded in the global namespace even if unused
        // dylibs are stripped, and `dlsym` resolves the public zero-arg
        // `Boolean IsSecureEventInputEnabled(void)` symbol (`u8` ABI).
        unsafe {
            let handle = nix::libc::dlopen(
                appkit.as_ptr(),
                nix::libc::RTLD_LAZY | nix::libc::RTLD_GLOBAL,
            );
            let name = c"IsSecureEventInputEnabled".as_ptr();
            let mut sym = if handle.is_null() {
                null_mut()
            } else {
                nix::libc::dlsym(handle, name)
            };
            if sym.is_null() {
                sym = nix::libc::dlsym(nix::libc::RTLD_DEFAULT, name);
            }
            if sym.is_null() {
                None
            } else {
                Some(std::mem::transmute::<*mut c_void, SecureInputFn>(sym))
            }
        }
    });
    match query {
        // SAFETY: `IsSecureEventInputEnabled` is a pure HIToolbox state query.
        Some(f) => unsafe { f() != 0 },
        // Fail closed when HIToolbox Secure Event Input cannot be queried.
        None => true,
    }
}

fn is_security_overlay_owner(owner_name: Option<&str>) -> bool {
    owner_name.is_some_and(|n| {
        matches!(
            n.trim().to_ascii_lowercase().as_str(),
            "securityagent"
                | "coreautha"
                | "authorizationhost"
                | "usernotificationcenter"
                | "coreservicesuiagent"
        )
    })
}

fn frontmost_focus_sync(displays: &[HostDisplayInfo]) -> Result<FocusInfo, String> {
    require_ax_trusted()?;
    let secure_input = is_secure_event_input_enabled();
    let (app_id, app_name, pid) = frontmost_app_sync();
    let mut ax_title = None;
    let mut ax_rect = None;
    let mut is_security_dialog = false;
    if let Some(p) = pid {
        if let Some(app_el) = ax_app_element(p) {
            if let Some(win_el) = ax_copy_attr(app_el.as_ptr(), "AXFocusedWindow") {
                ax_title = ax_string(win_el.as_ptr(), "AXTitle");
                ax_rect = ax_bounds(win_el.as_ptr());
                if ax_string(win_el.as_ptr(), "AXSubrole").as_deref() == Some("AXSystemDialog") {
                    is_security_dialog = true;
                }
            }
        }
    }
    let (cg_wins, _) = list_cg_windows_checked()?;
    if cg_wins
        .iter()
        .any(|w| w.layer > 0 && is_security_overlay_owner(w.owner_name.as_deref()))
    {
        is_security_dialog = true;
    }
    let matched = pid.and_then(|p| {
        let mine: Vec<&CgWinEntry> = cg_wins.iter().filter(|w| w.pid == p).collect();
        if let Some(ar) = ax_rect {
            if let Some(hit) = mine.iter().find(|w| {
                (w.bounds.x - ar.x).abs() <= 2.0
                    && (w.bounds.y - ar.y).abs() <= 2.0
                    && (w.bounds.width - ar.width).abs() <= 2.0
                    && (w.bounds.height - ar.height).abs() <= 2.0
            }) {
                return Some((*hit).clone());
            }
        }
        if let Some(ref at) = ax_title {
            if let Some(hit) = mine.iter().find(|w| w.title.as_deref() == Some(at.as_str())) {
                return Some((*hit).clone());
            }
        }
        mine.iter()
            .find(|w| w.layer == 0)
            .or_else(|| mine.first())
            .map(|w| (*w).clone())
    });
    let window_bounds = ax_rect.or_else(|| matched.as_ref().map(|m| m.bounds));
    let window_title = ax_title.or_else(|| matched.as_ref().and_then(|m| m.title.clone()));
    let window_id = matched.map(|m| m.id.to_string());
    let display_id =
        window_bounds.and_then(|wb| display_for_rect(displays, wb).map(|d| d.display_id.clone()));
    Ok(FocusInfo {
        app_id,
        app_name,
        window_id,
        window_title,
        window_bounds,
        display_id,
        pid: pid.and_then(|p| u32::try_from(p).ok()),
        secure_input,
        is_security_dialog,
    })
}

fn probe_overlay_ax_passthrough(pid: i32, point: LogicalPoint) -> PassiveOverlayAxProbe {
    let Some(app_el) = ax_app_element(pid) else {
        return PassiveOverlayAxProbe::Error;
    };
    let mut out: CfTypeRef = null();
    // SAFETY: `app_el` is a live `AXUIElementRef`; `out` is `+1` on success.
    let rc = unsafe {
        AXUIElementCopyElementAtPosition(app_el.as_ptr(), point.x as f32, point.y as f32, &raw mut out)
    };
    if rc == AX_ERROR_NO_VALUE {
        return PassiveOverlayAxProbe::NoValue;
    }
    if rc != AX_ERROR_SUCCESS {
        return PassiveOverlayAxProbe::Error;
    }
    let Some(el) = OwnedCf::from_owned(out) else {
        return PassiveOverlayAxProbe::Error;
    };
    let mut hit_pid: i32 = 0;
    // SAFETY: `el` is a live `AXUIElementRef` and `hit_pid` is a valid out-pointer.
    if unsafe { AXUIElementGetPid(el.as_ptr(), &raw mut hit_pid) } != AX_ERROR_SUCCESS {
        return PassiveOverlayAxProbe::Error;
    }
    if hit_pid != pid {
        return PassiveOverlayAxProbe::OtherPid;
    }
    PassiveOverlayAxProbe::SamePid { element_bounds: ax_bounds(el.as_ptr()) }
}

fn window_at_point_sync(
    point: LogicalPoint,
    displays: &[HostDisplayInfo],
) -> Result<Option<FocusInfo>, String> {
    require_ax_trusted()?;
    // SAFETY: Non-prompting TCC check; without Screen Recording, macOS strips
    // `kCGWindowName`, which would mask denied window titles during hit-testing.
    if !unsafe { CGPreflightScreenCaptureAccess() } {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} {ERR_OS_PERMISSION_DENIED}: macOS Screen Recording permission \
             is not granted"
        ));
    }
    let disp_bounds = display_for_logical_point(displays, point).map(HostDisplayInfo::logical_rect);
    let (cg_wins, truncated) = list_cg_windows_checked()?;
    for w in cg_wins {
        if !w.bounds.contains(point) {
            continue;
        }
        let (bid, loc_name, exe) = app_identity_for_pid(w.pid);
        let cand = CgWindowHitCandidate {
            alpha: w.alpha,
            layer: w.layer,
            bounds: w.bounds,
            owner_name: w.owner_name.as_deref(),
            title: w.title.as_deref(),
            bundle_id: bid.as_deref(),
            executable_path: exe.as_deref(),
        };
        match classify_cg_window_hit(&cand, disp_bounds) {
            CgWindowHitDisposition::Skip => continue,
            CgWindowHitDisposition::VerifyPassiveOverlayWithAx
                if passive_overlay_ax_allows_passthrough(
                    probe_overlay_ax_passthrough(w.pid, point),
                    disp_bounds,
                ) =>
            {
                continue;
            }
            CgWindowHitDisposition::VerifyPassiveOverlayWithAx | CgWindowHitDisposition::Hit => {}
        }
        let is_security_dialog =
            w.layer > 0 && is_security_overlay_owner(w.owner_name.as_deref());
        let display_id = display_for_rect(displays, w.bounds).map(|d| d.display_id.clone());
        return Ok(Some(FocusInfo {
            app_id: bid,
            app_name: w.owner_name.or(loc_name),
            window_id: Some(w.id.to_string()),
            window_title: w.title,
            window_bounds: Some(w.bounds),
            display_id,
            pid: u32::try_from(w.pid).ok(),
            secure_input: false,
            is_security_dialog,
        }));
    }
    if truncated {
        return Err(format!(
            "CGWindowListCopyWindowInfo exceeded {MAX_WINDOWS} windows during pointer hit-test"
        ));
    }
    Ok(None)
}

fn ax_meta_node(el: CfTypeRef) -> RawAxNode {
    RawAxNode {
        role: ax_string(el, "AXRole").unwrap_or_default(),
        subrole: ax_string(el, "AXSubrole"),
        title: ax_string(el, "AXTitle"),
        description: ax_string(el, "AXDescription"),
        identifier: ax_string(el, "AXIdentifier"),
        ..RawAxNode::default()
    }
}

fn walk_ax_parent_sensitivity(
    start: OwnedCf,
    deadline: Instant,
    cancel: &CancellationToken,
) -> Result<TargetSensitivity, String> {
    let mut best = TargetSensitivity::Normal;
    let mut cur = Some(start);
    for _ in 0..(MAX_AX_DEPTH * 2) {
        let Some(el) = cur else {
            return Ok(best);
        };
        if cancel.is_cancelled() {
            return Err("AXUIElement sensitivity inspection cancelled".into());
        }
        if Instant::now() >= deadline {
            return Err("AXUIElement sensitivity inspection timed out".into());
        }
        let node = ax_meta_node(el.as_ptr());
        best = merge_sensitivity(best, classify_ax_node(&node));
        if best == TargetSensitivity::Credential || node.role == "AXApplication" {
            return Ok(best);
        }
        let (rc, parent) = ax_copy_attr_status(el.as_ptr(), "AXParent");
        if rc != AX_ERROR_SUCCESS
            && rc != AX_ERROR_NO_VALUE
            && rc != AX_ERROR_ATTRIBUTE_UNSUPPORTED
        {
            return Err(format!("AXUIElement AXParent query failed (AXError {rc})"));
        }
        cur = parent;
    }
    if cur.is_some() {
        return Err("AXUIElement ancestor chain exceeded depth bound".into());
    }
    Ok(best)
}

fn inspect_ax_sensitivity_sync(
    pid: i32,
    point: Option<LogicalPoint>,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<TargetSensitivity, String> {
    require_ax_trusted()?;
    let deadline = Instant::now() + timeout.min(AX_SENSITIVITY_BUDGET);
    let app_el =
        ax_app_element(pid).ok_or_else(|| "failed to open AXUIElement for app".to_string())?;
    let (rc, hit) = match point {
        Some(pt) => {
            let mut out: CfTypeRef = null();
            // SAFETY: `app_el` is a live `AXUIElementRef`; `out` is `+1` on success.
            let rc = unsafe {
                AXUIElementCopyElementAtPosition(
                    app_el.as_ptr(),
                    pt.x as f32,
                    pt.y as f32,
                    &raw mut out,
                )
            };
            (rc, (rc == AX_ERROR_SUCCESS).then(|| OwnedCf::from_owned(out)).flatten())
        }
        None => ax_copy_attr_status(app_el.as_ptr(), "AXFocusedUIElement"),
    };
    if let Some(el) = hit {
        return walk_ax_parent_sensitivity(el, deadline, cancel);
    }
    if rc == AX_ERROR_NO_VALUE || (point.is_none() && rc == AX_ERROR_ATTRIBUTE_UNSUPPORTED) {
        if point.is_none() {
            if let Some(win) = ax_copy_attr(app_el.as_ptr(), "AXFocusedWindow") {
                return Ok(classify_ax_node(&ax_meta_node(win.as_ptr())));
            }
        }
        return Ok(TargetSensitivity::Normal);
    }
    let (nodes, raw_trunc) = collect_ax_tree_sync(pid, deadline, cancel)?;
    let sens = inspect_ax_sensitivity(&nodes, point);
    let covers_pt =
        point.is_none_or(|pt| nodes.first().and_then(|n| n.bounds).is_some_and(|b| b.contains(pt)));
    if (raw_trunc || nodes.is_empty() || !covers_pt) && sens != TargetSensitivity::Credential {
        return Err(format!(
            "AXUIElement sensitivity inspection incomplete (AXError {rc}, truncated={raw_trunc})"
        ));
    }
    Ok(sens)
}

fn collect_ax_tree_sync(
    pid: i32,
    deadline: Instant,
    cancel: &CancellationToken,
) -> Result<(Vec<RawAxNode>, bool), String> {
    require_ax_trusted()?;
    let app_el =
        ax_app_element(pid).ok_or_else(|| "failed to open AXUIElement for app".to_string())?;
    // Never fall back to `app_el`, which would expose unfocused/denied-title windows.
    let (win_rc, root) = ax_copy_attr_status(app_el.as_ptr(), "AXFocusedWindow");
    let Some(root) = root else {
        if win_rc == AX_ERROR_NO_VALUE || win_rc == AX_ERROR_ATTRIBUTE_UNSUPPORTED {
            return Ok((Vec::new(), false));
        }
        return Err(format!("failed to query AXFocusedWindow (AXError {win_rc})"));
    };
    let mut nodes = Vec::new();
    let mut stack: Vec<(OwnedCf, usize, Option<usize>, bool)> = vec![(root, 0, None, false)];
    let mut truncated = false;
    while let Some((el, depth, parent, parent_cred)) = stack.pop() {
        if cancel.is_cancelled() {
            return Err("AXUIElement traversal cancelled".into());
        }
        if nodes.len() >= MAX_AX_RAW_NODES || Instant::now() >= deadline {
            truncated = true;
            break;
        }
        let mut node = ax_meta_node(el.as_ptr());
        node.bounds = ax_bounds(el.as_ptr());
        node.enabled = ax_bool(el.as_ptr(), "AXEnabled").unwrap_or(true);
        node.focused = ax_bool(el.as_ptr(), "AXFocused").unwrap_or(false);
        node.selected = ax_bool(el.as_ptr(), "AXSelected").unwrap_or(false);
        node.depth = depth;
        node.parent = parent;
        let is_cred = parent_cred || classify_ax_node(&node) == TargetSensitivity::Credential;
        if is_cred {
            // Never read AXValue from a secure/credential field or its descendants.
            node.value = Some("[REDACTED]".to_string());
        } else if matches!(node.role.as_str(), "AXCheckBox" | "AXRadioButton" | "AXSwitch") {
            node.checked = ax_bool(el.as_ptr(), "AXValue");
        } else {
            node.value = ax_string(el.as_ptr(), "AXValue");
        }
        let idx = nodes.len();
        nodes.push(node);
        if let Some(children) = ax_copy_attr(el.as_ptr(), "AXChildren") {
            // SAFETY: Verify CFArray type ID before iterating borrowed children.
            unsafe {
                if CFGetTypeID(children.as_ptr()) == CFArrayGetTypeID() {
                    let count = CFArrayGetCount(children.as_ptr()).max(0) as usize;
                    if depth >= MAX_AX_DEPTH {
                        if count > 0 {
                            truncated = true;
                        }
                        continue;
                    }
                    let limit = count.min(256);
                    if count > limit {
                        truncated = true;
                    }
                    for i in (0..limit).rev() {
                        let ch = CFArrayGetValueAtIndex(children.as_ptr(), i as CfIndex);
                        if let Some(owned) = OwnedCf::from_borrowed(ch) {
                            stack.push((owned, depth + 1, Some(idx), is_cred));
                        }
                    }
                }
            }
        }
    }
    Ok((nodes, truncated))
}

fn capture_sckit_sync(
    target: &HostCaptureTarget,
    scope: &HostScopePolicy,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<HostCaptureFrame, String> {
    let _pool = AutoreleasePool::push();
    if !screencapturekit_available() {
        return Err("ScreenCaptureKit (macOS 14.0+) is unavailable".into());
    }
    // SAFETY: Non-prompting TCC check right before capture avoids blank wallpaper frames.
    if !unsafe { CGPreflightScreenCaptureAccess() } {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} {ERR_OS_PERMISSION_DENIED}: macOS Screen Recording permission \
             is not granted"
        ));
    }

    let content_slot = CompletionSlot::new();
    let content_block = HeapBlock::new(Arc::clone(&content_slot))?;
    // SAFETY: Exact signature for `+[SCShareableContent getShareableContentExcludingDesktopWindows:onScreenWindowsOnly:completionHandler:]`.
    unsafe {
        let f: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcBool, ObjcBool, ObjcId) =
            std::mem::transmute(msg_send_ptr());
        f(
            cls(c"SCShareableContent"),
            sel(c"getShareableContentExcludingDesktopWindows:onScreenWindowsOnly:completionHandler:"),
            objc_bool(true),
            objc_bool(true),
            content_block.as_ptr(),
        );
    }
    let content = content_slot.wait(timeout, cancel)?;

    let (filter, expected_geom) = build_sc_filter(content.as_mut(), target, scope)?;
    let config = build_sc_config(expected_geom.physical_width, expected_geom.physical_height)?;

    let img_slot = CompletionSlot::new();
    let img_block = HeapBlock::new(Arc::clone(&img_slot))?;
    // SAFETY: Exact signature for `+[SCScreenshotManager captureImageWithFilter:configuration:completionHandler:]`.
    unsafe {
        let f: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId, ObjcId, ObjcId) =
            std::mem::transmute(msg_send_ptr());
        f(
            cls(c"SCScreenshotManager"),
            sel(c"captureImageWithFilter:configuration:completionHandler:"),
            filter.as_mut(),
            config.as_mut(),
            img_block.as_ptr(),
        );
    }
    let cg_img = img_slot.wait(timeout, cancel)?;
    let image = cg_image_to_rgba(cg_img.as_ptr())?;
    let geometry = expected_geom.with_physical(image.width(), image.height())?;
    Ok(HostCaptureFrame { image, geometry })
}

fn build_sc_filter(
    content: ObjcId,
    target: &HostCaptureTarget,
    scope: &HostScopePolicy,
) -> Result<(OwnedCf, DisplayGeometry), String> {
    // SAFETY: Exact Objective-C signatures for `SCShareableContent`, `SCContentFilter`,
    // `SCWindow`, `SCDisplay`, `SCRunningApplication`, and `NSMutableArray`.
    unsafe {
        let get_obj: unsafe extern "C" fn(ObjcId, ObjcSel) -> ObjcId =
            std::mem::transmute(msg_send_ptr());
        let get_u32: unsafe extern "C" fn(ObjcId, ObjcSel) -> u32 =
            std::mem::transmute(msg_send_ptr());
        let get_usize: unsafe extern "C" fn(ObjcId, ObjcSel) -> usize =
            std::mem::transmute(msg_send_ptr());
        let obj_at: unsafe extern "C" fn(ObjcId, ObjcSel, usize) -> ObjcId =
            std::mem::transmute(msg_send_ptr());
        let init_1: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId) -> ObjcId =
            std::mem::transmute(msg_send_ptr());
        let init_2: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId, ObjcId) -> ObjcId =
            std::mem::transmute(msg_send_ptr());
        let add_obj: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId) =
            std::mem::transmute(msg_send_ptr());

        let windows = get_obj(content, sel(c"windows"));
        let win_count = if windows.is_null() {
            0
        } else {
            get_usize(windows, sel(c"count"))
        };

        match target {
            HostCaptureTarget::Window {
                window_id,
                bounds,
                display,
            } => {
                let want_id: u32 = window_id
                    .parse()
                    .map_err(|_| format!("invalid macOS CGWindowID '{window_id}'"))?;
                let mut found: ObjcId = null_mut();
                for i in 0..win_count {
                    let w = obj_at(windows, sel(c"objectAtIndex:"), i);
                    if !w.is_null() && get_u32(w, sel(c"windowID")) == want_id {
                        found = w;
                        break;
                    }
                }
                if found.is_null() {
                    return Err(format!("SCWindow {want_id} is no longer on screen"));
                }
                let filter_alloc = get_obj(cls(c"SCContentFilter"), sel(c"alloc"));
                if filter_alloc.is_null() {
                    return Err("failed to allocate SCContentFilter".into());
                }
                let filter = OwnedCf::from_owned(
                    init_1(
                        filter_alloc,
                        sel(c"initWithDesktopIndependentWindow:"),
                        found,
                    )
                    .cast_const(),
                )
                .ok_or_else(|| "SCContentFilter window init failed".to_string())?;
                let geom = window_geometry_on_display(*bounds, display, None)?;
                Ok((filter, geom))
            }
            HostCaptureTarget::Display(display) => {
                let want_id: u32 = display
                    .display_id
                    .strip_prefix("cg-")
                    .unwrap_or(&display.display_id)
                    .parse()
                    .map_err(|_| format!("invalid macOS display_id '{}'", display.display_id))?;
                let displays = get_obj(content, sel(c"displays"));
                let dcount = if displays.is_null() {
                    0
                } else {
                    get_usize(displays, sel(c"count"))
                };
                let mut found: ObjcId = null_mut();
                for i in 0..dcount {
                    let d = obj_at(displays, sel(c"objectAtIndex:"), i);
                    if !d.is_null() && get_u32(d, sel(c"displayID")) == want_id {
                        found = d;
                        break;
                    }
                }
                if found.is_null() {
                    return Err(format!("SCDisplay {want_id} is no longer active"));
                }
                let excluded = get_obj(cls(c"NSMutableArray"), sel(c"array"));
                if excluded.is_null() {
                    return Err("failed to allocate SCContentFilter exclusion array".into());
                }
                for i in 0..win_count {
                    let w = obj_at(windows, sel(c"objectAtIndex:"), i);
                    if w.is_null() {
                        continue;
                    }
                    let title = ns_string_to_rust(get_obj(w, sel(c"title")));
                    let app = get_obj(w, sel(c"owningApplication"));
                    let (bid, aname) = if app.is_null() {
                        (None, None)
                    } else {
                        (
                            ns_string_to_rust(get_obj(app, sel(c"bundleIdentifier"))),
                            ns_string_to_rust(get_obj(app, sel(c"applicationName"))),
                        )
                    };
                    if scope.is_denied_window(bid.as_deref(), aname.as_deref(), title.as_deref()) {
                        add_obj(excluded, sel(c"addObject:"), w);
                    }
                }
                let filter_alloc = get_obj(cls(c"SCContentFilter"), sel(c"alloc"));
                if filter_alloc.is_null() {
                    return Err("failed to allocate SCContentFilter".into());
                }
                let filter = OwnedCf::from_owned(
                    init_2(
                        filter_alloc,
                        sel(c"initWithDisplay:excludingWindows:"),
                        found,
                        excluded,
                    )
                    .cast_const(),
                )
                .ok_or_else(|| "SCContentFilter display init failed".to_string())?;
                Ok((filter, display.geometry))
            }
        }
    }
}

fn build_sc_config(width: u32, height: u32) -> Result<OwnedCf, String> {
    // SAFETY: Exact signatures for `SCStreamConfiguration` init and property setters.
    unsafe {
        let get_obj: unsafe extern "C" fn(ObjcId, ObjcSel) -> ObjcId =
            std::mem::transmute(msg_send_ptr());
        let set_usize: unsafe extern "C" fn(ObjcId, ObjcSel, usize) =
            std::mem::transmute(msg_send_ptr());
        let set_bool: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcBool) =
            std::mem::transmute(msg_send_ptr());
        let alloc = get_obj(cls(c"SCStreamConfiguration"), sel(c"alloc"));
        let cfg = OwnedCf::from_owned(get_obj(alloc, sel(c"init")).cast_const())
            .ok_or_else(|| "failed to allocate SCStreamConfiguration".to_string())?;
        set_usize(cfg.as_mut(), sel(c"setWidth:"), width as usize);
        set_usize(cfg.as_mut(), sel(c"setHeight:"), height as usize);
        set_bool(cfg.as_mut(), sel(c"setShowsCursor:"), objc_bool(false));
        set_bool(cfg.as_mut(), sel(c"setScalesToFit:"), objc_bool(true));
        set_bool(
            cfg.as_mut(),
            sel(c"setIgnoreShadowsSingleWindow:"),
            objc_bool(true),
        );
        set_bool(
            cfg.as_mut(),
            sel(c"setIgnoreGlobalClipSingleWindow:"),
            objc_bool(true),
        );
        Ok(cfg)
    }
}

fn cg_image_to_rgba(img: CfTypeRef) -> Result<RgbaImage, String> {
    // SAFETY: `img` is a live retained `CGImageRef`.
    let (w, h) = unsafe { (CGImageGetWidth(img), CGImageGetHeight(img)) };
    let w32 = u32::try_from(w).map_err(|_| "CGImage width overflow".to_string())?;
    let h32 = u32::try_from(h).map_err(|_| "CGImage height overflow".to_string())?;
    if w32 == 0 || h32 == 0 {
        return Err("ScreenCaptureKit returned an empty CGImage".into());
    }
    let pixels = u64::from(w32)
        .checked_mul(u64::from(h32))
        .ok_or_else(|| "CGImage pixel count overflow".to_string())?;
    if pixels > MAX_CAPTURE_PIXELS {
        return Err(format!(
            "CGImage {w32}x{h32} exceeds max {MAX_CAPTURE_PIXELS} pixels"
        ));
    }
    let stride = w.checked_mul(4).ok_or_else(|| "CGImage stride overflow".to_string())?;
    let total = stride
        .checked_mul(h)
        .ok_or_else(|| "CGImage buffer overflow".to_string())?;
    if total as u64 > MAX_DECODE_ALLOC_BYTES {
        return Err(format!(
            "CGImage buffer {total} exceeds max {MAX_DECODE_ALLOC_BYTES} bytes"
        ));
    }
    let mut buf = vec![0u8; total];
    // SAFETY: `CGColorSpaceCreateDeviceRGB` takes no arguments and returns a `+1` (or null) ref.
    let space = OwnedCf::from_owned(unsafe { CGColorSpaceCreateDeviceRGB() })
        .ok_or_else(|| "CGColorSpaceCreateDeviceRGB failed".to_string())?;
    let ctx = OwnedCf::from_owned(
        // SAFETY: `buf` is sized exactly `stride * h` bytes and outlives `ctx`; `space` is live.
        unsafe {
            CGBitmapContextCreate(
                buf.as_mut_ptr().cast::<c_void>(),
                w,
                h,
                8,
                stride,
                space.as_ptr(),
                CG_ALPHA_PREMULTIPLIED_LAST | CG_BYTE_ORDER_32_BIG,
            )
        }
        .cast_const(),
    )
    .ok_or_else(|| "CGBitmapContextCreate failed".to_string())?;
    let rect = CgRect {
        origin: CgPoint { x: 0.0, y: 0.0 },
        size: CgSize {
            width: f64::from(w32),
            height: f64::from(h32),
        },
    };
    // SAFETY: Draws `img` into the valid `CGBitmapContext` backed by `buf`.
    unsafe { CGContextDrawImage(ctx.as_mut(), rect, img) };
    drop(ctx);
    for px in buf.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a > 0 && a < 255 {
            let af = u32::from(a);
            px[0] = ((u32::from(px[0]) * 255 + af / 2) / af).min(255) as u8;
            px[1] = ((u32::from(px[1]) * 255 + af / 2) / af).min(255) as u8;
            px[2] = ((u32::from(px[2]) * 255 + af / 2) / af).min(255) as u8;
        }
    }
    RgbaImage::from_raw(w32, h32, buf).ok_or_else(|| "failed to construct RgbaImage".into())
}

fn modifier_flags(modifiers: &[KeyModifier], extra_shift: bool) -> u64 {
    let mut flags = 0u64;
    for m in modifiers {
        flags |= match m {
            KeyModifier::Shift => CG_FLAG_SHIFT,
            KeyModifier::Control => CG_FLAG_CONTROL,
            KeyModifier::Alt => CG_FLAG_ALTERNATE,
            KeyModifier::Meta => CG_FLAG_COMMAND,
        };
    }
    if extra_shift {
        flags |= CG_FLAG_SHIFT;
    }
    flags
}

fn cg_button(btn: MouseButton) -> u32 {
    match btn {
        MouseButton::Left => CG_BTN_LEFT,
        MouseButton::Right => CG_BTN_RIGHT,
        MouseButton::Middle => CG_BTN_CENTER,
    }
}

fn new_tagged_source(tag: i64) -> Result<OwnedCf, String> {
    // SAFETY: Creates a private `CGEventSourceRef` and stamps `kCGEventSourceUserData`.
    let src = OwnedCf::from_owned(unsafe { CGEventSourceCreate(CG_SOURCE_STATE_PRIVATE) }.cast_const())
        .ok_or_else(|| "CGEventSourceCreate failed".to_string())?;
    // SAFETY: `src` is a live, non-null `CGEventSourceRef` created above.
    unsafe { CGEventSourceSetUserData(src.as_mut(), tag) };
    Ok(src)
}

fn post_tagged(ev: OwnedCf, tag: i64, flags: u64) {
    // SAFETY: `ev` is a live `CGEventRef`; stamp tag and flags then post to HID tap.
    unsafe {
        CGEventSetIntegerValueField(ev.as_mut(), CG_FIELD_SOURCE_USER_DATA, tag);
        CGEventSetFlags(ev.as_mut(), flags);
        CGEventPost(CG_HID_EVENT_TAP, ev.as_mut());
    }
}

fn post_mouse(
    tag: i64,
    ev_type: u32,
    point: LogicalPoint,
    button: MouseButton,
    click_count: Option<u32>,
    modifiers: &[KeyModifier],
) -> Result<(), String> {
    let src = new_tagged_source(tag)?;
    // SAFETY: `src` is a live `CGEventSourceRef`.
    let ev = OwnedCf::from_owned(
        unsafe {
            CGEventCreateMouseEvent(
                src.as_mut(),
                ev_type,
                CgPoint {
                    x: point.x,
                    y: point.y,
                },
                cg_button(button),
            )
        }
        .cast_const(),
    )
    .ok_or_else(|| "CGEventCreateMouseEvent failed".to_string())?;
    if let Some(cc) = click_count {
        // SAFETY: `ev` is a live mouse `CGEventRef`.
        unsafe {
            CGEventSetIntegerValueField(ev.as_mut(), CG_FIELD_MOUSE_CLICK_STATE, i64::from(cc));
        }
    }
    post_tagged(ev, tag, modifier_flags(modifiers, false));
    Ok(())
}

fn post_key(tag: i64, key: &str, down: bool, modifiers: &[KeyModifier]) -> Result<(), String> {
    let spec = macos_key_to_spec(key)?;
    let src = new_tagged_source(tag)?;
    match spec {
        MacosKeySpec::Virtual {
            keycode,
            needs_shift,
        } => {
            // SAFETY: `src` is a live `CGEventSourceRef`.
            let ev = OwnedCf::from_owned(
                unsafe { CGEventCreateKeyboardEvent(src.as_mut(), keycode, down) }.cast_const(),
            )
            .ok_or_else(|| "CGEventCreateKeyboardEvent failed".to_string())?;
            post_tagged(ev, tag, modifier_flags(modifiers, needs_shift));
        }
        MacosKeySpec::Unicode(ch) => {
            let mut buf = [0u16; 2];
            let units = ch.encode_utf16(&mut buf);
            // SAFETY: `src` is valid and `units` is valid for `units.len()` UTF-16 code units.
            let ev = OwnedCf::from_owned(
                unsafe { CGEventCreateKeyboardEvent(src.as_mut(), 0, down) }.cast_const(),
            )
            .ok_or_else(|| "CGEventCreateKeyboardEvent failed".to_string())?;
            // SAFETY: `ev` is a live `CGEventRef` and `units` is valid for `units.len()` code units.
            unsafe {
                CGEventKeyboardSetUnicodeString(ev.as_mut(), units.len(), units.as_ptr());
            }
            post_tagged(ev, tag, modifier_flags(modifiers, false));
            buf.zeroize();
        }
    }
    Ok(())
}

struct CachedAxRefs {
    pid: i32,
    window_id: Option<String>,
    window_bounds: Option<QuartzRect>,
    geometry: DisplayGeometry,
    refs: BTreeMap<String, ResolvedRef>,
}

struct MacosHostDriver {
    synthetic_tag: i64,
    require_global_input_tap: bool,
    timeout: Duration,
    tap_alive: Arc<AtomicBool>,
    tap: Mutex<Option<EventTapHandle>>,
    refs: Mutex<Option<CachedAxRefs>>,
    displays_cache: Mutex<Vec<HostDisplayInfo>>,
}

#[async_trait]
impl HostPlatformDriver for MacosHostDriver {
    fn driver_kind(&self) -> HostDriver {
        HostDriver::Macos
    }

    fn has_accessibility(&self) -> bool {
        true
    }

    fn has_windows(&self) -> bool {
        true
    }

    fn has_global_input_tap(&self) -> bool {
        self.tap_alive.load(Ordering::Acquire)
    }

    async fn preflight(&self, _cancel: &CancellationToken) -> Result<HostProbeStatus, String> {
        let require_tap = self.require_global_input_tap;
        let mut facts = tokio::task::spawn_blocking(move || preflight_facts(require_tap))
            .await
            .map_err(|e| format!("macOS preflight task failed: {e}"))?;
        facts.global_input_tap = self.has_global_input_tap();
        Ok(evaluate_macos_preflight(true, facts))
    }

    async fn list_displays(&self, _cancel: &CancellationToken) -> Result<Vec<HostDisplayInfo>, String> {
        let displays = tokio::task::spawn_blocking(list_displays_sync)
            .await
            .map_err(|e| format!("list macOS displays task failed: {e}"))??;
        *lock_or_recover(&self.displays_cache) = displays.clone();
        Ok(displays)
    }

    async fn frontmost_focus(&self, _cancel: &CancellationToken) -> Result<FocusInfo, String> {
        let displays = lock_or_recover(&self.displays_cache).clone();
        tokio::task::spawn_blocking(move || frontmost_focus_sync(&displays))
            .await
            .map_err(|e| format!("inspect macOS focus task failed: {e}"))?
    }

    async fn window_at_point(
        &self,
        point: LogicalPoint,
        _cancel: &CancellationToken,
    ) -> Result<Option<FocusInfo>, String> {
        let displays = lock_or_recover(&self.displays_cache).clone();
        tokio::task::spawn_blocking(move || window_at_point_sync(point, &displays))
            .await
            .map_err(|e| format!("macOS window hit-test task failed: {e}"))?
    }

    async fn current_pointer(&self, _cancel: &CancellationToken) -> Option<LogicalPoint> {
        // SAFETY: `CGEventCreate(NULL)` returns a `+1` event at the current cursor location.
        let ev = OwnedCf::from_owned(unsafe { CGEventCreate(null_mut()) }.cast_const())?;
        // SAFETY: `ev` is a live, non-null `CGEventRef` created above.
        let loc = unsafe { CGEventGetLocation(ev.as_mut()) };
        Some(LogicalPoint { x: loc.x, y: loc.y })
    }

    async fn capture(
        &self,
        target: &HostCaptureTarget,
        scope: &HostScopePolicy,
        cancel: &CancellationToken,
    ) -> Result<HostCaptureFrame, String> {
        let target = target.clone();
        let scope = scope.clone();
        let timeout = self.timeout;
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || capture_sckit_sync(&target, &scope, timeout, &cancel))
            .await
            .map_err(|e| format!("ScreenCaptureKit capture task failed: {e}"))?
    }

    async fn pointer_move(
        &self,
        point: LogicalPoint,
        held_buttons: &[MouseButton],
        modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        let (ev_type, btn) = match held_buttons.first().copied() {
            Some(MouseButton::Left) => (CG_EV_LEFT_MOUSE_DRAGGED, MouseButton::Left),
            Some(MouseButton::Right) => (CG_EV_RIGHT_MOUSE_DRAGGED, MouseButton::Right),
            Some(MouseButton::Middle) => (CG_EV_OTHER_MOUSE_DRAGGED, MouseButton::Middle),
            None => (CG_EV_MOUSE_MOVED, MouseButton::Left),
        };
        post_mouse(self.synthetic_tag, ev_type, point, btn, None, modifiers)
    }

    async fn pointer_down(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        click_count: u32,
        modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        let ev_type = match button {
            MouseButton::Left => CG_EV_LEFT_MOUSE_DOWN,
            MouseButton::Right => CG_EV_RIGHT_MOUSE_DOWN,
            MouseButton::Middle => CG_EV_OTHER_MOUSE_DOWN,
        };
        post_mouse(
            self.synthetic_tag,
            ev_type,
            point,
            button,
            Some(click_count.max(1)),
            modifiers,
        )
    }

    async fn pointer_up(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        click_count: u32,
        modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        let ev_type = match button {
            MouseButton::Left => CG_EV_LEFT_MOUSE_UP,
            MouseButton::Right => CG_EV_RIGHT_MOUSE_UP,
            MouseButton::Middle => CG_EV_OTHER_MOUSE_UP,
        };
        post_mouse(
            self.synthetic_tag,
            ev_type,
            point,
            button,
            Some(click_count.max(1)),
            modifiers,
        )
    }

    async fn scroll(
        &self,
        point: LogicalPoint,
        delta_x: f64,
        delta_y: f64,
        modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        post_mouse(
            self.synthetic_tag,
            CG_EV_MOUSE_MOVED,
            point,
            MouseButton::Left,
            None,
            modifiers,
        )?;
        let src = new_tagged_source(self.synthetic_tag)?;
        // CoreGraphics positive wheel1 scrolls up; canonical positive delta_y scrolls down.
        let wy = (-delta_y).round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        let wx = (-delta_x).round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        // SAFETY: Non-variadic `CGEventCreateScrollWheelEvent2` with a live source.
        let ev = OwnedCf::from_owned(
            unsafe {
                CGEventCreateScrollWheelEvent2(
                    src.as_mut(),
                    CG_SCROLL_UNIT_PIXEL,
                    2,
                    wy,
                    wx,
                    0,
                )
            }
            .cast_const(),
        )
        .ok_or_else(|| "CGEventCreateScrollWheelEvent2 failed".to_string())?;
        post_tagged(ev, self.synthetic_tag, modifier_flags(modifiers, false));
        Ok(())
    }

    fn validate_key(&self, key: &str) -> Result<(), String> {
        macos_key_to_spec(key).map(|_| ())
    }

    async fn key_down(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        post_key(self.synthetic_tag, key, true, modifiers)
    }

    async fn key_up(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        post_key(self.synthetic_tag, key, false, modifiers)
    }

    async fn insert_text(&self, text: &str, cancel: &CancellationToken) -> Result<(), String> {
        let src = new_tagged_source(self.synthetic_tag)?;
        let mut chunks = chunk_utf16_for_cgevent(text, MAX_UTF16_CHUNK);
        let mut outcome = Ok(());
        for chunk in &mut chunks {
            if cancel.is_cancelled() {
                outcome = Err("macOS insert_text cancelled".into());
                break;
            }
            // Abort immediately if Secure Event Input turned on mid-chunk.
            if is_secure_event_input_enabled() {
                outcome = Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {}: OS Secure Event Input became active during typing",
                    crate::contract::ERR_SCOPE_MISMATCH
                ));
                break;
            }
            for down in [true, false] {
                // SAFETY: `src` is valid and `chunk` contains `chunk.len()` UTF-16 code units.
                let Some(ev) = OwnedCf::from_owned(
                    unsafe { CGEventCreateKeyboardEvent(src.as_mut(), 0, down) }.cast_const(),
                ) else {
                    outcome = Err("CGEventCreateKeyboardEvent failed".into());
                    break;
                };
                // SAFETY: `ev` is a live keyboard `CGEventRef` and `chunk` is valid UTF-16.
                unsafe {
                    CGEventKeyboardSetUnicodeString(ev.as_mut(), chunk.len(), chunk.as_ptr());
                }
                post_tagged(ev, self.synthetic_tag, 0);
            }
            if outcome.is_err() {
                break;
            }
        }
        for chunk in &mut chunks {
            chunk.zeroize();
        }
        outcome
    }

    async fn snapshot(
        &self,
        focus: &FocusInfo,
        _scope: &HostScopePolicy,
        geometry: DisplayGeometry,
        opts: SnapshotOptions,
        cancel: &CancellationToken,
    ) -> Result<A11ySnapshot, String> {
        let pid = focus
            .pid
            .and_then(|p| i32::try_from(p).ok())
            .ok_or_else(|| "frontmost macOS app PID unavailable".to_string())?;
        let cancel = cancel.clone();
        let deadline = Instant::now() + self.timeout;
        let (nodes, raw_trunc) =
            tokio::task::spawn_blocking(move || collect_ax_tree_sync(pid, deadline, &cancel))
                .await
                .map_err(|e| format!("AXUIElement snapshot task failed: {e}"))??;
        let built = build_ax_snapshot(&nodes, geometry, opts);
        let ref_count = built.refs.len();
        *lock_or_recover(&self.refs) = Some(CachedAxRefs {
            pid,
            window_id: focus.window_id.clone(),
            window_bounds: focus.window_bounds,
            geometry,
            refs: built.refs,
        });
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
            truncated: built.truncated || raw_trunc,
        })
    }

    async fn resolve_ref(
        &self,
        ref_id: &str,
        focus: &FocusInfo,
        scope: &HostScopePolicy,
        geometry: DisplayGeometry,
        cancel: &CancellationToken,
    ) -> Result<ResolvedRef, String> {
        let key = ref_id.trim();
        let pid = focus
            .pid
            .and_then(|p| i32::try_from(p).ok())
            .ok_or_else(|| "frontmost macOS app PID unavailable".to_string())?;
        let mut resolved = lock_or_recover(&self.refs)
            .as_ref()
            .filter(|c| {
                c.pid == pid
                    && c.window_id == focus.window_id
                    && c.window_bounds == focus.window_bounds
                    && c.geometry == geometry
            })
            .and_then(|c| c.refs.get(key).cloned())
            .ok_or_else(|| {
                format!("E_STALE_REF: stale or unknown accessibility ref '{key}'; call computer_snapshot")
            })?;
        if resolved.sensitivity != TargetSensitivity::Credential {
            let live = self
                .inspect_sensitivity(Some(resolved.center), focus, scope, geometry, cancel)
                .await?;
            resolved.sensitivity = merge_sensitivity(resolved.sensitivity, live);
        }
        Ok(resolved)
    }

    async fn inspect_sensitivity(
        &self,
        point: Option<LogicalPoint>,
        focus: &FocusInfo,
        _scope: &HostScopePolicy,
        _geometry: DisplayGeometry,
        cancel: &CancellationToken,
    ) -> Result<TargetSensitivity, String> {
        let pid = focus
            .pid
            .and_then(|p| i32::try_from(p).ok())
            .ok_or_else(|| "target macOS app PID unavailable".to_string())?;
        let timeout = self.timeout;
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            inspect_ax_sensitivity_sync(pid, point, timeout, &cancel)
        })
        .await
        .map_err(|e| format!("AXUIElement sensitivity task failed: {e}"))?
    }

    async fn list_windows(&self, _cancel: &CancellationToken) -> Result<Vec<WindowInfo>, String> {
        tokio::task::spawn_blocking(|| {
            let (_, _, front_pid) = frontmost_app_sync();
            let mut bundle_cache: BTreeMap<i32, Option<String>> = BTreeMap::new();
            let mut out = Vec::new();
            let mut marked_focused = false;
            for w in list_cg_windows_sync() {
                if w.layer != 0 {
                    continue;
                }
                let bid = bundle_cache
                    .entry(w.pid)
                    .or_insert_with(|| app_identity_for_pid(w.pid).0)
                    .clone()
                    .or(w.owner_name);
                let focused = !marked_focused && front_pid == Some(w.pid);
                if focused {
                    marked_focused = true;
                }
                out.push(WindowInfo {
                    window_id: w.id.to_string(),
                    title: w.title.unwrap_or_default(),
                    app_id: bid,
                    x: w.bounds.x.round() as i32,
                    y: w.bounds.y.round() as i32,
                    width: w.bounds.width.round().max(0.0) as u32,
                    height: w.bounds.height.round().max(0.0) as u32,
                    focused,
                });
            }
            Ok(out)
        })
        .await
        .map_err(|e| format!("list macOS windows task failed: {e}"))?
    }

    async fn focus_window(
        &self,
        window_id: &str,
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        let want_id: u32 = window_id
            .trim()
            .parse()
            .map_err(|_| format!("invalid macOS CGWindowID '{window_id}'"))?;
        tokio::task::spawn_blocking(move || {
            let _pool = AutoreleasePool::push();
            let win = list_cg_windows_sync()
                .into_iter()
                .find(|w| w.id == want_id)
                .ok_or_else(|| format!("macOS window {want_id} not found"))?;
            let app_cls = cls(c"NSRunningApplication");
            // SAFETY: Exact signatures for `NSRunningApplication` lookup and `activateWithOptions:`.
            unsafe {
                let by_pid: unsafe extern "C" fn(ObjcId, ObjcSel, i32) -> ObjcId =
                    std::mem::transmute(msg_send_ptr());
                let activate: unsafe extern "C" fn(ObjcId, ObjcSel, usize) -> ObjcBool =
                    std::mem::transmute(msg_send_ptr());
                let app = by_pid(app_cls, sel(c"runningApplicationWithProcessIdentifier:"), win.pid);
                if !app.is_null() {
                    let _ = activate(app, sel(c"activateWithOptions:"), 0);
                }
            }
            if let (Some(app_el), Some(raise)) = (ax_app_element(win.pid), cf_string("AXRaise")) {
                if let Some(wins) = ax_copy_attr(app_el.as_ptr(), "AXWindows") {
                    // SAFETY: Verify CFArray type ID and raise the matching AXWindow.
                    unsafe {
                        if CFGetTypeID(wins.as_ptr()) == CFArrayGetTypeID() {
                            let count = CFArrayGetCount(wins.as_ptr()).max(0) as usize;
                            for i in 0..count.min(64) {
                                let el = CFArrayGetValueAtIndex(wins.as_ptr(), i as CfIndex);
                                if el.is_null() {
                                    continue;
                                }
                                if let Some(b) = ax_bounds(el) {
                                    if (b.x - win.bounds.x).abs() <= 2.0
                                        && (b.y - win.bounds.y).abs() <= 2.0
                                    {
                                        let _ = AXUIElementPerformAction(el, raise.as_ptr());
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("focus macOS window task failed: {e}"))?
    }

    async fn close(&self) -> Result<(), String> {
        let tap = lock_or_recover(&self.tap).take();
        if let Some(mut t) = tap {
            let _ = tokio::task::spawn_blocking(move || t.stop()).await;
        }
        Ok(())
    }
}

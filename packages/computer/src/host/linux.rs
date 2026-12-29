//! Native Linux `computer_host` driver (`#[cfg(target_os = "linux")]`).
//!
//! - **X11:** explicit local Unix `DISPLAY` (reusing [`X11Driver`]), RandR 1.5
//!   monitor geometry, `XTEST` injection, dedicated `XInput2` passive raw-event
//!   listener (distinguishing `XTEST` virtual devices + `Ctrl+Period` kill
//!   switch) plus synchronous `QueryPointer` drift detection, and
//!   `GetInputFocus`/`_NET_ACTIVE_WINDOW` focus verification.
//! - **Wayland:** explicit local `WAYLAND_DISPLAY` (reusing [`WaylandDriver`]),
//!   non-interactive `xdg-desktop-portal` capability probing, Sway/i3 IPC
//!   active-window focus & output discovery, and default-`true`
//!   `require_global_input_tap` failing closed with `E_BACKEND_UNAVAILABLE`.
//! - **Accessibility:** optional host AT-SPI2 bus (`org.a11y.Bus.GetAddress` or
//!   explicit `atspi_bus_address`), strictly filtered by [`HostScopePolicy`] so
//!   denied or out-of-scope background apps are never queried or emitted.

use crate::backend::{
    A11ySnapshot, KeyModifier, MouseButton, ResolvedRef, SnapshotOptions, TargetInfo,
    TargetSensitivity, WindowInfo,
};
use crate::config::{ComputerConfig, ComputerHostConfig};
use crate::contract::{HostDriver, HostProbeStatus};
use crate::coords::{DisplayGeometry, LogicalPoint};
use crate::desktop::atspi::{AtspiClient, BusctlTransport};
use crate::desktop::isolation::{
    apply_isolated_env, find_executable, is_unix_socket, read_xauthority_file, run_bounded_command,
    NamespaceMode, RuntimeDir, SessionDisplayEnv, SessionEnvSpec, XauthCookie,
};
use crate::desktop::keys::{
    key_to_keysym, key_to_xkb_name, XK_ALT_L, XK_ALT_R, XK_CONTROL_L, XK_CONTROL_R, XK_SHIFT_L,
    XK_SHIFT_R,
};
use crate::desktop::wayland_proto::{WaylandDriver, WaylandDriverOptions};
use crate::desktop::x11_proto::{
    X11Connection, X11Connector, X11Driver, X11DriverOptions, X11FocusSnapshot, ERR_X11_NO_XTEST,
};
use crate::desktop::{find_grim_bin, find_wtype_bin, UnixSocketConnector};
use crate::host::contention::{ContentionMonitor, HidEvent};
use crate::host::coords::{
    clip_window_to_output, display_for_rect, HostDisplayInfo, QuartzRect, X11MonitorSpec,
};
use crate::host::probe::{evaluate_linux_preflight, format_preflight_error, LinuxPreflightFacts};
use crate::host::scope::{FocusInfo, HostAtspiFilter, HostScopePolicy};
use crate::host::x11_ext::{
    encode_rr_query_version, encode_xi_query_device, encode_xi_query_version,
    encode_xi_select_raw_events, parse_busctl_call_string, parse_local_x11_display,
    parse_portal_introspect, parse_rr_query_version_reply, parse_sway_command_reply,
    parse_sway_outputs, parse_sway_tree, parse_xi_query_device_reply,
    parse_xi_query_version_reply, parse_xi_raw_event, randr_monitors_to_displays,
    resolve_local_wayland_socket, sway_window_at_point, LocalX11Target, PortalInterfaces,
    XiRawTranslator, SWAY_IPC_GET_OUTPUTS, SWAY_IPC_GET_TREE, SWAY_IPC_MAGIC, SWAY_IPC_RUN_COMMAND,
    XI_ALL_DEVICES, XI_ALL_MASTER_DEVICES,
};
use crate::host::{
    filter_host_env, host_env_from_process, HostBackend, HostCaptureFrame, HostCaptureTarget,
    HostOpenOptions, HostPlatformDriver,
};
use crate::imaging::crop_rgba;
use async_trait::async_trait;
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::lock_or_recover;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const PROBE_IO_TIMEOUT: Duration = Duration::from_millis(800);
const SWAY_IPC_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_SWAY_IPC_BYTES: usize = 2 * 1024 * 1024;
const MAX_XI_REPLY_BYTES: usize = 256 * 1024;
const MAX_DBUS_PROBE_BYTES: usize = 256 * 1024;

pub async fn probe_host_os(
    enabled: bool,
    computer: &ComputerConfig,
    host: &ComputerHostConfig,
    env: Option<&BTreeMap<String, String>>,
) -> HostProbeStatus {
    let env = env.map_or_else(host_env_from_process, filter_host_env);
    let cancel = CancellationToken::new();
    let (facts, _) = gather_linux_facts(computer, host, host.driver, &env, &cancel).await;
    evaluate_linux_preflight(enabled, &facts)
}

pub async fn open_host_os(
    opts: HostOpenOptions,
    cancel: &CancellationToken,
) -> Result<HostBackend, String> {
    let env = filter_host_env(&opts.env);
    let requested_driver = opts.driver.or(opts.host_config.driver);
    let (facts, atspi_addr) = gather_linux_facts(
        &opts.computer_config,
        &opts.host_config,
        requested_driver,
        &env,
        cancel,
    )
    .await;
    let status = evaluate_linux_preflight(true, &facts);
    if !status.available {
        return Err(format_preflight_error(&status));
    }

    let contention = ContentionMonitor::with_random_tag(opts.host_config.yield_pointer_delta_px)?;
    let timeout = Duration::from_millis(opts.computer_config.action_timeout_ms);
    let runtime = RuntimeDir::create()?;
    let atspi = if opts.host_config.enable_accessibility {
        match (
            find_executable(
                opts.computer_config.busctl_bin.as_deref(),
                &["busctl"],
                &["/usr/bin/busctl"],
            ),
            atspi_addr,
        ) {
            (Some(busctl), Some(addr)) => {
                let env_spec =
                    SessionEnvSpec::from_runtime(&runtime, SessionDisplayEnv::None, Some(addr.clone()));
                Some(AtspiClient::new(Arc::new(BusctlTransport::new(
                    busctl, addr, env_spec,
                ))))
            }
            _ => None,
        }
    } else {
        None
    };

    let driver: Arc<dyn HostPlatformDriver> = match status.driver {
        Some(HostDriver::X11) => Arc::new(
            LinuxX11HostDriver::open(
                &opts.host_config,
                &env,
                status,
                contention.clone(),
                atspi,
                runtime,
                (timeout, cancel),
            )
            .await?,
        ),
        Some(HostDriver::Wayland) => Arc::new(
            LinuxWaylandHostDriver::open(
                &opts.computer_config,
                &opts.host_config,
                &env,
                status,
                atspi,
                runtime,
                (timeout, cancel),
            )
            .await?,
        ),
        _ => return Err(format_preflight_error(&status)),
    };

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

fn env_val(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key).and_then(|v| opt_trimmed(Some(v)))
}

fn resolve_x11_target(
    host: &ComputerHostConfig,
    env: &BTreeMap<String, String>,
) -> Option<Result<LocalX11Target, String>> {
    let raw = host
        .x11_display
        .as_deref()
        .and_then(|s| opt_trimmed(Some(s)))
        .or_else(|| env_val(env, "DISPLAY"))?;
    Some(parse_local_x11_display(&raw))
}

fn load_host_xauth(
    host: &ComputerHostConfig,
    env: &BTreeMap<String, String>,
    display_num: Option<u32>,
) -> Result<Option<XauthCookie>, String> {
    if let Some(explicit) = host.xauthority_path.as_deref() {
        return read_xauthority_file(Path::new(explicit), display_num);
    }
    if let Some(path) = env_val(env, "XAUTHORITY") {
        let p = PathBuf::from(path);
        if p.exists() {
            return read_xauthority_file(&p, display_num);
        }
        return Ok(None);
    }
    if let Some(home) = env_val(env, "HOME") {
        let p = PathBuf::from(home).join(".Xauthority");
        if p.exists() {
            return read_xauthority_file(&p, display_num);
        }
    }
    Ok(None)
}

fn resolve_wayland_target(
    host: &ComputerHostConfig,
    env: &BTreeMap<String, String>,
) -> Option<Result<(PathBuf, PathBuf, String), String>> {
    let raw = host
        .wayland_display
        .as_deref()
        .and_then(|s| opt_trimmed(Some(s)))
        .or_else(|| env_val(env, "WAYLAND_DISPLAY"))?;
    let xdg = env_val(env, "XDG_RUNTIME_DIR").map(PathBuf::from);
    Some(resolve_local_wayland_socket(&raw, xdg.as_deref()))
}

fn resolve_swaysock(
    host: &ComputerHostConfig,
    env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    host.swaysock_path
        .as_deref()
        .and_then(|s| opt_trimmed(Some(s)))
        .or_else(|| env_val(env, "SWAYSOCK"))
        .map(PathBuf::from)
        .filter(|p| is_unix_socket(p))
}

async fn gather_linux_facts(
    computer: &ComputerConfig,
    host: &ComputerHostConfig,
    requested_driver: Option<HostDriver>,
    env: &BTreeMap<String, String>,
    cancel: &CancellationToken,
) -> (LinuxPreflightFacts, Option<String>) {
    let mut facts = LinuxPreflightFacts {
        requested_driver,
        require_global_input_tap: host.require_global_input_tap,
        wayland_grim: find_grim_bin(computer.grim_bin.as_deref()).is_some(),
        wayland_wtype: find_wtype_bin(computer.wtype_bin.as_deref()).is_some(),
        wayland_focus_ipc: resolve_swaysock(host, env).is_some(),
        ..LinuxPreflightFacts::default()
    };

    if let Some(wl) = resolve_wayland_target(host, env) {
        facts.wayland_display_present = true;
        if let Ok((sock, _, _)) = wl {
            facts.wayland_socket_reachable = is_unix_socket(&sock);
        }
    }

    let probe_x11 = matches!(requested_driver, Some(HostDriver::X11))
        || (requested_driver.is_none() && !facts.wayland_display_present);
    if let Some(x11) = resolve_x11_target(host, env) {
        facts.x11_display_present = true;
        if probe_x11 {
            if let Ok(target) = x11 {
                if is_unix_socket(&target.socket_path) {
                    if let Ok(auth) = load_host_xauth(host, env, target.display_num) {
                        let connector =
                            UnixSocketConnector::new(target.socket_path, PROBE_IO_TIMEOUT);
                        if let Ok(stream) = connector.connect(cancel).await {
                            match X11Connection::handshake(
                                stream,
                                auth.as_ref(),
                                PROBE_IO_TIMEOUT,
                                cancel,
                            )
                            .await
                            {
                                Ok(mut conn) => {
                                    facts.x11_reachable = true;
                                    facts.x11_xtest = true;
                                    facts.x11_xinput2 =
                                        probe_xinput2(&mut conn, PROBE_IO_TIMEOUT, cancel)
                                            .await
                                            .is_some();
                                    facts.x11_randr =
                                        probe_randr(&mut conn, PROBE_IO_TIMEOUT, cancel).await;
                                }
                                Err(e) if e == ERR_X11_NO_XTEST => {
                                    facts.x11_reachable = true;
                                    facts.x11_xtest = false;
                                }
                                Err(_) => {}
                            }
                        }
                    }
                }
            }
        }
    }

    let busctl = find_executable(
        computer.busctl_bin.as_deref(),
        &["busctl"],
        &["/usr/bin/busctl"],
    );
    let mut atspi_addr = host
        .atspi_bus_address
        .as_deref()
        .and_then(|s| opt_trimmed(Some(s)))
        .or_else(|| env_val(env, "AT_SPI_BUS_ADDRESS"))
        .filter(|a| is_single_unix_dbus_addr(a));

    if let Some(ref busctl_bin) = busctl {
        let session_bus = env_val(env, "DBUS_SESSION_BUS_ADDRESS")
            .filter(|a| is_single_unix_dbus_addr(a));
        let probe_wayland = matches!(requested_driver, Some(HostDriver::Wayland))
            || (requested_driver.is_none() && facts.wayland_display_present);
        if let Some(ref sbus) = session_bus {
            if probe_wayland {
                let portals = probe_portals(busctl_bin, sbus, cancel).await;
                facts.portal_screencast = portals.screencast;
                facts.portal_remote_desktop = portals.remote_desktop;
                facts.portal_global_shortcuts = portals.global_shortcuts;
            }
            if atspi_addr.is_none() && host.enable_accessibility {
                atspi_addr = query_host_atspi_address(busctl_bin, sbus, cancel).await;
            }
        }
        facts.atspi_available = atspi_addr.is_some();
    }

    (facts, atspi_addr)
}

async fn probe_xinput2(
    conn: &mut X11Connection,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Option<(u8, u16, u16)> {
    let op = conn
        .query_extension("XInputExtension", timeout, cancel)
        .await
        .ok()??;
    let req = encode_xi_query_version(op, 2, 2);
    let (hdr, _) = conn.roundtrip(&req, 0, timeout, cancel).await.ok()?;
    let (maj, min) = parse_xi_query_version_reply(&hdr);
    (maj >= 2).then_some((op, maj, min))
}

async fn probe_randr(
    conn: &mut X11Connection,
    timeout: Duration,
    cancel: &CancellationToken,
) -> bool {
    let Ok(Some(op)) = conn.query_extension("RANDR", timeout, cancel).await else {
        return false;
    };
    let req = encode_rr_query_version(op, 1, 5);
    let Ok((hdr, _)) = conn.roundtrip(&req, 0, timeout, cancel).await else {
        return false;
    };
    parse_rr_query_version_reply(&hdr) >= (1, 5)
}

async fn run_busctl_probe(
    busctl_bin: &Path,
    bus_addr: &str,
    args: &[&str],
    cancel: &CancellationToken,
) -> Option<String> {
    let rt = RuntimeDir::create().ok()?;
    let env_spec = SessionEnvSpec::from_runtime(&rt, SessionDisplayEnv::None, None);
    let mut cmd = Command::new(busctl_bin);
    cmd.arg("--json=short");
    cmd.arg(format!("--address={bus_addr}"));
    cmd.arg("--timeout=1");
    cmd.arg("call");
    cmd.args(args);
    apply_isolated_env(&mut cmd, &env_spec);
    let out = run_bounded_command(
        cmd,
        None,
        MAX_DBUS_PROBE_BYTES,
        4096,
        PROBE_IO_TIMEOUT,
        cancel,
    )
    .await
    .ok()?;
    if out.code != 0 {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

async fn probe_portals(
    busctl_bin: &Path,
    session_bus: &str,
    cancel: &CancellationToken,
) -> PortalInterfaces {
    let Some(raw) = run_busctl_probe(
        busctl_bin,
        session_bus,
        &[
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.DBus.Introspectable",
            "Introspect",
        ],
        cancel,
    )
    .await
    else {
        return PortalInterfaces::default();
    };
    parse_portal_introspect(&raw)
}

async fn query_host_atspi_address(
    busctl_bin: &Path,
    session_bus: &str,
    cancel: &CancellationToken,
) -> Option<String> {
    let raw = run_busctl_probe(
        busctl_bin,
        session_bus,
        &[
            "org.a11y.Bus",
            "/org/a11y/bus",
            "org.a11y.Bus",
            "GetAddress",
        ],
        cancel,
    )
    .await?;
    let addr = parse_busctl_call_string(&raw).ok()?;
    let trimmed = addr.trim();
    is_single_unix_dbus_addr(trimmed).then(|| trimmed.to_string())
}

fn is_single_unix_dbus_addr(addr: &str) -> bool {
    addr.starts_with("unix:") && !addr.contains(';') && !addr.chars().any(char::is_control)
}

fn x11_snapshot_to_focus(snap: X11FocusSnapshot, displays: &[HostDisplayInfo]) -> FocusInfo {
    let window_bounds = snap.bounds.map(|(x, y, w, h)| QuartzRect {
        x: f64::from(x),
        y: f64::from(y),
        width: f64::from(w),
        height: f64::from(h),
    });
    let display_id =
        window_bounds.and_then(|wb| display_for_rect(displays, wb).map(|d| d.display_id.clone()));
    FocusInfo {
        app_id: snap.app_id,
        app_name: snap.app_name,
        window_id: snap.window_id,
        window_title: snap.title,
        window_bounds,
        display_id,
        pid: snap.pid,
        secure_input: false,
        is_security_dialog: false,
    }
}

struct LinuxX11HostDriver {
    x11: X11Driver,
    status: HostProbeStatus,
    contention: ContentionMonitor,
    atspi: Option<AtspiClient>,
    displays_cache: Mutex<Vec<HostDisplayInfo>>,
    tap_alive: Arc<AtomicBool>,
    tap_stop: CancellationToken,
    tap_task: Mutex<Option<JoinHandle<()>>>,
    _runtime: RuntimeDir,
}

impl Drop for LinuxX11HostDriver {
    fn drop(&mut self) {
        self.tap_stop.cancel();
    }
}

impl LinuxX11HostDriver {
    async fn open(
        host: &ComputerHostConfig,
        env: &BTreeMap<String, String>,
        status: HostProbeStatus,
        contention: ContentionMonitor,
        atspi: Option<AtspiClient>,
        runtime: RuntimeDir,
        io: (Duration, &CancellationToken),
    ) -> Result<Self, String> {
        let (timeout, cancel) = io;
        let target = resolve_x11_target(host, env)
            .ok_or_else(|| "missing host X11 DISPLAY".to_string())??;
        let auth = load_host_xauth(host, env, target.display_num)?;
        let connector: Arc<dyn X11Connector> =
            Arc::new(UnixSocketConnector::new(target.socket_path, timeout));
        let x11 = X11Driver::connect(
            X11DriverOptions {
                connector: Arc::clone(&connector),
                auth: auth.clone(),
                display_label: format!("host://x11/{}", target.display_label),
                scale_factor: 1.0,
                explicit_logical: None,
                timeout,
            },
            cancel,
        )
        .await?;

        let tap_stop = CancellationToken::new();
        let tap_alive = Arc::new(AtomicBool::new(false));
        let tap_task = match start_xi2_tap(
            connector.as_ref(),
            auth.as_ref(),
            contention.clone(),
            Arc::clone(&tap_alive),
            tap_stop.clone(),
            timeout,
            cancel,
        )
        .await
        {
            Ok(handle) => Some(handle),
            Err(err) if host.require_global_input_tap => {
                x11.close().await;
                return Err(format!(
                    "{} {}: failed to start XInput2 passive input tap: {err}",
                    crate::contract::POLICY_BLOCKED_PREFIX,
                    crate::contract::ERR_BACKEND_UNAVAILABLE
                ));
            }
            Err(_) => None,
        };

        Ok(Self {
            x11,
            status,
            contention,
            atspi,
            displays_cache: Mutex::new(Vec::new()),
            tap_alive,
            tap_stop,
            tap_task: Mutex::new(tap_task),
            _runtime: runtime,
        })
    }

    async fn sync_pointer_anchor(&self, expected: LogicalPoint, cancel: &CancellationToken) {
        if let Ok(p) = self.x11.query_pointer(cancel).await {
            let actual = LogicalPoint {
                x: f64::from(p.root_x),
                y: f64::from(p.root_y),
            };
            if (actual.x - expected.x).hypot(actual.y - expected.y) <= 2.0 {
                self.contention.record_synthetic_pointer(actual);
            } else {
                self.contention.observe(HidEvent::PointerMotion {
                    x: actual.x,
                    y: actual.y,
                    user_data: None,
                    is_synthetic_device: false,
                });
            }
        }
    }
}

async fn start_xi2_tap(
    connector: &dyn X11Connector,
    auth: Option<&XauthCookie>,
    contention: ContentionMonitor,
    alive: Arc<AtomicBool>,
    stop: CancellationToken,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<JoinHandle<()>, String> {
    let stream = connector.connect(cancel).await?;
    let mut conn = X11Connection::handshake(stream, auth, timeout, cancel).await?;
    let (xi_op, maj, min) = probe_xinput2(&mut conn, timeout, cancel)
        .await
        .ok_or_else(|| "XInput2 >= 2.0 unavailable".to_string())?;
    let dreq = encode_xi_query_device(xi_op, XI_ALL_DEVICES);
    let (dhdr, dextra) = conn
        .roundtrip(&dreq, MAX_XI_REPLY_BYTES, timeout, cancel)
        .await?;
    let devices = parse_xi_query_device_reply(&dhdr, &dextra)?;

    let mut ctrl_codes = BTreeSet::new();
    for sym in [XK_CONTROL_L, XK_CONTROL_R] {
        if let Some(r) = conn.keymap().lookup(sym) {
            ctrl_codes.insert(u32::from(r.keycode));
        }
    }
    let mut other_mod_codes = BTreeSet::new();
    for sym in [XK_SHIFT_L, XK_SHIFT_R, XK_ALT_L, XK_ALT_R] {
        if let Some(r) = conn.keymap().lookup(sym) {
            other_mod_codes.insert(u32::from(r.keycode));
        }
    }
    let mut period_codes = BTreeSet::new();
    if let Some(r) = conn.keymap().lookup(u32::from(b'.')) {
        period_codes.insert(u32::from(r.keycode));
    }

    let (select_dev, ignore_masters) = if (maj, min) >= (2, 1) {
        (XI_ALL_MASTER_DEVICES, false)
    } else {
        (XI_ALL_DEVICES, true)
    };
    let sreq = encode_xi_select_raw_events(xi_op, conn.screen().root, select_dev);
    conn.send_raw(&sreq, timeout, cancel).await?;
    conn.sync(timeout, cancel).await?;

    let mut translator = XiRawTranslator::new(
        &devices,
        ctrl_codes,
        other_mod_codes,
        period_codes,
        ignore_masters,
    );
    alive.store(true, Ordering::Release);
    Ok(tokio::spawn(async move {
        loop {
            match conn.read_event(&stop).await {
                Ok((hdr, extra)) => match parse_xi_raw_event(xi_op, &hdr, &extra) {
                    Ok(Some(raw)) => {
                        if let Some(hid) = translator.translate(&raw) {
                            contention.observe(hid);
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        alive.store(false, Ordering::Release);
                        contention.observe(HidEvent::InputTapLost { detail: err });
                        break;
                    }
                },
                Err(err) => {
                    alive.store(false, Ordering::Release);
                    if !stop.is_cancelled() {
                        contention.observe(HidEvent::InputTapLost { detail: err });
                    }
                    break;
                }
            }
        }
    }))
}

#[async_trait]
impl HostPlatformDriver for LinuxX11HostDriver {
    fn driver_kind(&self) -> HostDriver {
        HostDriver::X11
    }

    fn has_accessibility(&self) -> bool {
        self.atspi.is_some()
    }

    fn has_windows(&self) -> bool {
        true
    }

    fn has_global_input_tap(&self) -> bool {
        self.tap_alive.load(Ordering::Acquire)
    }

    async fn preflight(&self, _cancel: &CancellationToken) -> Result<HostProbeStatus, String> {
        Ok(self.status.clone())
    }

    async fn list_displays(&self, cancel: &CancellationToken) -> Result<Vec<HostDisplayInfo>, String> {
        let (scr, monitors, atom_names) = self.x11.query_randr_monitors(cancel).await?;
        let displays = if monitors.is_empty() {
            vec![HostDisplayInfo::from_x11_monitor(X11MonitorSpec {
                display_id: "x11-0".into(),
                name: Some("root".into()),
                primary: true,
                root_x: 0,
                root_y: 0,
                physical_width: u32::from(scr.width),
                physical_height: u32::from(scr.height),
                scale_factor: 1.0,
            })?]
        } else {
            randr_monitors_to_displays(&monitors, &atom_names, 1.0)?
        };
        *lock_or_recover(&self.displays_cache) = displays.clone();
        Ok(displays)
    }

    async fn frontmost_focus(&self, cancel: &CancellationToken) -> Result<FocusInfo, String> {
        // Also detect pointer moves from XWarpPointer or remote-desktop XTEST
        // sessions between synchronous agent actions.
        if let Ok(p) = self.x11.query_pointer(cancel).await {
            self.contention.observe(HidEvent::PointerMotion {
                x: f64::from(p.root_x),
                y: f64::from(p.root_y),
                user_data: None,
                is_synthetic_device: false,
            });
        }
        let snap = self.x11.focused_window(cancel).await?;
        let cache = lock_or_recover(&self.displays_cache);
        Ok(x11_snapshot_to_focus(snap, &cache))
    }

    async fn window_at_point(
        &self,
        point: LogicalPoint,
        cancel: &CancellationToken,
    ) -> Result<Option<FocusInfo>, String> {
        let snap = self.x11.window_at_point(point, cancel).await?;
        let cache = lock_or_recover(&self.displays_cache);
        Ok(snap.map(|s| x11_snapshot_to_focus(s, &cache)))
    }

    async fn current_pointer(&self, cancel: &CancellationToken) -> Option<LogicalPoint> {
        let p = self.x11.query_pointer(cancel).await.ok()?;
        Some(LogicalPoint {
            x: f64::from(p.root_x),
            y: f64::from(p.root_y),
        })
    }

    async fn capture(
        &self,
        target: &HostCaptureTarget,
        _scope: &HostScopePolicy,
        cancel: &CancellationToken,
    ) -> Result<HostCaptureFrame, String> {
        let req_rect = match target {
            HostCaptureTarget::Display(d) => (
                d.physical_origin_x,
                d.physical_origin_y,
                d.geometry.physical_width,
                d.geometry.physical_height,
            ),
            HostCaptureTarget::Window { bounds, .. } => (
                bounds.x.round() as i32,
                bounds.y.round() as i32,
                bounds.width.round().max(1.0) as u32,
                bounds.height.round().max(1.0) as u32,
            ),
        };
        let (image, (cx, cy, cw, ch)) = self.x11.capture_rect(req_rect, cancel).await?;
        let geometry = DisplayGeometry::from_logical(f64::from(cx), f64::from(cy), cw, ch, 1.0)?;
        Ok(HostCaptureFrame { image, geometry })
    }

    async fn pointer_move(
        &self,
        point: LogicalPoint,
        _held_buttons: &[MouseButton],
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.x11.pointer_move(point, cancel).await?;
        self.sync_pointer_anchor(point, cancel).await;
        Ok(())
    }

    async fn pointer_down(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        _click_count: u32,
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.x11.pointer_button(point, button, true, cancel).await?;
        self.sync_pointer_anchor(point, cancel).await;
        Ok(())
    }

    async fn pointer_up(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        _click_count: u32,
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.x11.pointer_button(point, button, false, cancel).await
    }

    async fn scroll(
        &self,
        point: LogicalPoint,
        delta_x: f64,
        delta_y: f64,
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.x11.scroll(point, delta_x, delta_y, cancel).await?;
        self.sync_pointer_anchor(point, cancel).await;
        Ok(())
    }

    fn validate_key(&self, key: &str) -> Result<(), String> {
        key_to_keysym(key).map(|_| ())
    }

    async fn key_down(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.x11.key_down(key, modifiers, cancel).await
    }

    async fn key_up(
        &self,
        key: &str,
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.x11.key_up(key, cancel).await
    }

    async fn insert_text(&self, text: &str, cancel: &CancellationToken) -> Result<(), String> {
        self.x11.insert_text(text, cancel).await
    }

    async fn release_transient_inputs(&self) {
        self.x11.release_transient_inputs().await;
    }

    async fn snapshot(
        &self,
        focus: &FocusInfo,
        scope: &HostScopePolicy,
        geometry: DisplayGeometry,
        opts: SnapshotOptions,
        cancel: &CancellationToken,
    ) -> Result<A11ySnapshot, String> {
        let atspi = self
            .atspi
            .as_ref()
            .ok_or_else(|| "host AT-SPI2 accessibility is unavailable".to_string())?;
        let filter = HostAtspiFilter::new(scope, focus);
        atspi
            .snapshot_filtered(
                geometry,
                TargetInfo {
                    app_id: focus.app_id.clone(),
                    untrusted: true,
                    ..TargetInfo::default()
                },
                opts,
                Some(&filter),
                cancel,
            )
            .await
    }

    async fn resolve_ref(
        &self,
        ref_id: &str,
        focus: &FocusInfo,
        scope: &HostScopePolicy,
        _geometry: DisplayGeometry,
        cancel: &CancellationToken,
    ) -> Result<ResolvedRef, String> {
        let atspi = self
            .atspi
            .as_ref()
            .ok_or_else(|| "host AT-SPI2 accessibility is unavailable".to_string())?;
        let root_geom = self.x11.geometry().await?;
        let windows = match self.x11.list_windows(cancel).await {
            Ok(w) => w,
            Err(e) if cancel.is_cancelled() => return Err(e),
            Err(_) => Vec::new(),
        };
        let filter = HostAtspiFilter::new(scope, focus);
        atspi
            .resolve_ref_filtered(ref_id, root_geom, Some(&windows), Some(&filter), cancel)
            .await
    }

    async fn inspect_sensitivity(
        &self,
        point: Option<LogicalPoint>,
        focus: &FocusInfo,
        scope: &HostScopePolicy,
        _geometry: DisplayGeometry,
        cancel: &CancellationToken,
    ) -> Result<TargetSensitivity, String> {
        let atspi = self
            .atspi
            .as_ref()
            .ok_or_else(|| "host AT-SPI2 accessibility is unavailable".to_string())?;
        let root_geom = self.x11.geometry().await?;
        let windows = if point.is_some() {
            match self.x11.list_windows(cancel).await {
                Ok(w) => Some(w),
                Err(e) if cancel.is_cancelled() => return Err(e),
                Err(_) => Some(Vec::new()),
            }
        } else {
            None
        };
        let filter = HostAtspiFilter::new(scope, focus);
        atspi
            .inspect_sensitivity_filtered(
                point,
                root_geom,
                windows.as_deref(),
                Some(&filter),
                cancel,
            )
            .await
    }

    async fn list_windows(&self, cancel: &CancellationToken) -> Result<Vec<WindowInfo>, String> {
        self.x11.list_windows(cancel).await
    }

    async fn focus_window(
        &self,
        window_id: &str,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let _ = self.x11.focus_window(window_id, cancel).await?;
        Ok(())
    }

    async fn close(&self) -> Result<(), String> {
        self.tap_stop.cancel();
        let handle = lock_or_recover(&self.tap_task).take();
        if let Some(h) = handle {
            let _ = tokio::time::timeout(Duration::from_secs(1), h).await;
        }
        self.x11.close().await;
        Ok(())
    }
}

fn wayland_layout_geometry(displays: &[HostDisplayInfo]) -> Option<DisplayGeometry> {
    if displays.len() == 1 {
        return Some(displays[0].geometry);
    }
    let first = displays.first()?.logical_rect();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (
        first.x,
        first.y,
        first.x + first.width,
        first.y + first.height,
    );
    for d in &displays[1..] {
        let r = d.logical_rect();
        min_x = min_x.min(r.x);
        min_y = min_y.min(r.y);
        max_x = max_x.max(r.x + r.width);
        max_y = max_y.max(r.y + r.height);
    }
    let w = (max_x - min_x).round().max(1.0) as u32;
    let h = (max_y - min_y).round().max(1.0) as u32;
    DisplayGeometry::from_logical(min_x, min_y, w, h, 1.0).ok()
}

fn wayland_windows_in_layout(windows: &[WindowInfo], layout: DisplayGeometry) -> Vec<WindowInfo> {
    let sx = layout.effective_scale_x();
    let sy = layout.effective_scale_y();
    windows
        .iter()
        .map(|w| {
            let mut out = w.clone();
            out.x = ((f64::from(w.x) - layout.origin_x) * sx)
                .round()
                .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            out.y = ((f64::from(w.y) - layout.origin_y) * sy)
                .round()
                .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            out.width = (f64::from(w.width) * sx)
                .round()
                .clamp(0.0, f64::from(u32::MAX)) as u32;
            out.height = (f64::from(w.height) * sy)
                .round()
                .clamp(0.0, f64::from(u32::MAX)) as u32;
            out
        })
        .collect()
}

struct LinuxWaylandHostDriver {
    wayland: WaylandDriver,
    swaysock: PathBuf,
    status: HostProbeStatus,
    atspi: Option<AtspiClient>,
    _runtime: RuntimeDir,
}

impl LinuxWaylandHostDriver {
    async fn open(
        computer: &ComputerConfig,
        host: &ComputerHostConfig,
        env: &BTreeMap<String, String>,
        status: HostProbeStatus,
        atspi: Option<AtspiClient>,
        runtime: RuntimeDir,
        io: (Duration, &CancellationToken),
    ) -> Result<Self, String> {
        let (timeout, cancel) = io;
        let (sock_path, parent_dir, sock_name) = resolve_wayland_target(host, env)
            .ok_or_else(|| "missing host WAYLAND_DISPLAY".to_string())??;
        let swaysock = resolve_swaysock(host, env).ok_or_else(|| {
            "missing SWAYSOCK IPC socket for Wayland active-window scoping".to_string()
        })?;
        let grim_bin = find_grim_bin(computer.grim_bin.as_deref())
            .ok_or_else(|| "grim executable not found".to_string())?;
        let wtype_bin = find_wtype_bin(computer.wtype_bin.as_deref())
            .ok_or_else(|| "wtype executable not found".to_string())?;

        let env_spec = SessionEnvSpec::from_runtime(
            &runtime,
            SessionDisplayEnv::Wayland {
                wayland_display: Some(sock_name.clone()),
                xdg_runtime_dir_override: Some(parent_dir),
                headless_wlroots: false,
                swaysock: Some(swaysock.clone()),
            },
            None,
        );
        let initial_geometry = DisplayGeometry::from_logical(
            0.0,
            0.0,
            computer.viewport_width,
            computer.viewport_height,
            1.0,
        )?;
        let connector: Arc<dyn X11Connector> =
            Arc::new(UnixSocketConnector::new(sock_path, timeout));
        let wayland = WaylandDriver::connect(
            WaylandDriverOptions {
                connector,
                display_label: format!("host://wayland/{sock_name}"),
                grim_bin,
                wtype_bin,
                env_spec,
                namespace: NamespaceMode::None,
                private_x11_dir: runtime.x11_dir().to_path_buf(),
                initial_geometry,
                explicit_logical: None,
                timeout,
            },
            cancel,
        )
        .await?;
        Ok(Self {
            wayland,
            swaysock,
            status,
            atspi,
            _runtime: runtime,
        })
    }
}

async fn sway_ipc_call(
    sock: &Path,
    msg_type: u32,
    payload: &[u8],
    cancel: &CancellationToken,
) -> Result<String, String> {
    let fut = async {
        let mut stream = tokio::net::UnixStream::connect(sock)
            .await
            .map_err(|e| format!("connect sway IPC: {e}"))?;
        let len = u32::try_from(payload.len()).map_err(|_| "sway IPC payload too large")?;
        let mut hdr = [0u8; 14];
        hdr[..6].copy_from_slice(SWAY_IPC_MAGIC);
        hdr[6..10].copy_from_slice(&len.to_ne_bytes());
        hdr[10..14].copy_from_slice(&msg_type.to_ne_bytes());
        stream
            .write_all(&hdr)
            .await
            .map_err(|e| format!("write sway IPC header: {e}"))?;
        if !payload.is_empty() {
            stream
                .write_all(payload)
                .await
                .map_err(|e| format!("write sway IPC payload: {e}"))?;
        }
        let mut rhdr = [0u8; 14];
        stream
            .read_exact(&mut rhdr)
            .await
            .map_err(|e| format!("read sway IPC header: {e}"))?;
        if &rhdr[..6] != SWAY_IPC_MAGIC {
            return Err("invalid sway IPC reply magic".into());
        }
        let rlen = u32::from_ne_bytes([rhdr[6], rhdr[7], rhdr[8], rhdr[9]]) as usize;
        if rlen > MAX_SWAY_IPC_BYTES {
            return Err(format!("sway IPC reply exceeds {MAX_SWAY_IPC_BYTES} bytes"));
        }
        let mut body = vec![0u8; rlen];
        stream
            .read_exact(&mut body)
            .await
            .map_err(|e| format!("read sway IPC body: {e}"))?;
        String::from_utf8(body).map_err(|e| format!("sway IPC reply not UTF-8: {e}"))
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err("sway IPC cancelled".into()),
        r = tokio::time::timeout(SWAY_IPC_TIMEOUT, fut) => {
            r.map_err(|_| "sway IPC timed out".to_string())?
        }
    }
}

#[async_trait]
impl HostPlatformDriver for LinuxWaylandHostDriver {
    fn driver_kind(&self) -> HostDriver {
        HostDriver::Wayland
    }

    fn has_accessibility(&self) -> bool {
        self.atspi.is_some()
    }

    fn has_windows(&self) -> bool {
        true
    }

    fn has_global_input_tap(&self) -> bool {
        false
    }

    async fn preflight(&self, _cancel: &CancellationToken) -> Result<HostProbeStatus, String> {
        Ok(self.status.clone())
    }

    async fn list_displays(&self, cancel: &CancellationToken) -> Result<Vec<HostDisplayInfo>, String> {
        let raw = sway_ipc_call(&self.swaysock, SWAY_IPC_GET_OUTPUTS, &[], cancel).await?;
        let displays = parse_sway_outputs(&raw)?;
        if let Some(layout) = wayland_layout_geometry(&displays) {
            self.wayland.set_layout_geometry(layout).await?;
        }
        Ok(displays)
    }

    async fn frontmost_focus(&self, cancel: &CancellationToken) -> Result<FocusInfo, String> {
        let raw = sway_ipc_call(&self.swaysock, SWAY_IPC_GET_TREE, &[], cancel).await?;
        let (focused, _) = parse_sway_tree(&raw)?;
        Ok(focused.unwrap_or_default())
    }

    async fn window_at_point(
        &self,
        point: LogicalPoint,
        cancel: &CancellationToken,
    ) -> Result<Option<FocusInfo>, String> {
        let raw = sway_ipc_call(&self.swaysock, SWAY_IPC_GET_TREE, &[], cancel).await?;
        sway_window_at_point(&raw, point)
    }

    async fn capture(
        &self,
        target: &HostCaptureTarget,
        _scope: &HostScopePolicy,
        cancel: &CancellationToken,
    ) -> Result<HostCaptureFrame, String> {
        let display = match target {
            HostCaptureTarget::Display(d) => d,
            HostCaptureTarget::Window { display, .. } => display,
        };
        let full = self
            .wayland
            .capture_output(&display.display_id, cancel)
            .await?;
        let base = display
            .geometry
            .with_physical(full.width(), full.height())?;
        match target {
            HostCaptureTarget::Display(_) => Ok(HostCaptureFrame {
                image: full,
                geometry: base,
            }),
            HostCaptureTarget::Window {
                bounds, display, ..
            } => {
                let (rect, geom) = clip_window_to_output(*bounds, display, base)?;
                let cropped = crop_rgba(&full, rect)?;
                Ok(HostCaptureFrame {
                    image: cropped,
                    geometry: geom,
                })
            }
        }
    }

    async fn pointer_move(
        &self,
        point: LogicalPoint,
        _held_buttons: &[MouseButton],
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.wayland.pointer_move(point, cancel).await
    }

    async fn pointer_down(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        _click_count: u32,
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.wayland.pointer_button(point, button, true, cancel).await
    }

    async fn pointer_up(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        _click_count: u32,
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.wayland
            .pointer_button(point, button, false, cancel)
            .await
    }

    async fn scroll(
        &self,
        point: LogicalPoint,
        delta_x: f64,
        delta_y: f64,
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.wayland.scroll(point, delta_x, delta_y, cancel).await
    }

    fn validate_key(&self, key: &str) -> Result<(), String> {
        if KeyModifier::parse(key).is_some() {
            return Ok(());
        }
        key_to_xkb_name(key).map(|_| ())
    }

    async fn key_down(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.wayland.key_down(key, modifiers, cancel).await
    }

    async fn key_up(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.wayland.key_up(key, modifiers, cancel).await
    }

    async fn insert_text(&self, text: &str, cancel: &CancellationToken) -> Result<(), String> {
        self.wayland.insert_text(text, cancel).await
    }

    async fn snapshot(
        &self,
        focus: &FocusInfo,
        scope: &HostScopePolicy,
        geometry: DisplayGeometry,
        opts: SnapshotOptions,
        cancel: &CancellationToken,
    ) -> Result<A11ySnapshot, String> {
        let atspi = self
            .atspi
            .as_ref()
            .ok_or_else(|| "host AT-SPI2 accessibility is unavailable".to_string())?;
        let filter = HostAtspiFilter::new(scope, focus);
        atspi
            .snapshot_filtered(
                geometry,
                TargetInfo {
                    app_id: focus.app_id.clone(),
                    untrusted: true,
                    ..TargetInfo::default()
                },
                opts,
                Some(&filter),
                cancel,
            )
            .await
    }

    async fn resolve_ref(
        &self,
        ref_id: &str,
        focus: &FocusInfo,
        scope: &HostScopePolicy,
        _geometry: DisplayGeometry,
        cancel: &CancellationToken,
    ) -> Result<ResolvedRef, String> {
        let atspi = self
            .atspi
            .as_ref()
            .ok_or_else(|| "host AT-SPI2 accessibility is unavailable".to_string())?;
        let layout_geom = self.wayland.geometry().await?;
        let windows = match self.list_windows(cancel).await {
            Ok(w) => wayland_windows_in_layout(&w, layout_geom),
            Err(e) if cancel.is_cancelled() => return Err(e),
            Err(_) => Vec::new(),
        };
        let filter = HostAtspiFilter::new(scope, focus);
        atspi
            .resolve_ref_filtered(ref_id, layout_geom, Some(&windows), Some(&filter), cancel)
            .await
    }

    async fn inspect_sensitivity(
        &self,
        point: Option<LogicalPoint>,
        focus: &FocusInfo,
        scope: &HostScopePolicy,
        _geometry: DisplayGeometry,
        cancel: &CancellationToken,
    ) -> Result<TargetSensitivity, String> {
        let atspi = self
            .atspi
            .as_ref()
            .ok_or_else(|| "host AT-SPI2 accessibility is unavailable".to_string())?;
        let layout_geom = self.wayland.geometry().await?;
        let windows = if point.is_some() {
            match self.list_windows(cancel).await {
                Ok(w) => Some(wayland_windows_in_layout(&w, layout_geom)),
                Err(e) if cancel.is_cancelled() => return Err(e),
                Err(_) => Some(Vec::new()),
            }
        } else {
            None
        };
        let filter = HostAtspiFilter::new(scope, focus);
        atspi
            .inspect_sensitivity_filtered(
                point,
                layout_geom,
                windows.as_deref(),
                Some(&filter),
                cancel,
            )
            .await
    }

    async fn list_windows(&self, cancel: &CancellationToken) -> Result<Vec<WindowInfo>, String> {
        let raw = sway_ipc_call(&self.swaysock, SWAY_IPC_GET_TREE, &[], cancel).await?;
        let (_, windows) = parse_sway_tree(&raw)?;
        Ok(windows)
    }

    async fn focus_window(
        &self,
        window_id: &str,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let con_id: u64 = window_id
            .trim()
            .parse()
            .map_err(|_| "invalid Wayland container window_id (expected integer)".to_string())?;
        let cmd = format!("[con_id={con_id}] focus");
        let reply =
            sway_ipc_call(&self.swaysock, SWAY_IPC_RUN_COMMAND, cmd.as_bytes(), cancel).await?;
        parse_sway_command_reply(&reply)
    }

    async fn close(&self) -> Result<(), String> {
        self.wayland.close().await;
        Ok(())
    }
}

//! Isolated Linux virtual `desktop` backend (`backend = "desktop"`).
//!
//! Supports managed ephemeral `Xvfb`/X11 sessions, managed headless Wayland
//! compositor sessions, and opt-in detach-only attach to pre-isolated
//! container/VM display endpoints (`x11+unix://`, `wayland+unix://`, and
//! DNS-pinned `x11://host:port`), plus optional private-bus AT-SPI2
//! accessibility and X11 window listing/focusing.
//!
//! Non-Linux targets compile cleanly and fail closed with
//! `E_BACKEND_UNAVAILABLE` via `unsupported.rs`, while pure protocol,
//! isolation, endpoint, keymap, and AT-SPI2 modules stay testable everywhere.

pub mod atspi;
mod atspi_filter;
pub mod container;
pub mod isolation;
pub mod keys;
pub mod wayland_proto;
pub mod x11_proto;

#[cfg(target_os = "linux")]
mod linux_wayland;
#[cfg(target_os = "linux")]
mod linux_x11;
#[cfg(any(not(target_os = "linux"), test))]
mod unsupported;

use crate::backend::{
    A11ySnapshot, AccessibilityBackend, BackendCapabilities, BackendKind, DisplayBackend,
    KeyModifier, MouseButton, RawCapture, ResolvedRef, SnapshotOptions, TargetInfo,
    TargetSensitivity, WindowBackend, WindowInfo,
};
use crate::config::ComputerConfig;
use crate::contract::{DesktopDriver, DesktopProbeStatus, SessionMode};
use crate::coords::{DisplayGeometry, LogicalPoint};
use crate::policy::PolicyHandle;
use async_trait::async_trait;
use atspi::AtspiClient;
use container::CheckedDesktopEndpoint;
use isolation::{find_executable, DisplayLock, NamespaceMode, RuntimeDir, SessionChildren};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use wayland_proto::WaylandDriver;
use x11_proto::X11Driver;

#[cfg(target_os = "linux")]
use crate::contract::ERR_BACKEND_UNAVAILABLE;
#[cfg(target_os = "linux")]
use crate::imaging::MAX_CAPTURE_PIXELS;
#[cfg(target_os = "linux")]
use crate::local_io::ChildProcessGroup;
#[cfg(target_os = "linux")]
use impromptu_core::tool::ChildStdio;
#[cfg(target_os = "linux")]
use isolation::{apply_isolated_env, SessionEnvSpec};

/// Options for opening a [`DesktopBackend`].
#[derive(Debug, Clone)]
pub struct DesktopOpenOptions {
    pub mode: SessionMode,
    pub driver: DesktopDriver,
    pub attached_endpoint: Option<CheckedDesktopEndpoint>,
    pub app_cmd: Vec<String>,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub device_scale_factor: f64,
    pub override_attached_viewport: bool,
    pub config: ComputerConfig,
    pub policy: PolicyHandle,
}

/// Active transport backing a [`DesktopBackend`].
pub enum DesktopTransport {
    X11(Box<X11Driver>),
    Wayland(Box<WaylandDriver>),
}

impl DesktopTransport {
    const fn supports_windows(&self) -> bool {
        matches!(self, Self::X11(_))
    }
}

/// Owned managed process groups, display lock, and ephemeral runtime dir.
///
/// Field drop order is significant: `children` (PGIDs) are killed before
/// `display_lock` releases any socket/lock and before `runtime` deletes the
/// temporary directory.
#[derive(Default)]
pub(crate) struct DesktopResources {
    pub(crate) children: SessionChildren,
    pub(crate) display_lock: Option<DisplayLock>,
    pub(crate) runtime: Option<RuntimeDir>,
    pub(crate) drain_tasks: Vec<JoinHandle<()>>,
}

impl DesktopResources {
    pub(crate) async fn shutdown(&mut self) {
        self.children.shutdown_all().await;
        for task in self.drain_tasks.drain(..) {
            task.abort();
        }
        if let Some(mut lock) = self.display_lock.take() {
            lock.release();
        }
        if let Some(mut rt) = self.runtime.take() {
            rt.cleanup();
        }
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone)]
pub(crate) struct SpawnContext {
    pub(crate) namespace: NamespaceMode,
    pub(crate) private_x11_dir: PathBuf,
    pub(crate) home_dir: PathBuf,
    pub(crate) env_spec: SessionEnvSpec,
}

pub(crate) struct DesktopMeta {
    pub(crate) runtime_dir: Option<PathBuf>,
    pub(crate) socket_path: Option<PathBuf>,
    pub(crate) xauthority_path: Option<PathBuf>,
    pub(crate) display_number: Option<u32>,
    pub(crate) namespace: NamespaceMode,
    #[cfg(target_os = "linux")]
    pub(crate) spawn_ctx: Option<SpawnContext>,
    pub(crate) policy: PolicyHandle,
}

/// Isolated Linux virtual `desktop` [`DisplayBackend`] implementation.
pub struct DesktopBackend {
    driver_kind: DesktopDriver,
    transport: DesktopTransport,
    atspi: Option<AtspiClient>,
    attached: bool,
    primary_pid: Option<u32>,
    meta: DesktopMeta,
    resources: AsyncMutex<DesktopResources>,
    closed: std::sync::atomic::AtomicBool,
}

impl DesktopBackend {
    pub(crate) fn new(
        driver_kind: DesktopDriver,
        transport: DesktopTransport,
        atspi: Option<AtspiClient>,
        attached: bool,
        primary_pid: Option<u32>,
        resources: DesktopResources,
        meta: DesktopMeta,
    ) -> Self {
        Self {
            driver_kind,
            transport,
            atspi,
            attached,
            primary_pid,
            meta,
            resources: AsyncMutex::new(resources),
            closed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Constructs a [`DesktopBackend`] directly from an already-connected
    /// transport (and optional AT-SPI2 client) for hermetic cross-OS tests.
    pub fn from_transport(
        driver_kind: DesktopDriver,
        transport: DesktopTransport,
        atspi: Option<AtspiClient>,
        attached: bool,
        policy: PolicyHandle,
    ) -> Self {
        Self::new(
            driver_kind,
            transport,
            atspi,
            attached,
            None,
            DesktopResources::default(),
            DesktopMeta {
                runtime_dir: None,
                socket_path: None,
                xauthority_path: None,
                display_number: None,
                namespace: NamespaceMode::None,
                #[cfg(target_os = "linux")]
                spawn_ctx: None,
                policy,
            },
        )
    }

    /// Opens a managed or attached `desktop` session on Linux; returns
    /// `E_BACKEND_UNAVAILABLE` on non-Linux hosts.
    pub async fn open(
        opts: DesktopOpenOptions,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        #[cfg(target_os = "linux")]
        {
            match opts.mode {
                SessionMode::Isolated => match opts.driver {
                    DesktopDriver::X11 => Box::pin(linux_x11::open_managed(opts, cancel)).await,
                    DesktopDriver::Wayland => {
                        Box::pin(linux_wayland::open_managed(opts, cancel)).await
                    }
                    DesktopDriver::Container => Err(
                        "driver=\"container\" requires mode=\"attach\" and container_endpoint"
                            .into(),
                    ),
                },
                SessionMode::Attach => {
                    if !opts.app_cmd.is_empty() {
                        return Err("app_cmd is not valid with desktop mode=\"attach\"".into());
                    }
                    let checked = opts.attached_endpoint.clone().ok_or_else(|| {
                        "desktop mode=\"attach\" requires a validated container_endpoint"
                            .to_string()
                    })?;
                    match &checked.endpoint {
                        container::ContainerEndpoint::X11Unix { .. }
                        | container::ContainerEndpoint::X11Tcp { .. } => {
                            Box::pin(linux_x11::open_attached(opts, checked, cancel)).await
                        }
                        container::ContainerEndpoint::WaylandUnix { socket_path } => {
                            let label = checked.endpoint.display_label();
                            Box::pin(linux_wayland::open_attached(
                                opts,
                                socket_path.clone(),
                                label,
                                cancel,
                            ))
                            .await
                        }
                    }
                }
                SessionMode::Persistent => Err(
                    "backend 'desktop' does not support mode=\"persistent\" (use isolated or attach)"
                        .into(),
                ),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = cancel;
            unsupported::open(&opts)
        }
    }

    pub fn driver_kind(&self) -> DesktopDriver {
        self.driver_kind
    }

    pub fn runtime_dir(&self) -> Option<&Path> {
        self.meta.runtime_dir.as_deref()
    }

    pub fn display_socket_path(&self) -> Option<&Path> {
        self.meta.socket_path.as_deref()
    }

    pub fn xauthority_path(&self) -> Option<&Path> {
        self.meta.xauthority_path.as_deref()
    }

    pub fn display_number(&self) -> Option<u32> {
        self.meta.display_number
    }

    pub fn namespace_mode(&self) -> &NamespaceMode {
        &self.meta.namespace
    }

    /// Returns all managed child PGID leader PIDs owned by this session
    /// (display server, optional AT-SPI2 daemons, optional WM, and apps).
    pub async fn managed_pids(&self) -> Vec<u32> {
        self.resources.lock().await.children.pids()
    }

    /// Spawns an allowlisted application inside this managed session's private
    /// namespace, display, and scrubbed environment, tracking its PGID for
    /// automatic teardown on close, idle TTL, or shutdown.
    pub async fn spawn_app(&self, argv: &[String]) -> Result<u32, String> {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err("desktop session is closed".into());
        }
        self.meta.policy.check_desktop_app(argv)?;
        #[cfg(target_os = "linux")]
        {
            let Some(ref ctx) = self.meta.spawn_ctx else {
                return Err("cannot spawn local apps inside an attached desktop session".into());
            };
            let (prog, rest) = argv
                .split_first()
                .ok_or_else(|| "app_cmd must not be empty".to_string())?;
            let bin = find_executable(Some(prog), &[], &[]).ok_or_else(|| {
                format!("{ERR_BACKEND_UNAVAILABLE}: desktop app executable '{prog}' not found")
            })?;
            let mut res = self.resources.lock().await;
            if self.closed.load(std::sync::atomic::Ordering::Acquire) {
                return Err("desktop session is closed".into());
            }
            let group = spawn_isolated_child(ctx, &bin, rest)?;
            Ok(res.children.push(group))
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err("cannot spawn local apps inside an attached or non-Linux desktop session".into())
        }
    }

    /// Runs a short-lived allowlisted command inside this managed session's
    /// private namespace and scrubbed environment with bounded output.
    pub async fn run_in_session(
        &self,
        argv: &[String],
        stdin: Option<&[u8]>,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<isolation::BoundedOutput, String> {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err("desktop session is closed".into());
        }
        self.meta.policy.check_desktop_app(argv)?;
        #[cfg(target_os = "linux")]
        {
            let Some(ref ctx) = self.meta.spawn_ctx else {
                return Err("cannot run commands inside an attached desktop session".into());
            };
            let (prog, rest) = argv
                .split_first()
                .ok_or_else(|| "command must not be empty".to_string())?;
            let bin = find_executable(Some(prog), &[], &[]).ok_or_else(|| {
                format!("{ERR_BACKEND_UNAVAILABLE}: desktop app executable '{prog}' not found")
            })?;
            let mut cmd = ctx
                .namespace
                .wrap_command(&ctx.private_x11_dir, &bin, rest);
            apply_isolated_env(&mut cmd, &ctx.env_spec);
            cmd.current_dir(&ctx.home_dir);
            isolation::run_bounded_command(cmd, stdin, 64 * 1024, 16 * 1024, timeout, cancel).await
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (stdin, timeout, cancel);
            Err("cannot run commands inside an attached or non-Linux desktop session".into())
        }
    }
}

#[async_trait]
impl DisplayBackend for DesktopBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Desktop
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            accessibility: self.atspi.is_some(),
            navigation: false,
            tabs: false,
            windows: self.transport.supports_windows(),
            attached: self.attached,
            managed_process: self.primary_pid.is_some(),
        }
    }

    fn managed_pid(&self) -> Option<u32> {
        self.primary_pid
    }

    async fn geometry(&self) -> Result<DisplayGeometry, String> {
        match &self.transport {
            DesktopTransport::X11(d) => d.geometry().await,
            DesktopTransport::Wayland(d) => d.geometry().await,
        }
    }

    async fn target_info(&self) -> Result<TargetInfo, String> {
        let cancel = CancellationToken::new();
        match &self.transport {
            DesktopTransport::X11(d) => d.target_info(&cancel).await,
            DesktopTransport::Wayland(d) => Ok(d.target_info()),
        }
    }

    async fn capture(&self, cancel: &CancellationToken) -> Result<RawCapture, String> {
        let (image, geometry, target) = match &self.transport {
            DesktopTransport::X11(d) => d.capture(cancel).await?,
            DesktopTransport::Wayland(d) => d.capture(cancel).await?,
        };
        Ok(RawCapture {
            image,
            geometry,
            target,
        })
    }

    async fn pointer_move(
        &self,
        point: LogicalPoint,
        _held_buttons: &[MouseButton],
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        match &self.transport {
            DesktopTransport::X11(d) => d.pointer_move(point, cancel).await,
            DesktopTransport::Wayland(d) => d.pointer_move(point, cancel).await,
        }
    }

    async fn pointer_down(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        _click_count: u32,
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        match &self.transport {
            DesktopTransport::X11(d) => d.pointer_button(point, button, true, cancel).await,
            DesktopTransport::Wayland(d) => d.pointer_button(point, button, true, cancel).await,
        }
    }

    async fn pointer_up(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        _click_count: u32,
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        match &self.transport {
            DesktopTransport::X11(d) => d.pointer_button(point, button, false, cancel).await,
            DesktopTransport::Wayland(d) => d.pointer_button(point, button, false, cancel).await,
        }
    }

    async fn scroll(
        &self,
        point: LogicalPoint,
        delta_x: f64,
        delta_y: f64,
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        match &self.transport {
            DesktopTransport::X11(d) => d.scroll(point, delta_x, delta_y, cancel).await,
            DesktopTransport::Wayland(d) => d.scroll(point, delta_x, delta_y, cancel).await,
        }
    }

    async fn key_down(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        match &self.transport {
            DesktopTransport::X11(d) => d.key_down(key, modifiers, cancel).await,
            DesktopTransport::Wayland(d) => d.key_down(key, modifiers, cancel).await,
        }
    }

    async fn key_up(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        match &self.transport {
            DesktopTransport::X11(d) => d.key_up(key, cancel).await,
            DesktopTransport::Wayland(d) => d.key_up(key, modifiers, cancel).await,
        }
    }

    async fn insert_text(&self, text: &str, cancel: &CancellationToken) -> Result<(), String> {
        match &self.transport {
            DesktopTransport::X11(d) => d.insert_text(text, cancel).await,
            DesktopTransport::Wayland(d) => d.insert_text(text, cancel).await,
        }
    }

    async fn wait_settle(&self, budget: Duration, cancel: &CancellationToken) -> Result<(), String> {
        match &self.transport {
            DesktopTransport::X11(d) => d.wait_settle(budget, cancel).await,
            DesktopTransport::Wayland(d) => d.wait_settle(budget, cancel).await,
        }
    }

    async fn release_transient_inputs(&self) {
        if let DesktopTransport::X11(d) = &self.transport {
            d.release_transient_inputs().await;
        }
    }

    fn accessibility(&self) -> Option<&dyn AccessibilityBackend> {
        self.atspi.is_some().then_some(self)
    }

    fn windows(&self) -> Option<&dyn WindowBackend> {
        self.transport.supports_windows().then_some(self)
    }

    async fn close(&self) -> Result<(), String> {
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            match &self.transport {
                DesktopTransport::X11(d) => d.close().await,
                DesktopTransport::Wayland(d) => d.close().await,
            }
        })
        .await;
        self.resources.lock().await.shutdown().await;
        Ok(())
    }
}

#[async_trait]
impl AccessibilityBackend for DesktopBackend {
    async fn snapshot(
        &self,
        opts: SnapshotOptions,
        cancel: &CancellationToken,
    ) -> Result<A11ySnapshot, String> {
        let atspi = self
            .atspi
            .as_ref()
            .ok_or_else(|| "AT-SPI2 accessibility is not active on this session".to_string())?;
        let geom = self.geometry().await?;
        let target = self.target_info().await?;
        atspi.snapshot(geom, target, opts, cancel).await
    }

    async fn resolve_ref(
        &self,
        ref_id: &str,
        cancel: &CancellationToken,
    ) -> Result<ResolvedRef, String> {
        let atspi = self
            .atspi
            .as_ref()
            .ok_or_else(|| "AT-SPI2 accessibility is not active on this session".to_string())?;
        let geom = self.geometry().await?;
        let windows = match &self.transport {
            DesktopTransport::X11(d) => match d.list_windows(cancel).await {
                Ok(w) => Some(w),
                Err(e) if cancel.is_cancelled() => return Err(e),
                Err(_) => Some(Vec::new()),
            },
            DesktopTransport::Wayland(_) => None,
        };
        atspi
            .resolve_ref(ref_id, geom, windows.as_deref(), cancel)
            .await
    }

    async fn inspect_sensitivity(
        &self,
        point: Option<LogicalPoint>,
        cancel: &CancellationToken,
    ) -> Result<TargetSensitivity, String> {
        let atspi = self
            .atspi
            .as_ref()
            .ok_or_else(|| "AT-SPI2 accessibility is not active on this session".to_string())?;
        let geom = self.geometry().await?;
        let windows = if point.is_some() {
            match &self.transport {
                DesktopTransport::X11(d) => match d.list_windows(cancel).await {
                    Ok(w) => Some(w),
                    Err(e) if cancel.is_cancelled() => return Err(e),
                    Err(_) => Some(Vec::new()),
                },
                DesktopTransport::Wayland(_) => None,
            }
        } else {
            None
        };
        atspi
            .inspect_sensitivity(point, geom, windows.as_deref(), cancel)
            .await
    }
}

#[async_trait]
impl WindowBackend for DesktopBackend {
    async fn list_windows(&self, cancel: &CancellationToken) -> Result<Vec<WindowInfo>, String> {
        match &self.transport {
            DesktopTransport::X11(d) => d.list_windows(cancel).await,
            DesktopTransport::Wayland(_) => {
                Err("window listing is not supported on the Wayland desktop driver".into())
            }
        }
    }

    async fn focus_window(
        &self,
        window_id: &str,
        cancel: &CancellationToken,
    ) -> Result<TargetInfo, String> {
        match &self.transport {
            DesktopTransport::X11(d) => d.focus_window(window_id, cancel).await,
            DesktopTransport::Wayland(_) => {
                Err("window focusing is not supported on the Wayland desktop driver".into())
            }
        }
    }
}

/// Discovers `Xvfb` from an explicit override, `PATH`, or `/usr/bin/Xvfb`.
pub fn find_xvfb_bin(explicit: Option<&str>) -> Option<PathBuf> {
    find_executable(explicit, &["Xvfb"], &["/usr/bin/Xvfb"])
}

/// Discovers a headless wlroots Wayland compositor (`sway` or `cage`, which
/// implement `zwlr_virtual_pointer_manager_v1` and `zwlr_screencopy_manager_v1`;
/// `weston` is excluded from default discovery because it lacks `zwlr_*`).
pub fn find_wayland_compositor_bin(explicit: Option<&str>) -> Option<PathBuf> {
    find_executable(
        explicit,
        &["sway", "cage"],
        &["/usr/bin/sway", "/usr/bin/cage"],
    )
}

/// Discovers `grim` for Wayland screenshot capture.
pub fn find_grim_bin(explicit: Option<&str>) -> Option<PathBuf> {
    find_executable(explicit, &["grim"], &["/usr/bin/grim"])
}

/// Discovers `wtype` for Wayland virtual keyboard input.
pub fn find_wtype_bin(explicit: Option<&str>) -> Option<PathBuf> {
    find_executable(explicit, &["wtype"], &["/usr/bin/wtype"])
}

/// Non-interactive readiness probe for the `desktop` backend (used by
/// `computer/setup_probe`). Never reads ambient `DISPLAY` or `WAYLAND_DISPLAY`.
pub async fn probe_desktop(cfg: &ComputerConfig) -> DesktopProbeStatus {
    #[cfg(target_os = "linux")]
    {
        let xvfb = find_xvfb_bin(cfg.xvfb_bin.as_deref());
        let compositor = find_wayland_compositor_bin(cfg.wayland_compositor_bin.as_deref());
        let grim = find_grim_bin(cfg.grim_bin.as_deref());
        let wtype = find_wtype_bin(cfg.wtype_bin.as_deref());
        let atspi_available = atspi::find_atspi_bins(cfg.busctl_bin.as_deref()).is_some();
        let ns = isolation::probe_namespace_mode(true).await;
        let netns_ok = ns.isolates_network();
        let ns_gate_ok = !cfg.desktop_network_namespace || netns_ok;

        let x11_available = xvfb.is_some() && ns_gate_ok;
        let wayland_supported = compositor.as_deref().is_some_and(|p| !is_weston_bin(p));
        let wayland_available =
            wayland_supported && grim.is_some() && wtype.is_some() && ns_gate_ok;
        let driver = match cfg.desktop_driver {
            DesktopDriver::X11 if x11_available => Some(DesktopDriver::X11),
            DesktopDriver::Wayland if wayland_available => Some(DesktopDriver::Wayland),
            _ if x11_available => Some(DesktopDriver::X11),
            _ if wayland_available => Some(DesktopDriver::Wayland),
            _ => None,
        };
        let available = x11_available || wayland_available;
        let remediation = if available {
            None
        } else if !ns_gate_ok && (xvfb.is_some() || wayland_supported) {
            Some(
                "Install bubblewrap (bwrap) or enable unprivileged user/mount/network namespaces \
                 for unshare (or set plugins.computer.desktop_network_namespace = false inside an \
                 already-isolated container/VM)."
                    .to_string(),
            )
        } else {
            Some(
                "Install Xvfb (for X11) or sway/cage + grim + wtype (for headless Wayland)."
                    .to_string(),
            )
        };
        let name_of = |p: Option<PathBuf>| {
            p.and_then(|pb| pb.file_name().map(|n| n.to_string_lossy().into_owned()))
        };
        DesktopProbeStatus {
            supported: true,
            available,
            driver,
            x11_available,
            wayland_available,
            xvfb: name_of(xvfb),
            wayland_compositor: name_of(compositor),
            grim: name_of(grim),
            wtype: name_of(wtype),
            atspi_available,
            network_namespace_available: netns_ok,
            namespace_backend: netns_ok.then(|| ns.label().to_string()),
            remediation,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cfg;
        unsupported::probe()
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn spawn_isolated_child(
    ctx: &SpawnContext,
    program: &Path,
    args: &[String],
) -> Result<ChildProcessGroup, String> {
    let mut cmd = ctx
        .namespace
        .wrap_command(&ctx.private_x11_dir, program, args);
    apply_isolated_env(&mut cmd, &ctx.env_spec);
    cmd.current_dir(&ctx.home_dir);
    ChildProcessGroup::spawn_with_stdio(
        cmd,
        true,
        Some(ChildStdio::Null),
        Some(ChildStdio::Null),
        Some(ChildStdio::Null),
    )
    .map_err(|e| format!("spawn desktop child '{}': {e}", program.display()))
}

#[cfg(target_os = "linux")]
pub(crate) struct UnixSocketConnector {
    path: PathBuf,
    timeout: Duration,
}

#[cfg(target_os = "linux")]
impl UnixSocketConnector {
    pub(crate) fn new(path: PathBuf, timeout: Duration) -> Self {
        Self { path, timeout }
    }
}

#[cfg(target_os = "linux")]
#[async_trait]
impl x11_proto::X11Connector for UnixSocketConnector {
    async fn connect(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Box<dyn x11_proto::AsyncByteStream>, String> {
        if !isolation::is_unix_socket(&self.path) {
            return Err(format!(
                "display socket '{}' is missing or not a Unix domain socket",
                self.path.display()
            ));
        }
        let res = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err("display socket connect cancelled".into()),
            r = tokio::time::timeout(self.timeout, tokio::net::UnixStream::connect(&self.path)) => r,
        };
        match res {
            Ok(Ok(stream)) => Ok(Box::new(stream)),
            Ok(Err(e)) => Err(format!(
                "connect display socket '{}': {e}",
                self.path.display()
            )),
            Err(_) => Err(format!(
                "connect display socket '{}' timed out",
                self.path.display()
            )),
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn validate_desktop_geometry(
    viewport_width: u32,
    viewport_height: u32,
    scale_factor: f64,
) -> Result<DisplayGeometry, String> {
    let geom = DisplayGeometry::from_logical(0.0, 0.0, viewport_width, viewport_height, scale_factor)?;
    let pixels = u64::from(geom.physical_width).saturating_mul(u64::from(geom.physical_height));
    if pixels > MAX_CAPTURE_PIXELS {
        return Err(format!(
            "desktop physical framebuffer {}x{} ({pixels} px) exceeds max {MAX_CAPTURE_PIXELS}",
            geom.physical_width, geom.physical_height
        ));
    }
    Ok(geom)
}

#[cfg(target_os = "linux")]
pub(super) fn is_weston_bin(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("weston"))
}

/// Enforces the fail-closed `desktop_network_namespace` gate against a probed
/// [`NamespaceMode`].
pub fn enforce_namespace_mode(
    mode: NamespaceMode,
    require_net: bool,
) -> Result<NamespaceMode, String> {
    if require_net && !mode.isolates_network() {
        return Err(format!(
            "{}: managed desktop requires private user/mount/network \
             namespace isolation (bwrap or unshare unavailable); set \
             plugins.computer.desktop_network_namespace = false only inside an already-isolated \
             container/VM",
            crate::contract::ERR_BACKEND_UNAVAILABLE
        ));
    }
    Ok(mode)
}

#[cfg(target_os = "linux")]
pub(super) async fn resolve_namespace_mode(require_net: bool) -> Result<NamespaceMode, String> {
    let mode = isolation::probe_namespace_mode(require_net).await;
    enforce_namespace_mode(mode, require_net)
}

#[cfg(target_os = "linux")]
pub(super) async fn drain_stderr_tail(
    stderr: Option<tokio::process::ChildStderr>,
    tail: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) {
    use tokio::io::{AsyncBufReadExt, BufReader};
    const MAX_LINES: usize = 20;
    let Some(stderr) = stderr else {
        return;
    };
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let clean = impromptu_core::redact::redact_secrets(&line);
        let mut guard = impromptu_core::lock_or_recover(&tail);
        if guard.len() >= MAX_LINES {
            guard.remove(0);
        }
        guard.push(crate::framing::truncate_utf8(&clean, 240));
    }
}

#[cfg(target_os = "linux")]
pub(super) async fn drain_stdout_sink<R: tokio::io::AsyncRead + Unpin>(mut reader: R) {
    let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computer_desktop_unsupported_stub_contract() {
        let opts = DesktopOpenOptions {
            mode: SessionMode::Isolated,
            driver: DesktopDriver::X11,
            attached_endpoint: None,
            app_cmd: Vec::new(),
            viewport_width: 640,
            viewport_height: 480,
            device_scale_factor: 1.0,
            override_attached_viewport: false,
            config: ComputerConfig::default(),
            policy: PolicyHandle::default(),
        };
        let err = match unsupported::open(&opts) {
            Ok(_) => panic!("unsupported stub must fail closed"),
            Err(e) => e,
        };
        assert!(err.contains(crate::contract::ERR_BACKEND_UNAVAILABLE), "{err}");
        let status = unsupported::probe();
        assert!(!status.supported && !status.available && status.driver.is_none());
        assert!(status.remediation.is_some());
    }
}

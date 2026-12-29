//! Linux-only managed ephemeral `Xvfb` lifecycle and X11 container/VM attach.

use super::atspi::try_start_private_atspi;
use super::container::{CheckedDesktopEndpoint, ContainerEndpoint};
use super::isolation::{
    allocate_display_lock, apply_isolated_env, find_executable, generate_xauth_cookie,
    is_unix_socket, pick_display_number, read_xauthority_file, shutdown_child_group,
    write_xauthority_0600, DisplayLock, NamespaceMode, RuntimeDir, SessionChildren,
    SessionDisplayEnv, SessionEnvSpec, HOST_X11_SOCKET_DIR,
};
use super::x11_proto::{AsyncByteStream, X11Connector, X11Driver, X11DriverOptions};
use super::{
    drain_stderr_tail, drain_stdout_sink, find_xvfb_bin, resolve_namespace_mode,
    spawn_isolated_child, validate_desktop_geometry, DesktopBackend, DesktopOpenOptions,
    DesktopResources, DesktopTransport, SpawnContext, UnixSocketConnector,
};
use crate::contract::{DesktopDriver, ERR_BACKEND_UNAVAILABLE};
use async_trait::async_trait;
use crate::local_io::ChildProcessGroup;
use impromptu_core::tool::ChildStdio;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const LAUNCH_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const MAX_SHARED_LAUNCH_RETRIES: usize = 4;
const HOST_LOCK_DIR: &str = "/tmp";

/// Connects solely to policy-verified, DNS-pinned `SocketAddr`s for remote
/// `x11://host:port` container/VM display attachment (never re-resolves DNS).
struct PinnedTcpConnector {
    addrs: Vec<SocketAddr>,
    timeout: Duration,
}

#[async_trait]
impl X11Connector for PinnedTcpConnector {
    async fn connect(&self, cancel: &CancellationToken) -> Result<Box<dyn AsyncByteStream>, String> {
        if self.addrs.is_empty() {
            return Err("no pinned socket addresses for x11:// endpoint".into());
        }
        let mut last_err = String::from("connection failed");
        for &addr in &self.addrs {
            if cancel.is_cancelled() {
                return Err("X11 TCP connect cancelled".into());
            }
            let res = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err("X11 TCP connect cancelled".into()),
                r = tokio::time::timeout(self.timeout, tokio::net::TcpStream::connect(addr)) => r,
            };
            match res {
                Ok(Ok(stream)) => {
                    let _ = stream.set_nodelay(true);
                    return Ok(Box::new(stream));
                }
                Ok(Err(e)) => last_err = format!("connect X11 endpoint {addr}: {e}"),
                Err(_) => last_err = format!("connect X11 endpoint {addr} timed out"),
            }
        }
        Err(last_err)
    }
}

struct LaunchedXvfb {
    display_num: u32,
    socket_path: PathBuf,
    xauth_path: PathBuf,
    cookie: super::isolation::XauthCookie,
    group: ChildProcessGroup,
    display_lock: Option<DisplayLock>,
    drain_tasks: Vec<JoinHandle<()>>,
}

/// Launches an isolated, ephemeral managed `Xvfb` session with a private `0700`
/// runtime dir, `0600` 128-bit `MIT-MAGIC-COOKIE-1` `Xauthority`, scrubbed env,
/// private user/mount/network namespace (when enabled/available), optional
/// private AT-SPI2 bus, optional WM, and optional initial GUI app.
pub(super) async fn open_managed(
    opts: DesktopOpenOptions,
    cancel: &CancellationToken,
) -> Result<DesktopBackend, String> {
    let xvfb_bin = find_xvfb_bin(opts.config.xvfb_bin.as_deref()).ok_or_else(|| {
        format!(
            "{ERR_BACKEND_UNAVAILABLE}: Xvfb binary not found (install xvfb or set \
             plugins.computer.xvfb_bin)"
        )
    })?;
    let geom = validate_desktop_geometry(
        opts.viewport_width,
        opts.viewport_height,
        opts.device_scale_factor,
    )?;
    if !opts.app_cmd.is_empty() {
        opts.policy.check_desktop_app(&opts.app_cmd)?;
    }
    let ns = resolve_namespace_mode(opts.config.desktop_network_namespace).await?;
    let mut runtime = RuntimeDir::create()?;

    let attempts = if ns.isolates_x11_dir() && ns.isolates_network() {
        1
    } else {
        MAX_SHARED_LAUNCH_RETRIES
    };
    let mut launched: Option<LaunchedXvfb> = None;
    let mut last_err = String::new();
    for attempt in 0..attempts {
        match launch_xvfb_once(
            &xvfb_bin,
            &ns,
            &runtime,
            geom.physical_width,
            geom.physical_height,
            cancel,
        )
        .await
        {
            Ok(ok) => {
                launched = Some(ok);
                break;
            }
            Err((err, retryable)) => {
                last_err = err;
                if !retryable || attempt + 1 >= attempts || cancel.is_cancelled() {
                    break;
                }
            }
        }
    }
    let Some(xvfb) = launched else {
        runtime.cleanup();
        return Err(last_err);
    };

    let display_num = xvfb.display_num;
    let socket_path = xvfb.socket_path;
    let xauth_path = xvfb.xauth_path;
    let mut children = SessionChildren::default();
    let primary_pid = children.push(xvfb.group);
    let mut resources = DesktopResources {
        children,
        display_lock: xvfb.display_lock,
        runtime: Some(runtime),
        drain_tasks: xvfb.drain_tasks,
    };

    let timeout = Duration::from_millis(opts.config.action_timeout_ms);
    let setup_res = async {
        let connector = Arc::new(UnixSocketConnector::new(socket_path.clone(), timeout));
        let driver = X11Driver::connect(
            X11DriverOptions {
                connector,
                auth: Some(xvfb.cookie),
                display_label: format!("x11://:{display_num}"),
                scale_factor: opts.device_scale_factor,
                explicit_logical: Some((opts.viewport_width, opts.viewport_height)),
                timeout,
            },
            cancel,
        )
        .await?;

        let (atspi_addr, atspi) = if opts.config.desktop_atspi {
            let rt = resources
                .runtime
                .as_ref()
                .ok_or_else(|| "desktop runtime dir missing".to_string())?;
            match try_start_private_atspi(
                rt,
                &ns,
                opts.config.busctl_bin.as_deref(),
                &mut resources.children,
                cancel,
            )
            .await
            {
                Some((addr, client)) => (Some(addr), Some(client)),
                None => (None, None),
            }
        } else {
            (None, None)
        };

        let (env_spec, private_x11_dir, home_dir) = {
            let rt = resources
                .runtime
                .as_ref()
                .ok_or_else(|| "desktop runtime dir missing".to_string())?;
            let spec = SessionEnvSpec::from_runtime(
                rt,
                SessionDisplayEnv::X11 {
                    display: format!(":{display_num}"),
                    xauthority: xauth_path.clone(),
                },
                atspi_addr,
            );
            (spec, rt.x11_dir().to_path_buf(), rt.home().to_path_buf())
        };
        let spawn_ctx = SpawnContext {
            namespace: ns.clone(),
            private_x11_dir,
            home_dir,
            env_spec,
        };

        if let Some(ref wm_raw) = opts.config.desktop_wm_bin {
            let wm_bin = find_executable(Some(wm_raw), &[], &[]).ok_or_else(|| {
                format!(
                    "{ERR_BACKEND_UNAVAILABLE}: configured desktop_wm_bin '{wm_raw}' not found"
                )
            })?;
            let wm_group = spawn_isolated_child(&spawn_ctx, &wm_bin, &[])?;
            resources.children.push(wm_group);
        }

        if let Some((prog, rest)) = opts.app_cmd.split_first() {
            opts.policy.check_desktop_app(&opts.app_cmd)?;
            let app_bin = find_executable(Some(prog), &[], &[]).ok_or_else(|| {
                format!("{ERR_BACKEND_UNAVAILABLE}: desktop app executable '{prog}' not found")
            })?;
            let app_group = spawn_isolated_child(&spawn_ctx, &app_bin, rest)?;
            resources.children.push(app_group);
        }

        Ok::<_, String>((driver, atspi, spawn_ctx))
    }
    .await;

    match setup_res {
        Ok((driver, atspi, spawn_ctx)) => {
            let runtime_path = resources.runtime.as_ref().map(|r| r.root().to_path_buf());
            Ok(DesktopBackend::new(
                DesktopDriver::X11,
                DesktopTransport::X11(Box::new(driver)),
                atspi,
                false,
                Some(primary_pid),
                resources,
                super::DesktopMeta {
                    runtime_dir: runtime_path,
                    socket_path: Some(socket_path),
                    xauthority_path: Some(xauth_path),
                    display_number: Some(display_num),
                    namespace: ns,
                    spawn_ctx: Some(spawn_ctx),
                    policy: opts.policy,
                },
            ))
        }
        Err(err) => {
            resources.shutdown().await;
            Err(err)
        }
    }
}

/// Attaches to a pre-isolated container/VM X11 endpoint (`x11+unix://` or
/// DNS-pinned `x11://host:port`). Detaches cleanly on close without killing
/// the external server or deleting its socket or `Xauthority`.
pub(super) async fn open_attached(
    opts: DesktopOpenOptions,
    checked: CheckedDesktopEndpoint,
    cancel: &CancellationToken,
) -> Result<DesktopBackend, String> {
    let timeout = Duration::from_millis(opts.config.action_timeout_ms);
    let hint = checked.endpoint.x11_display_hint();
    let auth = match checked.xauthority_path.as_deref() {
        Some(path) => {
            let cookie = read_xauthority_file(path, hint)?.ok_or_else(|| {
                format!(
                    "no matching MIT-MAGIC-COOKIE-1 entry in Xauthority '{}'",
                    path.display()
                )
            })?;
            Some(cookie)
        }
        None => None,
    };

    let (connector, socket_path): (Arc<dyn X11Connector>, Option<PathBuf>) =
        match &checked.endpoint {
            ContainerEndpoint::X11Unix { socket_path } => {
                if !is_unix_socket(socket_path) {
                    return Err(format!(
                        "X11 attach target '{}' is not an existing Unix domain socket",
                        socket_path.display()
                    ));
                }
                (
                    Arc::new(UnixSocketConnector::new(socket_path.clone(), timeout)),
                    Some(socket_path.clone()),
                )
            }
            ContainerEndpoint::X11Tcp { .. } => (
                Arc::new(PinnedTcpConnector {
                    addrs: checked.pinned_addrs.clone(),
                    timeout,
                }),
                None,
            ),
            ContainerEndpoint::WaylandUnix { .. } => {
                return Err("internal error: Wayland endpoint routed to X11 attach".into());
            }
        };

    let explicit_logical = opts
        .override_attached_viewport
        .then_some((opts.viewport_width, opts.viewport_height));
    let driver = X11Driver::connect(
        X11DriverOptions {
            connector,
            auth,
            display_label: checked.endpoint.display_label(),
            scale_factor: opts.device_scale_factor,
            explicit_logical,
            timeout,
        },
        cancel,
    )
    .await?;

    Ok(DesktopBackend::new(
        opts.driver,
        DesktopTransport::X11(Box::new(driver)),
        None,
        true,
        None,
        DesktopResources::default(),
        super::DesktopMeta {
            runtime_dir: None,
            socket_path,
            xauthority_path: checked.xauthority_path,
            display_number: hint,
            namespace: NamespaceMode::None,
            spawn_ctx: None,
            policy: opts.policy,
        },
    ))
}

async fn launch_xvfb_once(
    xvfb_bin: &Path,
    ns: &NamespaceMode,
    runtime: &RuntimeDir,
    phys_w: u32,
    phys_h: u32,
    cancel: &CancellationToken,
) -> Result<LaunchedXvfb, (String, bool)> {
    let (display_num, socket_path, mut display_lock) = if ns.isolates_x11_dir() {
        let num = pick_display_number().map_err(|e| (e, false))?;
        (num, runtime.x11_dir().join(format!("X{num}")), None)
    } else {
        let lock = allocate_display_lock(Path::new(HOST_LOCK_DIR), Path::new(HOST_X11_SOCKET_DIR))
            .map_err(|e| (e, false))?;
        let num = lock.display_num();
        let sock = lock.socket_path().to_path_buf();
        (num, sock, Some(lock))
    };

    let xauth_path = runtime.root().join("Xauthority");
    let _ = std::fs::remove_file(&xauth_path);
    let cookie = generate_xauth_cookie().map_err(|e| (e, false))?;
    write_xauthority_0600(&xauth_path, display_num, &cookie).map_err(|e| (e, false))?;

    let args = vec![
        format!(":{display_num}"),
        "-displayfd".to_string(),
        "1".to_string(),
        "-screen".to_string(),
        "0".to_string(),
        format!("{phys_w}x{phys_h}x24"),
        "-nolisten".to_string(),
        "tcp".to_string(),
        "-noreset".to_string(),
        "-auth".to_string(),
        xauth_path.to_string_lossy().into_owned(),
    ];
    let mut cmd = ns.wrap_command(runtime.x11_dir(), xvfb_bin, &args);
    let env_spec = SessionEnvSpec::from_runtime(
        runtime,
        SessionDisplayEnv::X11 {
            display: format!(":{display_num}"),
            xauthority: xauth_path.clone(),
        },
        None,
    );
    apply_isolated_env(&mut cmd, &env_spec);
    cmd.current_dir(runtime.home());

    let mut group = ChildProcessGroup::spawn_with_stdio(
        cmd,
        true,
        Some(ChildStdio::Null),
        Some(ChildStdio::Piped),
        Some(ChildStdio::Piped),
    )
    .map_err(|e| (format!("spawn Xvfb '{}': {e}", xvfb_bin.display()), false))?;

    let (_, stdout_opt, stderr_opt) = match group.take_tokio_pipes() {
        Ok(p) => p,
        Err(e) => {
            shutdown_child_group(group).await;
            return Err((format!("attach Xvfb pipes: {e}"), false));
        }
    };

    let (disp_tx, mut disp_rx) = oneshot::channel::<Result<u32, String>>();
    let stdout_task = tokio::spawn(async move {
        let Some(out) = stdout_opt else {
            let _ = disp_tx.send(Err("Xvfb stdout pipe missing".into()));
            return;
        };
        use tokio::io::AsyncReadExt;
        let mut reader = BufReader::new(out);
        let mut line = String::new();
        match (&mut reader).take(128).read_line(&mut line).await {
            Ok(0) => {
                let _ = disp_tx.send(Err("Xvfb closed displayfd before reporting ready".into()));
            }
            Ok(_) => {
                let parsed = line.trim().parse::<u32>().map_err(|_| {
                    format!("Xvfb reported invalid displayfd value '{}'", line.trim())
                });
                let _ = disp_tx.send(parsed);
            }
            Err(e) => {
                let _ = disp_tx.send(Err(format!("read Xvfb displayfd: {e}")));
            }
        }
        drain_stdout_sink(reader).await;
    });
    let stderr_tail = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let stderr_task = tokio::spawn(drain_stderr_tail(stderr_opt, Arc::clone(&stderr_tail)));

    let deadline = Instant::now() + LAUNCH_TIMEOUT;
    let mut reported_ready = false;
    let wait_res: Result<(), String> = loop {
        if cancel.is_cancelled() {
            break Err("Xvfb launch cancelled".into());
        }
        if !reported_ready {
            if let Ok(msg) = disp_rx.try_recv() {
                match msg {
                    Ok(n) if n == display_num => reported_ready = true,
                    Ok(n) => {
                        break Err(format!(
                            "Xvfb reported unexpected display :{n} (expected :{display_num})"
                        ));
                    }
                    Err(e) => break Err(e),
                }
            }
        }
        if reported_ready && is_unix_socket(&socket_path) {
            break Ok(());
        }
        match group.try_wait() {
            Ok(Some(status)) => {
                break Err(format!("Xvfb exited prematurely during launch ({status})"));
            }
            Ok(None) => {}
            Err(e) => break Err(format!("poll Xvfb child: {e}")),
        }
        if Instant::now() >= deadline {
            break Err(format!(
                "timed out after {} s waiting for Xvfb :{display_num}",
                LAUNCH_TIMEOUT.as_secs()
            ));
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break Err("Xvfb launch cancelled".into()),
            _ = tokio::time::sleep(POLL_INTERVAL) => {}
        }
    };

    match wait_res {
        Ok(()) => {
            if let Some(ref mut lock) = display_lock {
                lock.mark_socket_owned();
            }
            Ok(LaunchedXvfb {
                display_num,
                socket_path,
                xauth_path,
                cookie,
                group,
                display_lock,
                drain_tasks: vec![stdout_task, stderr_task],
            })
        }
        Err(reason) => {
            shutdown_child_group(group).await;
            let _ = tokio::time::timeout(Duration::from_millis(200), stderr_task).await;
            stdout_task.abort();
            if let Some(ref mut lock) = display_lock {
                lock.release();
            }
            let tail = impromptu_core::lock_or_recover(&stderr_tail).join(" | ");
            let retryable = !(ns.isolates_x11_dir() && ns.isolates_network())
                && (tail.contains("server already running")
                    || tail.contains("Cannot establish any listening sockets"));
            let full = if tail.is_empty() {
                reason
            } else {
                format!("{reason}; stderr: {tail}")
            };
            Err((full, retryable))
        }
    }
}

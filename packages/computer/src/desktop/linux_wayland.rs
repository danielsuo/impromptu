//! Linux-only managed headless wlroots Wayland compositor lifecycle (`sway`,
//! `cage`, or custom wlroots compositor) and `wayland+unix://` attach.

use super::atspi::try_start_private_atspi;
use super::isolation::{
    apply_isolated_env, find_executable, is_unix_socket, shutdown_child_group, write_file_0600_new,
    NamespaceMode, RuntimeDir, SessionChildren, SessionDisplayEnv, SessionEnvSpec,
};
use super::wayland_proto::{WaylandDriver, WaylandDriverOptions};
use super::{
    drain_stderr_tail, find_grim_bin, find_wayland_compositor_bin, find_wtype_bin,
    resolve_namespace_mode, spawn_isolated_child, validate_desktop_geometry, DesktopBackend,
    DesktopMeta, DesktopOpenOptions, DesktopResources, DesktopTransport, SpawnContext,
    UnixSocketConnector,
};
use crate::contract::{DesktopDriver, ERR_BACKEND_UNAVAILABLE};
use crate::local_io::ChildProcessGroup;
use impromptu_core::tool::ChildStdio;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const LAUNCH_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(20);

fn require_wayland_helpers(opts: &DesktopOpenOptions) -> Result<(PathBuf, PathBuf), String> {
    let grim = find_grim_bin(opts.config.grim_bin.as_deref()).ok_or_else(|| {
        format!(
            "{ERR_BACKEND_UNAVAILABLE}: grim binary not found for Wayland capture \
             (install grim or set plugins.computer.grim_bin)"
        )
    })?;
    let wtype = find_wtype_bin(opts.config.wtype_bin.as_deref()).ok_or_else(|| {
        format!(
            "{ERR_BACKEND_UNAVAILABLE}: wtype binary not found for Wayland keyboard input \
             (install wtype or set plugins.computer.wtype_bin)"
        )
    })?;
    Ok((grim, wtype))
}

struct CompositorPlan {
    args: Vec<String>,
    headless_wlroots: bool,
    swaysock: Option<PathBuf>,
    app_launched_by_compositor: bool,
}

fn build_compositor_plan(
    compositor_bin: &Path,
    runtime: &RuntimeDir,
    phys_w: u32,
    phys_h: u32,
    scale_factor: f64,
    resolved_app: Option<(&Path, &[String])>,
) -> Result<CompositorPlan, String> {
    let base = compositor_bin
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match base.as_str() {
        "sway" => {
            let conf_path = runtime.config_dir().join("sway.conf");
            let conf = format!(
                "xwayland disable\n\
                 default_border none\n\
                 output * mode {phys_w}x{phys_h} scale {scale_factor}\n"
            );
            write_file_0600_new(&conf_path, conf.as_bytes())?;
            Ok(CompositorPlan {
                args: vec!["-c".to_string(), conf_path.to_string_lossy().into_owned()],
                headless_wlroots: true,
                swaysock: Some(runtime.root().join("sway.sock")),
                app_launched_by_compositor: false,
            })
        }
        "cage" => {
            let mut args = vec!["--".to_string()];
            let launched = if let Some((app_bin, rest)) = resolved_app {
                args.push(app_bin.to_string_lossy().into_owned());
                args.extend_from_slice(rest);
                true
            } else {
                let sleep_bin =
                    find_executable(None, &["sleep"], &["/usr/bin/sleep", "/bin/sleep"])
                        .ok_or_else(|| {
                            format!(
                                "{ERR_BACKEND_UNAVAILABLE}: cage requires an app_cmd or 'sleep' binary"
                            )
                        })?;
                args.push(sleep_bin.to_string_lossy().into_owned());
                args.push("infinity".to_string());
                false
            };
            Ok(CompositorPlan {
                args,
                headless_wlroots: true,
                swaysock: None,
                app_launched_by_compositor: launched,
            })
        }
        "weston" => Err(weston_unsupported_err()),
        _ => Ok(CompositorPlan {
            args: Vec::new(),
            headless_wlroots: true,
            swaysock: None,
            app_launched_by_compositor: false,
        }),
    }
}

fn weston_unsupported_err() -> String {
    format!(
        "{ERR_BACKEND_UNAVAILABLE}: weston --backend=headless does not implement \
         zwlr_virtual_pointer_manager_v1 or zwlr_screencopy_manager_v1; use a wlroots \
         compositor such as sway or cage"
    )
}

/// Launches an isolated managed headless Wayland compositor under a private
/// `0700` `XDG_RUNTIME_DIR` and connects `WaylandDriver`.
pub(super) async fn open_managed(
    opts: DesktopOpenOptions,
    cancel: &CancellationToken,
) -> Result<DesktopBackend, String> {
    let compositor_bin =
        find_wayland_compositor_bin(opts.config.wayland_compositor_bin.as_deref()).ok_or_else(
            || {
                format!(
                    "{ERR_BACKEND_UNAVAILABLE}: no headless Wayland compositor found \
                     (install sway or cage, or set plugins.computer.wayland_compositor_bin)"
                )
            },
        )?;
    if super::is_weston_bin(&compositor_bin) {
        return Err(weston_unsupported_err());
    }
    let (grim_bin, wtype_bin) = require_wayland_helpers(&opts)?;
    let geom = validate_desktop_geometry(
        opts.viewport_width,
        opts.viewport_height,
        opts.device_scale_factor,
    )?;

    let resolved_app = if let Some((prog, rest)) = opts.app_cmd.split_first() {
        opts.policy.check_desktop_app(&opts.app_cmd)?;
        let bin = find_executable(Some(prog), &[], &[]).ok_or_else(|| {
            format!("{ERR_BACKEND_UNAVAILABLE}: desktop app executable '{prog}' not found")
        })?;
        Some((bin, rest.to_vec()))
    } else {
        None
    };

    let ns = resolve_namespace_mode(opts.config.desktop_network_namespace).await?;
    let runtime = RuntimeDir::create()?;
    let mut resources = DesktopResources {
        children: SessionChildren::default(),
        display_lock: None,
        runtime: Some(runtime),
        drain_tasks: Vec::new(),
    };

    let timeout = Duration::from_millis(opts.config.action_timeout_ms);
    let setup_res = async {
        // Start optional AT-SPI2 first so `cage -- <app>` inherits its private bus.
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

        let (plan, cmd, rt_root, private_x11_dir, home_dir) = {
            let rt = resources
                .runtime
                .as_ref()
                .ok_or_else(|| "desktop runtime dir missing".to_string())?;
            let plan = build_compositor_plan(
                &compositor_bin,
                rt,
                geom.physical_width,
                geom.physical_height,
                opts.device_scale_factor,
                resolved_app
                    .as_ref()
                    .map(|(b, r)| (b.as_path(), r.as_slice())),
            )?;
            let mut cmd = ns.wrap_command(rt.x11_dir(), &compositor_bin, &plan.args);
            let comp_env = SessionEnvSpec::from_runtime(
                rt,
                SessionDisplayEnv::Wayland {
                    wayland_display: None,
                    xdg_runtime_dir_override: None,
                    headless_wlroots: plan.headless_wlroots,
                    swaysock: plan.swaysock.clone(),
                },
                atspi_addr.clone(),
            );
            apply_isolated_env(&mut cmd, &comp_env);
            cmd.current_dir(rt.home());
            (
                plan,
                cmd,
                rt.root().to_path_buf(),
                rt.x11_dir().to_path_buf(),
                rt.home().to_path_buf(),
            )
        };

        let mut group = ChildProcessGroup::spawn_with_stdio(
            cmd,
            true,
            Some(ChildStdio::Null),
            Some(ChildStdio::Null),
            Some(ChildStdio::Piped),
        )
        .map_err(|e| {
            format!(
                "spawn Wayland compositor '{}': {e}",
                compositor_bin.display()
            )
        })?;
        let (_, _, stderr_opt) = match group.take_tokio_pipes() {
            Ok(p) => p,
            Err(e) => {
                shutdown_child_group(group).await;
                return Err(format!("attach Wayland compositor stderr: {e}"));
            }
        };
        let stderr_tail = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let stderr_task = tokio::spawn(drain_stderr_tail(stderr_opt, Arc::clone(&stderr_tail)));

        let sock_res = wait_for_wayland_socket(&rt_root, &mut group, cancel).await;
        let (sock_name, sock_path) = match sock_res {
            Ok(pair) => pair,
            Err(reason) => {
                shutdown_child_group(group).await;
                let _ = tokio::time::timeout(Duration::from_millis(200), stderr_task).await;
                let tail = impromptu_core::lock_or_recover(&stderr_tail).join(" | ");
                return Err(if tail.is_empty() {
                    reason
                } else {
                    format!("{reason}; stderr: {tail}")
                });
            }
        };
        let primary_pid = resources.children.push(group);
        resources.drain_tasks.push(stderr_task);

        let client_env = {
            let rt = resources
                .runtime
                .as_ref()
                .ok_or_else(|| "desktop runtime dir missing".to_string())?;
            SessionEnvSpec::from_runtime(
                rt,
                SessionDisplayEnv::Wayland {
                    wayland_display: Some(sock_name.clone()),
                    xdg_runtime_dir_override: None,
                    headless_wlroots: false,
                    swaysock: plan.swaysock,
                },
                atspi_addr,
            )
        };

        let driver = WaylandDriver::connect(
            WaylandDriverOptions {
                connector: Arc::new(UnixSocketConnector::new(sock_path.clone(), timeout)),
                display_label: format!("wayland://{sock_name}"),
                grim_bin,
                wtype_bin,
                env_spec: client_env.clone(),
                namespace: ns.clone(),
                private_x11_dir: private_x11_dir.clone(),
                initial_geometry: geom,
                explicit_logical: Some((opts.viewport_width, opts.viewport_height)),
                timeout,
            },
            cancel,
        )
        .await?;

        let spawn_ctx = SpawnContext {
            namespace: ns.clone(),
            private_x11_dir,
            home_dir,
            env_spec: client_env,
        };
        if !plan.app_launched_by_compositor {
            if let Some((app_bin, rest)) = resolved_app {
                let app_group = spawn_isolated_child(&spawn_ctx, &app_bin, &rest)?;
                resources.children.push(app_group);
            }
        }

        Ok::<_, String>((driver, atspi, primary_pid, sock_path, spawn_ctx))
    }
    .await;

    match setup_res {
        Ok((driver, atspi, primary_pid, sock_path, spawn_ctx)) => {
            let runtime_path = resources.runtime.as_ref().map(|r| r.root().to_path_buf());
            Ok(DesktopBackend::new(
                DesktopDriver::Wayland,
                DesktopTransport::Wayland(Box::new(driver)),
                atspi,
                false,
                Some(primary_pid),
                resources,
                DesktopMeta {
                    runtime_dir: runtime_path,
                    socket_path: Some(sock_path),
                    xauthority_path: None,
                    display_number: None,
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

/// Attaches to a pre-isolated container/VM `wayland+unix://` socket. Detaches
/// cleanly on close without killing the compositor or deleting its socket.
pub(super) async fn open_attached(
    opts: DesktopOpenOptions,
    socket_path: PathBuf,
    display_label: String,
    cancel: &CancellationToken,
) -> Result<DesktopBackend, String> {
    if !is_unix_socket(&socket_path) {
        return Err(format!(
            "Wayland attach target '{}' is not an existing Unix domain socket",
            socket_path.display()
        ));
    }
    let (grim_bin, wtype_bin) = require_wayland_helpers(&opts)?;
    let geom = validate_desktop_geometry(
        opts.viewport_width,
        opts.viewport_height,
        opts.device_scale_factor,
    )?;
    let sock_parent = socket_path
        .parent()
        .ok_or_else(|| "Wayland socket path has no parent directory".to_string())?
        .to_path_buf();
    let sock_name = socket_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Wayland socket file name must be valid UTF-8".to_string())?
        .to_string();

    let mut runtime = RuntimeDir::create()?;
    let env_spec = SessionEnvSpec::from_runtime(
        &runtime,
        SessionDisplayEnv::Wayland {
            wayland_display: Some(sock_name),
            xdg_runtime_dir_override: Some(sock_parent),
            headless_wlroots: false,
            swaysock: None,
        },
        None,
    );
    let timeout = Duration::from_millis(opts.config.action_timeout_ms);
    let explicit_logical = opts
        .override_attached_viewport
        .then_some((opts.viewport_width, opts.viewport_height));
    let driver = match WaylandDriver::connect(
        WaylandDriverOptions {
            connector: Arc::new(UnixSocketConnector::new(socket_path.clone(), timeout)),
            display_label,
            grim_bin,
            wtype_bin,
            env_spec,
            namespace: NamespaceMode::None,
            private_x11_dir: runtime.x11_dir().to_path_buf(),
            initial_geometry: geom,
            explicit_logical,
            timeout,
        },
        cancel,
    )
    .await
    {
        Ok(d) => d,
        Err(e) => {
            runtime.cleanup();
            return Err(e);
        }
    };

    let runtime_path = runtime.root().to_path_buf();
    Ok(DesktopBackend::new(
        opts.driver,
        DesktopTransport::Wayland(Box::new(driver)),
        None,
        true,
        None,
        DesktopResources {
            runtime: Some(runtime),
            ..DesktopResources::default()
        },
        DesktopMeta {
            runtime_dir: Some(runtime_path),
            socket_path: Some(socket_path),
            xauthority_path: None,
            display_number: None,
            namespace: NamespaceMode::None,
            spawn_ctx: None,
            policy: opts.policy,
        },
    ))
}

async fn wait_for_wayland_socket(
    runtime_root: &Path,
    group: &mut ChildProcessGroup,
    cancel: &CancellationToken,
) -> Result<(String, PathBuf), String> {
    let deadline = Instant::now() + LAUNCH_TIMEOUT;
    loop {
        if cancel.is_cancelled() {
            return Err("Wayland compositor launch cancelled".into());
        }
        if let Some(found) = discover_wayland_socket(runtime_root) {
            return Ok(found);
        }
        match group.try_wait() {
            Ok(Some(status)) => {
                return Err(format!(
                    "Wayland compositor exited prematurely during launch ({status})"
                ));
            }
            Ok(None) => {}
            Err(e) => return Err(format!("poll Wayland compositor: {e}")),
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out after {} s waiting for Wayland compositor socket",
                LAUNCH_TIMEOUT.as_secs()
            ));
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err("Wayland compositor launch cancelled".into()),
            _ = tokio::time::sleep(POLL_INTERVAL) => {}
        }
    }
}

fn discover_wayland_socket(runtime_root: &Path) -> Option<(String, PathBuf)> {
    let mut names: Vec<String> = std::fs::read_dir(runtime_root)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("wayland-") && !n.ends_with(".lock"))
        .collect();
    names.sort();
    for name in names {
        let path = runtime_root.join(&name);
        if is_unix_socket(&path) {
            return Some((name, path));
        }
    }
    None
}

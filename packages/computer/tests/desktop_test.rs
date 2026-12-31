//! Unconditional hermetic unit/protocol/policy tests and live `Xvfb` E2E tests
//! for the isolated Linux virtual `desktop` backend
//! (`packages/computer/src/desktop/`).
//!
//! Live `Xvfb` tests run automatically on Linux whenever `Xvfb` is installed
//! and skip cleanly when absent (set `IMP_REQUIRE_XVFB=1` to fail if absent).

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use image::{Rgba, RgbaImage};
use impromptu_computer::desktop::atspi::{
    build_atspi_snapshot, classify_atspi_role, is_cache_unactivated_error, is_dbus_peer_gone_error,
    is_dbus_unknown_object_error, parse_cache_items_json, parse_children_json, parse_extents_json,
    parse_string_property_json, validate_dbus_name, validate_dbus_path, AtspiCacheItem,
    AtspiClient, AtspiExtents, AtspiObjectRef, AtspiToolkitInfo, AtspiTransport, BusctlTransport,
    ATSPI_IFACE_COMPONENT, ROLE_APPLICATION, ROLE_BUTTON, ROLE_FILE_CHOOSER, ROLE_FILLER,
    ROLE_FRAME, ROLE_LABEL, ROLE_PANEL, ROLE_PASSWORD_TEXT, STATE_ACTIVE, STATE_DEFUNCT,
    STATE_ENABLED, STATE_FOCUSABLE, STATE_FOCUSED, STATE_SENSITIVE, STATE_SHOWING, STATE_VISIBLE,
};
use impromptu_computer::desktop::container::{
    parse_container_endpoint, AmbientHostDisplay, ContainerEndpoint,
};
use impromptu_computer::desktop::isolation::{
    allocate_display_lock, build_isolated_env, encode_xauthority_entry, generate_xauth_cookie,
    parse_xauthority, read_xauthority_file, try_reserve_display, write_xauthority_0600,
    NamespaceMode, RuntimeDir, SessionDisplayEnv, SessionEnvSpec, MAX_EPHEMERAL_DISPLAY,
    MAX_RUNTIME_DIR_LEN, MAX_XAUTH_BYTES, MIN_EPHEMERAL_DISPLAY,
};
use impromptu_computer::desktop::keys::{
    char_to_keysym, key_to_keysym, key_to_xkb_name, mouse_button_to_evdev, mouse_button_to_x11,
    scroll_delta_to_steps, X11Keymap, EVDEV_BTN_LEFT, EVDEV_BTN_MIDDLE, EVDEV_BTN_RIGHT,
    MAX_SCROLL_STEPS, XK_ALT_L, XK_BACKSPACE, XK_CONTROL_L, XK_F1, XK_META_L, XK_RETURN,
    XK_SHIFT_L, XK_SPACE, XK_SUPER_L,
};
use impromptu_computer::desktop::wayland_proto::{
    encode_wl_message, push_wl_string, read_wl_string, to_wl_fixed, WaylandPointerClient,
    WL_DISPLAY_ID, WL_IFACE_OUTPUT, WL_IFACE_VIRTUAL_POINTER_MGR,
};
use impromptu_computer::desktop::x11_proto::{
    decode_zpixmap, geometry_for_physical, parse_window_id, AsyncByteStream, X11Connection,
    X11Connector, X11Driver, X11DriverOptions, X11ScreenInfo, X11_EV_BUTTON_PRESS,
    X11_EV_BUTTON_RELEASE, X11_EV_KEY_PRESS, X11_EV_KEY_RELEASE, X11_EV_MOTION_NOTIFY,
};
use impromptu_computer::{
    computer_plugin_methods, count_computer_inline_frames, decode_png_base64, is_clipboard_chord,
    probe_setup, prune_computer_screenshots, ActArgs, ActKind, BackendFactory, BackendKind,
    BackendOpenRequest, CallContext, ComputerConfig, ComputerPolicyConfig, ControlAction,
    CoordSpace, DesktopBackend, DesktopDriver, DesktopTransport, DisplayBackend, DisplayGeometry,
    DnsResolver, KeyModifier, LogicalPoint, MouseButton, PolicyHandle, ScreenshotArgs,
    SessionAction, SessionArgs, SessionManager, SessionMode, SessionState, SnapshotArgs,
    SnapshotOptions, TargetInfo, TargetSensitivity, WindowInfo, ZoomArgs, COMPUTER_PLUGIN_TOML,
    ERR_BACKEND_UNAVAILABLE, METHOD_COMPUTER_SETUP_PROBE, PLUGIN_NAME, POLICY_BLOCKED_PREFIX,
    UNTRUSTED_TAG,
};
use impromptu_core::agent::{Message, Part, ToolCall, ToolResult};
use impromptu_core::plugin::{parse_plugin_manifest_str, PluginPolicyConfig};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

struct MapDns(BTreeMap<String, Vec<IpAddr>>);

#[async_trait]
impl DnsResolver for MapDns {
    async fn resolve(&self, host: &str, _port: u16) -> Result<Vec<IpAddr>, String> {
        self.0
            .get(host)
            .cloned()
            .ok_or_else(|| format!("NXDOMAIN: {host}"))
    }
}

/// Stages an executable script via a separate `/bin/sh` process, sets `mode`,
/// and atomically renames it into `path`.
///
/// Keeping the writable fd out of this multithreaded test process prevents a
/// sibling thread's concurrent `fork()`/`posix_spawn()` from duplicating an
/// `O_WRONLY | O_CLOEXEC` fd on the script inode before `execve()` and
/// triggering Linux `ETXTBSY` (errno 26), which `rename` alone cannot avoid.
#[cfg(unix)]
fn write_executable_script(path: &Path, body: &str, mode: u32) {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().expect("script file name").to_string_lossy();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{name}.tmp.{}.{seq}", std::process::id()));
    let mut child = Command::new("/bin/sh")
        .args(["-c", "umask 077 && exec cat > \"$1\"", "sh"])
        .arg(&tmp)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn /bin/sh to stage executable script");
    let write_res = child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(body.as_bytes());
    let out = child.wait_with_output().expect("wait for script staging");
    assert!(
        out.status.success(),
        "stage {} failed ({}): {}",
        tmp.display(),
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    write_res.expect("write staged executable script");
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

fn desktop_session_args(action: SessionAction) -> SessionArgs {
    SessionArgs {
        action,
        session_id: None,
        backend: Some(BackendKind::Desktop),
        mode: Some(SessionMode::Isolated),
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
        ..SessionArgs::default_for(action)
    }
}

fn blank_act(action: ActKind) -> ActArgs {
    ActArgs {
        settle_ms: Some(0),
        ..ActArgs::default_for(action)
    }
}

fn state_bits(bits: &[u32]) -> Vec<u32> {
    let mut words = vec![0u32, 0u32];
    for &b in bits {
        words[(b / 32) as usize] |= 1u32 << (b % 32);
    }
    words
}

fn pad4(n: usize) -> usize {
    n.div_ceil(4) * 4
}

fn decode_first_png(parts: &[Part]) -> RgbaImage {
    match parts.first().expect("expected inline screenshot part") {
        Part::InlineData { data_base64, .. } => decode_png_base64(data_base64).unwrap(),
        other => panic!("expected Part::InlineData, got {other:?}"),
    }
}

#[tokio::test]
async fn computer_desktop_setup_manifest_probe_and_config_validation() {
    let tmp = tempfile::tempdir().unwrap();
    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        tmp.path(),
        COMPUTER_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .expect("parse plugin.toml");
    let setup = spec.setup.as_ref().expect("[setup] must be declared");
    assert!(
        setup
            .docs_url
            .as_deref()
            .is_some_and(|u| u.starts_with("https://")),
        "setup.docs_url must be https://"
    );
    assert!(
        setup
            .last_verified
            .as_deref()
            .is_some_and(|d| d.len() == 10 && d.as_bytes()[4] == b'-' && d.as_bytes()[7] == b'-'),
        "setup.last_verified must be YYYY-MM-DD"
    );
    assert!(setup
        .update_instructions
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty() && s.len() <= 1024 && !s.contains('\0')));
    assert!(!setup.steps.is_empty());
    assert!(!setup.require_any_binary);
    let bin_names: Vec<&str> = setup
        .requires_binaries
        .iter()
        .map(|b| b.effective_binary())
        .collect();
    for expected in [
        "chromium",
        "google-chrome",
        "Xvfb",
        "bwrap",
        "sway",
        "cage",
        "grim",
        "wtype",
        "busctl",
    ] {
        assert!(bin_names.contains(&expected), "missing setup binary {expected}");
    }
    assert!(setup
        .requires_binaries
        .iter()
        .all(|b| b.optional && b.any_of.is_none()));
    assert!(computer_plugin_methods()
        .iter()
        .any(|m| m.method == METHOD_COMPUTER_SETUP_PROBE));

    // Probe with nonexistent overrides reports ready=false unless allow_attach=true.
    let missing = tmp.path().join("does-not-exist").to_string_lossy().into_owned();
    let cfg = ComputerConfig {
        browser_bin: Some(missing.clone()),
        xvfb_bin: Some(missing.clone()),
        wayland_compositor_bin: Some(missing.clone()),
        grim_bin: Some(missing.clone()),
        wtype_bin: Some(missing.clone()),
        busctl_bin: Some(missing),
        ..Default::default()
    };
    let p_off = probe_setup(&cfg, &ComputerPolicyConfig::default()).await;
    assert!(!p_off.ready);
    assert!(!p_off.browser.available);
    assert!(!p_off.desktop.available);
    assert!(!p_off.desktop.atspi_available);
    assert!(!p_off.host.enabled && !p_off.host.available);
    assert!(p_off.desktop.remediation.is_some());

    let p_att = probe_setup(
        &cfg,
        &ComputerPolicyConfig {
            allow_attach: true,
            ..Default::default()
        },
    )
    .await;
    assert!(p_att.ready && p_att.attach_enabled);

    // Config validation fails closed on malformed desktop/policy fields.
    assert!(ComputerConfig {
        xvfb_bin: Some("  ".into()),
        ..Default::default()
    }
    .validate()
    .is_err());
    assert!(ComputerConfig {
        desktop_wm_bin: Some("openbox\n".into()),
        ..Default::default()
    }
    .validate()
    .is_err());
    for bad_dir in ["", "/", "relative/dir", "/var/run/../tmp", "/var/./run", " /var/run"] {
        assert!(
            ComputerPolicyConfig {
                allow_attach_socket_dirs: vec![bad_dir.into()],
                ..Default::default()
            }
            .validate()
            .is_err(),
            "expected socket dir {bad_dir:?} to be rejected"
        );
    }
    for bad_app in [
        "",
        "*",
        "x*",
        ".",
        "..",
        "./app",
        "/usr/./bin/xlogo",
        "/usr/../bin/xlogo",
        "sh",
        "/bin/bash",
        "zsh",
    ] {
        assert!(
            ComputerPolicyConfig {
                allow_desktop_apps: vec![bad_app.into()],
                ..Default::default()
            }
            .validate()
            .is_err(),
            "expected desktop app {bad_app:?} to be rejected"
        );
    }
    assert!(ComputerPolicyConfig {
        allow_attach_socket_dirs: vec!["/var/run/imp-containers".into()],
        allow_desktop_apps: vec!["xlogo".into(), "/usr/bin/xsetroot".into()],
        ..Default::default()
    }
    .validate()
    .is_ok());

    // DefaultBackendFactory never returns the CU-2 placeholder error.
    let mgr = SessionManager::new(cfg, None, PolicyHandle::default());
    let err = mgr
        .handle_session(desktop_session_args(SessionAction::Open), &CallContext::default())
        .await
        .unwrap_err();
    assert!(!err.contains("not enabled in this build yet"), "{err}");
    assert!(err.contains(ERR_BACKEND_UNAVAILABLE), "{err}");
}

#[test]
fn computer_desktop_xauth_runtime_dir_env_and_display_lock() {
    let mut rt = RuntimeDir::create().unwrap();
    let root = rt.root().to_path_buf();
    assert!(root.is_dir());
    assert!(root.as_os_str().len() <= MAX_RUNTIME_DIR_LEN);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for dir in [
            rt.root(),
            rt.home(),
            rt.x11_dir(),
            rt.config_dir(),
            rt.cache_dir(),
            rt.data_dir(),
            rt.state_dir(),
            rt.tmp_dir(),
        ] {
            let mode = std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "dir {} must be 0700", dir.display());
        }
    }

    // Xauthority generation, Debug redaction, 0600 O_EXCL write, and parsing.
    let c1 = generate_xauth_cookie().unwrap();
    let c2 = generate_xauth_cookie().unwrap();
    assert_ne!(c1.data(), c2.data());
    assert_eq!(c1.data().len(), 16);
    let dbg = format!("{c1:?}");
    assert!(dbg.contains("[REDACTED]"));
    assert!(!dbg.contains(&hex::encode(c1.data())));

    let auth_path = rt.root().join("Xauthority");
    write_xauthority_0600(&auth_path, 12345, &c1).unwrap();
    // O_EXCL rejects overwriting an existing file.
    assert!(write_xauthority_0600(&auth_path, 12345, &c2).is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&auth_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let link = rt.root().join("Xauth-link");
        std::os::unix::fs::symlink(&auth_path, &link).unwrap();
        assert!(read_xauthority_file(&link, Some(12345)).is_err());
    }
    assert_eq!(read_xauthority_file(&auth_path, Some(12345)).unwrap(), Some(c1.clone()));
    assert_eq!(read_xauthority_file(&auth_path, Some(99999)).unwrap(), None);
    assert_eq!(read_xauthority_file(&auth_path, None).unwrap(), Some(c1.clone()));

    let mut combined = encode_xauthority_entry(None, &c2).unwrap().to_vec();
    combined.extend_from_slice(&encode_xauthority_entry(Some(42), &c1).unwrap());
    assert_eq!(parse_xauthority(&combined, Some(42)).unwrap(), Some(c1.clone()));
    assert_eq!(parse_xauthority(&combined, Some(77)).unwrap(), Some(c2));
    assert!(parse_xauthority(&combined[..combined.len() - 1], None).is_err());
    assert!(parse_xauthority(&vec![0u8; MAX_XAUTH_BYTES + 1], None).is_err());

    // Strict allowlisted/scrubbed child env.
    let mut parent = BTreeMap::new();
    for (k, v) in [
        ("PATH", "/usr/bin:/bin"),
        ("LANG", "C.UTF-8"),
        ("TZ", "UTC"),
        ("DISPLAY", ":0"),
        ("WAYLAND_DISPLAY", "wayland-0"),
        ("XAUTHORITY", "/var/empty/host/.Xauthority"),
        ("HOME", "/var/empty/host"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
        ("AT_SPI_BUS_ADDRESS", "unix:path=/run/user/1000/at-spi/bus"),
        ("SSH_AUTH_SOCK", "/run/user/1000/ssh.sock"),
        ("HTTP_PROXY", "http://127.0.0.1:8888"),
        ("LD_PRELOAD", "/evil.so"),
        ("OPENAI_API_KEY", "dummy-openai-secret"),
        ("GEMINI_API_KEY", "dummy-gemini-secret"),
        ("IMP_STORE_AUTH_TOKEN", "store-secret"),
        ("CUSTOM_UNLISTED_VAR", "leak"),
    ] {
        parent.insert(k.to_string(), v.to_string());
    }
    let x11_spec = SessionEnvSpec::from_runtime(
        &rt,
        SessionDisplayEnv::X11 {
            display: ":12345".into(),
            xauthority: auth_path.clone(),
        },
        None,
    );
    let env = build_isolated_env(&parent, &x11_spec);
    assert_eq!(env.get("DISPLAY").map(String::as_str), Some(":12345"));
    assert_eq!(
        env.get("XAUTHORITY").map(String::as_str),
        Some(auth_path.to_str().unwrap())
    );
    assert_eq!(
        env.get("HOME").map(String::as_str),
        Some(rt.home().to_str().unwrap())
    );
    assert_eq!(
        env.get("XDG_RUNTIME_DIR").map(String::as_str),
        Some(rt.root().to_str().unwrap())
    );
    assert_eq!(env.get("NO_AT_BRIDGE").map(String::as_str), Some("1"));
    assert_eq!(env.get("LANG").map(String::as_str), Some("C.UTF-8"));
    assert_eq!(env.get("TZ").map(String::as_str), Some("UTC"));
    for forbidden in [
        "WAYLAND_DISPLAY",
        "DBUS_SESSION_BUS_ADDRESS",
        "AT_SPI_BUS_ADDRESS",
        "SSH_AUTH_SOCK",
        "HTTP_PROXY",
        "LD_PRELOAD",
        "OPENAI_API_KEY",
        "GEMINI_API_KEY",
        "IMP_STORE_AUTH_TOKEN",
        "CUSTOM_UNLISTED_VAR",
    ] {
        assert!(!env.contains_key(forbidden), "leaked env var {forbidden}");
    }

    let wl_spec = SessionEnvSpec::from_runtime(
        &rt,
        SessionDisplayEnv::Wayland {
            wayland_display: None,
            xdg_runtime_dir_override: None,
            headless_wlroots: true,
            swaysock: Some(rt.root().join("sway.sock")),
        },
        Some("unix:path=/private/atspi.sock".into()),
    );
    let wl_env = build_isolated_env(&parent, &wl_spec);
    assert!(!wl_env.contains_key("DISPLAY"));
    assert!(!wl_env.contains_key("WAYLAND_DISPLAY"));
    assert!(!wl_env.contains_key("XAUTHORITY"));
    assert!(!wl_env.contains_key("NO_AT_BRIDGE"));
    assert_eq!(wl_env.get("WLR_BACKENDS").map(String::as_str), Some("headless"));
    assert_eq!(
        wl_env.get("AT_SPI_BUS_ADDRESS").map(String::as_str),
        Some("unix:path=/private/atspi.sock")
    );

    // NamespaceMode::wrap_command carries --unshare-net, --unshare-pid, and private bind mount.
    let bw = NamespaceMode::Bwrap {
        bin: PathBuf::from("/usr/bin/bwrap"),
        isolate_net: true,
        isolate_pid: true,
    };
    let cmd = bw.wrap_command(
        rt.x11_dir(),
        Path::new("/usr/bin/Xvfb"),
        &[":12345".into(), "-auth".into(), auth_path.to_string_lossy().into_owned()],
    );
    let argv: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(argv.iter().any(|a| a == "--unshare-net"));
    assert!(argv.iter().any(|a| a == "--unshare-pid"));
    assert!(argv.iter().any(|a| a == "--proc"));
    assert!(argv.iter().any(|a| a == "--die-with-parent"));
    assert!(!argv.iter().any(|a| a == "-ac"));
    assert!(!argv.iter().any(|a| a.contains(&hex::encode(c1.data()))));

    // Fail-closed namespace gate when desktop_network_namespace = true.
    assert!(impromptu_computer::desktop::enforce_namespace_mode(NamespaceMode::None, true)
        .unwrap_err()
        .contains(ERR_BACKEND_UNAVAILABLE));
    let bw_no_net = NamespaceMode::Bwrap {
        bin: PathBuf::from("/usr/bin/bwrap"),
        isolate_net: false,
        isolate_pid: false,
    };
    assert!(
        impromptu_computer::desktop::enforce_namespace_mode(bw_no_net, true)
            .unwrap_err()
            .contains(ERR_BACKEND_UNAVAILABLE)
    );
    assert_eq!(
        impromptu_computer::desktop::enforce_namespace_mode(NamespaceMode::None, false).unwrap(),
        NamespaceMode::None
    );
    assert_eq!(
        impromptu_computer::desktop::enforce_namespace_mode(bw.clone(), true).unwrap(),
        bw
    );

    // DisplayLock: rejects low displays, skips existing locks/sockets, preserves foreign locks.
    let lock_dir = tempfile::tempdir().unwrap();
    let sock_dir = tempfile::tempdir().unwrap();
    assert!(try_reserve_display(lock_dir.path(), sock_dir.path(), 0, "1\n").is_err());
    assert!(try_reserve_display(lock_dir.path(), sock_dir.path(), 99, "1\n").is_err());
    let l1 = try_reserve_display(lock_dir.path(), sock_dir.path(), 20_001, "   owner-1\n")
        .unwrap()
        .expect("reserve 20001");
    assert!(
        try_reserve_display(lock_dir.path(), sock_dir.path(), 20_001, "   owner-2\n")
            .unwrap()
            .is_none()
    );
    // Simulate a foreign lock takeover: release must NOT delete it.
    let l1_path = l1.lock_path().to_path_buf();
    std::fs::write(&l1_path, "   foreign\n").unwrap();
    drop(l1);
    assert!(l1_path.exists(), "must not unlink foreign lock file");

    // Existing socket without lock is skipped.
    std::fs::write(sock_dir.path().join("X20002"), b"").unwrap();
    assert!(
        try_reserve_display(lock_dir.path(), sock_dir.path(), 20_002, "   owner-1\n")
            .unwrap()
            .is_none()
    );

    let auto_lock = allocate_display_lock(lock_dir.path(), sock_dir.path()).unwrap();
    assert!((MIN_EPHEMERAL_DISPLAY..=MAX_EPHEMERAL_DISPLAY).contains(&auto_lock.display_num()));
    let auto_path = auto_lock.lock_path().to_path_buf();
    assert!(auto_path.exists());
    drop(auto_lock);
    assert!(!auto_path.exists());

    rt.cleanup();
    assert!(!root.exists());
}

#[test]
fn computer_desktop_keys_keymap_and_zpixmap() {
    assert_eq!(mouse_button_to_x11(MouseButton::Left), 1);
    assert_eq!(mouse_button_to_x11(MouseButton::Middle), 2);
    assert_eq!(mouse_button_to_x11(MouseButton::Right), 3);
    assert_eq!(mouse_button_to_evdev(MouseButton::Left), EVDEV_BTN_LEFT);
    assert_eq!(mouse_button_to_evdev(MouseButton::Right), EVDEV_BTN_RIGHT);
    assert_eq!(mouse_button_to_evdev(MouseButton::Middle), EVDEV_BTN_MIDDLE);

    assert_eq!(scroll_delta_to_steps(0.0).unwrap(), 0);
    assert_eq!(scroll_delta_to_steps(5.0).unwrap(), 1);
    assert_eq!(scroll_delta_to_steps(-5.0).unwrap(), -1);
    assert_eq!(scroll_delta_to_steps(360.0).unwrap(), 3);
    assert_eq!(scroll_delta_to_steps(20_000.0).unwrap(), MAX_SCROLL_STEPS);
    assert_eq!(scroll_delta_to_steps(-20_000.0).unwrap(), -MAX_SCROLL_STEPS);
    assert!(scroll_delta_to_steps(f64::NAN).is_err());

    assert_eq!(key_to_keysym("Enter").unwrap(), XK_RETURN);
    assert_eq!(key_to_keysym(" ").unwrap(), XK_SPACE);
    assert_eq!(key_to_keysym("F12").unwrap(), XK_F1 + 11);
    assert_eq!(key_to_keysym("Meta").unwrap(), XK_SUPER_L);
    assert_eq!(char_to_keysym('é').unwrap(), 0x00e9);
    assert_eq!(char_to_keysym('λ').unwrap(), 0x0100_03bb);
    assert!(char_to_keysym('\0').is_err());
    assert!(char_to_keysym('\x07').is_err());
    assert_eq!(key_to_xkb_name("-").unwrap(), "minus");
    assert_eq!(key_to_xkb_name("λ").unwrap(), "U03BB");
    assert!(!key_to_xkb_name("-").unwrap().starts_with('-'));

    // Keymap: 8..=13, stride 2: [a,0], [Shift_L,0], [Meta_L,0], [1,!], [0,0], [0,0].
    let syms = vec![
        u32::from(b'a'),
        0,
        XK_SHIFT_L,
        0,
        XK_META_L,
        0,
        u32::from(b'1'),
        u32::from(b'!'),
        0,
        0,
        0,
        0,
    ];
    let mut km = X11Keymap::new(8, 13, 2, syms).unwrap();
    assert_eq!(km.shift_keycode(), Some(9));
    let low_a = km.lookup(u32::from(b'a')).unwrap();
    assert_eq!((low_a.keycode, low_a.needs_shift), (8, false));
    let up_a = km.lookup(u32::from(b'A')).unwrap();
    assert_eq!((up_a.keycode, up_a.needs_shift), (8, true));
    let bang = km.lookup(u32::from(b'!')).unwrap();
    assert_eq!((bang.keycode, bang.needs_shift), (11, true));
    // Super_L falls back to Meta_L.
    assert_eq!(km.lookup(XK_SUPER_L).unwrap().keycode, 10);
    // Scratch ring allocates 13, reuses 13, allocates 12, then wraps to 13.
    assert_eq!(km.allocate_scratch(0x0100_03bb), Some((13, true)));
    assert_eq!(km.allocate_scratch(0x0100_03bb), Some((13, false)));
    assert_eq!(km.allocate_scratch(0x0100_03c0), Some((12, true)));
    assert_eq!(km.allocate_scratch(0x0100_03a9), Some((13, true)));
    assert_eq!(km.dirty_scratch_keycodes().len(), 2);

    // ZPixmap decoding: 32-bpp LE BGRX, 32-bpp BE XRGB, 24-bpp padded, 16-bpp RGB565.
    let base = X11ScreenInfo {
        root: 1,
        width: 2,
        height: 1,
        root_depth: 24,
        bits_per_pixel: 32,
        scanline_pad: 32,
        msb_first: false,
        red_mask: 0x00ff_0000,
        green_mask: 0x0000_ff00,
        blue_mask: 0x0000_00ff,
        min_keycode: 8,
        max_keycode: 255,
    };
    let img_le = decode_zpixmap(&[0x33, 0x22, 0x11, 0, 0x66, 0x55, 0x44, 0], 2, 1, &base).unwrap();
    assert_eq!(*img_le.get_pixel(0, 0), Rgba([0x11, 0x22, 0x33, 255]));
    assert_eq!(*img_le.get_pixel(1, 0), Rgba([0x44, 0x55, 0x66, 255]));

    let be = X11ScreenInfo {
        msb_first: true,
        ..base
    };
    let img_be = decode_zpixmap(&[0, 0xaa, 0xbb, 0xcc], 1, 1, &be).unwrap();
    assert_eq!(*img_be.get_pixel(0, 0), Rgba([0xaa, 0xbb, 0xcc, 255]));

    let bpp24 = X11ScreenInfo {
        bits_per_pixel: 24,
        ..base
    };
    // 1x2 at 24bpp with 32-bit scanline pad -> 4 bytes per row.
    let img_24 = decode_zpixmap(&[3, 2, 1, 0xff, 6, 5, 4, 0xff], 1, 2, &bpp24).unwrap();
    assert_eq!(*img_24.get_pixel(0, 0), Rgba([1, 2, 3, 255]));
    assert_eq!(*img_24.get_pixel(0, 1), Rgba([4, 5, 6, 255]));

    let rgb565 = X11ScreenInfo {
        root_depth: 16,
        bits_per_pixel: 16,
        red_mask: 0xf800,
        green_mask: 0x07e0,
        blue_mask: 0x001f,
        ..base
    };
    let img_16 = decode_zpixmap(&[0x00, 0xf8, 0, 0], 1, 1, &rgb565).unwrap();
    assert_eq!(*img_16.get_pixel(0, 0), Rgba([255, 0, 0, 255]));

    assert!(decode_zpixmap(&[0, 0, 0], 1, 1, &base).is_err());
    assert!(decode_zpixmap(&[], 8192, 8192, &base).is_err());
    assert_eq!(parse_window_id("0x200001").unwrap(), 0x200001);
    assert_eq!(parse_window_id("42").unwrap(), 42);
    assert!(parse_window_id("0").is_err());
    assert!(parse_window_id("1").is_err());
}

#[tokio::test]
async fn computer_desktop_endpoint_policy_clipboard_and_app_gates() {
    assert_eq!(
        parse_container_endpoint("x11+unix:///run/box/X99").unwrap(),
        ContainerEndpoint::X11Unix {
            socket_path: PathBuf::from("/run/box/X99")
        }
    );
    assert_eq!(
        parse_container_endpoint("wayland+unix:///run/box/wayland-0").unwrap(),
        ContainerEndpoint::WaylandUnix {
            socket_path: PathBuf::from("/run/box/wayland-0")
        }
    );
    assert_eq!(
        parse_container_endpoint("x11://[::1]:6099").unwrap(),
        ContainerEndpoint::X11Tcp {
            host: "::1".into(),
            port: 6099
        }
    );
    for bad in [
        "",
        ":0",
        "unix:0",
        "wayland-0",
        "x11+unix://rel/X1",
        "x11+unix:///run/../X1",
        "x11+unix:///run/./X1",
        "x11+unix:///run/X1?a=1",
        "x11+unix:///",
        "x11://127.0.0.1",
        "x11://127.0.0.1:0",
        "x11://user:pass@127.0.0.1:6099",
        "x11://127.0.0.1:6099/extra",
        "x11://127.0.0.1:6099?token=x",
        "http://127.0.0.1:6099",
    ] {
        assert!(
            parse_container_endpoint(bad).is_err(),
            "expected {bad:?} to be rejected"
        );
    }

    let allowed_dir = tempfile::tempdir().unwrap();
    let outside_dir = tempfile::tempdir().unwrap();
    let host_home = allowed_dir.path().join("home");
    std::fs::create_dir(&host_home).unwrap();
    let host_default_xa = host_home.join(".Xauthority");
    std::fs::write(&host_default_xa, b"").unwrap();
    let host_env_xa = allowed_dir.path().join("host.xauth");
    std::fs::write(&host_env_xa, b"").unwrap();
    let ok_xa = allowed_dir.path().join("box.xauth");
    let cookie = generate_xauth_cookie().unwrap();
    write_xauthority_0600(&ok_xa, 99, &cookie).unwrap();
    let host_x11_sock = allowed_dir.path().join("host-X0");
    let host_wl_sock = allowed_dir.path().join("wayland-host");
    let ok_sock = allowed_dir.path().join("X99");
    let ok_ep = format!("x11+unix://{}", ok_sock.display());

    let ambient = AmbientHostDisplay {
        display: Some(host_x11_sock.to_string_lossy().into_owned()),
        wayland_display: Some("wayland-host".into()),
        xdg_runtime_dir: Some(allowed_dir.path().to_path_buf()),
        xauthority: Some(host_env_xa.clone()),
        home: Some(host_home.clone()),
    };

    // Denied by default (allow_attach = false).
    let mut dns_map = BTreeMap::new();
    dns_map.insert("vm.example.com".into(), vec!["10.0.0.5".parse().unwrap()]);
    dns_map.insert(
        "rebind.example.com".into(),
        vec!["169.254.169.254".parse().unwrap()],
    );
    dns_map.insert("localhost".into(), vec!["1.2.3.4".parse().unwrap()]);
    dns_map.insert("unspec.example.com".into(), vec!["0.0.0.0".parse().unwrap()]);
    let policy = PolicyHandle::default().with_dns(Arc::new(MapDns(dns_map)));
    assert!(policy
        .check_desktop_attach_endpoint_with_ambient(&ok_ep, None, &ambient)
        .await
        .is_err());

    // allow_attach = true, empty allow_attach_socket_dirs -> still denied.
    policy.update(
        true,
        ComputerPolicyConfig {
            allow_attach: true,
            ..Default::default()
        },
    );
    assert!(policy
        .check_desktop_attach_endpoint_with_ambient(&ok_ep, None, &ambient)
        .await
        .is_err());

    // Confined dir + allowed hosts.
    policy.update(
        true,
        ComputerPolicyConfig {
            allow_attach: true,
            allow_attach_socket_dirs: vec![allowed_dir.path().to_string_lossy().into_owned()],
            allow_attach_hosts: vec![
                "127.0.0.1".into(),
                "localhost".into(),
                "0.0.0.0".into(),
                "::".into(),
                "vm.example.com".into(),
                "rebind.example.com".into(),
                "unspec.example.com".into(),
            ],
            ..Default::default()
        },
    );
    let checked = policy
        .check_desktop_attach_endpoint_with_ambient(&ok_ep, ok_xa.to_str(), &ambient)
        .await
        .unwrap();
    assert!(checked.xauthority_path.is_some());

    // Outside dir, Wayland + xauth, and symlinks rejected.
    let out_ep = format!("x11+unix://{}", outside_dir.path().join("X99").display());
    assert!(policy
        .check_desktop_attach_endpoint_with_ambient(&out_ep, None, &ambient)
        .await
        .is_err());
    let wl_ok = format!(
        "wayland+unix://{}",
        allowed_dir.path().join("wayland-box").display()
    );
    assert!(policy
        .check_desktop_attach_endpoint_with_ambient(&wl_ok, ok_xa.to_str(), &ambient)
        .await
        .is_err());
    #[cfg(unix)]
    {
        let sym_sock = allowed_dir.path().join("sym-X");
        std::os::unix::fs::symlink(&ok_sock, &sym_sock).unwrap();
        assert!(policy
            .check_desktop_attach_endpoint_with_ambient(
                &format!("x11+unix://{}", sym_sock.display()),
                None,
                &ambient,
            )
            .await
            .is_err());
        let sym_xa = allowed_dir.path().join("sym.xauth");
        std::os::unix::fs::symlink(&ok_xa, &sym_xa).unwrap();
        assert!(policy
            .check_desktop_attach_endpoint_with_ambient(&ok_ep, sym_xa.to_str(), &ambient)
            .await
            .is_err());
    }

    // Ambient host displays and Xauthority rejected even when policy is disabled.
    for enabled in [true, false] {
        let cfg = policy.config();
        policy.update(enabled, cfg);
        assert!(policy
            .check_desktop_attach_endpoint_with_ambient(
                &format!("x11+unix://{}", host_x11_sock.display()),
                None,
                &ambient,
            )
            .await
            .is_err());
        assert!(policy
            .check_desktop_attach_endpoint_with_ambient(
                &format!("wayland+unix://{}", host_wl_sock.display()),
                None,
                &ambient,
            )
            .await
            .is_err());
        assert!(policy
            .check_desktop_attach_endpoint_with_ambient(&ok_ep, host_env_xa.to_str(), &ambient)
            .await
            .is_err());
        assert!(policy
            .check_desktop_attach_endpoint_with_ambient(&ok_ep, host_default_xa.to_str(), &ambient)
            .await
            .is_err());
        let tcp_ambient = AmbientHostDisplay {
            display: Some("localhost:10.0".into()),
            ..Default::default()
        };
        assert!(policy
            .check_desktop_attach_endpoint_with_ambient(
                "x11://127.0.0.1:6010",
                None,
                &tcp_ambient,
            )
            .await
            .is_err());
        assert!(policy
            .check_desktop_attach_endpoint_with_ambient(
                "x11://[::ffff:127.0.0.1]:6010",
                None,
                &tcp_ambient,
            )
            .await
            .is_err());
        // Unspecified IPs route to loopback on Linux and must be blocked by the host denylist.
        for unspec_ep in [
            "x11://0.0.0.0:6010",
            "x11://[::]:6010",
            "x11://[::ffff:0.0.0.0]:6010",
            "x11://unspec.example.com:6010",
        ] {
            let err = policy
                .check_desktop_attach_endpoint_with_ambient(unspec_ep, None, &tcp_ambient)
                .await
                .unwrap_err();
            assert!(
                err.contains("ambient host"),
                "expected {unspec_ep} blocked by ambient host denylist, got: {err}"
            );
        }
        // Trailing dots on DISPLAY hostnames (and direct-constructed endpoints) must still match.
        let dot_ambient = AmbientHostDisplay {
            display: Some("localhost.:10.0".into()),
            ..Default::default()
        };
        assert!(policy
            .check_desktop_attach_endpoint_with_ambient("x11://127.0.0.1:6010", None, &dot_ambient)
            .await
            .unwrap_err()
            .contains("ambient host"));
        let remote_dot_ambient = AmbientHostDisplay {
            display: Some("host.example.com:10.0".into()),
            ..Default::default()
        };
        assert!(remote_dot_ambient
            .reject_if_host_endpoint(&ContainerEndpoint::X11Tcp {
                host: "host.example.com.".into(),
                port: 6010,
            })
            .unwrap_err()
            .contains("ambient host"));
        // Same-filesystem hardlink aliasing of XAUTHORITY or host socket is caught via (dev, ino).
        #[cfg(unix)]
        {
            let hl_xa = allowed_dir.path().join(format!("hl-xa-{enabled}.xauth"));
            std::fs::hard_link(&host_env_xa, &hl_xa).unwrap();
            assert!(policy
                .check_desktop_attach_endpoint_with_ambient(&ok_ep, hl_xa.to_str(), &ambient)
                .await
                .unwrap_err()
                .contains("ambient host"));
            let _ = std::fs::remove_file(&hl_xa);

            std::fs::write(&host_x11_sock, b"").unwrap();
            let hl_sock = allowed_dir.path().join(format!("hl-sock-{enabled}"));
            std::fs::hard_link(&host_x11_sock, &hl_sock).unwrap();
            assert!(policy
                .check_desktop_attach_endpoint_with_ambient(
                    &format!("x11+unix://{}", hl_sock.display()),
                    None,
                    &ambient,
                )
                .await
                .unwrap_err()
                .contains("ambient host"));
            let _ = std::fs::remove_file(&hl_sock);
        }
        let local_ambient = AmbientHostDisplay {
            display: Some(":0".into()),
            ..Default::default()
        };
        assert!(policy
            .check_desktop_attach_endpoint_with_ambient(
                "x11+unix:///tmp/.X11-unix/X0",
                None,
                &local_ambient,
            )
            .await
            .is_err());
    }

    // Invalid desktop `url` / `profile` args must be rejected before touching net grants.
    {
        let cfg = policy.config();
        policy.update(true, cfg);
        let url_err = policy
            .check_tool_call_payload(
                &json!({
                    "id": "d-url",
                    "name": "computer_session",
                    "args": {
                        "action": "open",
                        "backend": "desktop",
                        "url": "https://example.com"
                    }
                }),
                None,
            )
            .await
            .unwrap_err();
        assert!(url_err.contains("only valid for backend=\"browser\""), "{url_err}");
        let prof_err = policy
            .check_tool_call_payload(
                &json!({
                    "id": "d-prof",
                    "name": "computer_session",
                    "args": {
                        "action": "open",
                        "backend": "desktop",
                        "mode": "persistent"
                    }
                }),
                None,
            )
            .await
            .unwrap_err();
        assert!(prof_err.contains("persistent"), "{prof_err}");
    }

    // Re-enable policy and verify TCP DNS pinning + SSRF/rebind denial.
    let cfg = policy.config();
    policy.update(true, cfg);
    let tcp_ok = policy
        .check_desktop_attach_endpoint_with_ambient("x11://vm.example.com:6099", None, &ambient)
        .await
        .unwrap();
    assert_eq!(tcp_ok.pinned_addrs, vec!["10.0.0.5:6099".parse().unwrap()]);
    for bad_tcp in [
        "x11://169.254.169.254:6000",
        "x11://rebind.example.com:6099",
        "x11://localhost:6099",
        "x11://unlisted.example.com:6099",
    ] {
        assert!(
            policy
                .check_desktop_attach_endpoint_with_ambient(bad_tcp, None, &ambient)
                .await
                .is_err(),
            "expected {bad_tcp} to be blocked"
        );
    }

    // Clipboard chord + middle-button gates.
    assert!(is_clipboard_chord(&[KeyModifier::Control], "c"));
    assert!(is_clipboard_chord(&[KeyModifier::Control, KeyModifier::Shift], "V"));
    assert!(is_clipboard_chord(&[KeyModifier::Meta], "x"));
    assert!(is_clipboard_chord(&[KeyModifier::Control], "Insert"));
    assert!(is_clipboard_chord(&[KeyModifier::Shift], "Insert"));
    assert!(!is_clipboard_chord(&[KeyModifier::Control], "a"));
    assert!(!is_clipboard_chord(&[KeyModifier::Control, KeyModifier::Shift], "k"));

    for payload in [
        json!({"id":"1","name":"computer_act","args":{"action":"key","key":"Control+v"}}),
        json!({"id":"2","name":"computer_act","args":{"action":"key","key":"c","modifiers":["control"]}}),
        json!({"id":"3","name":"computer_act","args":{"action":"key","key":"Shift+Insert"}}),
        json!({"id":"4","name":"computer_act","args":{"action":"key","key":"Ctrl+Insert"}}),
        json!({"id":"5","name":"computer_act","args":{"action":"key","key":"Meta+x"}}),
    ] {
        let err = policy.check_tool_call_payload(&payload, None).await.unwrap_err();
        assert!(err.starts_with(POLICY_BLOCKED_PREFIX), "{err}");
    }
    assert!(policy
        .check_tool_call_payload(
            &json!({"id":"6","name":"computer_act","args":{"action":"key","key":"Control+a"}}),
            None,
        )
        .await
        .is_ok());
    assert!(policy
        .check_clipboard_button(BackendKind::Desktop, ActKind::Click, MouseButton::Middle)
        .is_err());
    assert!(policy
        .check_clipboard_button(BackendKind::Desktop, ActKind::Drag, MouseButton::Middle)
        .is_err());
    assert!(policy
        .check_clipboard_button(BackendKind::Browser, ActKind::Click, MouseButton::Middle)
        .is_ok());

    // App launch gate.
    assert!(policy.check_desktop_app(&[]).is_err());
    assert!(policy.check_desktop_app(&["xlogo".into()]).is_err());
    policy.update(
        true,
        ComputerPolicyConfig {
            allow_clipboard: true,
            allow_desktop_apps: vec!["xlogo".into(), "/usr/bin/env".into()],
            ..Default::default()
        },
    );
    assert!(policy.check_desktop_app(&["xlogo".into()]).is_ok());
    assert!(policy
        .check_desktop_app(&["/usr/bin/env".into(), "sh".into(), "-c".into(), "id".into()])
        .is_err());
    assert!(policy.check_desktop_app(&["xlogo".into(), "a\0b".into()]).is_err());
    assert!(policy
        .check_clipboard_button(BackendKind::Desktop, ActKind::Click, MouseButton::Middle)
        .is_ok());
    assert!(policy
        .check_tool_call_payload(
            &json!({"id":"7","name":"computer_act","args":{"action":"key","key":"Control+v"}}),
            None,
        )
        .await
        .is_ok());
}

struct FakeAtspi {
    items: Vec<AtspiCacheItem>,
    extents: BTreeMap<String, AtspiExtents>,
}

#[async_trait]
impl AtspiTransport for FakeAtspi {
    async fn list_apps(&self, _cancel: &CancellationToken) -> Result<Vec<AtspiObjectRef>, String> {
        Ok(vec![AtspiObjectRef {
            bus_name: ":1.5".into(),
            path: "/org/a11y/atspi/accessible/root".into(),
        }])
    }

    async fn get_children(
        &self,
        _obj: &AtspiObjectRef,
        _cancel: &CancellationToken,
    ) -> Result<Vec<AtspiObjectRef>, String> {
        Ok(Vec::new())
    }

    async fn get_cache_items(
        &self,
        _bus_name: &str,
        _cancel: &CancellationToken,
    ) -> Result<Vec<AtspiCacheItem>, String> {
        Ok(self.items.clone())
    }

    async fn register_event(&self, _event: &str, _cancel: &CancellationToken) -> Result<(), String> {
        Ok(())
    }

    async fn get_extents(
        &self,
        obj: &AtspiObjectRef,
        _cancel: &CancellationToken,
    ) -> Result<AtspiExtents, String> {
        self.extents
            .get(&obj.path)
            .copied()
            .ok_or_else(|| format!("UnknownObject: missing extents for {}", obj.path))
    }
}

/// Stateful hermetic AT-SPI2 transport modeling GTK3 cache activation
/// (`UnknownMethod` until `RegisterEvent("object:")`), GTK4 lazy child
/// materialization (`Accessible.GetChildren`), GTK4 window-relative
/// `GetExtents(1)` + `ToolkitName`/`Version`, and non-disconnect vs peer-gone
/// D-Bus error semantics.
struct DynamicFakeAtspi {
    apps: Vec<AtspiObjectRef>,
    /// When `true`, `get_cache_items` returns GTK3's `UnknownMethod` until
    /// `register_event("object:")` has been called.
    require_wakeup: bool,
    woken: Mutex<bool>,
    registered_events: Mutex<Vec<String>>,
    /// Items returned before `get_children` expands `expand_trigger`.
    initial_items: Vec<AtspiCacheItem>,
    /// Items returned after `get_children` is called on `expand_trigger`.
    expanded_items: Vec<AtspiCacheItem>,
    expand_trigger: Option<String>,
    expanded_paths: Mutex<Vec<String>>,
    extents: BTreeMap<String, AtspiExtents>,
    window_extents: BTreeMap<String, AtspiExtents>,
    toolkit: Option<AtspiToolkitInfo>,
    /// Optional forced error on `get_cache_items` for a specific bus name.
    forced_err: BTreeMap<String, String>,
    /// Optional forced error on `get_extents` for a specific object path.
    forced_extents_err: BTreeMap<String, String>,
}

impl Default for DynamicFakeAtspi {
    fn default() -> Self {
        Self {
            apps: Vec::new(),
            require_wakeup: false,
            woken: Mutex::new(true),
            registered_events: Mutex::new(Vec::new()),
            initial_items: Vec::new(),
            expanded_items: Vec::new(),
            expand_trigger: None,
            expanded_paths: Mutex::new(Vec::new()),
            extents: BTreeMap::new(),
            window_extents: BTreeMap::new(),
            toolkit: None,
            forced_err: BTreeMap::new(),
            forced_extents_err: BTreeMap::new(),
        }
    }
}

#[async_trait]
impl AtspiTransport for DynamicFakeAtspi {
    async fn list_apps(&self, _cancel: &CancellationToken) -> Result<Vec<AtspiObjectRef>, String> {
        Ok(self.apps.clone())
    }

    async fn get_children(
        &self,
        obj: &AtspiObjectRef,
        _cancel: &CancellationToken,
    ) -> Result<Vec<AtspiObjectRef>, String> {
        self.expanded_paths.lock().unwrap().push(obj.path.clone());
        Ok(Vec::new())
    }

    async fn get_cache_items(
        &self,
        bus_name: &str,
        _cancel: &CancellationToken,
    ) -> Result<Vec<AtspiCacheItem>, String> {
        if let Some(err) = self.forced_err.get(bus_name) {
            return Err(err.clone());
        }
        if self.require_wakeup && !*self.woken.lock().unwrap() {
            return Err(
                "busctl exited 1: Call failed: Method \"GetItems\" with signature \"\" on interface \"org.a11y.atspi.Cache\" doesn't exist"
                    .into(),
            );
        }
        let expanded = self.expand_trigger.as_ref().is_some_and(|trigger| {
            self.expanded_paths
                .lock()
                .unwrap()
                .iter()
                .any(|p| p == trigger)
        });
        if expanded {
            Ok(self.expanded_items.clone())
        } else {
            Ok(self.initial_items.clone())
        }
    }

    async fn register_event(&self, event: &str, _cancel: &CancellationToken) -> Result<(), String> {
        self.registered_events
            .lock()
            .unwrap()
            .push(event.to_string());
        if event == "object:" {
            *self.woken.lock().unwrap() = true;
        }
        Ok(())
    }

    async fn get_extents(
        &self,
        obj: &AtspiObjectRef,
        _cancel: &CancellationToken,
    ) -> Result<AtspiExtents, String> {
        if let Some(err) = self.forced_extents_err.get(&obj.path) {
            return Err(err.clone());
        }
        self.extents
            .get(&obj.path)
            .copied()
            .ok_or_else(|| format!("UnknownObject: missing extents for {}", obj.path))
    }

    async fn get_window_extents(
        &self,
        obj: &AtspiObjectRef,
        _cancel: &CancellationToken,
    ) -> Result<AtspiExtents, String> {
        self.window_extents
            .get(&obj.path)
            .copied()
            .ok_or_else(|| format!("UnknownObject: missing window extents for {}", obj.path))
    }

    async fn get_toolkit_info(
        &self,
        _app: &AtspiObjectRef,
        _cancel: &CancellationToken,
    ) -> Result<Option<AtspiToolkitInfo>, String> {
        Ok(self.toolkit.clone())
    }
}

#[tokio::test]
async fn computer_desktop_atspi_parsing_and_sensitivity() {
    assert_eq!(classify_atspi_role(ROLE_PASSWORD_TEXT), TargetSensitivity::Credential);
    assert_eq!(classify_atspi_role(ROLE_FILE_CHOOSER), TargetSensitivity::FileUpload);
    assert_eq!(classify_atspi_role(ROLE_BUTTON), TargetSensitivity::Normal);
    assert!(validate_dbus_name(":1.42").is_ok());
    assert!(validate_dbus_name("--evil").is_err());
    assert!(validate_dbus_path("/org/a11y/atspi/accessible/1").is_ok());
    assert!(validate_dbus_path("/bad/../path").is_err());

    let apps = parse_children_json(
        r#"{"type":"a(so)","data":[[[":1.5","/org/a11y/atspi/accessible/root"],["--bad","/x"]]]}"#,
    )
    .unwrap();
    assert_eq!(apps.len(), 1);
    assert_eq!(
        parse_extents_json(r#"{"type":"(iiii)","data":[[10,20,100,40]]}"#).unwrap(),
        AtspiExtents {
            x: 10,
            y: 20,
            width: 100,
            height: 40
        }
    );

    let vis_en = state_bits(&[STATE_ENABLED, STATE_VISIBLE, STATE_SHOWING, STATE_FOCUSABLE]);
    let focused_pw = state_bits(&[
        STATE_ENABLED,
        STATE_VISIBLE,
        STATE_SHOWING,
        STATE_FOCUSABLE,
        STATE_FOCUSED,
    ]);
    let defunct = state_bits(&[STATE_DEFUNCT]);
    let active_fc = state_bits(&[STATE_ENABLED, STATE_VISIBLE, STATE_SHOWING, STATE_ACTIVE]);

    // Mix modern 10-tuple, legacy 9-tuple, and Qt 8-tuple.
    let raw = json!({
        "type": "a(...)",
        "data": [[
            // Modern 10-tuple root frame
            [[":1.5","/n/0"],[":1.5","/n/0"],["","/org/a11y/atspi/null"],0,4,[ATSPI_IFACE_COMPONENT],"Login",ROLE_FRAME,"",vis_en],
            // Modern 10-tuple button
            [[":1.5","/n/1"],[":1.5","/n/0"],[":1.5","/n/0"],0,0,[ATSPI_IFACE_COMPONENT],"Sign In",ROLE_BUTTON,"",vis_en],
            // Legacy 9-tuple password field with secret child
            [[":1.5","/n/2"],[":1.5","/n/0"],[":1.5","/n/0"],[[":1.5","/n/3"]],[ATSPI_IFACE_COMPONENT],"Password",ROLE_PASSWORD_TEXT,"secret-desc",focused_pw],
            // Child inside password field (must NEVER be emitted!)
            [[":1.5","/n/3"],[":1.5","/n/0"],[":1.5","/n/2"],0,0,[],"hunter2-secret",ROLE_LABEL,"",vis_en],
            // Qt 8-tuple file chooser
            [[":1.5","/n/4"],[":1.5","/n/0"],[],[ATSPI_IFACE_COMPONENT],"Pick File",ROLE_FILE_CHOOSER,"",active_fc],
            // Defunct node (skipped)
            [[":1.5","/n/5"],[":1.5","/n/0"],[":1.5","/n/0"],3,0,[ATSPI_IFACE_COMPONENT],"Gone",ROLE_BUTTON,"",defunct]
        ]]
    })
    .to_string();
    let items = parse_cache_items_json(&raw).unwrap();
    assert_eq!(items.len(), 6);

    let parsed = build_atspi_snapshot(
        &items,
        SnapshotOptions {
            max_nodes: 50,
            max_bytes: 4096,
            interactive_only: false,
        },
    );
    assert!(!parsed.truncated);
    assert!(parsed.tree_text.contains("password_text \"Password\" value=[redacted]"));
    assert!(parsed.tree_text.contains("[sensitive:credential]"));
    assert!(parsed.tree_text.contains("[sensitive:file_upload]"));
    assert!(!parsed.tree_text.contains("hunter2-secret"));
    assert!(!parsed.tree_text.contains("secret-desc"));
    assert!(!parsed.tree_text.contains("Gone"));

    let trunc = build_atspi_snapshot(
        &items,
        SnapshotOptions {
            max_nodes: 2,
            max_bytes: 4096,
            interactive_only: true,
        },
    );
    assert!(trunc.truncated);
    assert_eq!(trunc.node_count, 2);

    let mut extents = BTreeMap::new();
    extents.insert(
        "/n/1".into(),
        AtspiExtents {
            x: 100,
            y: 100,
            width: 80,
            height: 40,
        },
    );
    extents.insert(
        "/n/2".into(),
        AtspiExtents {
            x: 300,
            y: 200,
            width: 100,
            height: 40,
        },
    );
    let client = AtspiClient::new(Arc::new(FakeAtspi { items, extents }));
    let geom = DisplayGeometry::from_logical(0.0, 0.0, 400, 200, 2.0).unwrap();
    let cancel = CancellationToken::new();
    let snap = client
        .snapshot(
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
            &cancel,
        )
        .await
        .unwrap();
    let btn_ref = snap
        .tree_text
        .lines()
        .find(|l| l.contains("Sign In"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let resolved = client
        .resolve_ref(&btn_ref, geom, None, &cancel)
        .await
        .unwrap();
    // Physical center (140, 120) at 2x -> logical (70, 60).
    assert_eq!(resolved.center, LogicalPoint { x: 70.0, y: 60.0 });
    assert!(client
        .resolve_ref("@e999", geom, None, &cancel)
        .await
        .unwrap_err()
        .contains("E_STALE_REF"));
    assert_eq!(
        client
            .inspect_sensitivity(None, geom, None, &cancel)
            .await
            .unwrap(),
        TargetSensitivity::Credential
    );
    assert_eq!(
        client
            .inspect_sensitivity(Some(LogicalPoint { x: 175.0, y: 110.0 }), geom, None, &cancel)
            .await
            .unwrap(),
        TargetSensitivity::Credential
    );
    assert_eq!(
        client
            .inspect_sensitivity(Some(LogicalPoint { x: 70.0, y: 60.0 }), geom, None, &cancel)
            .await
            .unwrap(),
        TargetSensitivity::Normal
    );

    // Error classifiers: peer-gone vs unactivated cache vs unknown-object vs timeouts.
    assert!(is_dbus_peer_gone_error(
        "busctl exited 1: Call failed: The name :1.9999 was not provided by any .service files"
    ));
    assert!(is_dbus_peer_gone_error("org.freedesktop.DBus.Error.NameHasNoOwner"));
    assert!(!is_dbus_peer_gone_error(
        "busctl exited 1: Call failed: Method \"GetItems\" with signature \"\" on interface \"org.a11y.atspi.Cache\" doesn't exist"
    ));
    assert!(!is_dbus_peer_gone_error("command timed out after 3000 ms"));
    assert!(is_cache_unactivated_error(
        "busctl exited 1: Call failed: Method \"GetItems\" with signature \"\" on interface \"org.a11y.atspi.Cache\" doesn't exist"
    ));
    assert!(!is_cache_unactivated_error("command timed out after 3000 ms"));
    assert!(is_dbus_unknown_object_error(
        "busctl exited 1: Call failed: UnknownObject"
    ));
    assert!(!is_dbus_unknown_object_error(
        "command timed out after 3000 ms"
    ));
    assert_eq!(
        parse_string_property_json(r#"{"type":"s","data":"GTK"}"#).unwrap(),
        "GTK"
    );

    // GTK4 STATE_SENSITIVE without STATE_ENABLED must NOT be marked [disabled],
    // while a button lacking both IS marked [disabled]; ROLE_FILE_CHOOSER
    // sensitivity propagates to child interactive controls WITHOUT turning
    // nameless ROLE_FILLER containers into noisy `@eN filler` refs.
    let gtk4_enabled = state_bits(&[STATE_FOCUSABLE, STATE_FOCUSED, STATE_SENSITIVE, STATE_SHOWING, STATE_VISIBLE]);
    let gtk4_disabled = state_bits(&[STATE_FOCUSABLE, STATE_SHOWING, STATE_VISIBLE]);
    let fc_child_items = vec![
        AtspiCacheItem {
            obj: AtspiObjectRef {
                bus_name: ":1.8".into(),
                path: "/fc".into(),
            },
            parent: None,
            children: Vec::new(),
            child_count: Some(3),
            index_in_parent: 0,
            interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
            name: "Choose".into(),
            role: ROLE_FILE_CHOOSER,
            states: gtk4_enabled.clone(),
        },
        AtspiCacheItem {
            obj: AtspiObjectRef {
                bus_name: ":1.8".into(),
                path: "/fc/filler".into(),
            },
            parent: Some(AtspiObjectRef {
                bus_name: ":1.8".into(),
                path: "/fc".into(),
            }),
            children: Vec::new(),
            child_count: Some(1),
            index_in_parent: 0,
            interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
            name: String::new(),
            role: ROLE_FILLER,
            states: state_bits(&[STATE_SHOWING, STATE_VISIBLE]),
        },
        AtspiCacheItem {
            obj: AtspiObjectRef {
                bus_name: ":1.8".into(),
                path: "/fc/open".into(),
            },
            parent: Some(AtspiObjectRef {
                bus_name: ":1.8".into(),
                path: "/fc/filler".into(),
            }),
            children: Vec::new(),
            child_count: Some(0),
            index_in_parent: 0,
            interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
            name: "Open".into(),
            role: ROLE_BUTTON,
            states: gtk4_enabled.clone(),
        },
        AtspiCacheItem {
            obj: AtspiObjectRef {
                bus_name: ":1.8".into(),
                path: "/fc/dis".into(),
            },
            parent: Some(AtspiObjectRef {
                bus_name: ":1.8".into(),
                path: "/fc".into(),
            }),
            children: Vec::new(),
            child_count: Some(0),
            index_in_parent: 1,
            interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
            name: "Locked".into(),
            role: ROLE_BUTTON,
            states: gtk4_disabled,
        },
    ];
    let fc_tree = build_atspi_snapshot(
        &fc_child_items,
        SnapshotOptions {
            max_nodes: 50,
            max_bytes: 4096,
            interactive_only: false,
        },
    );
    assert!(
        !fc_tree.tree_text.contains("filler"),
        "nameless filler inside FileChooserDialog must not emit @eN filler: {}",
        fc_tree.tree_text
    );
    let open_line = fc_tree
        .tree_text
        .lines()
        .find(|l| l.contains("\"Open\""))
        .unwrap();
    assert!(!open_line.contains("disabled"), "GTK4 STATE_SENSITIVE button mislabeled: {open_line}");
    assert!(
        open_line.contains("[sensitive:file_upload]"),
        "file chooser child must inherit FileUpload: {open_line}"
    );
    let locked_line = fc_tree
        .tree_text
        .lines()
        .find(|l| l.contains("\"Locked\""))
        .unwrap();
    assert!(locked_line.contains("disabled"), "expected disabled flag: {locked_line}");
    let open_ref = open_line.split_whitespace().next().unwrap();
    assert_eq!(fc_tree.refs[open_ref].sensitivity, TargetSensitivity::FileUpload);

    // GTK3 UnknownMethod wake-up + GTK4 lazy child expansion (unfocused PasswordEntry).
    let app_ref = AtspiObjectRef {
        bus_name: ":1.9".into(),
        path: "/org/a11y/atspi/accessible/root".into(),
    };
    let panel_ref = AtspiObjectRef {
        bus_name: ":1.9".into(),
        path: "/panel".into(),
    };
    let ok_ref = AtspiObjectRef {
        bus_name: ":1.9".into(),
        path: "/ok4".into(),
    };
    let pw_ref = AtspiObjectRef {
        bus_name: ":1.9".into(),
        path: "/pw4".into(),
    };
    let lazy_initial = vec![
        AtspiCacheItem {
            obj: app_ref.clone(),
            parent: None,
            children: Vec::new(),
            child_count: Some(1),
            index_in_parent: 0,
            interfaces: Vec::new(),
            name: "App4".into(),
            role: ROLE_APPLICATION,
            states: Vec::new(),
        },
        AtspiCacheItem {
            obj: panel_ref.clone(),
            parent: Some(app_ref.clone()),
            children: Vec::new(),
            child_count: Some(2),
            index_in_parent: 0,
            interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
            name: String::new(),
            role: ROLE_PANEL,
            states: gtk4_enabled.clone(),
        },
        AtspiCacheItem {
            obj: ok_ref.clone(),
            parent: Some(panel_ref.clone()),
            children: Vec::new(),
            child_count: Some(0),
            index_in_parent: 0,
            interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
            name: "OK4".into(),
            role: ROLE_BUTTON,
            states: gtk4_enabled.clone(),
        },
    ];
    let mut lazy_expanded = lazy_initial.clone();
    lazy_expanded.push(AtspiCacheItem {
        obj: pw_ref.clone(),
        parent: Some(panel_ref.clone()),
        children: Vec::new(),
        child_count: Some(1), // credential node must NEVER be expanded
        index_in_parent: 1,
        interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
        name: "Pass4".into(),
        role: ROLE_PASSWORD_TEXT,
        states: state_bits(&[STATE_FOCUSABLE, STATE_SENSITIVE, STATE_SHOWING, STATE_VISIBLE]),
    });
    let dyn_transport = Arc::new(DynamicFakeAtspi {
        apps: vec![app_ref.clone()],
        require_wakeup: true,
        woken: Mutex::new(false),
        initial_items: lazy_initial,
        expanded_items: lazy_expanded,
        expand_trigger: Some("/panel".into()),
        extents: BTreeMap::from([(
            "/pw4".into(),
            AtspiExtents {
                x: 200,
                y: 50,
                width: 120,
                height: 40,
            },
        )]),
        ..Default::default()
    });
    let dyn_client = AtspiClient::new(Arc::clone(&dyn_transport) as Arc<dyn AtspiTransport>);
    let dyn_snap = dyn_client
        .snapshot(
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
            &cancel,
        )
        .await
        .unwrap();
    assert!(
        dyn_transport
            .registered_events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e == "object:"),
        "expected GTK3 cache wake-up via RegisterEvent(\"object:\")"
    );
    assert!(dyn_snap.tree_text.contains("\"OK4\""));
    assert!(
        dyn_snap.tree_text.contains("password_text \"Pass4\" value=[redacted]"),
        "expected lazy-expanded unfocused PasswordEntry in snapshot: {}",
        dyn_snap.tree_text
    );
    assert!(
        !dyn_transport
            .expanded_paths
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == "/pw4"),
        "must never call GetChildren on ROLE_PASSWORD_TEXT"
    );
    // Point hit-test onto unfocused PasswordEntry at physical (260, 70) -> logical (130, 35) at 2x.
    assert_eq!(
        dyn_client
            .inspect_sensitivity(Some(LogicalPoint { x: 130.0, y: 35.0 }), geom, None, &cancel)
            .await
            .unwrap(),
        TargetSensitivity::Credential
    );

    // GTK4 phantom `index_in_parent == child_count` + `index_in_parent == -1` +
    // root-only `child_count == Some(0)` must still expand uncached subtrees.
    let frame_ref = AtspiObjectRef {
        bus_name: ":1.10".into(),
        path: "/frame".into(),
    };
    let app10_ref = AtspiObjectRef {
        bus_name: ":1.10".into(),
        path: "/org/a11y/atspi/accessible/root".into(),
    };
    let hb_ref = AtspiObjectRef {
        bus_name: ":1.10".into(),
        path: "/hb".into(),
    };
    let phantom_ref = AtspiObjectRef {
        bus_name: ":1.10".into(),
        path: "/phantom".into(),
    };
    let neg_idx_ref = AtspiObjectRef {
        bus_name: ":1.10".into(),
        path: "/neg".into(),
    };
    let body_pw_ref = AtspiObjectRef {
        bus_name: ":1.10".into(),
        path: "/body_pw".into(),
    };
    let body_ok_ref = AtspiObjectRef {
        bus_name: ":1.10".into(),
        path: "/body_ok".into(),
    };
    let phantom_initial = vec![
        AtspiCacheItem {
            obj: app10_ref.clone(),
            parent: Some(app10_ref.clone()),
            children: Vec::new(),
            child_count: Some(0), // GTK4 root reports 0 even when windows exist
            index_in_parent: -1,
            interfaces: Vec::new(),
            name: "gtk4app".into(),
            role: ROLE_APPLICATION,
            states: Vec::new(),
        },
        AtspiCacheItem {
            obj: frame_ref.clone(),
            parent: Some(app10_ref.clone()),
            children: Vec::new(),
            child_count: Some(2),
            index_in_parent: 0,
            interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
            name: "Login4".into(),
            role: ROLE_FRAME,
            states: state_bits(&[STATE_ACTIVE, STATE_SHOWING, STATE_VISIBLE]),
        },
        AtspiCacheItem {
            obj: hb_ref.clone(),
            parent: Some(frame_ref.clone()),
            children: Vec::new(),
            child_count: Some(0),
            index_in_parent: 1,
            interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
            name: "Back".into(),
            role: ROLE_BUTTON,
            states: gtk4_enabled.clone(),
        },
        AtspiCacheItem {
            obj: phantom_ref.clone(),
            parent: Some(frame_ref.clone()),
            children: Vec::new(),
            child_count: Some(0),
            index_in_parent: 2, // out-of-range phantom panel (== child_count)
            interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
            name: String::new(),
            role: ROLE_PANEL,
            states: state_bits(&[STATE_SHOWING, STATE_VISIBLE]),
        },
        AtspiCacheItem {
            obj: neg_idx_ref,
            parent: Some(frame_ref.clone()),
            children: Vec::new(),
            child_count: Some(0),
            index_in_parent: -1, // negative index must not count toward child_count
            interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
            name: String::new(),
            role: ROLE_PANEL,
            states: state_bits(&[STATE_SHOWING, STATE_VISIBLE]),
        },
    ];
    let mut phantom_expanded = phantom_initial.clone();
    phantom_expanded.push(AtspiCacheItem {
        obj: body_ok_ref.clone(),
        parent: Some(frame_ref.clone()),
        children: Vec::new(),
        child_count: Some(0),
        index_in_parent: 0,
        interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
        name: "OK4".into(),
        role: ROLE_BUTTON,
        states: state_bits(&[STATE_FOCUSABLE, STATE_SENSITIVE, STATE_SHOWING, STATE_VISIBLE]),
    });
    phantom_expanded.push(AtspiCacheItem {
        obj: body_pw_ref.clone(),
        parent: Some(frame_ref.clone()),
        children: Vec::new(),
        child_count: Some(0),
        index_in_parent: 0,
        interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
        name: "Secret4".into(),
        role: ROLE_PASSWORD_TEXT,
        states: state_bits(&[STATE_FOCUSABLE, STATE_SENSITIVE, STATE_SHOWING, STATE_VISIBLE]),
    });
    // Model GTK4 extents: GetExtents(0) is always (0, 0, w, h); GetExtents(1)
    // has CSD frame_e1 = (-5, -5, 400, 300), ok_e1 = (-5, 41, 390, 34),
    // pw_e1 = (-5, 81, 390, 34) inside window moved to (70, 90).
    let gtk4_geom = DisplayGeometry::from_logical(0.0, 0.0, 800, 600, 1.0).unwrap();
    let gtk4_win = vec![WindowInfo {
        window_id: "0x400005".into(),
        title: "Login4".into(),
        app_id: Some("python3".into()),
        x: 70,
        y: 90,
        width: 400,
        height: 300,
        focused: true,
    }];
    let gtk4_transport = Arc::new(DynamicFakeAtspi {
        apps: vec![app10_ref.clone()],
        initial_items: phantom_initial,
        expanded_items: phantom_expanded,
        expand_trigger: Some("/frame".into()),
        toolkit: Some(AtspiToolkitInfo {
            name: "GTK".into(),
            version: "4.24.1".into(),
        }),
        extents: BTreeMap::from([
            ("/frame".into(), AtspiExtents { x: 0, y: 0, width: 400, height: 300 }),
            ("/hb".into(), AtspiExtents { x: 0, y: 0, width: 67, height: 34 }),
            ("/body_ok".into(), AtspiExtents { x: 0, y: 0, width: 390, height: 34 }),
            ("/body_pw".into(), AtspiExtents { x: 0, y: 0, width: 390, height: 34 }),
        ]),
        window_extents: BTreeMap::from([
            ("/frame".into(), AtspiExtents { x: -5, y: -5, width: 400, height: 300 }),
            ("/hb".into(), AtspiExtents { x: -6, y: 0, width: 67, height: 34 }),
            ("/body_ok".into(), AtspiExtents { x: -5, y: 41, width: 390, height: 34 }),
            ("/body_pw".into(), AtspiExtents { x: -5, y: 81, width: 390, height: 34 }),
        ]),
        ..Default::default()
    });
    let gtk4_client = AtspiClient::new(Arc::clone(&gtk4_transport) as Arc<dyn AtspiTransport>);
    let gtk4_snap = gtk4_client
        .snapshot(
            gtk4_geom,
            TargetInfo { untrusted: true, ..Default::default() },
            SnapshotOptions { max_nodes: 50, max_bytes: 4096, interactive_only: false },
            &cancel,
        )
        .await
        .unwrap();
    assert!(
        gtk4_snap.tree_text.contains("\"Back\"")
            && gtk4_snap.tree_text.contains("\"OK4\"")
            && gtk4_snap.tree_text.contains("password_text \"Secret4\""),
        "phantom index_in_parent masked body subtree: {}",
        gtk4_snap.tree_text
    );
    let ok4_ref_id = gtk4_snap
        .tree_text
        .lines()
        .find(|l| l.contains("\"OK4\""))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let pw4_ref_id = gtk4_snap
        .tree_text
        .lines()
        .find(|l| l.contains("\"Secret4\""))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    // OK4 screen rect: (70 + (-5) + 10, 90 + 41 + 10) = (75, 141, 390, 34) -> center (269, 157).
    let res_ok4 = gtk4_client
        .resolve_ref(&ok4_ref_id, gtk4_geom, Some(&gtk4_win), &cancel)
        .await
        .unwrap();
    assert_eq!(res_ok4.sensitivity, TargetSensitivity::Normal);
    assert!(
        (res_ok4.center.x - 269.5).abs() <= 1.0 && (res_ok4.center.y - 157.5).abs() <= 1.0,
        "unexpected reconstructed OK4 center: {:?}",
        res_ok4.center
    );
    // PW screen rect: (75, 181, 390, 34) -> center (269, 197).
    let res_pw4 = gtk4_client
        .resolve_ref(&pw4_ref_id, gtk4_geom, Some(&gtk4_win), &cancel)
        .await
        .unwrap();
    assert_eq!(res_pw4.sensitivity, TargetSensitivity::Credential);
    assert!(
        (res_pw4.center.x - 269.5).abs() <= 1.0 && (res_pw4.center.y - 197.5).abs() <= 1.0,
        "unexpected reconstructed PW center: {:?}",
        res_pw4.center
    );
    // Clicking OK4's real center is Normal; clicking PW's real center (or peek icon at x=450, y=198) is Credential.
    assert_eq!(
        gtk4_client
            .inspect_sensitivity(Some(LogicalPoint { x: 270.0, y: 158.0 }), gtk4_geom, Some(&gtk4_win), &cancel)
            .await
            .unwrap(),
        TargetSensitivity::Normal
    );
    assert_eq!(
        gtk4_client
            .inspect_sensitivity(Some(LogicalPoint { x: 450.0, y: 198.0 }), gtk4_geom, Some(&gtk4_win), &cancel)
            .await
            .unwrap(),
        TargetSensitivity::Credential
    );
    // Without a matching window origin (e.g. non-fullscreen Wayland), resolve_ref
    // and inspect_sensitivity both fail closed instead of fabricating (0, 0).
    assert!(gtk4_client
        .resolve_ref(&ok4_ref_id, gtk4_geom, None, &cancel)
        .await
        .is_err());
    assert_eq!(
        gtk4_client
            .inspect_sensitivity(Some(LogicalPoint { x: 270.0, y: 158.0 }), gtk4_geom, None, &cancel)
            .await
            .unwrap(),
        TargetSensitivity::Credential
    );

    // Root-only GTK4 cache with `child_count == Some(0)` still probes GetChildren on root.
    let root_only_transport = Arc::new(DynamicFakeAtspi {
        apps: vec![app10_ref.clone()],
        initial_items: vec![AtspiCacheItem {
            obj: app10_ref.clone(),
            parent: Some(app10_ref.clone()),
            children: Vec::new(),
            child_count: Some(0),
            index_in_parent: -1,
            interfaces: Vec::new(),
            name: "gtk4app".into(),
            role: ROLE_APPLICATION,
            states: Vec::new(),
        }],
        expanded_items: vec![
            AtspiCacheItem {
                obj: app10_ref.clone(),
                parent: Some(app10_ref.clone()),
                children: Vec::new(),
                child_count: Some(0),
                index_in_parent: -1,
                interfaces: Vec::new(),
                name: "gtk4app".into(),
                role: ROLE_APPLICATION,
                states: Vec::new(),
            },
            AtspiCacheItem {
                obj: body_ok_ref.clone(),
                parent: Some(app10_ref.clone()),
                children: Vec::new(),
                child_count: Some(0),
                index_in_parent: 0,
                interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
                name: "RootChild".into(),
                role: ROLE_BUTTON,
                states: gtk4_enabled.clone(),
            },
        ],
        expand_trigger: Some("/org/a11y/atspi/accessible/root".into()),
        ..Default::default()
    });
    let root_only_snap = AtspiClient::new(root_only_transport)
        .snapshot(
            gtk4_geom,
            TargetInfo { untrusted: true, ..Default::default() },
            SnapshotOptions { max_nodes: 50, max_bytes: 4096, interactive_only: false },
            &cancel,
        )
        .await
        .unwrap();
    assert!(
        root_only_snap.tree_text.contains("\"RootChild\""),
        "root-only GTK4 cache with child_count=0 was not expanded: {}",
        root_only_snap.tree_text
    );

    // Offscreen G_MININT extents (e.g. unmapped GTK3 FileChooserDialog widgets)
    // must be rejected by resolve_ref rather than clamped to (0, 0), and
    // non-peer-gone/non-unknown-object get_extents errors must propagate.
    let offscreen_transport = Arc::new(DynamicFakeAtspi {
        apps: vec![app10_ref.clone()],
        initial_items: vec![
            AtspiCacheItem {
                obj: body_ok_ref.clone(),
                parent: None,
                children: Vec::new(),
                child_count: Some(0),
                index_in_parent: 0,
                interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
                name: "OffscreenBtn".into(),
                role: ROLE_BUTTON,
                states: gtk4_enabled.clone(),
            },
            AtspiCacheItem {
                obj: body_pw_ref.clone(),
                parent: None,
                children: Vec::new(),
                child_count: Some(0),
                index_in_parent: 1,
                interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
                name: "TimeoutPw".into(),
                role: ROLE_PASSWORD_TEXT,
                states: state_bits(&[STATE_SHOWING, STATE_VISIBLE]),
            },
        ],
        extents: BTreeMap::from([(
            "/body_ok".into(),
            AtspiExtents {
                x: i32::MIN,
                y: i32::MIN,
                width: 100,
                height: 30,
            },
        )]),
        forced_extents_err: BTreeMap::from([(
            "/body_pw".into(),
            "command timed out after 3000 ms".into(),
        )]),
        ..Default::default()
    });
    let offscreen_client = AtspiClient::new(offscreen_transport);
    let _ = offscreen_client
        .snapshot(
            gtk4_geom,
            TargetInfo { untrusted: true, ..Default::default() },
            SnapshotOptions { max_nodes: 50, max_bytes: 4096, interactive_only: false },
            &cancel,
        )
        .await
        .unwrap();
    assert!(
        offscreen_client
            .resolve_ref("@e1", gtk4_geom, None, &cancel)
            .await
            .unwrap_err()
            .contains("offscreen"),
        "expected G_MININT offscreen ref rejected"
    );
    assert!(
        offscreen_client
            .inspect_sensitivity(Some(LogicalPoint { x: 10.0, y: 10.0 }), gtk4_geom, None, &cancel)
            .await
            .is_err(),
        "expected non-unknown-object get_extents timeout to propagate"
    );

    // DAG + disconnected cycle sensitivity propagation: a node reachable from
    // both a normal parent and a FileChooser parent must inherit FileUpload,
    // and a disconnected cycle containing Credential propagates across the cycle.
    let dag_norm = AtspiObjectRef { bus_name: ":1.11".into(), path: "/norm".into() };
    let dag_fc = AtspiObjectRef { bus_name: ":1.11".into(), path: "/fc".into() };
    let dag_shared = AtspiObjectRef { bus_name: ":1.11".into(), path: "/shared".into() };
    let cyc_pw = AtspiObjectRef { bus_name: ":1.11".into(), path: "/cyc_pw".into() };
    let cyc_btn = AtspiObjectRef { bus_name: ":1.11".into(), path: "/cyc_btn".into() };
    let dag_transport = Arc::new(DynamicFakeAtspi {
        apps: vec![AtspiObjectRef { bus_name: ":1.11".into(), path: "/root".into() }],
        initial_items: vec![
            AtspiCacheItem {
                obj: dag_norm.clone(),
                parent: None,
                children: vec![dag_shared.clone()],
                child_count: Some(1),
                index_in_parent: 0,
                interfaces: Vec::new(),
                name: "Norm".into(),
                role: ROLE_PANEL,
                states: state_bits(&[STATE_SHOWING, STATE_VISIBLE]),
            },
            AtspiCacheItem {
                obj: dag_fc.clone(),
                parent: None,
                children: vec![dag_shared.clone()],
                child_count: Some(1),
                index_in_parent: 1,
                interfaces: Vec::new(),
                name: "Chooser".into(),
                role: ROLE_FILE_CHOOSER,
                states: state_bits(&[STATE_SHOWING, STATE_VISIBLE]),
            },
            AtspiCacheItem {
                obj: dag_shared.clone(),
                parent: Some(dag_norm),
                children: Vec::new(),
                child_count: Some(0),
                index_in_parent: 0,
                interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
                name: "SharedBtn".into(),
                role: ROLE_BUTTON,
                states: gtk4_enabled.clone(),
            },
            AtspiCacheItem {
                obj: cyc_pw.clone(),
                parent: Some(cyc_btn.clone()),
                children: vec![cyc_btn.clone()],
                child_count: Some(1),
                index_in_parent: 0,
                interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
                name: "CycPw".into(),
                role: ROLE_PASSWORD_TEXT,
                states: state_bits(&[STATE_SHOWING, STATE_VISIBLE]),
            },
            AtspiCacheItem {
                obj: cyc_btn.clone(),
                parent: Some(cyc_pw.clone()),
                children: vec![cyc_pw],
                child_count: Some(1),
                index_in_parent: 0,
                interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
                name: "CycBtn".into(),
                role: ROLE_BUTTON,
                states: state_bits(&[STATE_SHOWING, STATE_VISIBLE, STATE_FOCUSABLE]),
            },
        ],
        extents: BTreeMap::from([
            ("/shared".into(), AtspiExtents { x: 10, y: 10, width: 80, height: 30 }),
            ("/cyc_pw".into(), AtspiExtents { x: 300, y: 300, width: 40, height: 20 }),
            ("/cyc_btn".into(), AtspiExtents { x: 150, y: 150, width: 80, height: 30 }),
        ]),
        ..Default::default()
    });
    let dag_client = AtspiClient::new(dag_transport);
    assert_eq!(
        dag_client
            .inspect_sensitivity(Some(LogicalPoint { x: 40.0, y: 20.0 }), gtk4_geom, None, &cancel)
            .await
            .unwrap(),
        TargetSensitivity::FileUpload
    );
    assert_eq!(
        dag_client
            .inspect_sensitivity(Some(LogicalPoint { x: 180.0, y: 160.0 }), gtk4_geom, None, &cancel)
            .await
            .unwrap(),
        TargetSensitivity::Credential
    );

    // Non-disconnect D-Bus errors (e.g., timeout) propagate instead of failing open;
    // peer-gone errors skip cleanly.
    let err_transport = Arc::new(DynamicFakeAtspi {
        apps: vec![app_ref.clone()],
        forced_err: BTreeMap::from([(":1.9".into(), "command timed out after 3000 ms".into())]),
        ..Default::default()
    });
    let err_client = AtspiClient::new(err_transport);
    assert!(err_client
        .inspect_sensitivity(Some(LogicalPoint { x: 10.0, y: 10.0 }), geom, None, &cancel)
        .await
        .is_err());

    let gone_transport = Arc::new(DynamicFakeAtspi {
        apps: vec![app_ref],
        forced_err: BTreeMap::from([(
            ":1.9".into(),
            "busctl exited 1: Call failed: The name :1.9 was not provided by any .service files"
                .into(),
        )]),
        ..Default::default()
    });
    let gone_client = AtspiClient::new(gone_transport);
    assert_eq!(
        gone_client
            .inspect_sensitivity(Some(LogicalPoint { x: 10.0, y: 10.0 }), geom, None, &cancel)
            .await
            .unwrap(),
        TargetSensitivity::Normal
    );
}

#[tokio::test]
async fn computer_desktop_atspi_cu3_hardening_regressions() {
    let cancel = CancellationToken::new();
    let geom = DisplayGeometry::from_logical(0.0, 0.0, 800, 600, 1.0).unwrap();
    let app_ref = AtspiObjectRef {
        bus_name: ":1.77".into(),
        path: "/org/a11y/atspi/accessible/root".into(),
    };
    let frame_ref = AtspiObjectRef {
        bus_name: ":1.77".into(),
        path: "/frame".into(),
    };
    let pw_ref = AtspiObjectRef {
        bus_name: ":1.77".into(),
        path: "/pw".into(),
    };
    let vis_states = vec![(1u32 << STATE_VISIBLE) | (1u32 << STATE_SHOWING) | (1u32 << STATE_ENABLED)];
    let items = vec![
        AtspiCacheItem {
            obj: app_ref.clone(),
            parent: None,
            children: vec![frame_ref.clone()],
            child_count: Some(1),
            index_in_parent: 0,
            interfaces: Vec::new(),
            name: "gtk4app".into(),
            role: ROLE_APPLICATION,
            states: Vec::new(),
        },
        AtspiCacheItem {
            obj: frame_ref.clone(),
            parent: Some(app_ref.clone()),
            children: vec![pw_ref.clone()],
            child_count: Some(1),
            index_in_parent: 0,
            interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
            name: "HiddenOrOffscreen".into(),
            role: ROLE_FRAME,
            states: vis_states.clone(),
        },
        AtspiCacheItem {
            obj: pw_ref.clone(),
            parent: Some(frame_ref.clone()),
            children: Vec::new(),
            child_count: Some(0),
            index_in_parent: 0,
            interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
            name: "Secret".into(),
            role: ROLE_PASSWORD_TEXT,
            states: vis_states,
        },
    ];
    let sole_main_win = vec![WindowInfo {
        window_id: "0x101".into(),
        title: "Main".into(),
        app_id: Some("gtk4app".into()),
        x: 50,
        y: 60,
        width: 400,
        height: 300,
        focused: true,
    }];
    let gtk4 = Some(AtspiToolkitInfo {
        name: "GTK".into(),
        version: "4.24.1".into(),
    });

    // 1. i32::MIN (G_MININT) frame_e1 origin must not overflow/panic and must
    //    be treated as offscreen (not projected onto the sole viewable window).
    let gmin_transport = Arc::new(DynamicFakeAtspi {
        apps: vec![app_ref.clone()],
        initial_items: items.clone(),
        toolkit: gtk4.clone(),
        extents: BTreeMap::from([
            ("/frame".into(), AtspiExtents { x: 0, y: 0, width: 400, height: 300 }),
            ("/pw".into(), AtspiExtents { x: 0, y: 0, width: 300, height: 200 }),
        ]),
        window_extents: BTreeMap::from([
            (
                "/frame".into(),
                AtspiExtents { x: i32::MIN, y: i32::MIN, width: 400, height: 300 },
            ),
            ("/pw".into(), AtspiExtents { x: 10, y: 20, width: 300, height: 200 }),
        ]),
        ..Default::default()
    });
    let gmin_client = AtspiClient::new(gmin_transport);
    let gmin_snap = gmin_client
        .snapshot(
            geom,
            TargetInfo { untrusted: true, ..Default::default() },
            SnapshotOptions { max_nodes: 50, max_bytes: 4096, interactive_only: false },
            &cancel,
        )
        .await
        .unwrap();
    let pw_ref_id = gmin_snap
        .tree_text
        .lines()
        .find(|l| l.contains("password_text"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let gmin_err = gmin_client
        .resolve_ref(&pw_ref_id, geom, Some(&sole_main_win), &cancel)
        .await
        .expect_err("i32::MIN frame origin must fail as offscreen");
    assert!(
        gmin_err.contains("offscreen") || gmin_err.contains("empty bounds"),
        "unexpected i32::MIN error: {gmin_err}"
    );
    assert_eq!(
        gmin_client
            .inspect_sensitivity(
                Some(LogicalPoint { x: 100.0, y: 100.0 }),
                geom,
                Some(&sole_main_win),
                &cancel,
            )
            .await
            .unwrap(),
        TargetSensitivity::Normal
    );

    // 2. Hidden 0x0 GTK4 frame must not project stale child PasswordEntry
    //    bounds onto the sole viewable Main window via tier 6.
    let hidden_transport = Arc::new(DynamicFakeAtspi {
        apps: vec![app_ref.clone()],
        initial_items: items.clone(),
        toolkit: gtk4,
        extents: BTreeMap::from([
            ("/frame".into(), AtspiExtents { x: 0, y: 0, width: 0, height: 0 }),
            ("/pw".into(), AtspiExtents { x: 0, y: 0, width: 300, height: 200 }),
        ]),
        window_extents: BTreeMap::from([
            ("/frame".into(), AtspiExtents { x: 0, y: 0, width: 0, height: 0 }),
            ("/pw".into(), AtspiExtents { x: 0, y: 0, width: 300, height: 200 }),
        ]),
        ..Default::default()
    });
    let hidden_client = AtspiClient::new(hidden_transport);
    assert_eq!(
        hidden_client
            .inspect_sensitivity(
                Some(LogicalPoint { x: 100.0, y: 100.0 }),
                geom,
                Some(&sole_main_win),
                &cancel,
            )
            .await
            .unwrap(),
        TargetSensitivity::Normal,
        "hidden 0x0 GTK4 frame must not shadow Main window"
    );

    // 3. BusctlTransport::get_toolkit_info must propagate transient errors and
    //    malformed JSON (never swallowing into Ok(None)), while returning
    //    Ok(None) on unknown-object/interface/property or peer-gone errors.
    #[cfg(unix)]
    {
        let rt = RuntimeDir::create().unwrap();
        let mode_file = rt.tmp_dir().join("mode");
        let shim = rt.tmp_dir().join("fake-busctl");
        let script = format!(
            "#!/bin/sh\n\
             mode=$(cat '{mode}')\n\
             case \"$mode\" in\n\
               timeout) echo 'Call failed: Connection timed out' >&2; exit 1 ;;\n\
               bad_json) printf 'not-json' ;;\n\
               bad_ver_json)\n\
                 case \"$*\" in\n\
                   *ToolkitName*) printf '{{\"type\":\"s\",\"data\":\"GTK\"}}' ;;\n\
                   *Version*) printf '{{broken' ;;\n\
                 esac ;;\n\
               ver_timeout)\n\
                 case \"$*\" in\n\
                   *ToolkitName*) printf '{{\"type\":\"s\",\"data\":\"GTK\"}}' ;;\n\
                   *Version*) echo 'Call failed: Connection timed out' >&2; exit 1 ;;\n\
                 esac ;;\n\
               unknown_prop) echo 'Call failed: org.freedesktop.DBus.Error.UnknownProperty: No such property' >&2; exit 1 ;;\n\
               peer_gone) echo 'Call failed: The name :1.77 was not provided by any .service files' >&2; exit 1 ;;\n\
               gtk4)\n\
                 case \"$*\" in\n\
                   *ToolkitName*) printf '{{\"type\":\"s\",\"data\":\"GTK\"}}' ;;\n\
                   *Version*) printf '{{\"type\":\"s\",\"data\":\"4.24.1\"}}' ;;\n\
                 esac ;;\n\
             esac\n",
            mode = mode_file.display()
        );
        write_executable_script(&shim, &script, 0o700);
        let env_spec = SessionEnvSpec::from_runtime(&rt, SessionDisplayEnv::None, None);
        let busctl = BusctlTransport::new(
            shim,
            format!("unix:path={}", rt.tmp_dir().join("bus.sock").display()),
            env_spec,
        );

        for bad in ["timeout", "bad_json", "bad_ver_json", "ver_timeout"] {
            std::fs::write(&mode_file, bad).unwrap();
            let res = busctl.get_toolkit_info(&app_ref, &cancel).await;
            assert!(res.is_err(), "mode '{bad}' must return Err, got {res:?}");
        }
        for absent in ["unknown_prop", "peer_gone"] {
            std::fs::write(&mode_file, absent).unwrap();
            assert_eq!(
                busctl.get_toolkit_info(&app_ref, &cancel).await.unwrap(),
                None,
                "mode '{absent}' must return Ok(None)"
            );
        }
        std::fs::write(&mode_file, "gtk4").unwrap();
        assert_eq!(
            busctl.get_toolkit_info(&app_ref, &cancel).await.unwrap(),
            Some(AtspiToolkitInfo {
                name: "GTK".into(),
                version: "4.24.1".into(),
            })
        );
    }

    // 4. AtspiClient::toolkit_info_for_bus must not cache transient errors,
    //    and must cache Ok(None) on unknown-property errors.
    struct FlakyToolkitAtspi {
        inner: DynamicFakeAtspi,
        responses: Mutex<Vec<Result<Option<AtspiToolkitInfo>, String>>>,
        calls: Mutex<usize>,
    }
    #[async_trait]
    impl AtspiTransport for FlakyToolkitAtspi {
        async fn list_apps(&self, c: &CancellationToken) -> Result<Vec<AtspiObjectRef>, String> {
            self.inner.list_apps(c).await
        }
        async fn get_children(&self, o: &AtspiObjectRef, c: &CancellationToken) -> Result<Vec<AtspiObjectRef>, String> {
            self.inner.get_children(o, c).await
        }
        async fn get_cache_items(&self, b: &str, c: &CancellationToken) -> Result<Vec<AtspiCacheItem>, String> {
            self.inner.get_cache_items(b, c).await
        }
        async fn register_event(&self, e: &str, c: &CancellationToken) -> Result<(), String> {
            self.inner.register_event(e, c).await
        }
        async fn get_extents(&self, o: &AtspiObjectRef, c: &CancellationToken) -> Result<AtspiExtents, String> {
            self.inner.get_extents(o, c).await
        }
        async fn get_window_extents(&self, o: &AtspiObjectRef, c: &CancellationToken) -> Result<AtspiExtents, String> {
            self.inner.get_window_extents(o, c).await
        }
        async fn get_toolkit_info(&self, _a: &AtspiObjectRef, _c: &CancellationToken) -> Result<Option<AtspiToolkitInfo>, String> {
            *self.calls.lock().unwrap() += 1;
            self.responses.lock().unwrap().remove(0)
        }
    }
    let moved_win = vec![WindowInfo {
        window_id: "0x102".into(),
        title: "HiddenOrOffscreen".into(),
        app_id: Some("gtk4app".into()),
        x: 200,
        y: 200,
        width: 400,
        height: 300,
        focused: true,
    }];
    let flaky = Arc::new(FlakyToolkitAtspi {
        inner: DynamicFakeAtspi {
            apps: vec![app_ref.clone()],
            initial_items: items,
            extents: BTreeMap::from([
                ("/frame".into(), AtspiExtents { x: 0, y: 0, width: 400, height: 300 }),
                ("/pw".into(), AtspiExtents { x: 0, y: 0, width: 100, height: 40 }),
            ]),
            window_extents: BTreeMap::from([
                ("/frame".into(), AtspiExtents { x: 0, y: 0, width: 400, height: 300 }),
                ("/pw".into(), AtspiExtents { x: 0, y: 0, width: 100, height: 40 }),
            ]),
            ..Default::default()
        },
        responses: Mutex::new(vec![
            Err("command timed out after 3000 ms".into()),
            Ok(Some(AtspiToolkitInfo { name: "GTK".into(), version: "4.24.1".into() })),
        ]),
        calls: Mutex::new(0),
    });
    let flaky_client = AtspiClient::new(Arc::clone(&flaky) as Arc<dyn AtspiTransport>);
    assert!(flaky_client
        .inspect_sensitivity(Some(LogicalPoint { x: 250.0, y: 220.0 }), geom, Some(&moved_win), &cancel)
        .await
        .is_err());
    assert_eq!(
        flaky_client
            .inspect_sensitivity(Some(LogicalPoint { x: 250.0, y: 220.0 }), geom, Some(&moved_win), &cancel)
            .await
            .unwrap(),
        TargetSensitivity::Credential
    );
    assert_eq!(*flaky.calls.lock().unwrap(), 2);

    let unknown_prop = Arc::new(FlakyToolkitAtspi {
        inner: DynamicFakeAtspi {
            apps: vec![app_ref],
            initial_items: flaky.inner.initial_items.clone(),
            extents: flaky.inner.extents.clone(),
            window_extents: flaky.inner.window_extents.clone(),
            ..Default::default()
        },
        responses: Mutex::new(vec![Err(
            "busctl exited 1: org.freedesktop.DBus.Error.UnknownProperty: ToolkitName".into(),
        )]),
        calls: Mutex::new(0),
    });
    let unknown_client = AtspiClient::new(Arc::clone(&unknown_prop) as Arc<dyn AtspiTransport>);
    for _ in 0..2 {
        assert_eq!(
            unknown_client
                .inspect_sensitivity(Some(LogicalPoint { x: 20.0, y: 20.0 }), geom, Some(&moved_win), &cancel)
                .await
                .unwrap(),
            TargetSensitivity::Credential
        );
    }
    assert_eq!(*unknown_prop.calls.lock().unwrap(), 1);
}

// --- Hermetic fake X11 server ---

#[derive(Debug, Default)]
struct FakeX11State {
    width: u16,
    height: u16,
    cookie: Vec<u8>,
    events: Vec<(u8, u8, i16, i16)>,
    remaps: Vec<(u8, u32)>,
    focused: u32,
    connections: usize,
    motion_count: usize,
    drop_on_motion: Option<usize>,
    hang_on_keycode: Option<u8>,
}

struct FakeX11Connector(Arc<Mutex<FakeX11State>>);

#[async_trait]
impl X11Connector for FakeX11Connector {
    async fn connect(&self, _cancel: &CancellationToken) -> Result<Box<dyn AsyncByteStream>, String> {
        let (cli, srv) = tokio::io::duplex(256 * 1024);
        let st = Arc::clone(&self.0);
        tokio::spawn(serve_fake_x11(srv, st));
        Ok(Box::new(cli))
    }
}

fn build_fake_x11_setup(width: u16, height: u16) -> Vec<u8> {
    let mut body = vec![0u8; 32];
    body[20] = 1; // numRoots
    body[21] = 1; // numFormats
    body[22] = 0; // LSBFirst
    body[26] = 8; // minKeyCode
    body[27] = 160; // maxKeyCode
    // Pixmap format: depth 24, bpp 32, pad 32
    body.extend_from_slice(&[24, 32, 32, 0, 0, 0, 0, 0]);
    // Screen 0 (40 bytes)
    let mut scr = [0u8; 40];
    scr[0..4].copy_from_slice(&0x100u32.to_le_bytes());
    scr[20..22].copy_from_slice(&width.to_le_bytes());
    scr[22..24].copy_from_slice(&height.to_le_bytes());
    scr[32..36].copy_from_slice(&0x21u32.to_le_bytes());
    scr[38] = 24;
    scr[39] = 1;
    body.extend_from_slice(&scr);
    // Depth 24 with 1 visual
    body.extend_from_slice(&[24, 0, 1, 0, 0, 0, 0, 0]);
    // Visual 0x21 TrueColor BGRX
    let mut vis = [0u8; 24];
    vis[0..4].copy_from_slice(&0x21u32.to_le_bytes());
    vis[4] = 4;
    vis[5] = 8;
    vis[8..12].copy_from_slice(&0x00ff_0000u32.to_le_bytes());
    vis[12..16].copy_from_slice(&0x0000_ff00u32.to_le_bytes());
    vis[16..20].copy_from_slice(&0x0000_00ffu32.to_le_bytes());
    body.extend_from_slice(&vis);
    body
}

async fn serve_fake_x11(mut s: tokio::io::DuplexStream, st: Arc<Mutex<FakeX11State>>) {
    let mut hdr = [0u8; 12];
    if s.read_exact(&mut hdr).await.is_err() {
        return;
    }
    let nlen = usize::from(u16::from_le_bytes([hdr[6], hdr[7]]));
    let dlen = usize::from(u16::from_le_bytes([hdr[8], hdr[9]]));
    let mut name = vec![0u8; pad4(nlen)];
    let mut data = vec![0u8; pad4(dlen)];
    if s.read_exact(&mut name).await.is_err() || s.read_exact(&mut data).await.is_err() {
        return;
    }
    let (ok, w, h) = {
        let mut g = st.lock().unwrap();
        g.connections += 1;
        let auth_ok = &name[..nlen] == b"MIT-MAGIC-COOKIE-1" && data[..dlen] == g.cookie;
        (auth_ok, g.width, g.height)
    };
    if !ok {
        let reason = b"bad cookie\0\0";
        let prefix = [0, 10, 11, 0, 0, 0, 3, 0];
        let _ = s.write_all(&prefix).await;
        let _ = s.write_all(reason).await;
        return;
    }
    let body = build_fake_x11_setup(w, h);
    let mut prefix = [1u8, 0, 11, 0, 0, 0, 0, 0];
    prefix[6..8].copy_from_slice(&((body.len() / 4) as u16).to_le_bytes());
    if s.write_all(&prefix).await.is_err() || s.write_all(&body).await.is_err() {
        return;
    }

    let mut seq: u16 = 0;
    loop {
        let mut rh = [0u8; 4];
        if s.read_exact(&mut rh).await.is_err() {
            return;
        }
        seq = seq.wrapping_add(1);
        let op = rh[0];
        let detail = rh[1];
        let words = usize::from(u16::from_le_bytes([rh[2], rh[3]]));
        let mut rest = vec![0u8; words.saturating_sub(1) * 4];
        if !rest.is_empty() && s.read_exact(&mut rest).await.is_err() {
            return;
        }
        let mut rep = [0u8; 32];
        rep[0] = 1;
        rep[2..4].copy_from_slice(&seq.to_le_bytes());
        match op {
            98 => {
                // QueryExtension -> XTEST opcode 132
                rep[8] = 1;
                rep[9] = 132;
                let _ = s.write_all(&rep).await;
            }
            132 if detail == 0 => {
                rep[1] = 2;
                rep[8..10].copy_from_slice(&1u16.to_le_bytes());
                let _ = s.write_all(&rep).await;
            }
            132 if detail == 2 => {
                let ev_ty = rest[0];
                let ev_det = rest[1];
                let rx = i16::from_le_bytes([rest[20], rest[21]]);
                let ry = i16::from_le_bytes([rest[22], rest[23]]);
                let (drop_now, hang_now) = {
                    let mut g = st.lock().unwrap();
                    g.events.push((ev_ty, ev_det, rx, ry));
                    let mut d = false;
                    if ev_ty == X11_EV_MOTION_NOTIFY {
                        g.motion_count += 1;
                        if g.drop_on_motion == Some(g.motion_count) {
                            g.drop_on_motion = None;
                            d = true;
                        }
                    }
                    let mut h = false;
                    if ev_ty == X11_EV_KEY_PRESS && g.hang_on_keycode == Some(ev_det) {
                        g.hang_on_keycode = None;
                        h = true;
                    }
                    (d, h)
                };
                if drop_now {
                    return;
                }
                if hang_now {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    return;
                }
            }
            101 => {
                // GetKeyboardMapping: 8..=160 (153 keycodes), 2 syms each.
                let count = 153usize;
                let mut syms = vec![0u32; count * 2];
                let mut set = |kc: u8, s0: u32, s1: u32| {
                    let i = usize::from(kc - 8) * 2;
                    syms[i] = s0;
                    syms[i + 1] = s1;
                };
                set(10, XK_SHIFT_L, 0);
                set(11, XK_CONTROL_L, 0);
                set(12, XK_ALT_L, 0);
                set(13, XK_SUPER_L, 0);
                set(14, XK_RETURN, 0);
                set(15, XK_BACKSPACE, 0);
                set(16, XK_SPACE, 0);
                for b in b'a'..=b'z' {
                    set(20 + (b - b'a'), u32::from(b), u32::from(b.to_ascii_uppercase()));
                }
                // 150..=160 remain unused scratch slots.
                rep[1] = 2;
                rep[4..8].copy_from_slice(&(syms.len() as u32).to_le_bytes());
                let _ = s.write_all(&rep).await;
                let mut raw = Vec::with_capacity(syms.len() * 4);
                for v in syms {
                    raw.extend_from_slice(&v.to_le_bytes());
                }
                let _ = s.write_all(&raw).await;
            }
            100 => {
                let kc = rest[0];
                let sym = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]);
                st.lock().unwrap().remaps.push((kc, sym));
            }
            16 => {
                // InternAtom -> 0 (bare Xvfb without WM)
                let _ = s.write_all(&rep).await;
            }
            43 => {
                let foc = st.lock().unwrap().focused;
                rep[8..12].copy_from_slice(&foc.to_le_bytes());
                let _ = s.write_all(&rep).await;
            }
            42 => {
                let wid = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
                st.lock().unwrap().focused = wid;
            }
            12 | 25 => {}
            14 => {
                let wid = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
                rep[1] = 24;
                let (gw, gh) = if wid == 0x100 { (w, h) } else { (120, 80) };
                rep[16..18].copy_from_slice(&gw.to_le_bytes());
                rep[18..20].copy_from_slice(&gh.to_le_bytes());
                let _ = s.write_all(&rep).await;
            }
            40 => {
                // TranslateCoordinates -> sameScreen=1, dstX=0, dstY=0
                rep[1] = 1;
                let _ = s.write_all(&rep).await;
            }
            3 => {
                rep[4..8].copy_from_slice(&3u32.to_le_bytes());
                rep[26] = 2; // IsViewable
                let _ = s.write_all(&rep).await;
                let _ = s.write_all(&[0u8; 12]).await;
            }
            15 => {
                let kids = [0x201u32, 0x202u32];
                rep[4..8].copy_from_slice(&2u32.to_le_bytes());
                rep[16..18].copy_from_slice(&2u16.to_le_bytes());
                let _ = s.write_all(&rep).await;
                for k in kids {
                    let _ = s.write_all(&k.to_le_bytes()).await;
                }
            }
            20 => {
                let wid = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
                let prop = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]);
                let bytes: &[u8] = match (wid, prop) {
                    (0x201, 39) => b"Alpha",
                    (0x202, 39) => b"Beta",
                    (0x201, 67) => b"alpha\0AlphaApp\0",
                    _ => &[],
                };
                if !bytes.is_empty() {
                    let padded = pad4(bytes.len());
                    rep[1] = 8;
                    rep[4..8].copy_from_slice(&((padded / 4) as u32).to_le_bytes());
                    rep[8..12].copy_from_slice(&31u32.to_le_bytes());
                    rep[16..20].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
                    let _ = s.write_all(&rep).await;
                    let mut buf = vec![0u8; padded];
                    buf[..bytes.len()].copy_from_slice(bytes);
                    let _ = s.write_all(&buf).await;
                } else {
                    let _ = s.write_all(&rep).await;
                }
            }
            73 => {
                // GetImage: dark blue background, green patch in [w/2..w, h/2..h]
                let mut raw = vec![0u8; usize::from(w) * usize::from(h) * 4];
                for y in 0..usize::from(h) {
                    for x in 0..usize::from(w) {
                        let o = (y * usize::from(w) + x) * 4;
                        if x >= usize::from(w) / 2 && y >= usize::from(h) / 2 {
                            raw[o..o + 4].copy_from_slice(&[0x30, 0xd0, 0x10, 0]);
                        } else {
                            raw[o..o + 4].copy_from_slice(&[0x80, 0x20, 0x10, 0]);
                        }
                    }
                }
                rep[1] = 24;
                rep[4..8].copy_from_slice(&((raw.len() / 4) as u32).to_le_bytes());
                let _ = s.write_all(&rep).await;
                let _ = s.write_all(&raw).await;
            }
            _ => return,
        }
    }
}

struct PrebuiltFactory(Mutex<Vec<Arc<dyn DisplayBackend>>>);

#[async_trait]
impl BackendFactory for PrebuiltFactory {
    async fn open(
        &self,
        _req: BackendOpenRequest,
        _cancel: &CancellationToken,
    ) -> Result<Arc<dyn DisplayBackend>, String> {
        self.0
            .lock()
            .unwrap()
            .pop()
            .ok_or_else(|| "no prebuilt backend".into())
    }
}

#[tokio::test]
async fn computer_desktop_fake_x11_session_roundtrip_and_recovery() {
    let cookie = generate_xauth_cookie().unwrap();
    let bad_cookie = generate_xauth_cookie().unwrap();
    // Fractional scale 1.75: logical 400x200 -> physical 700x350.
    let state = Arc::new(Mutex::new(FakeX11State {
        width: 700,
        height: 350,
        cookie: cookie.data().to_vec(),
        focused: 0x201,
        ..Default::default()
    }));
    let connector: Arc<dyn X11Connector> = Arc::new(FakeX11Connector(Arc::clone(&state)));
    let cancel = CancellationToken::new();

    // Bad cookie is rejected fail-closed.
    let bad_stream = connector.connect(&cancel).await.unwrap();
    assert!(X11Connection::handshake(
        bad_stream,
        Some(&bad_cookie),
        Duration::from_secs(1),
        &cancel
    )
    .await
    .is_err());

    let driver = X11Driver::connect(
        X11DriverOptions {
            connector,
            auth: Some(cookie),
            display_label: "x11://:12345".into(),
            scale_factor: 1.75,
            explicit_logical: Some((400, 200)),
            timeout: Duration::from_millis(400),
        },
        &cancel,
    )
    .await
    .unwrap();

    // Attach fake AT-SPI with a password field at physical [0..50, 0..50].
    let vis = state_bits(&[STATE_ENABLED, STATE_VISIBLE, STATE_SHOWING, STATE_FOCUSABLE]);
    let atspi = AtspiClient::new(Arc::new(FakeAtspi {
        items: vec![AtspiCacheItem {
            obj: AtspiObjectRef {
                bus_name: ":1.5".into(),
                path: "/pw".into(),
            },
            parent: None,
            children: Vec::new(),
            child_count: Some(0),
            index_in_parent: 0,
            interfaces: vec![ATSPI_IFACE_COMPONENT.into()],
            name: "Secret".into(),
            role: ROLE_PASSWORD_TEXT,
            states: vis,
        }],
        extents: BTreeMap::from([(
            "/pw".into(),
            AtspiExtents {
                x: 0,
                y: 0,
                width: 50,
                height: 50,
            },
        )]),
    }));

    let policy = PolicyHandle::default();
    let backend = Arc::new(DesktopBackend::from_transport(
        DesktopDriver::X11,
        DesktopTransport::X11(Box::new(driver)),
        Some(atspi),
        false,
        policy.clone(),
    ));
    let cfg = ComputerConfig {
        action_timeout_ms: 400,
        settle_ms: 0,
        ..Default::default()
    };
    let mgr = SessionManager::with_factory(
        cfg,
        None,
        policy.clone(),
        Arc::new(PrebuiltFactory(Mutex::new(vec![backend]))),
    );
    let ctx = CallContext {
        principal: Some("agent:worker".into()),
        turn: 7,
        cancel: CancellationToken::new(),
        is_subagent: false,
    };

    let open = mgr
        .handle_session(desktop_session_args(SessionAction::Open), &ctx)
        .await
        .unwrap();
    assert!(open.untrusted);
    assert!(policy.is_turn_tainted(7));

    // Snapshot is nonced-framed and clicking password field is blocked.
    let snap = mgr.handle_snapshot(SnapshotArgs::default(), &ctx).await.unwrap();
    assert!(snap.text.contains(&format!("<{UNTRUSTED_TAG} nonce=\"")));
    let mut pw_click = blank_act(ActKind::Click);
    pw_click.target_ref = Some("@e1".into());
    assert!(mgr.handle_act(pw_click, &ctx).await.is_err());

    // Screenshot + zoom + fractional-scale crop-relative click.
    let shot = mgr
        .handle_screenshot(
            ScreenshotArgs {
                draw_cursor: Some(false),
                ..Default::default()
            },
            &ctx,
        )
        .await
        .unwrap();
    let img = decode_first_png(&shot.parts);
    assert_eq!((img.width(), img.height()), (700, 350));
    assert_eq!(*img.get_pixel(10, 10), Rgba([0x10, 0x20, 0x80, 255]));
    assert_eq!(*img.get_pixel(500, 250), Rgba([0x10, 0xd0, 0x30, 255]));

    let zoom = mgr
        .handle_zoom(
            ZoomArgs {
                session_id: None,
                x1: 500.0,
                y1: 500.0,
                x2: 1000.0,
                y2: 1000.0,
                refresh: false,
                format: None,
                draw_cursor: Some(false),
            },
            &ctx,
        )
        .await
        .unwrap();
    let zv: Value = serde_json::from_str(&zoom.text).unwrap();
    let zid = zv["zoom_id"].as_str().unwrap().to_string();
    let zimg = decode_first_png(&zoom.parts);
    assert_eq!((zimg.width(), zimg.height()), (350, 175));
    assert_eq!(*zimg.get_pixel(0, 0), Rgba([0x10, 0xd0, 0x30, 255]));

    let mut zclick = blank_act(ActKind::Click);
    zclick.x = Some(500.0);
    zclick.y = Some(500.0);
    zclick.coord_space = Some(CoordSpace::Zoom);
    zclick.zoom_id = Some(zid);
    mgr.handle_act(zclick, &ctx).await.unwrap();
    {
        let evs = &state.lock().unwrap().events;
        // Crop [350..700, 175..350] center -> (350+175, 175+88) = (525, 263).
        assert!(evs.contains(&(X11_EV_MOTION_NOTIFY, 0, 525, 263)), "{evs:?}");
        assert!(evs.contains(&(X11_EV_BUTTON_PRESS, 1, 0, 0)));
        assert!(evs.contains(&(X11_EV_BUTTON_RELEASE, 1, 0, 0)));
    }

    // Move, double/triple/right click, scroll, type (ASCII + shifted + Unicode), wait.
    state.lock().unwrap().events.clear();
    let mut mv = blank_act(ActKind::Move);
    mv.x = Some(400.0);
    mv.y = Some(400.0);
    mgr.handle_act(mv, &ctx).await.unwrap();
    let mut dclick = blank_act(ActKind::DoubleClick);
    dclick.x = Some(500.0);
    dclick.y = Some(500.0);
    mgr.handle_act(dclick, &ctx).await.unwrap();
    let mut tclick = blank_act(ActKind::TripleClick);
    tclick.x = Some(500.0);
    tclick.y = Some(500.0);
    mgr.handle_act(tclick, &ctx).await.unwrap();
    let mut rclick = blank_act(ActKind::RightClick);
    rclick.x = Some(500.0);
    rclick.y = Some(500.0);
    mgr.handle_act(rclick, &ctx).await.unwrap();
    let mut scroll = blank_act(ActKind::Scroll);
    scroll.delta_y = Some(240.0);
    scroll.delta_x = Some(-120.0);
    mgr.handle_act(scroll, &ctx).await.unwrap();
    let mut ty = blank_act(ActKind::Type);
    ty.text = Some("aBλ".into());
    let ty_out = mgr.handle_act(ty, &ctx).await.unwrap();
    assert!(!ty_out.text.contains("aBλ"), "must not echo typed text");
    assert!(ty_out.text.contains("\"typed_chars\":3"));
    let mut wait = blank_act(ActKind::Wait);
    wait.wait_ms = Some(10);
    mgr.handle_act(wait, &ctx).await.unwrap();
    {
        let g = state.lock().unwrap();
        assert!(g.events.contains(&(X11_EV_MOTION_NOTIFY, 0, 280, 140)));
        assert_eq!(
            g.events.iter().filter(|e| **e == (X11_EV_BUTTON_PRESS, 1, 0, 0)).count(),
            5
        );
        assert_eq!(
            g.events.iter().filter(|e| **e == (X11_EV_BUTTON_RELEASE, 1, 0, 0)).count(),
            5
        );
        assert!(g.events.contains(&(X11_EV_BUTTON_PRESS, 3, 0, 0)));
        assert_eq!(
            g.events.iter().filter(|e| **e == (X11_EV_BUTTON_PRESS, 5, 0, 0)).count(),
            2
        );
        assert_eq!(
            g.events.iter().filter(|e| **e == (X11_EV_BUTTON_PRESS, 6, 0, 0)).count(),
            1
        );
        assert!(g.remaps.contains(&(160, 0x0100_03bb)), "{:?}", g.remaps);
        assert!(g.events.contains(&(X11_EV_KEY_PRESS, 160, 0, 0)));
        assert!(g.events.contains(&(X11_EV_KEY_RELEASE, 160, 0, 0)));
    }

    // Clipboard chord & middle-click blocked on desktop by default.
    let mut mid = blank_act(ActKind::Click);
    mid.x = Some(500.0);
    mid.y = Some(500.0);
    mid.button = Some(MouseButton::Middle);
    assert!(mgr.handle_act(mid, &ctx).await.is_err());
    let mut paste = blank_act(ActKind::Key);
    paste.key = Some("Control+v".into());
    assert!(mgr.handle_act(paste, &ctx).await.is_err());

    // Window list and focus.
    let wins = mgr
        .handle_session(desktop_session_args(SessionAction::ListWindows), &ctx)
        .await
        .unwrap();
    assert!(wins.untrusted && wins.text.contains("Alpha") && wins.text.contains("Beta"));
    let mut foc_args = desktop_session_args(SessionAction::FocusWindow);
    foc_args.window_id = Some("0x202".into());
    let foc = mgr.handle_session(foc_args, &ctx).await.unwrap();
    assert!(foc.text.contains("Beta"));

    // Mid-drag connection drop with Shift held -> reconnects & releases button then Shift!
    {
        let mut g = state.lock().unwrap();
        g.events.clear();
        g.motion_count = 0;
        // Motion 1: move(from), Motion 2: pointer_down move(from), Motion 3: drag step 1 -> drop!
        g.drop_on_motion = Some(3);
    }
    let mut drag = blank_act(ActKind::Drag);
    drag.x = Some(200.0);
    drag.y = Some(200.0);
    drag.to_x = Some(800.0);
    drag.to_y = Some(800.0);
    drag.steps = Some(4);
    drag.modifiers = vec![KeyModifier::Shift];
    assert!(mgr.handle_act(drag, &ctx).await.is_err());
    {
        let evs = &state.lock().unwrap().events;
        let btn_up = evs
            .iter()
            .position(|e| *e == (X11_EV_BUTTON_RELEASE, 1, 0, 0))
            .expect("button released after reconnect");
        let shift_up = evs
            .iter()
            .position(|e| *e == (X11_EV_KEY_RELEASE, 10, 0, 0))
            .expect("Shift released after reconnect");
        assert!(btn_up < shift_up, "expected LIFO release, got {evs:?}");
    }

    // Mid-chord timeout (Control+k hangs on 'k' = keycode 30) -> reconnects & releases k then Ctrl!
    {
        let mut g = state.lock().unwrap();
        g.events.clear();
        g.hang_on_keycode = Some(20 + (b'k' - b'a'));
    }
    let mut chord = blank_act(ActKind::Key);
    chord.key = Some("Control+k".into());
    assert!(mgr.handle_act(chord, &ctx).await.is_err());
    {
        let evs = &state.lock().unwrap().events;
        let k_up = evs
            .iter()
            .position(|e| *e == (X11_EV_KEY_RELEASE, 30, 0, 0))
            .expect("k released after timeout");
        let ctrl_up = evs
            .iter()
            .position(|e| *e == (X11_EV_KEY_RELEASE, 11, 0, 0))
            .expect("Control released after timeout");
        assert!(k_up < ctrl_up, "expected LIFO release, got {evs:?}");
    }

    // Pause/takeover freeze blocks agent actions, captures, and window ops.
    let tk = mgr
        .control(None, ControlAction::Takeover, Some("SSO"), Some("human:owner"))
        .await
        .unwrap();
    assert_eq!(tk.state, SessionState::Takeover);
    assert!(mgr.handle_screenshot(ScreenshotArgs::default(), &ctx).await.is_err());
    assert!(mgr
        .handle_session(desktop_session_args(SessionAction::ListWindows), &ctx)
        .await
        .is_err());
    assert!(mgr.handle_act(blank_act(ActKind::Wait), &ctx).await.is_err());
    assert!(mgr
        .control(None, ControlAction::Resume, None, Some("agent:worker"))
        .await
        .is_err());
    mgr.control(None, ControlAction::Resume, None, Some("human:owner"))
        .await
        .unwrap();

    // Rolling keep_last_screenshots = 3 pruning across 6 desktop captures.
    let mut user = Message::user("inspect");
    user.parts.push(Part::InlineData {
        mime_type: "image/png".into(),
        data_base64: B64.encode(b"user-img"),
    });
    let mut msgs = vec![user];
    for i in 1..=6 {
        let s = mgr.handle_screenshot(ScreenshotArgs::default(), &ctx).await.unwrap();
        let id = format!("d-{i}");
        msgs.push(Message {
            role: "model".into(),
            calls: vec![ToolCall {
                id: id.clone(),
                name: "computer_screenshot".into(),
                args: json!({}),
                signature: None,
            }],
            ..Default::default()
        });
        msgs.push(Message {
            role: "tool".into(),
            results: vec![ToolResult {
                id,
                name: "computer_screenshot".into(),
                output: Ok(s.text),
                parts: s.parts,
            }],
            ..Default::default()
        });
    }
    let pruned = prune_computer_screenshots(&msgs, 3);
    assert_eq!((pruned.pruned_count, pruned.remaining_count), (3, 3));
    let out_msgs = pruned.messages.unwrap();
    assert_eq!(out_msgs.len(), 13);
    assert_eq!(count_computer_inline_frames(&out_msgs), 3);
    assert!(matches!(out_msgs[0].parts[0], Part::InlineData { .. }));

    // Close after reconnect without re-typing Unicode: driver-level dirty_scratch
    // still restores keycode 160 to NoSymbol on the attached/reconnected server.
    mgr.shutdown_all().await;
    assert!(
        state.lock().unwrap().remaps.contains(&(160, 0)),
        "expected scratch keycode 160 restored after reconnect, got {:?}",
        state.lock().unwrap().remaps
    );
}

// --- Hermetic fake Wayland compositor ---

#[derive(Debug, Default)]
struct FakeWlState {
    advertise_vpm: bool,
    ops: Vec<(u16, Vec<u32>)>,
}

struct FakeWlConnector(Arc<Mutex<FakeWlState>>);

#[async_trait]
impl X11Connector for FakeWlConnector {
    async fn connect(&self, _cancel: &CancellationToken) -> Result<Box<dyn AsyncByteStream>, String> {
        let (cli, srv) = tokio::io::duplex(64 * 1024);
        let st = Arc::clone(&self.0);
        tokio::spawn(serve_fake_wayland(srv, st));
        Ok(Box::new(cli))
    }
}

async fn serve_fake_wayland(mut s: tokio::io::DuplexStream, st: Arc<Mutex<FakeWlState>>) {
    let mut reg_id = 0u32;
    let mut mgr_id = 0u32;
    let mut ptr_id = 0u32;
    loop {
        let mut hdr = [0u8; 8];
        if s.read_exact(&mut hdr).await.is_err() {
            return;
        }
        let obj = u32::from_ne_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let w1 = u32::from_ne_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let size = (w1 >> 16) as usize;
        let op = (w1 & 0xffff) as u16;
        let mut body = vec![0u8; size - 8];
        if !body.is_empty() && s.read_exact(&mut body).await.is_err() {
            return;
        }
        if obj == WL_DISPLAY_ID && op == 1 {
            reg_id = u32::from_ne_bytes(body[0..4].try_into().unwrap());
            let mut p = Vec::new();
            p.extend_from_slice(&1u32.to_ne_bytes());
            push_wl_string(&mut p, WL_IFACE_OUTPUT);
            p.extend_from_slice(&2u32.to_ne_bytes());
            let _ = s.write_all(&encode_wl_message(reg_id, 0, &p).unwrap()).await;
            if st.lock().unwrap().advertise_vpm {
                let mut p2 = Vec::new();
                p2.extend_from_slice(&2u32.to_ne_bytes());
                push_wl_string(&mut p2, WL_IFACE_VIRTUAL_POINTER_MGR);
                p2.extend_from_slice(&2u32.to_ne_bytes());
                let _ = s.write_all(&encode_wl_message(reg_id, 0, &p2).unwrap()).await;
            }
        } else if obj == WL_DISPLAY_ID && op == 0 {
            let cb = u32::from_ne_bytes(body[0..4].try_into().unwrap());
            let _ = s
                .write_all(&encode_wl_message(cb, 0, &0u32.to_ne_bytes()).unwrap())
                .await;
        } else if obj == reg_id && op == 0 {
            let mut pos = 4;
            let iface = read_wl_string(&body, &mut pos).unwrap();
            pos += 4; // version
            let new_id = u32::from_ne_bytes(body[pos..pos + 4].try_into().unwrap());
            if iface == WL_IFACE_OUTPUT {
                let mut mp = Vec::new();
                for v in [1u32, 600, 400, 60_000] {
                    mp.extend_from_slice(&v.to_ne_bytes());
                }
                let _ = s.write_all(&encode_wl_message(new_id, 1, &mp).unwrap()).await;
                let _ = s
                    .write_all(&encode_wl_message(new_id, 3, &2u32.to_ne_bytes()).unwrap())
                    .await;
            } else if iface == WL_IFACE_VIRTUAL_POINTER_MGR {
                mgr_id = new_id;
            }
        } else if obj == mgr_id && op == 0 {
            ptr_id = u32::from_ne_bytes(body[4..8].try_into().unwrap());
        } else if obj == ptr_id {
            let words = body
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_ne_bytes)
                .collect();
            st.lock().unwrap().ops.push((op, words));
        }
    }
}

#[tokio::test]
async fn computer_desktop_fake_wayland_driver_and_stdin_wtype() {
    let cancel = CancellationToken::new();
    // Compositor without zwlr_virtual_pointer_manager_v1 fails closed.
    let no_vpm = FakeWlConnector(Arc::new(Mutex::new(FakeWlState {
        advertise_vpm: false,
        ops: Vec::new(),
    })));
    let err = match WaylandPointerClient::connect(
        no_vpm.connect(&cancel).await.unwrap(),
        Duration::from_secs(1),
        &cancel,
    )
    .await
    {
        Ok(_) => panic!("expected missing virtual pointer error"),
        Err(e) => e,
    };
    assert!(err.contains(ERR_BACKEND_UNAVAILABLE), "{err}");
    assert_eq!(to_wl_fixed(1.5), 384);

    #[cfg(unix)]
    {
        use impromptu_computer::desktop::wayland_proto::{WaylandDriver, WaylandDriverOptions};
        use impromptu_computer::encode_png_bytes;

        let rt = RuntimeDir::create().unwrap();
        let png_path = rt.root().join("frame.png");
        let img = RgbaImage::from_pixel(600, 400, Rgba([9, 88, 77, 255]));
        std::fs::write(&png_path, encode_png_bytes(&img).unwrap()).unwrap();
        let log_path = rt.root().join("wtype.log");

        let grim = rt.root().join("fake-grim");
        write_executable_script(
            &grim,
            &format!("#!/bin/sh\nexec cat '{}'\n", png_path.display()),
            0o755,
        );

        let wtype = rt.root().join("fake-wtype");
        write_executable_script(
            &wtype,
            &format!(
                "#!/bin/sh\n{{\n  printf 'ARGS:%s|WD:%s|DISP:%s|IN:' \"$*\" \"$WAYLAND_DISPLAY\" \"${{DISPLAY:-}}\"\n  cat\n  printf '\\n'\n}} >> '{}'\n",
                log_path.display()
            ),
            0o755,
        );

        let wl_state = Arc::new(Mutex::new(FakeWlState {
            advertise_vpm: true,
            ops: Vec::new(),
        }));
        let env_spec = SessionEnvSpec::from_runtime(
            &rt,
            SessionDisplayEnv::Wayland {
                wayland_display: Some("wayland-0".into()),
                xdg_runtime_dir_override: None,
                headless_wlroots: false,
                swaysock: None,
            },
            None,
        );
        let driver = WaylandDriver::connect(
            WaylandDriverOptions {
                connector: Arc::new(FakeWlConnector(Arc::clone(&wl_state))),
                display_label: "wayland://wayland-0".into(),
                grim_bin: grim,
                wtype_bin: wtype,
                env_spec,
                namespace: NamespaceMode::None,
                private_x11_dir: rt.x11_dir().to_path_buf(),
                initial_geometry: DisplayGeometry::from_logical(0.0, 0.0, 400, 267, 1.5).unwrap(),
                explicit_logical: Some((400, 267)),
                timeout: Duration::from_secs(2),
            },
            &cancel,
        )
        .await
        .unwrap();

        let (cap, geom, target) = driver.capture(&cancel).await.unwrap();
        assert_eq!((geom.physical_width, geom.physical_height), (600, 400));
        assert_eq!(*cap.get_pixel(0, 0), Rgba([9, 88, 77, 255]));
        assert!(target.untrusted);

        driver
            .pointer_button(LogicalPoint { x: 200.0, y: 0.0 }, MouseButton::Left, true, &cancel)
            .await
            .unwrap();
        driver
            .pointer_button(LogicalPoint { x: 200.0, y: 0.0 }, MouseButton::Left, false, &cancel)
            .await
            .unwrap();
        driver
            .scroll(LogicalPoint { x: 200.0, y: 0.0 }, 0.0, 240.0, &cancel)
            .await
            .unwrap();
        driver.key_down("Control", &[KeyModifier::Control], &cancel).await.unwrap();
        driver
            .key_down(
                "Shift",
                &[KeyModifier::Control, KeyModifier::Shift],
                &cancel,
            )
            .await
            .unwrap();
        driver
            .key_down("a", &[KeyModifier::Control, KeyModifier::Shift], &cancel)
            .await
            .unwrap();
        driver
            .key_up("a", &[KeyModifier::Control, KeyModifier::Shift], &cancel)
            .await
            .unwrap();
        driver
            .key_up("Shift", &[KeyModifier::Control], &cancel)
            .await
            .unwrap();
        driver.key_up("Control", &[], &cancel).await.unwrap();
        driver.insert_text("secret-stdin-text", &cancel).await.unwrap();
        driver.close().await;
        tokio::time::sleep(Duration::from_millis(20)).await;

        let ops = wl_state.lock().unwrap().ops.clone();
        assert!(ops.iter().any(|(op, w)| *op == 1 && w[1..5] == [300, 0, 600, 400]), "{ops:?}");
        assert!(ops.iter().any(|(op, w)| *op == 2 && w[1..3] == [EVDEV_BTN_LEFT, 1]));
        assert!(ops.iter().any(|(op, w)| *op == 2 && w[1..3] == [EVDEV_BTN_LEFT, 0]));
        assert!(ops.iter().any(|(op, w)| *op == 7 && w[1] == 0 && w[3] == 2));
        assert!(ops.iter().any(|(op, _)| *op == 8), "expected destroy");

        let log = std::fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(
            lines,
            vec![
                "ARGS:-M ctrl|WD:wayland-0|DISP:|IN:",
                "ARGS:-M ctrl -M shift|WD:wayland-0|DISP:|IN:",
                "ARGS:-M ctrl -M shift -P a|WD:wayland-0|DISP:|IN:",
                "ARGS:-p a|WD:wayland-0|DISP:|IN:",
                "ARGS:-M ctrl|WD:wayland-0|DISP:|IN:",
                "ARGS:-m ctrl|WD:wayland-0|DISP:|IN:",
                "ARGS:-|WD:wayland-0|DISP:|IN:secret-stdin-text",
            ],
            "unexpected multi-modifier wtype sequence: {log}"
        );
        assert!(!log.contains("ARGS:secret-stdin-text"));

        // geometry_for_physical drops mismatched explicit_logical (e.g. cage 1280x720 default)
        // while preserving exact fractional-scale logical size within ±1 px.
        let cage_geom = geometry_for_physical(1280, 720, 1.0, Some((640, 480))).unwrap();
        assert_eq!(
            (cage_geom.logical_width, cage_geom.logical_height, cage_geom.physical_width, cage_geom.physical_height),
            (1280, 720, 1280, 720)
        );
        let frac_geom = geometry_for_physical(600, 400, 1.5, Some((400, 267))).unwrap();
        assert_eq!(
            (frac_geom.logical_width, frac_geom.logical_height, frac_geom.physical_width, frac_geom.physical_height),
            (400, 267, 600, 400)
        );

        // Weston lacks zwlr_* and is rejected fail-closed by probe and open.
        #[cfg(target_os = "linux")]
        {
            let fake_weston = rt.root().join("weston");
            write_executable_script(&fake_weston, "#!/bin/sh\nexit 1\n", 0o755);
            let wcfg = ComputerConfig {
                wayland_compositor_bin: Some(fake_weston.to_string_lossy().into_owned()),
                grim_bin: Some(rt.root().join("fake-grim").to_string_lossy().into_owned()),
                wtype_bin: Some(rt.root().join("fake-wtype").to_string_lossy().into_owned()),
                desktop_network_namespace: false,
                ..Default::default()
            };
            let p = impromptu_computer::probe_desktop(&wcfg).await;
            assert!(!p.wayland_available);
            let wmgr = SessionManager::new(wcfg, None, PolicyHandle::default());
            let mut wargs = desktop_session_args(SessionAction::Open);
            wargs.driver = Some(DesktopDriver::Wayland);
            let werr = wmgr
                .handle_session(wargs, &CallContext::default())
                .await
                .unwrap_err();
            assert!(werr.contains(ERR_BACKEND_UNAVAILABLE), "{werr}");
            assert!(werr.contains("weston"), "{werr}");
        }
    }
}

#[cfg(not(target_os = "linux"))]
#[tokio::test]
async fn computer_desktop_non_linux_fails_closed() {
    let mgr = SessionManager::new(ComputerConfig::default(), None, PolicyHandle::default());
    let err = mgr
        .handle_session(desktop_session_args(SessionAction::Open), &CallContext::default())
        .await
        .unwrap_err();
    assert!(err.contains(ERR_BACKEND_UNAVAILABLE), "{err}");
}

// --- Live Linux Xvfb E2E tests ---

#[cfg(target_os = "linux")]
mod live_xvfb {
    use super::*;
    use impromptu_computer::desktop::atspi::find_atspi_bins;
    use impromptu_computer::desktop::isolation::{
        find_executable, probe_namespace_mode, XauthCookie,
    };
    use impromptu_computer::{
        find_xvfb_bin, DesktopOpenOptions, HeldInputTracker, RPC_VERSION,
    };
    use impromptu_core::plugin::{
        ToolCallResult, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    use tokio::net::{TcpListener, UnixStream};

    fn is_pgid_alive(pid: u32) -> bool {
        nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid as i32), None).is_ok()
    }

    fn find_oop_bin() -> PathBuf {
        if let Some(bin) = option_env!("CARGO_BIN_EXE_impromptu-computer") {
            let p = PathBuf::from(bin);
            if p.is_file() {
                return p.canonicalize().unwrap_or(p);
            }
        }
        if let (Some(rel), Some(srcdir)) = (
            option_env!("IMP_COMPUTER_BIN_REL"),
            std::env::var_os("TEST_SRCDIR"),
        ) {
            let base = PathBuf::from(srcdir);
            if let Some(ws) = std::env::var_os("TEST_WORKSPACE") {
                let p = base.join(ws).join(rel);
                if p.is_file() {
                    return p.canonicalize().unwrap_or(p);
                }
            }
            let p = base.join(rel);
            if p.is_file() {
                return p.canonicalize().unwrap_or(p);
            }
        }
        panic!("cannot locate compiled impromptu-computer binary");
    }

    /// Minimal X11 observer client that creates colored mapped windows, sets
    /// `WM_NAME`/`CLIPBOARD` selection ownership, and records real X11 events.
    struct X11Observer {
        stream: UnixStream,
        seq: u16,
        root: u32,
        rid_base: u32,
        next_rid: u32,
        events: Vec<[u8; 32]>,
    }

    impl X11Observer {
        async fn connect(sock: &Path, cookie: &XauthCookie) -> Self {
            let mut stream = UnixStream::connect(sock).await.unwrap();
            let name = cookie.name().as_bytes();
            let data = cookie.data();
            let mut req = vec![b'l', 0, 11, 0, 0, 0];
            req.extend_from_slice(&(name.len() as u16).to_le_bytes());
            req.extend_from_slice(&(data.len() as u16).to_le_bytes());
            req.extend_from_slice(&0u16.to_le_bytes());
            req.extend_from_slice(name);
            req.resize(12 + pad4(name.len()), 0);
            req.extend_from_slice(data);
            req.resize(12 + pad4(name.len()) + pad4(data.len()), 0);
            stream.write_all(&req).await.unwrap();
            let mut prefix = [0u8; 8];
            stream.read_exact(&mut prefix).await.unwrap();
            assert_eq!(prefix[0], 1, "observer X11 auth failed");
            let mut body = vec![0u8; usize::from(u16::from_le_bytes([prefix[6], prefix[7]])) * 4];
            stream.read_exact(&mut body).await.unwrap();
            let rid_base = u32::from_le_bytes(body[4..8].try_into().unwrap());
            let vlen = usize::from(u16::from_le_bytes([body[16], body[17]]));
            let nfmt = usize::from(body[21]);
            let s_off = 32 + pad4(vlen) + nfmt * 8;
            let root = u32::from_le_bytes(body[s_off..s_off + 4].try_into().unwrap());
            Self {
                stream,
                seq: 0,
                root,
                rid_base,
                next_rid: 1,
                events: Vec::new(),
            }
        }

        async fn send(&mut self, req: &[u8]) -> u16 {
            self.seq = self.seq.wrapping_add(1);
            self.stream.write_all(req).await.unwrap();
            self.stream.flush().await.unwrap();
            self.seq
        }

        async fn wait_reply(&mut self, want: u16) -> [u8; 32] {
            loop {
                let mut hdr = [0u8; 32];
                self.stream.read_exact(&mut hdr).await.unwrap();
                match hdr[0] {
                    0 => panic!("observer X11 error code={} major={}", hdr[1], hdr[10]),
                    1 => {
                        let seq = u16::from_le_bytes([hdr[2], hdr[3]]);
                        let extra = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize * 4;
                        if extra > 0 {
                            let mut buf = vec![0u8; extra];
                            self.stream.read_exact(&mut buf).await.unwrap();
                        }
                        if seq == want {
                            return hdr;
                        }
                    }
                    _ => self.events.push(hdr),
                }
            }
        }

        async fn sync(&mut self) {
            let seq = self.send(&[43, 0, 1, 0]).await;
            self.wait_reply(seq).await;
        }

        async fn create_window(
            &mut self,
            rect: (i16, i16, u16, u16),
            bg_rgb: u32,
            title: &str,
        ) -> u32 {
            let wid = self.rid_base | self.next_rid;
            self.next_rid += 1;
            // CreateWindow (op 1): CWBackPixel (0x2) | CWEventMask (0x800)
            let ev_mask: u32 = 0x1 | 0x2 | 0x4 | 0x8 | 0x40; // Key/Button/PointerMotion
            let mut req = [0u8; 40];
            req[0] = 1;
            req[2..4].copy_from_slice(&10u16.to_le_bytes());
            req[4..8].copy_from_slice(&wid.to_le_bytes());
            req[8..12].copy_from_slice(&self.root.to_le_bytes());
            req[12..14].copy_from_slice(&rect.0.to_le_bytes());
            req[14..16].copy_from_slice(&rect.1.to_le_bytes());
            req[16..18].copy_from_slice(&rect.2.to_le_bytes());
            req[18..20].copy_from_slice(&rect.3.to_le_bytes());
            req[22..24].copy_from_slice(&1u16.to_le_bytes()); // InputOutput
            req[28..32].copy_from_slice(&0x0802u32.to_le_bytes());
            req[32..36].copy_from_slice(&bg_rgb.to_le_bytes());
            req[36..40].copy_from_slice(&ev_mask.to_le_bytes());
            self.send(&req).await;

            // ChangeProperty WM_NAME (op 18, atom 39, type STRING 31)
            let tb = title.as_bytes();
            let total = 24 + pad4(tb.len());
            let mut pr = vec![0u8; total];
            pr[0] = 18;
            pr[2..4].copy_from_slice(&((total / 4) as u16).to_le_bytes());
            pr[4..8].copy_from_slice(&wid.to_le_bytes());
            pr[8..12].copy_from_slice(&39u32.to_le_bytes());
            pr[12..16].copy_from_slice(&31u32.to_le_bytes());
            pr[16] = 8;
            pr[20..24].copy_from_slice(&(tb.len() as u32).to_le_bytes());
            pr[24..24 + tb.len()].copy_from_slice(tb);
            self.send(&pr).await;

            // MapWindow (op 8)
            let mut mr = [8u8, 0, 2, 0, 0, 0, 0, 0];
            mr[4..8].copy_from_slice(&wid.to_le_bytes());
            self.send(&mr).await;
            self.sync().await;
            wid
        }

        async fn intern_atom(&mut self, name: &str) -> u32 {
            let b = name.as_bytes();
            let total = 8 + pad4(b.len());
            let mut req = vec![0u8; total];
            req[0] = 16;
            req[2..4].copy_from_slice(&((total / 4) as u16).to_le_bytes());
            req[4..6].copy_from_slice(&(b.len() as u16).to_le_bytes());
            req[8..8 + b.len()].copy_from_slice(b);
            let seq = self.send(&req).await;
            let rep = self.wait_reply(seq).await;
            u32::from_le_bytes(rep[8..12].try_into().unwrap())
        }

        async fn set_selection_owner(&mut self, owner: u32, selection: u32) {
            let mut req = [0u8; 16];
            req[0] = 22;
            req[2..4].copy_from_slice(&4u16.to_le_bytes());
            req[4..8].copy_from_slice(&owner.to_le_bytes());
            req[8..12].copy_from_slice(&selection.to_le_bytes());
            self.send(&req).await;
            self.sync().await;
        }

        async fn get_selection_owner(&mut self, selection: u32) -> u32 {
            let mut req = [23u8, 0, 2, 0, 0, 0, 0, 0];
            req[4..8].copy_from_slice(&selection.to_le_bytes());
            let seq = self.send(&req).await;
            let rep = self.wait_reply(seq).await;
            u32::from_le_bytes(rep[8..12].try_into().unwrap())
        }

        async fn drain_events(&mut self) -> Vec<[u8; 32]> {
            self.sync().await;
            std::mem::take(&mut self.events)
        }
    }

    async fn open_live_x11(
        cfg: &ComputerConfig,
        policy: &PolicyHandle,
        size: (u32, u32, f64),
    ) -> Arc<DesktopBackend> {
        Arc::new(
            DesktopBackend::open(
                DesktopOpenOptions {
                    mode: SessionMode::Isolated,
                    driver: DesktopDriver::X11,
                    attached_endpoint: None,
                    app_cmd: Vec::new(),
                    viewport_width: size.0,
                    viewport_height: size.1,
                    device_scale_factor: size.2,
                    override_attached_viewport: false,
                    config: cfg.clone(),
                    policy: policy.clone(),
                },
                &CancellationToken::new(),
            )
            .await
            .expect("open live Xvfb session"),
        )
    }

    #[tokio::test]
    async fn computer_desktop_live_xvfb_e2e() {
        let require = std::env::var("IMP_REQUIRE_XVFB").is_ok_and(|v| v == "1" || v == "true");
        let Some(xvfb) = find_xvfb_bin(None) else {
            assert!(!require, "IMP_REQUIRE_XVFB=1: Xvfb binary not found");
            eprintln!("[desktop_test] skipping live Xvfb test: Xvfb not installed");
            return;
        };
        let ns = probe_namespace_mode(true).await;
        let use_netns = ns.isolates_network();
        if !use_netns {
            assert!(
                !require,
                "IMP_REQUIRE_XVFB=1: user/mount/network namespace isolation unavailable"
            );
            // Verify default desktop_network_namespace = true fails closed.
            let fail_cfg = ComputerConfig {
                xvfb_bin: Some(xvfb.to_string_lossy().into_owned()),
                desktop_network_namespace: true,
                ..Default::default()
            };
            let err = match DesktopBackend::open(
                DesktopOpenOptions {
                    mode: SessionMode::Isolated,
                    driver: DesktopDriver::X11,
                    attached_endpoint: None,
                    app_cmd: Vec::new(),
                    viewport_width: 320,
                    viewport_height: 240,
                    device_scale_factor: 1.0,
                    override_attached_viewport: false,
                    config: fail_cfg,
                    policy: PolicyHandle::default(),
                },
                &CancellationToken::new(),
            )
            .await
            {
                Ok(_) => panic!("expected fail-closed netns error"),
                Err(e) => e,
            };
            assert!(err.contains(ERR_BACKEND_UNAVAILABLE), "{err}");
            if !Path::new("/tmp/.X11-unix").is_dir() {
                eprintln!("[desktop_test] skipping live Xvfb test: no netns and no /tmp/.X11-unix");
                return;
            }
        }

        let sleep_bin = find_executable(None, &["sleep"], &["/usr/bin/sleep", "/bin/sleep"]);
        let env_bin = find_executable(
            None,
            &["printenv", "env"],
            &["/usr/bin/printenv", "/bin/printenv", "/usr/bin/env", "/bin/env"],
        );
        let readlink_bin =
            find_executable(None, &["readlink"], &["/usr/bin/readlink", "/bin/readlink"]);
        let mut allowed_apps = Vec::new();
        if let Some(ref s) = sleep_bin {
            allowed_apps.push(s.to_string_lossy().into_owned());
        }
        if let Some(ref e) = env_bin {
            allowed_apps.push(e.to_string_lossy().into_owned());
        }
        if let Some(ref r) = readlink_bin {
            allowed_apps.push(r.to_string_lossy().into_owned());
        }

        let has_atspi = find_atspi_bins(None).is_some();
        let cfg_a = ComputerConfig {
            xvfb_bin: Some(xvfb.to_string_lossy().into_owned()),
            desktop_network_namespace: use_netns,
            desktop_atspi: true,
            settle_ms: 80,
            ..Default::default()
        };
        let cfg_b = ComputerConfig {
            desktop_atspi: false,
            settle_ms: 0,
            ..cfg_a.clone()
        };
        let policy = PolicyHandle::new(ComputerPolicyConfig {
            allow_desktop_apps: allowed_apps.clone(),
            ..Default::default()
        });
        let cancel = CancellationToken::new();

        // 1. Open two concurrent isolated sessions (A at 1.5x -> 600x360, B at 1x -> 320x240).
        let sess_a = open_live_x11(&cfg_a, &policy, (400, 240, 1.5)).await;
        let sess_b = open_live_x11(&cfg_b, &policy, (320, 240, 1.0)).await;
        let rt_a = sess_a.runtime_dir().unwrap().to_path_buf();
        let rt_b = sess_b.runtime_dir().unwrap().to_path_buf();
        let sock_a = sess_a.display_socket_path().unwrap().to_path_buf();
        let sock_b = sess_b.display_socket_path().unwrap().to_path_buf();
        let xa_a = sess_a.xauthority_path().unwrap().to_path_buf();
        let xa_b = sess_b.xauthority_path().unwrap().to_path_buf();
        let dnum_a = sess_a.display_number().unwrap();
        let dnum_b = sess_b.display_number().unwrap();
        assert_ne!(rt_a, rt_b);
        assert_ne!(sock_a, sock_b);
        assert_eq!(std::fs::metadata(&rt_a).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(&xa_a).unwrap().permissions().mode() & 0o777, 0o600);
        if use_netns {
            assert!(sess_a.namespace_mode().isolates_network());
            assert!(!Path::new(&format!("/tmp/.X11-unix/X{dnum_a}")).exists());
            assert!(!Path::new(&format!("/tmp/.X{dnum_a}-lock")).exists());
        }
        let cookie_a = read_xauthority_file(&xa_a, Some(dnum_a)).unwrap().unwrap();
        let cookie_b = read_xauthority_file(&xa_b, Some(dnum_b)).unwrap().unwrap();
        assert_ne!(cookie_a.data(), cookie_b.data());

        // Unauthenticated and cross-session cookie connections are rejected by Xvfb.
        for bad in [None, Some(&cookie_b)] {
            let s = UnixStream::connect(&sock_a).await.unwrap();
            assert!(X11Connection::handshake(Box::new(s), bad, Duration::from_secs(2), &cancel)
                .await
                .is_err());
        }

        // Verify scrubbed env inside managed session A.
        if let Some(ref e) = env_bin {
            let out = sess_a
                .run_in_session(
                    &[e.to_string_lossy().into_owned()],
                    None,
                    Duration::from_secs(3),
                    &cancel,
                )
                .await
                .unwrap();
            assert_eq!(out.code, 0);
            let txt = String::from_utf8_lossy(&out.stdout);
            assert!(txt.contains(&format!("DISPLAY=:{dnum_a}\n")));
            assert!(txt.contains(&format!("XAUTHORITY={}\n", xa_a.display())));
            assert!(!txt.contains("WAYLAND_DISPLAY="));
            assert!(!txt.contains("SSH_AUTH_SOCK="));
            assert!(!txt.contains(&hex::encode(cookie_a.data())));
        }
        // Verify distinct network namespace when namespace isolation is active.
        if use_netns {
            if let (Some(ref r), Ok(host_ns)) =
                (&readlink_bin, std::fs::read_link("/proc/self/ns/net"))
            {
                let out = sess_a
                    .run_in_session(
                        &[
                            r.to_string_lossy().into_owned(),
                            "/proc/self/ns/net".into(),
                        ],
                        None,
                        Duration::from_secs(3),
                        &cancel,
                    )
                    .await
                    .unwrap();
                assert_eq!(out.code, 0);
                let child_ns = String::from_utf8_lossy(&out.stdout).trim().to_string();
                assert!(!child_ns.is_empty());
                assert_ne!(child_ns, host_ns.to_string_lossy());
            }
        }

        // Create colored windows on A and B.
        let mut obs_a = X11Observer::connect(&sock_a, &cookie_a).await;
        let win_a1 = obs_a
            .create_window((0, 0, 600, 360), 0x0011_2233, "WinA-Main")
            .await;
        let win_a2 = obs_a
            .create_window((300, 180, 300, 180), 0x0000_dc3c, "WinA-Green")
            .await;
        let mut obs_b = X11Observer::connect(&sock_b, &cookie_b).await;
        let _win_b = obs_b
            .create_window((0, 0, 320, 240), 0x00cc_1122, "WinB-Red")
            .await;

        // Clipboard isolation: set CLIPBOARD owner on A; B must see 0.
        let clip_a = obs_a.intern_atom("CLIPBOARD").await;
        let clip_b = obs_b.intern_atom("CLIPBOARD").await;
        obs_a.set_selection_owner(win_a1, clip_a).await;
        assert_eq!(obs_a.get_selection_owner(clip_a).await, win_a1);
        assert_eq!(obs_b.get_selection_owner(clip_b).await, 0);

        // Drive session A through SessionManager.
        let mgr_a = SessionManager::with_factory(
            cfg_a.clone(),
            None,
            policy.clone(),
            Arc::new(PrebuiltFactory(Mutex::new(vec![Arc::clone(&sess_a) as _]))),
        );
        let ctx = CallContext {
            principal: Some("agent:worker".into()),
            turn: 1,
            cancel: CancellationToken::new(),
            is_subagent: false,
        };
        let open_a = mgr_a
            .handle_session(desktop_session_args(SessionAction::Open), &ctx)
            .await
            .unwrap();
        assert!(open_a.untrusted);
        assert!(!sess_b.capabilities().accessibility);
        if has_atspi {
            if require {
                assert!(
                    sess_a.capabilities().accessibility,
                    "expected private AT-SPI2 bus to start when AT-SPI2 binaries are installed"
                );
            }
            if sess_a.capabilities().accessibility {
                let snap = mgr_a.handle_snapshot(SnapshotArgs::default(), &ctx).await.unwrap();
                assert!(snap.untrusted && snap.text.contains(&format!("<{UNTRUSTED_TAG} nonce=\"")));
            }
        }

        // Screenshot + zoom + cursor overlay.
        let shot_a = mgr_a
            .handle_screenshot(
                ScreenshotArgs {
                    draw_cursor: Some(false),
                    ..Default::default()
                },
                &ctx,
            )
            .await
            .unwrap();
        let img_a = decode_first_png(&shot_a.parts);
        assert_eq!((img_a.width(), img_a.height()), (600, 360));
        assert_eq!(*img_a.get_pixel(50, 50), Rgba([0x11, 0x22, 0x33, 255]));
        assert_eq!(*img_a.get_pixel(450, 270), Rgba([0x00, 0xdc, 0x3c, 255]));

        let cap_b = sess_b.capture(&cancel).await.unwrap();
        assert_eq!(*cap_b.image.get_pixel(50, 50), Rgba([0xcc, 0x11, 0x22, 255]));

        let zoom_a = mgr_a
            .handle_zoom(
                ZoomArgs {
                    session_id: None,
                    x1: 500.0,
                    y1: 500.0,
                    x2: 1000.0,
                    y2: 1000.0,
                    refresh: false,
                    format: None,
                    draw_cursor: Some(false),
                },
                &ctx,
            )
            .await
            .unwrap();
        let zimg_a = decode_first_png(&zoom_a.parts);
        assert_eq!((zimg_a.width(), zimg_a.height()), (300, 180));
        assert_eq!(*zimg_a.get_pixel(10, 10), Rgba([0x00, 0xdc, 0x3c, 255]));

        // Window list & focus.
        let wins = mgr_a
            .handle_session(desktop_session_args(SessionAction::ListWindows), &ctx)
            .await
            .unwrap();
        assert!(wins.text.contains("WinA-Main") && wins.text.contains("WinA-Green"));
        let mut foc = desktop_session_args(SessionAction::FocusWindow);
        foc.window_id = Some(format!("0x{win_a2:x}"));
        mgr_a.handle_session(foc, &ctx).await.unwrap();

        // Pointer/key/drag/scroll round-trip on A.
        let _ = obs_a.drain_events().await;
        let _ = obs_b.drain_events().await;
        let mut click = blank_act(ActKind::DoubleClick);
        click.x = Some(750.0);
        click.y = Some(750.0);
        mgr_a.handle_act(click, &ctx).await.unwrap();

        let mut probe_a = X11Connection::handshake(
            Box::new(UnixStream::connect(&sock_a).await.unwrap()),
            Some(&cookie_a),
            Duration::from_secs(2),
            &cancel,
        )
        .await
        .unwrap();
        let ptr = probe_a.query_pointer(Duration::from_secs(2), &cancel).await.unwrap();
        assert_eq!((ptr.root_x, ptr.root_y, ptr.mask), (450, 270, 0));

        // Cursor overlay visibly marks (450, 270).
        let shot_cur = mgr_a
            .handle_screenshot(
                ScreenshotArgs {
                    draw_cursor: Some(true),
                    ..Default::default()
                },
                &ctx,
            )
            .await
            .unwrap();
        assert_ne!(
            *decode_first_png(&shot_cur.parts).get_pixel(450, 270),
            Rgba([0x00, 0xdc, 0x3c, 255])
        );

        let mut drag = blank_act(ActKind::Drag);
        drag.x = Some(600.0);
        drag.y = Some(600.0);
        drag.to_x = Some(800.0);
        drag.to_y = Some(800.0);
        drag.steps = Some(3);
        mgr_a.handle_act(drag, &ctx).await.unwrap();

        let mut scroll = blank_act(ActKind::Scroll);
        scroll.delta_y = Some(120.0);
        mgr_a.handle_act(scroll, &ctx).await.unwrap();

        let mut ty = blank_act(ActKind::Type);
        ty.text = Some("Hiλ".into());
        mgr_a.handle_act(ty, &ctx).await.unwrap();

        let mut key = blank_act(ActKind::Key);
        key.key = Some("Control+a".into());
        mgr_a.handle_act(key, &ctx).await.unwrap();

        let evs_a = obs_a.drain_events().await;
        assert!(evs_a.iter().any(|e| (e[0] & 0x7f) == X11_EV_MOTION_NOTIFY));
        assert!(
            evs_a
                .iter()
                .filter(|e| (e[0] & 0x7f) == X11_EV_BUTTON_PRESS && e[1] == 1)
                .count()
                >= 3
        );
        assert!(evs_a
            .iter()
            .any(|e| (e[0] & 0x7f) == X11_EV_BUTTON_PRESS && e[1] == 5));
        assert!(evs_a.iter().any(|e| (e[0] & 0x7f) == X11_EV_KEY_PRESS));
        assert!(evs_a.iter().any(|e| (e[0] & 0x7f) == X11_EV_KEY_RELEASE));

        // Session B received ZERO input events from session A's actions.
        let evs_b = obs_b.drain_events().await;
        assert!(
            evs_b.iter().all(|e| !matches!(e[0] & 0x7f, 2..=6)),
            "session B leaked events from A: {evs_b:?}"
        );

        // Verify live modifier/button release via HeldInputTracker + QueryPointer/QueryKeymap.
        let mut held = HeldInputTracker::default();
        let pt = LogicalPoint { x: 200.0, y: 120.0 };
        held.record_modifier_down(KeyModifier::Shift);
        sess_a.key_down("Shift", &[KeyModifier::Shift], &cancel).await.unwrap();
        held.record_button_down(MouseButton::Left, pt);
        sess_a
            .pointer_down(pt, MouseButton::Left, 1, &[KeyModifier::Shift], &cancel)
            .await
            .unwrap();
        let ptr_held = probe_a.query_pointer(Duration::from_secs(2), &cancel).await.unwrap();
        assert_ne!(ptr_held.mask, 0, "expected Shift+Button1 held");
        let errs = held
            .release_all(sess_a.as_ref(), Duration::from_secs(1))
            .await;
        assert!(errs.is_empty(), "{errs:?}");
        let ptr_free = probe_a.query_pointer(Duration::from_secs(2), &cancel).await.unwrap();
        assert_eq!(ptr_free.mask, 0, "stuck pointer/modifier mask");
        let km = probe_a.query_keymap(Duration::from_secs(2), &cancel).await.unwrap();
        assert!(km.iter().all(|&b| b == 0), "stuck key in X11 keymap: {km:?}");

        // 2. Attach to live session B via x11+unix:// and x11://127.0.0.1:<port> (detach-only).
        // Under NamespaceMode::None, sock_b lives in /tmp/.X11-unix outside rt_b.
        let mut att_dirs = vec![rt_b.to_string_lossy().into_owned()];
        if !sock_b.starts_with(&rt_b) {
            if let Some(parent) = sock_b.parent() {
                att_dirs.push(parent.to_string_lossy().into_owned());
            }
        }
        let pid_b = sess_b.managed_pid().unwrap();
        let att_policy = PolicyHandle::new(ComputerPolicyConfig {
            allow_attach: true,
            allow_attach_socket_dirs: att_dirs.clone(),
            ..Default::default()
        });
        let att_mgr = SessionManager::new(cfg_b.clone(), None, att_policy);
        let mut unix_att = desktop_session_args(SessionAction::Open);
        unix_att.mode = Some(SessionMode::Attach);
        unix_att.driver = Some(DesktopDriver::Container);
        unix_att.container_endpoint = Some(format!("x11+unix://{}", sock_b.display()));
        unix_att.xauthority_path = Some(xa_b.to_string_lossy().into_owned());
        att_mgr.handle_session(unix_att, &ctx).await.unwrap();
        let att_shot = att_mgr.handle_screenshot(ScreenshotArgs::default(), &ctx).await.unwrap();
        assert_eq!(
            *decode_first_png(&att_shot.parts).get_pixel(20, 20),
            Rgba([0xcc, 0x11, 0x22, 255])
        );
        att_mgr.shutdown_all().await;
        assert!(is_pgid_alive(pid_b) && sock_b.exists() && xa_b.exists());

        // Loopback TCP-to-Unix bridge (with wildcard Xauthority entry for ephemeral port).
        let wild_xa = rt_b.join("wild.xauth");
        std::fs::write(&wild_xa, encode_xauthority_entry(None, &cookie_b).unwrap().as_slice())
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp_addr = listener.local_addr().unwrap();
        let sock_b_c = sock_b.clone();
        let bridge = tokio::spawn(async move {
            while let Ok((mut tcp, _)) = listener.accept().await {
                if let Ok(mut ux) = UnixStream::connect(&sock_b_c).await {
                    tokio::spawn(async move {
                        let _ = tokio::io::copy_bidirectional(&mut tcp, &mut ux).await;
                    });
                }
            }
        });
        let mut tcp_att = desktop_session_args(SessionAction::Open);
        tcp_att.mode = Some(SessionMode::Attach);
        tcp_att.container_endpoint = Some(format!("x11://{tcp_addr}"));
        tcp_att.xauthority_path = Some(wild_xa.to_string_lossy().into_owned());
        att_mgr.handle_session(tcp_att, &ctx).await.unwrap();
        let tcp_shot = att_mgr.handle_screenshot(ScreenshotArgs::default(), &ctx).await.unwrap();
        assert_eq!(
            *decode_first_png(&tcp_shot.parts).get_pixel(20, 20),
            Rgba([0xcc, 0x11, 0x22, 255])
        );
        att_mgr.shutdown_all().await;
        bridge.abort();
        assert!(is_pgid_alive(pid_b));

        // 3. Idle TTL reaping on session A (with a spawned app child) leaves B intact.
        if let Some(ref s) = sleep_bin {
            sess_a
                .spawn_app(&[s.to_string_lossy().into_owned(), "60".into()])
                .await
                .unwrap();
        }
        let pids_a = sess_a.managed_pids().await;
        assert!(!pids_a.is_empty());
        drop(probe_a);
        drop(obs_a);
        let reaped = mgr_a.reap_idle(Some(Duration::ZERO)).await;
        assert_eq!(reaped.len(), 1);
        for pid in pids_a {
            assert!(!is_pgid_alive(pid), "TTL reap leaked PGID {pid}");
        }
        assert!(!rt_a.exists() && !sock_a.exists() && !xa_a.exists());
        assert!(is_pgid_alive(pid_b), "closing A affected B");

        // 4. Standalone OOP binary: sentinel host-DISPLAY (session B) non-interference,
        //    setup_probe, attach rejection of sentinel, and plugin/shutdown PGID cleanup.
        let _ = obs_b.drain_events().await;
        let oop_tmp = tempfile::tempdir().unwrap();
        let bin = find_oop_bin();
        let mut child = tokio::process::Command::new(&bin)
            .env("DISPLAY", &sock_b)
            .env("XAUTHORITY", &xa_b)
            .env("WAYLAND_DISPLAY", rt_b.join("sentinel-wl"))
            .env("TMPDIR", oop_tmp.path())
            .env("OPENAI_API_KEY", "sentinel-must-not-leak")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let peer = RpcPeer::spawn(
            tokio::io::BufReader::new(child.stdout.take().unwrap()),
            child.stdin.take().unwrap(),
            RpcRegistry::default(),
        );
        let _: Value = peer
            .call(
                METHOD_PLUGIN_HELLO,
                json!({
                    "rpc_version": RPC_VERSION,
                    "agent_id": "oop-desktop",
                    "group_configs": {
                        "computer": {
                            "enabled": true,
                            "config": {
                                "xvfb_bin": xvfb.to_string_lossy(),
                                "desktop_network_namespace": use_netns,
                                "desktop_atspi": false,
                                "settle_ms": 0
                            }
                        },
                        "computer_policy": {
                            "enabled": true,
                            "config": {
                                "allow_attach": true,
                                "allow_attach_socket_dirs": att_dirs,
                                "allow_desktop_apps": allowed_apps
                            }
                        }
                    }
                }),
                None,
                None,
            )
            .await
            .unwrap();

        let probe_res: Value = peer
            .call(METHOD_COMPUTER_SETUP_PROBE, json!({}), None, None)
            .await
            .unwrap();
        assert_eq!(probe_res["ready"], json!(true));
        assert_eq!(probe_res["desktop"]["x11_available"], json!(true));

        // Attaching to the sentinel ambient host DISPLAY must fail closed.
        let host_att: Result<ToolCallResult, _> = peer
            .call_typed(
                METHOD_TOOLS_CALL,
                &json!({
                    "name": "computer_session",
                    "args": {
                        "action": "open",
                        "backend": "desktop",
                        "mode": "attach",
                        "container_endpoint": format!("x11+unix://{}", sock_b.display())
                    },
                    "turn": 1
                }),
                None,
                None,
            )
            .await;
        let host_att_err = match host_att {
            Err(e) => e.to_string(),
            Ok(ok) => panic!("attaching to sentinel host DISPLAY must fail closed, got {ok:?}"),
        };
        assert!(
            host_att_err.contains("ambient host"),
            "expected ambient host denylist error, got: {host_att_err}"
        );

        // Open isolated desktop, click, screenshot, verify sentinel B untouched.
        let oop_open: ToolCallResult = peer
            .call_typed(
                METHOD_TOOLS_CALL,
                &json!({
                    "name": "computer_session",
                    "args": {
                        "action": "open",
                        "backend": "desktop",
                        "viewport_width": 320,
                        "viewport_height": 240
                    },
                    "turn": 1
                }),
                None,
                None,
            )
            .await
            .unwrap();
        let oop_pid = serde_json::from_str::<Value>(&oop_open.text.unwrap()).unwrap()["session"]
            ["managed_pid"]
            .as_u64()
            .unwrap() as u32;
        assert!(is_pgid_alive(oop_pid));
        if oop_tmp.path().as_os_str().len() + 14 <= MAX_RUNTIME_DIR_LEN {
            assert!(
                std::fs::read_dir(oop_tmp.path()).unwrap().count() >= 1,
                "expected OOP desktop runtime dir inside TMPDIR"
            );
        }
        let _: ToolCallResult = peer
            .call_typed(
                METHOD_TOOLS_CALL,
                &json!({
                    "name": "computer_act",
                    "args": { "action": "click", "x": 800.0, "y": 200.0 },
                    "turn": 1
                }),
                None,
                None,
            )
            .await
            .unwrap();
        let sentinel_evs = obs_b.drain_events().await;
        assert!(
            sentinel_evs.iter().all(|e| !matches!(e[0] & 0x7f, 2..=6)),
            "OOP desktop interfered with sentinel host DISPLAY!"
        );

        peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" }))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        peer.close();
        drop(peer);
        let status = tokio::time::timeout(Duration::from_secs(15), child.wait())
            .await
            .expect("OOP exit timeout")
            .unwrap();
        assert!(status.success());
        assert!(!is_pgid_alive(oop_pid), "plugin/shutdown leaked Xvfb PGID {oop_pid}");
        assert_eq!(
            std::fs::read_dir(oop_tmp.path()).unwrap().count(),
            0,
            "plugin/shutdown leaked runtime dir in TMPDIR"
        );

        // 5. Crash cleanup on session B: SIGKILL Xvfb while an app child runs, then close().
        let app_pid = if let Some(ref s) = sleep_bin {
            Some(
                sess_b
                    .spawn_app(&[s.to_string_lossy().into_owned(), "60".into()])
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        drop(obs_b);
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pid_b as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(sess_b.capture(&cancel).await.is_err());
        sess_b.close().await.unwrap();
        assert!(!is_pgid_alive(pid_b));
        if let Some(ap) = app_pid {
            assert!(!is_pgid_alive(ap), "crash close leaked app PGID {ap}");
        }
        assert!(!rt_b.exists() && !sock_b.exists() && !xa_b.exists());
    }

    fn has_python_gtk(py: &Path, version: &str) -> bool {
        let code = format!(
            "import gi; gi.require_version('Gtk', '{version}'); from gi.repository import Gtk"
        );
        std::process::Command::new(py)
            .args(["-c", &code])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    #[tokio::test]
    async fn computer_desktop_live_atspi_gtk_password_gate() {
        let Some(xvfb) = find_xvfb_bin(None) else {
            return;
        };
        if find_atspi_bins(None).is_none() {
            return;
        }
        let Some(py) = find_executable(None, &[], &["/usr/bin/python3"]) else {
            return;
        };
        let has_gtk3 = has_python_gtk(&py, "3.0");
        let has_gtk4 = has_python_gtk(&py, "4.0");
        if !has_gtk3 && !has_gtk4 {
            return;
        }
        let ns = probe_namespace_mode(true).await;
        let use_netns = ns.isolates_network();
        if !use_netns && !Path::new("/tmp/.X11-unix").is_dir() {
            return;
        }

        let py_str = py.to_string_lossy().into_owned();
        let cfg = ComputerConfig {
            xvfb_bin: Some(xvfb.to_string_lossy().into_owned()),
            desktop_network_namespace: use_netns,
            desktop_atspi: true,
            settle_ms: 0,
            ..Default::default()
        };
        let policy = PolicyHandle::new(ComputerPolicyConfig {
            allow_credential_fields: false,
            allow_desktop_apps: vec![py_str.clone()],
            ..Default::default()
        });
        let cancel = CancellationToken::new();
        let ctx = CallContext {
            principal: Some("agent:worker".into()),
            turn: 1,
            cancel: CancellationToken::new(),
            is_subagent: false,
        };

        // 1. Live GTK3: libatk-bridge lazy Cache.GetItems wake-up + password type/click block.
        if has_gtk3 {
            let sess = open_live_x11(&cfg, &policy, (400, 200, 1.0)).await;
            assert!(sess.capabilities().accessibility, "expected live AT-SPI2 for GTK3");
            let script = r#"
import gi
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk
w = Gtk.Window(title='Gtk3Pw')
w.set_default_size(380, 160)
w.move(0, 0)
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
pw = Gtk.Entry()
pw.set_visibility(False)
btn = Gtk.Button(label='OK3')
box.pack_start(pw, False, False, 0)
box.pack_start(btn, False, False, 0)
w.add(box)
w.show_all()
pw.grab_focus()
Gtk.main()
"#;
            sess.spawn_app(&[py_str.clone(), "-c".into(), script.into()])
                .await
                .unwrap();

            let mgr = SessionManager::with_factory(
                cfg.clone(),
                None,
                policy.clone(),
                Arc::new(PrebuiltFactory(Mutex::new(vec![Arc::clone(&sess) as _]))),
            );
            mgr.handle_session(desktop_session_args(SessionAction::Open), &ctx)
                .await
                .unwrap();

            let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
            let mut snap_text = String::new();
            while tokio::time::Instant::now() < deadline {
                let s = mgr.handle_snapshot(SnapshotArgs::default(), &ctx).await.unwrap();
                if s.text.contains("password_text") && s.text.contains("OK3") {
                    snap_text = s.text;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
            assert!(
                snap_text.contains("password_text")
                    && snap_text.contains("[sensitive:credential]")
                    && snap_text.contains("OK3"),
                "GTK3 AT-SPI2 snapshot missing password_text or OK3: {snap_text}"
            );
            let pw_ref = snap_text
                .lines()
                .find(|l| l.contains("password_text"))
                .and_then(|l| l.split_whitespace().find(|t| t.starts_with("@e")))
                .expect("password_text @eN ref")
                .to_string();
            let resolved = sess
                .accessibility()
                .unwrap()
                .resolve_ref(&pw_ref, &cancel)
                .await
                .unwrap();
            let geom = sess.geometry().await.unwrap();
            let norm = geom.logical_to_norm(resolved.center).unwrap();

            // Typing by (x, y) into the live GTK3 password entry MUST be blocked.
            let mut ty_xy = blank_act(ActKind::Type);
            ty_xy.x = Some(norm.x);
            ty_xy.y = Some(norm.y);
            ty_xy.text = Some("pw123".into());
            let err = mgr.handle_act(ty_xy, &ctx).await.unwrap_err();
            assert!(
                err.contains(POLICY_BLOCKED_PREFIX) && err.to_ascii_lowercase().contains("credential"),
                "expected GTK3 password type blocked, got: {err}"
            );
            // Typing without coordinates while password entry is focused MUST also be blocked.
            let mut ty_foc = blank_act(ActKind::Type);
            ty_foc.text = Some("pw123".into());
            let err_foc = mgr.handle_act(ty_foc, &ctx).await.unwrap_err();
            assert!(
                err_foc.contains(POLICY_BLOCKED_PREFIX),
                "expected focused GTK3 password type blocked, got: {err_foc}"
            );

            let pids = sess.managed_pids().await;
            mgr.shutdown_all().await;
            for pid in pids {
                assert!(!is_pgid_alive(pid), "GTK3 test leaked PGID {pid}");
            }
        }

        // 2. Live GTK4: HeaderBar + moved X11 window + phantom-panel lazy expansion
        //    + independent GTK-reported bounds verifying real OK4 click, @eN SECOND
        //    click, and blocked PasswordEntry center & peek-icon clicks.
        if has_gtk4 {
            let sess = open_live_x11(&cfg, &policy, (800, 600, 1.0)).await;
            assert!(sess.capabilities().accessibility, "expected live AT-SPI2 for GTK4");
            let events_path = sess
                .runtime_dir()
                .expect("managed desktop runtime_dir")
                .join("home")
                .join("gtk4_events.jsonl");
            let script = r#"
import ctypes, gi, json, os
gi.require_version('Gtk', '4.0')
from gi.repository import Gtk, GLib

log_path = os.path.join(os.environ['HOME'], 'gtk4_events.jsonl')
def record(entry):
    with open(log_path, 'a', encoding='utf-8') as f:
        f.write(json.dumps(entry) + '\n')

def move_own_x11_window(tx, ty):
    lib = ctypes.CDLL('libX11.so.6')
    vp, ul, ci, cu = ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_uint
    P, br = ctypes.POINTER, ctypes.byref
    ulp, ip, up = P(ul), P(ci), P(cu)
    lib.XOpenDisplay.argtypes, lib.XOpenDisplay.restype = [ctypes.c_char_p], vp
    lib.XDefaultRootWindow.argtypes, lib.XDefaultRootWindow.restype = [vp], ul
    lib.XQueryTree.argtypes, lib.XQueryTree.restype = [vp, ul, ulp, ulp, P(ulp), up], ci
    lib.XGetGeometry.argtypes, lib.XGetGeometry.restype = [vp, ul, ulp, ip, ip, up, up, up, up], ci
    lib.XMoveWindow.argtypes, lib.XMoveWindow.restype = [vp, ul, ci, ci], ci
    lib.XFlush.argtypes, lib.XFlush.restype = [vp], ci
    lib.XSync.argtypes, lib.XSync.restype = [vp, ci], ci
    lib.XFree.argtypes, lib.XFree.restype = [vp], ci
    lib.XCloseDisplay.argtypes, lib.XCloseDisplay.restype = [vp], ci
    d = lib.XOpenDisplay(os.environ['DISPLAY'].encode())
    if not d:
        return
    try:
        root = lib.XDefaultRootWindow(d)
        r_ret, p_ret, kids, n = ul(), ul(), ulp(), cu()
        if lib.XQueryTree(d, root, br(r_ret), br(p_ret), br(kids), br(n)):
            try:
                for i in range(n.value):
                    w = kids[i]
                    rr, x, y, wi, hi, bw, dp = ul(), ci(), ci(), cu(), cu(), cu(), cu()
                    if lib.XGetGeometry(d, w, br(rr), br(x), br(y), br(wi), br(hi), br(bw), br(dp)) and wi.value >= 200:
                        lib.XMoveWindow(d, w, tx, ty)
                        lib.XFlush(d)
                        lib.XSync(d, 0)
                        break
            finally:
                if kids:
                    lib.XFree(kids)
    finally:
        lib.XCloseDisplay(d)

def on_activate(app):
    w = Gtk.ApplicationWindow(application=app, title='Gtk4Moved')
    w.set_default_size(400, 300)
    hb = Gtk.HeaderBar()
    back = Gtk.Button(label='Back')
    back.connect('clicked', lambda _: record({'event': 'clicked', 'widget': 'Back'}))
    hb.pack_start(back)
    w.set_titlebar(hb)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
    ok = Gtk.Button(label='OK4')
    ok.connect('clicked', lambda _: record({'event': 'clicked', 'widget': 'OK4'}))
    sec = Gtk.Button(label='SECOND')
    sec.connect('clicked', lambda _: record({'event': 'clicked', 'widget': 'SECOND'}))
    pw = Gtk.PasswordEntry()
    pw.set_show_peek_icon(True)
    pw.set_text('hunter2')
    box.append(ok)
    box.append(sec)
    box.append(pw)
    w.set_child(box)
    w.present()
    # Start with focus on HeaderBar Back (reproduces GTK4 phantom role=39 panel).
    back.grab_focus()
    def on_focus_change(*_):
        fw = w.get_focus()
        record({'event': 'focus', 'widget': type(fw).__name__ if fw else 'None'})
    w.connect('notify::focus-widget', on_focus_change)
    ch = pw.get_first_child()
    while ch:
        if type(ch).__name__ == 'Text':
            ch.connect('notify::visibility', lambda t, *_: record({'event': 'pw_vis', 'visible': bool(t.get_visibility())}))
        ch = ch.get_next_sibling()
    def report_bounds():
        move_own_x11_window(70, 90)
        tx, ty = w.get_surface_transform()
        out = {'event': 'bounds', 'win_origin': [70, 90]}
        for nm, wg in [('back', back), ('ok', ok), ('sec', sec), ('pw', pw)]:
            _, b = wg.compute_bounds(w)
            out[nm] = [70.0 + b.origin.x + tx, 90.0 + b.origin.y + ty, b.size.width, b.size.height]
        c = pw.get_first_child()
        while c:
            _, b = c.compute_bounds(w)
            if type(c).__name__ == 'Image' and b.size.width > 0:
                out['peek'] = [70.0 + b.origin.x + tx, 90.0 + b.origin.y + ty, b.size.width, b.size.height]
            c = c.get_next_sibling()
        record(out)
        return False
    GLib.timeout_add(300, report_bounds)

app = Gtk.Application(application_id='org.impromptu.test.gtk4pw')
app.connect('activate', on_activate)
app.run(None)
"#;
            let script_path = events_path
                .parent()
                .expect("runtime home dir")
                .join("gtk4_test.py");
            std::fs::write(&script_path, script).unwrap();
            sess.spawn_app(&[py_str.clone(), script_path.to_string_lossy().into_owned()])
                .await
                .unwrap();

            let mgr = SessionManager::with_factory(
                cfg.clone(),
                None,
                policy.clone(),
                Arc::new(PrebuiltFactory(Mutex::new(vec![Arc::clone(&sess) as _]))),
            );
            mgr.handle_session(desktop_session_args(SessionAction::Open), &ctx)
                .await
                .unwrap();

            // Wait for independent GTK-reported bounds + full HeaderBar/body snapshot.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
            let mut snap_text = String::new();
            let mut bounds_json: Option<Value> = None;
            while tokio::time::Instant::now() < deadline {
                if bounds_json.is_none() {
                    if let Ok(raw) = std::fs::read_to_string(&events_path) {
                        bounds_json = raw
                            .lines()
                            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                            .find(|v| v["event"] == "bounds");
                    }
                }
                if bounds_json.is_some() {
                    let s = mgr.handle_snapshot(SnapshotArgs::default(), &ctx).await.unwrap();
                    if s.text.contains("\"Back\"")
                        && s.text.contains("\"OK4\"")
                        && s.text.contains("\"SECOND\"")
                        && s.text.contains("password_text")
                    {
                        snap_text = s.text;
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
            let bounds = bounds_json.expect("GTK4 app did not emit independent widget bounds");
            assert!(
                snap_text.contains("\"Back\"")
                    && snap_text.contains("\"OK4\"")
                    && snap_text.contains("\"SECOND\"")
                    && snap_text.contains("password_text")
                    && snap_text.contains("[sensitive:credential]"),
                "GTK4 HeaderBar/body AT-SPI2 snapshot incomplete: {snap_text}"
            );
            let ok_line = snap_text
                .lines()
                .find(|l| l.contains("\"OK4\""))
                .expect("OK4 line");
            assert!(
                !ok_line.contains("disabled"),
                "enabled GTK4 button mislabeled as disabled: {ok_line}"
            );

            let geom = sess.geometry().await.unwrap();
            let center_norm = |key: &str| {
                let arr = bounds[key].as_array().expect("widget bounds array");
                let x = arr[0].as_f64().unwrap() + arr[2].as_f64().unwrap() * 0.5;
                let y = arr[1].as_f64().unwrap() + arr[3].as_f64().unwrap() * 0.5;
                geom.logical_to_norm(LogicalPoint { x, y }).unwrap()
            };

            // 2a. Clicking OK4's real GTK-reported center MUST succeed (not falsely blocked).
            let ok_norm = center_norm("ok");
            let mut click_ok = blank_act(ActKind::Click);
            click_ok.x = Some(ok_norm.x);
            click_ok.y = Some(ok_norm.y);
            mgr.handle_act(click_ok, &ctx)
                .await
                .expect("clicking real OK4 center must succeed");

            // 2b. Clicking SECOND by `@eN` MUST click SECOND (not OK4 or PasswordEntry).
            let sec_ref = snap_text
                .lines()
                .find(|l| l.contains("\"SECOND\""))
                .and_then(|l| l.split_whitespace().find(|t| t.starts_with("@e")))
                .expect("SECOND @eN ref")
                .to_string();
            let mut click_sec = blank_act(ActKind::Click);
            click_sec.target_ref = Some(sec_ref);
            mgr.handle_act(click_sec, &ctx)
                .await
                .expect("clicking SECOND by @eN must succeed");

            // 2c. Clicking UNFOCUSED PasswordEntry's real GTK-reported center MUST be blocked.
            let pw_norm = center_norm("pw");
            let mut click_pw = blank_act(ActKind::Click);
            click_pw.x = Some(pw_norm.x);
            click_pw.y = Some(pw_norm.y);
            let err = mgr.handle_act(click_pw, &ctx).await.unwrap_err();
            assert!(
                err.contains(POLICY_BLOCKED_PREFIX) && err.to_ascii_lowercase().contains("credential"),
                "expected click on real GTK4 PasswordEntry center blocked, got: {err}"
            );

            // 2d. Clicking PasswordEntry's peek-icon center MUST also be blocked (no unmasking).
            let peek_norm = center_norm("peek");
            let mut click_peek = blank_act(ActKind::Click);
            click_peek.x = Some(peek_norm.x);
            click_peek.y = Some(peek_norm.y);
            let err_peek = mgr.handle_act(click_peek, &ctx).await.unwrap_err();
            assert!(
                err_peek.contains(POLICY_BLOCKED_PREFIX)
                    && err_peek.to_ascii_lowercase().contains("credential"),
                "expected click on GTK4 PasswordEntry peek icon blocked, got: {err_peek}"
            );

            // Verify GTK4 app observed OK4 & SECOND clicks, NEVER focused Text,
            // and NEVER flipped password visibility to True.
            let ev_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            let mut ev_raw = String::new();
            while tokio::time::Instant::now() < ev_deadline {
                ev_raw = std::fs::read_to_string(&events_path).unwrap_or_default();
                if ev_raw.contains("\"OK4\"") && ev_raw.contains("\"SECOND\"") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(
                ev_raw.contains("\"widget\": \"OK4\"") && ev_raw.contains("\"widget\": \"SECOND\""),
                "expected GTK4 app to receive OK4 and SECOND clicks, log: {ev_raw}"
            );
            assert!(
                !ev_raw.contains("\"widget\": \"Text\"") && !ev_raw.contains("\"visible\": true"),
                "PasswordEntry was focused or unmasked despite policy block, log: {ev_raw}"
            );

            let pids = sess.managed_pids().await;
            mgr.shutdown_all().await;
            for pid in pids {
                assert!(!is_pgid_alive(pid), "GTK4 test leaked PGID {pid}");
            }

            // 2e. Live GTK4 with `w.set_focus(None)` (unfocused window where GTK4
            //     initially caches only root + frame + phantom panel): snapshot
            //     must still materialize all widgets and block unfocused PasswordEntry.
            let sess_nf = open_live_x11(&cfg, &policy, (400, 220, 1.0)).await;
            let nf_script = r#"
import gi
gi.require_version('Gtk', '4.0')
from gi.repository import Gtk
def on_activate(app):
    w = Gtk.ApplicationWindow(application=app, title='Gtk4NoFocus')
    w.set_default_size(380, 180)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
    box.append(Gtk.Button(label='NF_ONE'))
    box.append(Gtk.Button(label='NF_TWO'))
    box.append(Gtk.PasswordEntry())
    w.set_child(box)
    w.present()
    w.set_focus(None)
app = Gtk.Application(application_id='org.impromptu.test.gtk4nf')
app.connect('activate', on_activate)
app.run(None)
"#;
            sess_nf
                .spawn_app(&[py_str.clone(), "-c".into(), nf_script.into()])
                .await
                .unwrap();
            let mgr_nf = SessionManager::with_factory(
                cfg.clone(),
                None,
                policy.clone(),
                Arc::new(PrebuiltFactory(Mutex::new(vec![Arc::clone(&sess_nf) as _]))),
            );
            mgr_nf
                .handle_session(desktop_session_args(SessionAction::Open), &ctx)
                .await
                .unwrap();
            let nf_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
            let mut nf_snap = String::new();
            while tokio::time::Instant::now() < nf_deadline {
                let s = mgr_nf
                    .handle_snapshot(SnapshotArgs::default(), &ctx)
                    .await
                    .unwrap();
                if s.text.contains("\"NF_ONE\"")
                    && s.text.contains("\"NF_TWO\"")
                    && s.text.contains("password_text")
                {
                    nf_snap = s.text;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
            assert!(
                nf_snap.contains("\"NF_ONE\"")
                    && nf_snap.contains("\"NF_TWO\"")
                    && nf_snap.contains("password_text")
                    && nf_snap.contains("[sensitive:credential]"),
                "GTK4 set_focus(None) snapshot omitted widgets: {nf_snap}"
            );
            let nf_pids = sess_nf.managed_pids().await;
            mgr_nf.shutdown_all().await;
            for pid in nf_pids {
                assert!(!is_pgid_alive(pid), "GTK4 no-focus test leaked PGID {pid}");
            }
        }
    }
}

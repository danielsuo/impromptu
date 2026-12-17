//! Integration tests for unauthenticated O(1) `GET /healthz` and `GET /readyz`
//! probes, versioned `/sw.js` cache rotation & bypass rules (`task-4407` C1),
//! and `impromptu-ui --build-info` CLI output (`task-4425` C2b).

use agent_test_common::http::raw_http;
use impromptu_ui::{start_server, ServerConfig};
use serde_json::Value;
use std::path::PathBuf;
use tempfile::TempDir;

fn header_val<'a>(raw_headers: &'a str, name: &str) -> Option<&'a str> {
    raw_headers.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn find_bin_under(dir: &std::path::Path, depth: usize) -> Option<PathBuf> {
    let cand = dir.join("ui/impromptu-ui");
    if cand.is_file() {
        return Some(cand);
    }
    if depth == 0 {
        return None;
    }
    for ent in std::fs::read_dir(dir).ok()?.flatten() {
        let p = ent.path();
        if p.is_dir() {
            if let Some(found) = find_bin_under(&p, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn find_impromptu_ui_bin() -> PathBuf {
    for env_key in ["CARGO_BIN_EXE_impromptu-ui", "CARGO_BIN_EXE_impromptu_ui"] {
        if let Ok(p) = std::env::var(env_key) {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return pb;
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for cand in [
                dir.join("impromptu-ui"),
                dir.parent().map_or_else(PathBuf::new, |p| p.join("impromptu-ui")),
            ] {
                if cand.is_file() {
                    return cand;
                }
            }
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR") {
        if let Some(found) = find_bin_under(&PathBuf::from(srcdir), 5) {
            return found;
        }
    }
    for rel in ["ui/impromptu-ui", "impromptu-ui"] {
        let p = PathBuf::from(rel);
        if p.is_file() {
            return p;
        }
    }
    panic!("impromptu-ui binary not found in Cargo or test runfiles");
}

#[tokio::test]
async fn healthz_readyz_probes_and_sw_versioning() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("probes.db");
    let _seed = impromptu_store::open_store_path(&db).unwrap();

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.auth_token = Some("super-secret-probe-token".into());
    cfg.poll_ms = 25;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // 1. Auth middleware still protects /api/state when auth_token is set.
    let unauth_state = raw_http(addr, "GET", "/api/state", &[], None).await;
    assert_eq!(unauth_state.status, 401, "/api/state must remain auth-protected");

    // 2. Unauthenticated GET /healthz returns 200 OK with strictly 4 keys and Cache-Control: no-store.
    let hz = raw_http(addr, "GET", "/healthz", &[], None).await;
    assert_eq!(hz.status, 200, "GET /healthz failed: {}", hz.body());
    assert!(
        header_val(&hz.headers, "cache-control")
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("no-store"),
        "GET /healthz must set Cache-Control: no-store: {}",
        hz.headers
    );
    let hz_json: Value = serde_json::from_str(hz.body()).expect("valid /healthz json");
    let hz_obj = hz_json.as_object().expect("/healthz json object");
    assert_eq!(hz_obj.len(), 4, "/healthz must expose strictly 4 keys: {hz_json}");
    assert_eq!(hz_obj["ok"], Value::Bool(true));
    assert_eq!(hz_obj["store_ok"], Value::Bool(true));
    let boot_id = hz_obj["boot_id"].as_str().expect("boot_id string");
    let ui_version = hz_obj["ui_version"].as_str().expect("ui_version string");
    assert!(!boot_id.is_empty());
    assert_eq!(ui_version.len(), 16, "expected 16-hex ui_version: {ui_version}");

    // 3. Unauthenticated GET /readyz returns 200 OK with matching boot_id and ui_version.
    let rz = raw_http(addr, "GET", "/readyz", &[], None).await;
    assert_eq!(rz.status, 200, "GET /readyz failed: {}", rz.body());
    assert!(
        header_val(&rz.headers, "cache-control")
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("no-store"),
        "GET /readyz must set Cache-Control: no-store: {}",
        rz.headers
    );
    let rz_json: Value = serde_json::from_str(rz.body()).expect("valid /readyz json");
    let rz_obj = rz_json.as_object().expect("/readyz json object");
    assert_eq!(rz_obj.len(), 4, "/readyz must expose strictly 4 keys: {rz_json}");
    assert_eq!(rz_obj["ok"], Value::Bool(true));
    assert_eq!(rz_obj["store_ok"], Value::Bool(true));
    assert_eq!(rz_obj["boot_id"].as_str(), Some(boot_id));
    assert_eq!(rz_obj["ui_version"].as_str(), Some(ui_version));

    // 4. GET /sw.js injects live ui_version into CACHE_NAME and bypasses ESM, /readyz, and no-store.
    let sw = raw_http(addr, "GET", "/sw.js", &[], None).await;
    assert_eq!(sw.status, 200);
    assert!(header_val(&sw.headers, "cache-control")
        .unwrap_or("")
        .to_ascii_lowercase()
        .contains("no-store"));
    assert_eq!(header_val(&sw.headers, "service-worker-allowed"), Some("/"));
    let sw_body = sw.body();
    assert!(sw_body.contains(ui_version), "/sw.js must inject concrete ui_version '{ui_version}'");
    assert!(
        !sw_body.contains("__IMP_UI_VERSION__"),
        "/sw.js must not leave raw __IMP_UI_VERSION__ placeholder"
    );
    for needle in [
        "/readyz",
        "/sse_mux_worker.js",
        "/widget_frame",
        "/themes/oop/",
        "/sdk/",
        "/core/",
        "/widgets/",
        "/presets/",
        "/widgets/plugins/",
        "no-store",
    ] {
        assert!(sw_body.contains(needle), "/sw.js missing required bypass/guard '{needle}'");
    }

    // 5. GET /core/sse_mux/index.js versions SharedWorker URL by <meta name="store-ui-version">,
    // and GET /runtime.js detects boot_id changes across both SSE ready and live /api/state polls.
    let auth = [("authorization", "Bearer super-secret-probe-token")];
    let mux_js = raw_http(addr, "GET", "/core/sse_mux/index.js", &auth, None).await;
    assert_eq!(mux_js.status, 200);
    assert!(
        mux_js.body().contains("/sse_mux_worker.js?v="),
        "/core/sse_mux/index.js must version SharedWorker script URL by ui_version"
    );
    let runtime_js = raw_http(addr, "GET", "/widgets.js", &auth, None).await;
    assert_eq!(runtime_js.status, 200);
    assert!(
        runtime_js.body().contains("formatReloadKey(")
            && runtime_js.body().contains("sawInitialSseReady"),
        "/widgets.js must pair (ui_version, boot_id) for reload keys and reload on first-ready boot_id drift"
    );

    srv.shutdown().await;

    // 6. Restarting server against the same Store rotates boot_id across /readyz and /api/state.
    let mut cfg2 = ServerConfig::new(&db);
    cfg2.port = 0;
    cfg2.hot_reload = true;
    cfg2.poll_ms = 25;
    let srv2 = start_server(cfg2).await.unwrap();
    let rz2 = raw_http(srv2.addr(), "GET", "/readyz", &[], None).await;
    assert_eq!(rz2.status, 200);
    let rz2_json: Value = serde_json::from_str(rz2.body()).unwrap();
    let boot_id_2 = rz2_json["boot_id"].as_str().expect("restarted boot_id");
    assert_ne!(boot_id_2, boot_id, "server restart must mint a fresh boot_id");
    let st2 = raw_http(srv2.addr(), "GET", "/api/state", &[], None).await;
    assert_eq!(st2.status, 200);
    assert!(
        header_val(&st2.headers, "cache-control")
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("no-store"),
        "GET /api/state must set Cache-Control: no-store"
    );
    let st2_json: Value = serde_json::from_str(st2.body()).unwrap();
    assert_eq!(st2_json["boot_id"].as_str(), Some(boot_id_2));
    assert_eq!(st2_json["hot_reload"], Value::Bool(true));
    let html2 = raw_http(srv2.addr(), "GET", "/", &[], None).await;
    assert_eq!(html2.status, 200);
    assert!(
        html2.body().contains(&format!("<meta name=\"store-ui-version\" content=\"{ui_version}\">")),
        "GET / must embed current store-ui-version meta tag"
    );
    srv2.shutdown().await;
}

#[test]
fn impromptu_ui_binary_build_info_flag_returns_json() {
    let bin = find_impromptu_ui_bin();
    let out = std::process::Command::new(&bin)
        .arg("--build-info")
        .output()
        .unwrap_or_else(|e| panic!("failed to run {} --build-info: {e}", bin.display()));
    assert!(
        out.status.success(),
        "impromptu-ui --build-info exited {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).expect("valid --build-info JSON");
    assert!(
        matches!(v["package"].as_str(), Some("impromptu_ui" | "impromptu-ui")),
        "unexpected package name in --build-info: {v}"
    );
    assert!(
        v["version"].as_str().is_some_and(|s| !s.is_empty()),
        "expected non-empty version in --build-info: {v}"
    );
}

struct StoreSockReaper(std::path::PathBuf);
impl Drop for StoreSockReaper {
    fn drop(&mut self) {
        let pid_p = impromptu_store::resolve_shared_store_pid_path(&self.0);
        if let Some(pid) =
            std::fs::read_to_string(&pid_p).ok().and_then(|s| s.trim().parse::<u32>().ok())
        {
            let _ = std::process::Command::new("kill").args(["-TERM", &pid.to_string()]).status();
            let dl = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while std::time::Instant::now() < dl && agent_test_common::is_pid_alive(pid as i32) {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            if agent_test_common::is_pid_alive(pid as i32) {
                let _ =
                    std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status();
            }
        }
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(&pid_p);
        let _ = std::fs::remove_file(impromptu_store::resolve_shared_store_lock_path(&self.0));
    }
}

#[tokio::test]
async fn ui_discovery_path_is_keyed_per_store_and_cleaned_on_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let db_a = dir.path().join("ws_a.db");
    let db_b = dir.path().join("ws_b.db");
    let disc_a = impromptu_ui::resolve_ui_discovery_path(&db_a);
    let disc_b = impromptu_ui::resolve_ui_discovery_path(&db_b);
    assert_ne!(disc_a, disc_b, "UI discovery descriptor must be isolated per store_path");

    let _sock_reaper = StoreSockReaper(impromptu_store::resolve_shared_store_socket_path(&db_a));

    let mut cfg = ServerConfig::new(&db_a);
    cfg.port = 0;
    let bin = find_impromptu_ui_bin();
    let mut cmd = std::process::Command::new(&bin);
    cmd.args(["--store", &db_a.to_string_lossy(), "--bind", "127.0.0.1", "--port", "0"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child =
        agent_test_common::ChildProcessGroup::spawn(cmd, true).expect("spawn impromptu-ui");

    let dl = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let desc: impromptu_ui::UiPeerDescriptor = loop {
        if let Ok(raw) = std::fs::read_to_string(&disc_a) {
            if let Ok(d) = serde_json::from_str(&raw) {
                break d;
            }
        }
        assert!(
            tokio::time::Instant::now() < dl,
            "impromptu-ui did not write {}",
            disc_a.display()
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };
    assert_eq!(desc.pid, child.id());
    assert_eq!(desc.store_path, db_a.to_string_lossy());
    assert!(desc.port > 0 && desc.url.starts_with("http://127.0.0.1:"));

    #[cfg(unix)]
    let _ = std::process::Command::new("kill").args(["-TERM", &child.id().to_string()]).status();
    let _ = child.wait();
    assert!(!disc_a.exists(), "clean shutdown must remove discovery descriptor");
}

#[cfg(unix)]
#[tokio::test]
async fn impromptu_ui_sigterm_during_watch_exe_shutdown_exits_without_reexec() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("sigterm_race.db");
    let _seed = impromptu_store::open_store_path(&db).unwrap();
    let _sock_reaper = StoreSockReaper(impromptu_store::resolve_shared_store_socket_path(&db));
    let disc = impromptu_ui::resolve_ui_discovery_path(&db);

    let watched = dir.path().join("watched-ui");
    let reexec_marker = dir.path().join("reexec_happened");
    let shutdown_entered = dir.path().join("shutdown_entered");
    let plug_dir = dir.path().join("plugins/slow_drain");
    std::fs::create_dir_all(&plug_dir).unwrap();
    let plug_bin = plug_dir.join("slow-drain-plugin");
    std::fs::write(&watched, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&watched, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Stays open on stdin until `plugin_host.shutdown()` closes stdin inside `handle.shutdown()`,
    // then signals `shutdown_entered` and sleeps briefly so SIGTERM deterministically lands
    // mid-shutdown (exact live `systemctl restart` vs `watch_bin` race).
    std::fs::write(
        &plug_bin,
        format!(
            "#!/bin/sh\nwhile IFS= read -r line; do\n  case \"$line\" in\n    *shutdown*) echo 1 > '{}'; sleep 0.6; exit 0 ;;\n  esac\ndone\necho 1 > '{}'\nsleep 0.6\nexit 0\n",
            shutdown_entered.display(),
            shutdown_entered.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&plug_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        plug_dir.join("plugin.toml"),
        format!(
            "name = \"slow_drain\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [{:?}]\nhandshake = false\nconsumes = [\"*\"]\n\n[[callbacks]]\npattern = \"*\"\nmode = \"observe\"\nstate = \"none\"\n",
            plug_bin.to_string_lossy()
        ),
    )
    .unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!("[plugins]\npaths = [{:?}]\n", plug_dir.to_string_lossy()),
    )
    .unwrap();

    let bin = find_impromptu_ui_bin();
    let mut cmd = std::process::Command::new(&bin);
    cmd.args([
        "--store",
        &db.to_string_lossy(),
        "--config",
        &cfg_path.to_string_lossy(),
        "--bind",
        "127.0.0.1",
        "--port",
        "0",
        "--hot-reload",
        "--watch-exe",
        &watched.to_string_lossy(),
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
    let mut child =
        agent_test_common::ChildProcessGroup::spawn(cmd, true).expect("spawn impromptu-ui");

    let dl = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let desc: impromptu_ui::UiPeerDescriptor = loop {
        if let Ok(raw) = std::fs::read_to_string(&disc) {
            if let Ok(d) = serde_json::from_str(&raw) {
                break d;
            }
        }
        assert!(tokio::time::Instant::now() < dl, "impromptu-ui did not publish descriptor");
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };

    let addr: std::net::SocketAddr = format!("127.0.0.1:{}", desc.port).parse().unwrap();
    assert_eq!(raw_http(addr, "GET", "/readyz", &[], None).await.status, 200);
    let origin = format!("http://{addr}");
    assert_eq!(
        raw_http(
            addr,
            "POST",
            "/api/feedback",
            &[("content-type", "application/json"), ("origin", origin.as_str())],
            Some(r#"{"title":"wake slow_drain plugin"}"#),
        )
        .await
        .status,
        200
    );
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    // Atomically swap `watched` so `wait_for_binary_update` wins `select!` and enters
    // `handle.shutdown().await`, then deliver SIGTERM the instant `shutdown_entered` appears.
    let tmp_watched = dir.path().join("watched-ui.new");
    let script = format!("#!/bin/sh\necho reexec > '{}'\nexit 42\n", reexec_marker.display());
    std::fs::write(&tmp_watched, script.as_bytes()).unwrap();
    std::fs::set_permissions(&tmp_watched, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp_watched, &watched).unwrap();

    let enter_dl = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while !shutdown_entered.is_file() {
        assert!(tokio::time::Instant::now() < enter_dl, "watch_bin did not enter shutdown");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(child.try_wait().unwrap().is_none(), "server must still be in handle.shutdown()");
    let t_sig = std::time::Instant::now();
    let _ = std::process::Command::new("kill").args(["-TERM", &child.id().to_string()]).status();

    let wait_dl = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let status = loop {
        if let Some(st) = child.try_wait().expect("try_wait impromptu-ui") {
            break st;
        }
        assert!(std::time::Instant::now() < wait_dl, "impromptu-ui hung after SIGTERM");
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };
    assert!(status.success(), "expected clean exit 0 on SIGTERM, got {status:?}");
    assert!(
        !reexec_marker.exists(),
        "SIGTERM arriving during watch_bin shutdown must NOT exec() the new binary"
    );
    assert!(t_sig.elapsed() < std::time::Duration::from_secs(5));
    assert!(!disc.exists(), "discovery descriptor removed on SIGTERM exit");
}

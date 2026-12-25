//! Integration tests for unauthenticated O(1) `GET /healthz` and `GET /readyz`
//! probes, versioned `/sw.js` cache rotation & bypass rules (`task-4407` C1),
//! and `impromptu-ui --build-info` CLI output (`task-4425` C2b).

use agent_test_common::http::raw_http;
use impromptu_ui::{ServerConfig, ServerHandle};
use serde_json::Value;
use std::path::PathBuf;
use tempfile::TempDir;

async fn start_server(cfg: ServerConfig) -> Result<ServerHandle, String> {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    Box::pin(impromptu_ui::start_server(cfg)).await
}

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
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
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

    // 4. GET /sw.js serves the v2 Service Worker controller with no-store, Service-Worker-Allowed: /,
    //    and strict bypass/deny guards (no raw placeholders).
    let sw = raw_http(addr, "GET", "/sw.js", &[], None).await;
    assert_eq!(sw.status, 200);
    assert!(
        header_val(&sw.headers, "cache-control")
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("no-store"),
        "unexpected /sw.js headers: {}",
        sw.headers
    );
    assert_eq!(header_val(&sw.headers, "service-worker-allowed"), Some("/"));
    let sw_body = sw.body();
    assert!(
        !sw_body.contains("__IMP_ASSET_MANIFEST_HASH__")
            && !sw_body.contains("__IMP_UI_VERSION__")
            && !sw_body.contains("__IMP_INSTANCE_ID__")
            && !sw_body.contains("__IMP_BASE_PATH__"),
        "/sw.js must not leave raw placeholders"
    );
    for needle in [
        "imp-sw-v2:",
        "imp-sw-v1:",
        "createSwController",
        r"assets\/[0-9a-f]{16}|(plugin-assets)\/",
        "widget_frame",
        "healthz",
        "readyz",
        "no-store",
    ] {
        assert!(sw_body.contains(needle), "/sw.js missing required v2 guard '{needle}'");
    }

    // 5. Legacy v1 asset/tmux/windows/v2/widget_frame routes must all return 404
    //    (and retired /widget_frame has no auth exemption: 401 before auth).
    for retired_wf in ["/widget_frame", "/widget_frame/foo"] {
        let unauth = raw_http(addr, "GET", retired_wf, &[], None).await;
        assert_eq!(
            unauth.status, 401,
            "retired {retired_wf} must require auth (401) when unauthenticated"
        );
    }
    let auth = [("authorization", "Bearer super-secret-probe-token")];
    for retired in [
        "/v2",
        "/tmux/api/state",
        "/api/windows",
        "/widget_frame",
        "/widget_frame/foo",
        "/components",
        "/components.js",
        "/widgets.js",
        "/sdk/components.js",
        "/core/sse_mux/index.js",
        "/sse_mux_worker.js",
        "/presets/tasks_board.view.json",
        "/tokens.css",
    ] {
        let rr = raw_http(addr, "GET", retired, &auth, None).await;
        assert_eq!(rr.status, 404, "retired legacy route {retired} must return 404");
        assert!(
            !rr.body().contains("<!doctype html>"),
            "retired legacy route {retired} must not serve SPA HTML"
        );
    }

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
    let ver2 = raw_http(srv2.addr(), "GET", "/api/version", &[], None).await;
    assert_eq!(ver2.status, 200);
    let ver2_json: Value = serde_json::from_str(ver2.body()).unwrap();
    let mhash = ver2_json["asset_manifest_hash"].as_str().expect("asset_manifest_hash");
    assert_eq!(rz2_json["ui_version"].as_str(), Some(ui_version));
    let html2 = raw_http(srv2.addr(), "GET", "/", &[], None).await;
    assert_eq!(html2.status, 200);
    assert!(
        html2
            .body()
            .contains(&format!("<meta name=\"imp-asset-manifest\" content=\"{mhash}\">"))
            && html2.body().contains(r#"<div id="imp-root" data-imp-shell="mvp"></div>"#),
        "GET / must serve canonical Workbench shell stamped with current imp-asset-manifest"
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
    std::fs::write(&cfg_path, format!("[plugins]\npaths = [{:?}]\n", plug_dir.to_string_lossy()))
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

#[tokio::test]
async fn llms_txt_and_custom_elements_json_serve_deterministic_cem_and_respect_auth() {
    let tmp = tempfile::TempDir::new().unwrap();
    let db = tmp.path().join("cem_routes.db");
    let _seed = impromptu_store::open_store_path(&db).unwrap();

    let token = "secret-m4e-cem-auth-token";
    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.auth_token = Some(token.into());
    cfg.poll_ms = 50;
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // 1. Auth-gated server rejects unauthenticated GETs without leaking the token or manifest body.
    for path in ["/llms.txt", "/custom-elements.json"] {
        let unauth = raw_http(addr, "GET", path, &[], None).await;
        assert_eq!(unauth.status, 401, "{path} must require auth when auth_token is configured");
        assert_eq!(header_val(&unauth.headers, "x-content-type-options"), Some("nosniff"));
        assert!(!unauth.body().contains(token), "{path} 401 body leaked auth token");
    }

    // 2. Authenticated GET /llms.txt returns 200 text/plain; charset=utf-8 matching ui/dist/llms.txt.
    let auth = [("authorization", "Bearer secret-m4e-cem-auth-token")];
    let llms = raw_http(addr, "GET", "/llms.txt", &auth, None).await;
    assert_eq!(llms.status, 200, "GET /llms.txt failed: {}", llms.headers);
    assert_eq!(header_val(&llms.headers, "content-type"), Some("text/plain; charset=utf-8"));
    assert_eq!(header_val(&llms.headers, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header_val(&llms.headers, "referrer-policy"), Some("same-origin"));
    assert_eq!(header_val(&llms.headers, "cache-control"), Some("no-cache"));
    let llms_etag = header_val(&llms.headers, "etag").expect("/llms.txt ETag");
    let llms_304 =
        raw_http(addr, "GET", "/llms.txt", &[auth[0], ("if-none-match", llms_etag)], None).await;
    assert_eq!(llms_304.status, 304);
    assert!(llms_304.body().is_empty());
    let llms_body = llms.body();
    assert_eq!(llms_body, include_str!("../dist/llms.txt"));
    assert!(llms_body.len() <= 16 * 1024, "/llms.txt exceeds 16 KiB budget: {}B", llms_body.len());
    assert!(llms_body.contains("# Impromptu UI") && llms_body.contains("/custom-elements.json"));
    assert!(llms_body.contains("--imp-bg") && llms_body.contains("--imp-accent"));
    assert!(llms_body.contains("`<imp-button>`") && llms_body.contains("`<imp-frame>`"));
    assert!(!llms_body.contains(token) && !llms_body.contains("legacy_"));

    // 3. Authenticated GET /custom-elements.json returns 200 application/json matching CEM 2.1.0.
    let cem = raw_http(addr, "GET", "/custom-elements.json", &auth, None).await;
    assert_eq!(cem.status, 200, "GET /custom-elements.json failed: {}", cem.headers);
    assert_eq!(header_val(&cem.headers, "content-type"), Some("application/json"));
    assert_eq!(header_val(&cem.headers, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header_val(&cem.headers, "referrer-policy"), Some("same-origin"));
    assert_eq!(header_val(&cem.headers, "cache-control"), Some("no-cache"));
    let cem_etag = header_val(&cem.headers, "etag").expect("/custom-elements.json ETag");
    let cem_304 = raw_http(
        addr,
        "GET",
        "/custom-elements.json",
        &[auth[0], ("if-none-match", cem_etag)],
        None,
    )
    .await;
    assert_eq!(cem_304.status, 304);
    assert!(cem_304.body().is_empty());
    let cem_body = cem.body();
    assert_eq!(cem_body, include_str!("../dist/custom-elements.json"));
    assert!(!cem_body.contains(token) && !cem_body.contains("legacy_"));
    let cem_json: Value = serde_json::from_str(cem_body).expect("valid CEM 2.1.0 JSON");
    assert_eq!(cem_json["schemaVersion"].as_str(), Some("2.1.0"));
    let mods = cem_json["modules"].as_array().expect("CEM modules array");
    assert!(
        mods.len() >= 53,
        "expected >= 53 shipped v2 component modules (48 V0 + 5 M4-S), got {}",
        mods.len()
    );
    let mut pane_slots: Option<Vec<String>> = None;
    for m in mods {
        let path = m["path"].as_str().expect("module path");
        assert!(
            path.starts_with("ui/components/")
                && path.ends_with(".js")
                && !path.contains("legacy_")
                && !path.contains("gallery"),
            "unexpected CEM module path: {path}"
        );
        let decl = &m["declarations"][0];
        assert_eq!(decl["customElement"], Value::Bool(true));
        let tag = decl["tagName"].as_str().unwrap_or("");
        assert!(tag.starts_with("imp-"));
        if tag == "imp-pane" {
            pane_slots = Some(
                decl["slots"]
                    .as_array()
                    .map(|arr| {
                        arr.iter().filter_map(|s| s["name"].as_str().map(str::to_string)).collect()
                    })
                    .unwrap_or_default(),
            );
        }
    }
    assert_eq!(
        pane_slots.as_deref(),
        Some(&[String::new()][..]),
        "<imp-pane> must expose only its default child slot (not host data-slot='float')"
    );

    // 3b. Immutable /assets/<ui_version>/ui/* never exposes dev-only ui/gallery/*, fixtures, or an
    // unauthenticated copy of custom-elements.json / llms.txt.
    let ver_resp = raw_http(srv.addr(), "GET", "/api/version", &auth, None).await;
    assert_eq!(ver_resp.status, 200);
    let ver_json: Value = serde_json::from_str(ver_resp.body()).expect("valid /api/version JSON");
    let hash = ver_json["asset_manifest_hash"].as_str().expect("asset_manifest_hash");
    for blocked in [
        format!("/assets/{hash}/ui/gallery/index.js"),
        format!("/assets/{hash}/ui/gallery/index.html"),
        format!("/assets/{hash}/ui/gallery/fixtures/button.fixture.js"),
        format!("/assets/{hash}/ui/custom-elements.json"),
        format!("/assets/{hash}/ui/llms.txt"),
    ] {
        let r = raw_http(srv.addr(), "GET", &blocked, &[], None).await;
        assert_eq!(r.status, 404, "expected 404 for non-packed path {blocked}, got {}", r.status);
        assert_eq!(header_val(&r.headers, "x-content-type-options"), Some("nosniff"));
    }
    // Sanity check: packed immutable theme.css at the same hash serves 200.
    let ok_asset =
        raw_http(srv.addr(), "GET", &format!("/assets/{hash}/ui/theme.css"), &[], None).await;
    assert_eq!(ok_asset.status, 200);

    srv.shutdown().await;

    // 4. Default loopback server (auth_token = None) serves both routes directly with nosniff.
    let mut open_cfg = ServerConfig::new(&db);
    open_cfg.port = 0;
    open_cfg.poll_ms = 50;
    let srv2 = start_server(open_cfg).await.unwrap();
    let llms_open = raw_http(srv2.addr(), "GET", "/llms.txt", &[], None).await;
    let cem_open = raw_http(srv2.addr(), "GET", "/custom-elements.json", &[], None).await;
    assert_eq!(llms_open.status, 200);
    assert_eq!(cem_open.status, 200);
    assert_eq!(header_val(&llms_open.headers, "x-content-type-options"), Some("nosniff"));
    assert_eq!(header_val(&cem_open.headers, "x-content-type-options"), Some("nosniff"));
    srv2.shutdown().await;
}

/// End-to-end live hot-reload integration test (task-6314: AC1, AC2, EC4, EC5):
/// - Auth-fenced `private, max-age=0, must-revalidate` + weak `ETag` on `/`, and strict
///   `no-store` Cache-Control on `/sw.js`, `/manifest.webmanifest`, `/api/version`.
/// - External symlinked plugin UI dir is included in `ui_build_id` and watched live (EC5).
/// - CSS-only edit rotates only the `<css_8hex>` suffix of `ui_build_id` and emits SSE
///   `event: frontend_reload` with `css_only: true`.
/// - Rapid burst of JS edits coalesces via debounce (EC4) and emits `frontend_reload` with
///   `css_only: false` and a rotated `<non_css_8hex>` prefix.
#[cfg(unix)]
#[tokio::test]
async fn live_hot_reload_watcher_css_only_debounce_and_symlink_plugins() {
    use tokio::time::Duration;

    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("hot_reload.db");
    let _seed = impromptu_store::open_store_path(&db).unwrap();

    // EC5: External plugin UI directory reached via a symlink.
    let real_plugins = tmp.path().join("real_plugins");
    let real_ext_ui = real_plugins.join("ext_demo").join("ui");
    std::fs::create_dir_all(&real_ext_ui).unwrap();
    let css_path = real_ext_ui.join("style.css");
    let js_path = real_ext_ui.join("panel.js");
    std::fs::write(&css_path, ".ext-demo { color: var(--imp-fg); }\n").unwrap();
    std::fs::write(&js_path, "export const v = 1;\n").unwrap();
    let symlink_plugins = tmp.path().join("linked_plugins");
    std::os::unix::fs::symlink(&real_plugins, &symlink_plugins).unwrap();

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.hot_reload = true;
    cfg.poll_ms = 25;
    cfg.plugin_roots = vec![symlink_plugins];
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // AC1: strict no-store on /api/version, auth-fenced private revalidate on /, and matching ui_build_id.
    let ver1_res = raw_http(addr, "GET", "/api/version", &[], None).await;
    assert_eq!(ver1_res.status, 200);
    assert!(
        header_val(&ver1_res.headers, "cache-control")
            .unwrap_or("")
            .contains("no-store")
    );
    let ver1: Value = serde_json::from_str(ver1_res.body()).unwrap();
    let id1 = ver1["ui_build_id"].as_str().expect("ui_build_id").to_string();
    assert_eq!(id1.len(), 16, "composite 16-hex ui_build_id: {id1}");
    assert_eq!(ver1["ui_version"].as_str(), Some(id1.as_str()));
    assert_eq!(ver1["hot_reload_watching"], Value::Bool(true));

    let root1 = raw_http(addr, "GET", "/", &[], None).await;
    assert_eq!(root1.status, 200);
    assert_eq!(
        header_val(&root1.headers, "cache-control"),
        Some("private, max-age=0, must-revalidate")
    );
    assert_eq!(
        header_val(&root1.headers, "vary"),
        Some("Accept-Encoding, Cookie, Authorization")
    );
    assert!(
        header_val(&root1.headers, "etag")
            .unwrap_or("")
            .starts_with("W/\"shell:")
    );
    assert!(
        root1
            .body()
            .contains(&format!(r#"<meta name="imp-ui-build-id" content="{id1}">"#)),
        "GET / missing matching imp-ui-build-id meta tag for {id1}"
    );
    assert!(
        root1.body().contains(r#"<meta name="imp-hot-reload" content="1">"#),
        "GET / must emit imp-hot-reload=1 when cfg.hot_reload is true"
    );
    let manifest_res = raw_http(addr, "GET", "/manifest.webmanifest", &[], None).await;
    assert_eq!(manifest_res.status, 200);
    assert!(
        header_val(&manifest_res.headers, "cache-control")
            .unwrap_or("")
            .contains("no-store")
    );

    // Open a live SSE stream to `/api/events` and wait for `event: hello`.
    let mut reader = open_sse_stream(addr).await;

    let hello = read_sse_event(&mut reader, "hello").await;
    assert_eq!(hello["ui_version"].as_str(), Some(id1.as_str()));
    assert_eq!(hello["ui_build_id"].as_str(), Some(id1.as_str()));

    // 1. CSS-only edit through symlinked plugin dir -> `css_only: true`, same non-CSS 8-hex prefix!
    tokio::time::sleep(Duration::from_millis(60)).await;
    std::fs::write(&css_path, ".ext-demo { color: var(--imp-accent); }\n").unwrap();
    let css_ev = read_sse_event(&mut reader, "frontend_reload").await;
    let id2 = css_ev["ui_build_id"].as_str().expect("css ui_build_id").to_string();
    assert_eq!(css_ev["css_only"], Value::Bool(true), "CSS edit must flag css_only: {css_ev}");
    assert_eq!(&id1[..8], &id2[..8], "CSS-only edit must keep non-CSS 8-hex prefix stable");
    assert_ne!(&id1[8..], &id2[8..], "CSS-only edit must rotate CSS 8-hex suffix");

    // 2. EC4: Rapid burst of 5 JS writes coalesces and rotates the non-CSS 8-hex prefix (`css_only: false`).
    tokio::time::sleep(Duration::from_millis(80)).await;
    for i in 2..=6 {
        std::fs::write(&js_path, format!("export const v = {i};\n")).unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let js_ev = read_sse_event(&mut reader, "frontend_reload").await;
    let id3 = js_ev["ui_build_id"].as_str().expect("js ui_build_id").to_string();
    assert_eq!(js_ev["css_only"], Value::Bool(false), "JS edit must flag css_only=false: {js_ev}");
    assert_ne!(&id2[..8], &id3[..8], "JS edit must rotate non-CSS 8-hex prefix");

    // `/api/version` and `/` immediately serve the fresh `id3` build fingerprint.
    let ver3_res = raw_http(addr, "GET", "/api/version", &[], None).await;
    let ver3: Value = serde_json::from_str(ver3_res.body()).unwrap();
    assert_eq!(ver3["ui_build_id"].as_str(), Some(id3.as_str()));
    let root3 = raw_http(addr, "GET", "/", &[], None).await;
    assert!(
        root3
            .body()
            .contains(&format!(r#"<meta name="imp-ui-build-id" content="{id3}">"#)),
        "GET / must reflect latest ui_build_id {id3}"
    );

    srv.shutdown().await;
}

#[cfg(unix)]
async fn open_sse_stream(
    addr: std::net::SocketAddr,
) -> tokio::io::BufReader<tokio::net::TcpStream> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            format!("GET /api/events HTTP/1.1\r\nHost: {addr}\r\nAccept: text/event-stream\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
    }
    reader
}

#[cfg(unix)]
async fn read_sse_event(
    reader: &mut tokio::io::BufReader<tokio::net::TcpStream>,
    want_event: &str,
) -> Value {
    use tokio::io::AsyncBufReadExt;
    tokio::time::timeout(tokio::time::Duration::from_secs(5), async {
        let mut cur_ev = String::new();
        let mut cur_data = String::new();
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).await.unwrap();
            assert!(n > 0, "SSE stream closed before {want_event}");
            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            if let Some(ev) = trimmed.strip_prefix("event:") {
                cur_ev = ev.trim().to_string();
            } else if let Some(data) = trimmed.strip_prefix("data:") {
                if !cur_data.is_empty() {
                    cur_data.push('\n');
                }
                cur_data.push_str(data.trim());
            } else if trimmed.is_empty() {
                if cur_ev == want_event && !cur_data.is_empty() {
                    return serde_json::from_str::<Value>(&cur_data)
                        .expect("valid SSE JSON payload");
                }
                cur_ev.clear();
                cur_data.clear();
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for SSE event '{want_event}'"))
}

fn test_embedded_plugin_packs() -> Vec<impromptu_ui::EmbeddedPluginAssetPack> {
    static CORE_ASSETS: &[(&str, &[u8])] = &[
        ("ui/dist/index.js", b"export const core = 'embedded';\n"),
        ("ui/panel.css", b".demo-core { opacity: 0.1; }\n"),
    ];
    static EXTRA_ASSETS: &[(&str, &[u8])] = &[
        ("ui/dist/index.js", b"export const extra = 'embedded';\n"),
        ("ui/widget.css", b".demo-extra { opacity: 0.2; }\n"),
    ];
    vec![
        impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "demo_core",
            assets: CORE_ASSETS,
        },
        impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "demo_extra",
            assets: EXTRA_ASSETS,
        },
    ]
}

fn plugin_sha16(mvp_json: &Value, name: &str) -> Option<String> {
    mvp_json["enabled"]
        .as_array()?
        .iter()
        .find(|p| p["name"].as_str() == Some(name))
        .and_then(|p| p["sha16"].as_str())
        .map(str::to_string)
}

#[tokio::test]
async fn ui_assets_overlay_unset_and_absent_preserve_embedded_serving() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = TempDir::new().unwrap();
    let db_unset = tmp.path().join("unset.db");
    let db_absent = tmp.path().join("absent.db");
    let _ = impromptu_store::open_store_path(&db_unset).unwrap();
    let _ = impromptu_store::open_store_path(&db_absent).unwrap();

    // Verify `IMP_UI_ASSETS_ROOT` env binding on `ServerConfig::new`.
    let env_target = tmp.path().join("env-overlay");
    agent_test_common::with_env(impromptu_ui::UI_ASSETS_ROOT_ENV, None, || {
        assert_eq!(ServerConfig::new(&db_unset).ui_assets_root, None);
    });
    agent_test_common::with_env(
        impromptu_ui::UI_ASSETS_ROOT_ENV,
        Some(env_target.to_str().unwrap()),
        || {
            assert_eq!(
                ServerConfig::new(&db_unset).ui_assets_root.as_deref(),
                Some(env_target.as_path())
            );
        },
    );

    let mut cfg_unset = ServerConfig::new(&db_unset)
        .with_ui_assets_root(None)
        .with_embedded_plugin_assets(test_embedded_plugin_packs());
    cfg_unset.port = 0;
    cfg_unset.hot_reload = false;
    cfg_unset.allow_unauthenticated = true;

    // Even with a decoy `frontend_dir`, an absent `ui_assets_root` stays isolated and serves
    // the exact compiled-in embedded bytes.
    let decoy_ui = tmp.path().join("decoy_ui");
    std::fs::create_dir_all(decoy_ui.join("dist")).unwrap();
    std::fs::write(decoy_ui.join("dist/theme.css"), "/* DECOY_SHOULD_NOT_LEAK */\n").unwrap();
    let mut cfg_absent = ServerConfig::new(&db_absent)
        .with_ui_assets_root(Some(tmp.path().join("not-yet-staged")))
        .with_embedded_plugin_assets(test_embedded_plugin_packs());
    cfg_absent.port = 0;
    cfg_absent.hot_reload = false;
    cfg_absent.allow_unauthenticated = true;
    cfg_absent.frontend_dir = Some(decoy_ui);

    let srv_unset = start_server(cfg_unset).await.unwrap();
    let srv_absent = start_server(cfg_absent).await.unwrap();
    let (au, aa) = (srv_unset.addr(), srv_absent.addr());

    let vu: Value =
        serde_json::from_str(raw_http(au, "GET", "/api/version", &[], None).await.body()).unwrap();
    let va: Value =
        serde_json::from_str(raw_http(aa, "GET", "/api/version", &[], None).await.body()).unwrap();
    assert_eq!(vu["ui_version"], va["ui_version"]);
    assert_eq!(vu["asset_manifest_hash"], va["asset_manifest_hash"]);
    let hash = vu["asset_manifest_hash"].as_str().unwrap();

    for path in [
        format!("/assets/{hash}/ui/theme.css"),
        format!("/assets/{hash}/ui/boot.js"),
        "/manifest.webmanifest".to_string(),
    ] {
        let ru = raw_http(au, "GET", &path, &[], None).await;
        let ra = raw_http(aa, "GET", &path, &[], None).await;
        assert_eq!(ru.status, 200, "unset {path}");
        assert_eq!(ra.status, 200, "absent {path}");
        assert_eq!(ru.body(), ra.body(), "body parity for {path}");
        assert_eq!(
            header_val(&ru.headers, "etag"),
            header_val(&ra.headers, "etag"),
            "etag parity for {path}"
        );
        assert!(!ra.body().contains("DECOY_SHOULD_NOT_LEAK"));
    }

    srv_unset.shutdown().await;
    srv_absent.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn ui_assets_overlay_live_updates_css_js_plugin_and_sse_without_restart() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("overlay.db");
    let _ = impromptu_store::open_store_path(&db).unwrap();

    // Point `ui_assets_root` at an atomic-swap symlink path that does not exist yet.
    let overlay_link = tmp.path().join("ui-assets");
    let rel_a = tmp.path().join("rel-a");
    let rel_b = tmp.path().join("rel-b");

    let mut cfg = ServerConfig::new(&db)
        .with_ui_assets_root(Some(overlay_link.clone()))
        .with_ui_assets_plugin_subdirs([PathBuf::from("plugins"), PathBuf::from("extra/plugins")])
        .with_embedded_plugin_assets(test_embedded_plugin_packs());
    cfg.port = 0;
    cfg.hot_reload = false; // Must work with zero restart even under --no-hot-reload.
    cfg.allow_unauthenticated = true;
    cfg.poll_ms = 25;

    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let rz0: Value =
        serde_json::from_str(raw_http(addr, "GET", "/readyz", &[], None).await.body()).unwrap();
    let boot_id = rz0["boot_id"].as_str().unwrap().to_string();
    let v0 = rz0["ui_version"].as_str().unwrap().to_string();
    let ver0: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/version", &[], None).await.body())
            .unwrap();
    let h0 = ver0["asset_manifest_hash"].as_str().unwrap().to_string();
    let css0 = raw_http(addr, "GET", &format!("/assets/{h0}/ui/theme.css"), &[], None).await;
    assert_eq!(css0.status, 200);
    let etag_css0 = header_val(&css0.headers, "etag").unwrap().to_string();

    // Prime `/api/state` cache before mutating the overlay.
    let st0: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/state", &[], None).await.body()).unwrap();
    assert_eq!(st0["ui_version"].as_str(), Some(v0.as_str()));

    let mut sse = open_sse_stream(addr).await;
    let hello = read_sse_event(&mut sse, "hello").await;
    assert_eq!(hello["ui_version"].as_str(), Some(v0.as_str()));

    // 1. Stage `rel_a` with an overlaid `ui/dist/theme.css` and symlink `ui-assets -> rel_a`.
    std::fs::create_dir_all(rel_a.join("ui/dist")).unwrap();
    let css_v1 = ":root { --imp-overlay-marker: 111; }\n";
    std::fs::write(rel_a.join("ui/dist/theme.css"), css_v1).unwrap();
    std::os::unix::fs::symlink(&rel_a, &overlay_link).unwrap();

    // Immediate (no sleep!) `/readyz`, `/healthz`, `/api/version`, `/api/state` flip.
    let rz1: Value =
        serde_json::from_str(raw_http(addr, "GET", "/readyz", &[], None).await.body()).unwrap();
    let v1 = rz1["ui_version"].as_str().unwrap().to_string();
    assert_eq!(rz1["boot_id"].as_str(), Some(boot_id.as_str()), "no restart");
    assert_ne!(v1, v0, "CSS overlay must flip /readyz ui_version");
    assert_eq!(&v1[..8], &v0[..8], "CSS-only overlay keeps non-CSS prefix");

    let hz1: Value =
        serde_json::from_str(raw_http(addr, "GET", "/healthz", &[], None).await.body()).unwrap();
    assert_eq!(hz1["ui_version"].as_str(), Some(v1.as_str()));
    let st1: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/state", &[], None).await.body()).unwrap();
    assert_eq!(st1["ui_version"].as_str(), Some(v1.as_str()));

    let ver1: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/version", &[], None).await.body())
            .unwrap();
    let h1 = ver1["asset_manifest_hash"].as_str().unwrap().to_string();
    assert_ne!(h1, h0);
    let css1 = raw_http(addr, "GET", &format!("/assets/{h1}/ui/theme.css"), &[], None).await;
    assert_eq!(css1.status, 200);
    assert_eq!(css1.body(), css_v1);
    let etag_css1 = header_val(&css1.headers, "etag").unwrap().to_string();
    assert_ne!(etag_css1, etag_css0);
    let css1_304 = raw_http(
        addr,
        "GET",
        &format!("/assets/{h1}/ui/theme.css"),
        &[("If-None-Match", &etag_css1)],
        None,
    )
    .await;
    assert_eq!(css1_304.status, 304);
    let bundle1 = raw_http(addr, "GET", &format!("/assets/{h1}/ui/bundle.css"), &[], None).await;
    assert_eq!(bundle1.status, 200);
    assert!(bundle1.body().contains("--imp-overlay-marker:111"));
    for retired_wf in ["/widget_frame", "/widget_frame/foo"] {
        let wf = raw_http(addr, "GET", retired_wf, &[], None).await;
        assert_eq!(wf.status, 404, "retired {retired_wf} must return 404");
    }
    let origin = format!("http://{addr}");
    let fm1 = raw_http(
        addr,
        "POST",
        "/api/frame",
        &[
            ("Content-Type", "application/json"),
            ("Origin", origin.as_str()),
            ("Sec-Fetch-Site", "same-origin"),
        ],
        Some(r#"{"title":"overlay","srcHtml":"<p>ok</p>"}"#),
    )
    .await;
    assert_eq!(fm1.status, 201, "POST /api/frame failed: {}", fm1.body());
    let fm1_json: Value = serde_json::from_str(fm1.body()).unwrap();
    let frame_url1 = fm1_json["url"].as_str().expect("frame url");
    let frame_hdrs = [
        ("Sec-Fetch-Dest", "iframe"),
        ("Sec-Fetch-Site", "same-origin"),
    ];
    let fr1 = raw_http(addr, "GET", frame_url1, &frame_hdrs, None).await;
    assert_eq!(fr1.status, 200, "GET {frame_url1} failed: {}", fr1.body());
    let fr1_theme_href = format!("{origin}/assets/{h1}/ui/theme.css");
    assert!(
        fr1.body().contains(&fr1_theme_href) && !fr1.body().contains(&format!("/assets/{h0}/")),
        "frame document must reference overlaid manifest hash {h1}: {}",
        fr1.body()
    );
    let fr1_csp = header_val(&fr1.headers, "content-security-policy").expect("frame CSP");
    assert!(
        fr1_csp.contains(&format!("{origin}/assets/{h1}/ui/"))
            && fr1_csp.contains("connect-src 'none'")
            && !fr1_csp.contains("blob:")
            && !fr1_csp.contains("unsafe-inline"),
        "unexpected frame CSP: {fr1_csp}"
    );
    let fr1_css = raw_http(
        addr,
        "GET",
        &format!("/assets/{h1}/ui/theme.css"),
        &[("Origin", "null")],
        None,
    )
    .await;
    assert_eq!(fr1_css.status, 200);
    assert_eq!(
        header_val(&fr1_css.headers, "access-control-allow-origin"),
        Some("*")
    );
    assert!(fr1_css.body().contains("--imp-overlay-marker: 111"));
    assert_eq!(
        raw_http(addr, "GET", frame_url1, &frame_hdrs, None)
            .await
            .status,
        404,
        "frame capability must be single-use"
    );
    let sw1 = raw_http(addr, "GET", "/sw.js", &[], None).await;
    assert_eq!(sw1.status, 200);
    assert!(sw1.body().contains("imp-sw-v1:"));
    assert!(!sw1.body().contains("__IMP_ASSET_MANIFEST_HASH__"));

    // SSE pushes `frontend_reload` with the new `ui_version` even when `hot_reload = false`.
    let ev1 = read_sse_event(&mut sse, "frontend_reload").await;
    assert_eq!(ev1["ui_version"].as_str(), Some(v1.as_str()));
    assert_eq!(ev1["css_only"], Value::Bool(true));

    // 2. Same-length immediate in-place overwrite exercises the racy-mtime guard.
    let css_v1b = ":root { --imp-overlay-marker: 222; }\n";
    assert_eq!(css_v1b.len(), css_v1.len());
    std::fs::write(rel_a.join("ui/dist/theme.css"), css_v1b).unwrap();
    let rz1b: Value =
        serde_json::from_str(raw_http(addr, "GET", "/readyz", &[], None).await.body()).unwrap();
    let v1b = rz1b["ui_version"].as_str().unwrap().to_string();
    assert_ne!(v1b, v1, "same-length rapid CSS overwrite must flip ui_version");
    let ver1b: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/version", &[], None).await.body())
            .unwrap();
    let h1b = ver1b["asset_manifest_hash"].as_str().unwrap().to_string();
    let css1b = raw_http(addr, "GET", &format!("/assets/{h1b}/ui/theme.css"), &[], None).await;
    assert_eq!(css1b.body(), css_v1b);
    assert_ne!(header_val(&css1b.headers, "etag").unwrap(), etag_css1);

    // 3. Edit `ui/dist/boot.js` -> rotates non-CSS prefix, serves new JS + ETag, 404s old hash.
    let js0 = raw_http(addr, "GET", &format!("/assets/{h1b}/ui/boot.js"), &[], None).await;
    let etag_js0 = header_val(&js0.headers, "etag").unwrap().to_string();
    let js_v2 = "export const overlayBoot = 'v2';\n";
    std::fs::write(rel_a.join("ui/dist/boot.js"), js_v2).unwrap();
    let st2: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/state", &[], None).await.body()).unwrap();
    let v2 = st2["ui_version"].as_str().unwrap().to_string();
    assert_ne!(&v2[..8], &v1b[..8], "JS edit must rotate non-CSS prefix");
    let ver2: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/version", &[], None).await.body())
            .unwrap();
    let h2 = ver2["asset_manifest_hash"].as_str().unwrap().to_string();
    let js2 = raw_http(addr, "GET", &format!("/assets/{h2}/ui/boot.js"), &[], None).await;
    assert_eq!(js2.status, 200);
    assert_eq!(js2.body(), js_v2);
    assert_ne!(header_val(&js2.headers, "etag").unwrap(), etag_js0);
    assert_eq!(
        raw_http(addr, "GET", &format!("/assets/{h1b}/ui/boot.js"), &[], None)
            .await
            .status,
        404
    );

    // 4. Atomic symlink swap to `rel_b` overlaying both `plugins/*` and `extra/plugins/*`
    //    (without needing `plugin.toml` copied into the staged asset directory).
    std::fs::create_dir_all(rel_b.join("plugins/demo_core/ui/dist")).unwrap();
    std::fs::write(
        rel_b.join("plugins/demo_core/ui/dist/index.js"),
        "export const core = 'overlaid';\n",
    )
    .unwrap();
    std::fs::write(
        rel_b.join("plugins/demo_core/ui/panel.css"),
        ".demo-core { opacity: 0.99; }\n",
    )
    .unwrap();
    std::fs::create_dir_all(rel_b.join("ui/core/dist")).unwrap();
    std::fs::write(
        rel_b.join("ui/core/dist/sw.js"),
        "export const OVERLAY_SW = '__IMP_ASSET_MANIFEST_HASH__';\n",
    )
    .unwrap();
    std::fs::create_dir_all(rel_b.join("extra/plugins/demo_extra/ui/dist")).unwrap();
    std::fs::write(
        rel_b.join("extra/plugins/demo_extra/ui/dist/index.js"),
        "export const extra = 'overlaid-extra';\n",
    )
    .unwrap();
    let tmp_link = tmp.path().join("ui-assets.next");
    std::os::unix::fs::symlink(&rel_b, &tmp_link).unwrap();
    std::fs::rename(&tmp_link, &overlay_link).unwrap();

    let rz3: Value =
        serde_json::from_str(raw_http(addr, "GET", "/readyz", &[], None).await.body()).unwrap();
    assert_eq!(rz3["boot_id"].as_str(), Some(boot_id.as_str()));
    assert_ne!(rz3["ui_version"].as_str(), Some(v2.as_str()));
    let ver3: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/version", &[], None).await.body())
            .unwrap();
    let h3 = ver3["asset_manifest_hash"].as_str().unwrap().to_string();
    let sw3 = raw_http(addr, "GET", "/sw.js", &[], None).await;
    assert_eq!(sw3.status, 200);
    assert_eq!(sw3.body(), format!("export const OVERLAY_SW = '{h3}';\n"));

    let mvp: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/mvp/plugins", &[], None)
            .await
            .body(),
    )
    .unwrap();
    let core_sha = plugin_sha16(&mvp, "demo_core").expect("demo_core bundle");
    let extra_sha = plugin_sha16(&mvp, "demo_extra").expect("demo_extra bundle");
    let p_css = raw_http(
        addr,
        "GET",
        &format!("/plugin-assets/demo_core/{core_sha}/ui/panel.css"),
        &[],
        None,
    )
    .await;
    assert_eq!(p_css.status, 200);
    assert_eq!(p_css.body(), ".demo-core { opacity: 0.99; }\n");
    let p_extra = raw_http(
        addr,
        "GET",
        &format!("/plugin-assets/demo_extra/{extra_sha}/ui/dist/index.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(p_extra.status, 200);
    assert_eq!(p_extra.body(), "export const extra = 'overlaid-extra';\n");

    srv.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn ui_assets_overlay_rejects_traversal_symlinks_and_non_assets_with_404() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("sec.db");
    let _ = impromptu_store::open_store_path(&db).unwrap();

    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(outside.join("ui/dist")).unwrap();
    let secret = outside.join("secret.txt");
    std::fs::write(&secret, "TOP_SECRET_OUTSIDE_ROOT").unwrap();
    std::fs::write(outside.join("ui/dist/index.js"), "TOP_SECRET_PLUGIN").unwrap();

    let root = tmp.path().join("overlay");
    std::fs::create_dir_all(root.join("ui/dist")).unwrap();
    std::fs::create_dir_all(root.join("ui/static")).unwrap();
    std::fs::create_dir_all(root.join("ui/src")).unwrap();
    std::fs::write(root.join("ui/src/lib.rs"), "pub fn secret_rs() {}").unwrap();
    std::fs::write(root.join("ui/Cargo.toml"), "[package]\nname = 'secret'\n").unwrap();
    std::fs::write(root.join("ui/dist/unlisted.js"), "/* not in manifest */").unwrap();
    std::os::unix::fs::symlink(&secret, root.join("ui/dist/theme.css")).unwrap();
    std::os::unix::fs::symlink(&secret, root.join("ui/static/manifest.webmanifest")).unwrap();

    std::fs::create_dir_all(root.join("plugins/demo_core/ui/dist")).unwrap();
    std::fs::write(
        root.join("plugins/demo_core/ui/dist/index.js"),
        "export const ok = true;\n",
    )
    .unwrap();
    std::fs::write(root.join("plugins/demo_core/ui/secret.rs"), "fn nope() {}").unwrap();
    std::fs::write(root.join("plugins/demo_core/ui/secret.toml"), "k = 'v'\n").unwrap();
    std::os::unix::fs::symlink(&secret, root.join("plugins/demo_core/ui/leak.css")).unwrap();

    // Symlinked plugin directory must fail closed (404, no fallback to embedded `demo_extra`).
    std::os::unix::fs::symlink(&outside, root.join("plugins/demo_extra")).unwrap();
    // Unregistered plugin directory must never be exposed.
    std::fs::create_dir_all(root.join("plugins/unregistered/ui/dist")).unwrap();
    std::fs::write(
        root.join("plugins/unregistered/ui/dist/index.js"),
        "export const evil = 1;\n",
    )
    .unwrap();

    // Record embedded `demo_extra` sha16 first to prove symlinked overlay does not fall back to it.
    let mut cfg_emb = ServerConfig::new(tmp.path().join("emb.db"))
        .with_ui_assets_root(None)
        .with_embedded_plugin_assets(test_embedded_plugin_packs());
    cfg_emb.port = 0;
    cfg_emb.hot_reload = false;
    cfg_emb.allow_unauthenticated = true;
    let srv_emb = start_server(cfg_emb).await.unwrap();
    let mvp_emb: Value = serde_json::from_str(
        raw_http(srv_emb.addr(), "GET", "/api/mvp/plugins", &[], None)
            .await
            .body(),
    )
    .unwrap();
    let emb_extra_sha = plugin_sha16(&mvp_emb, "demo_extra").unwrap();
    srv_emb.shutdown().await;

    let mut cfg = ServerConfig::new(&db)
        .with_ui_assets_root(Some(root))
        .with_embedded_plugin_assets(test_embedded_plugin_packs());
    cfg.port = 0;
    cfg.hot_reload = false;
    cfg.allow_unauthenticated = true;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let ver: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/version", &[], None).await.body())
            .unwrap();
    let hash = ver["asset_manifest_hash"].as_str().unwrap();
    let mvp: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/mvp/plugins", &[], None)
            .await
            .body(),
    )
    .unwrap();
    let core_sha = plugin_sha16(&mvp, "demo_core").expect("demo_core still present");
    assert_eq!(plugin_sha16(&mvp, "demo_extra"), None, "symlinked plugin rejected");
    assert_eq!(plugin_sha16(&mvp, "unregistered"), None, "unregistered plugin hidden");

    let forbidden_paths = [
        format!("/assets/{hash}/ui/theme.css"),
        format!("/assets/{hash}/ui/unlisted.js"),
        format!("/assets/{hash}/ui/src/lib.rs"),
        format!("/assets/{hash}/ui/Cargo.toml"),
        format!("/assets/{hash}/ui/../../outside/secret.txt"),
        format!("/assets/{hash}/ui/%2e%2e/Cargo.toml"),
        format!("/assets/{hash}/ui/boot.js%00.css"),
        format!("/assets/{hash}/ui/..\\Cargo.toml"),
        "/manifest.webmanifest".to_string(),
        format!("/plugin-assets/demo_core/{core_sha}/ui/leak.css"),
        format!("/plugin-assets/demo_core/{core_sha}/ui/secret.rs"),
        format!("/plugin-assets/demo_core/{core_sha}/ui/secret.toml"),
        format!("/plugin-assets/demo_core/{core_sha}/ui/../../outside/secret.txt"),
        format!("/plugin-assets/demo_core/{core_sha}/ui/%2e%2e/secret.toml"),
        format!("/plugin-assets/demo_extra/{emb_extra_sha}/ui/dist/index.js"),
        format!("/plugin-assets/unregistered/{core_sha}/ui/dist/index.js"),
    ];
    for path in forbidden_paths {
        let resp = raw_http(addr, "GET", &path, &[], None).await;
        assert_eq!(resp.status, 404, "expected 404 for {path}, got {}", resp.status);
        assert!(!resp.body().contains("TOP_SECRET"), "leaked secret on {path}");
    }

    srv.shutdown().await;
}

#[tokio::test]
async fn ui_assets_overlay_absent_isolates_embedded_plugins_from_disk_paths_and_hashes_dist_meta() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = TempDir::new().unwrap();

    // Mirror `~/.local/share/impromptu-demo/plugins -> <workspace>/plugins`: a symlinked parent
    // whose child plugin dirs are regular directories (so `lstat` on `plugins/demo_core` passes).
    let real_plugins = tmp.path().join("workspace/plugins");
    let disk_core = real_plugins.join("demo_core");
    let disk_oop = real_plugins.join("oop_extra");
    std::fs::create_dir_all(disk_core.join("ui/dist")).unwrap();
    std::fs::write(
        disk_core.join("plugin.toml"),
        "name = \"demo_core\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        disk_core.join("ui/dist/index.js"),
        "export const core = 'UNSTAGED_DISK_LEAK';\n",
    )
    .unwrap();
    std::fs::write(
        disk_core.join("ui/panel.css"),
        ".demo-core { content: 'UNSTAGED_DISK_V1'; }\n",
    )
    .unwrap();

    std::fs::create_dir_all(disk_oop.join("ui/dist")).unwrap();
    std::fs::write(
        disk_oop.join("plugin.toml"),
        "name = \"oop_extra\"\nversion = \"0.1.0\"\n\n[ui]\n\n[[ui.blocks]]\nkind = \"oop_extra.panel\"\ntitle = \"OOP Panel\"\n\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
    )
    .unwrap();
    std::fs::write(
        disk_oop.join("ui/dist/index.js"),
        "export const oop = 'from_disk';\n",
    )
    .unwrap();

    let link_plugins = tmp.path().join("linked_plugins");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real_plugins, &link_plugins).unwrap();
    #[cfg(not(unix))]
    let link_plugins = real_plugins.clone();

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\", \"{}\"]\n\n[plugins.demo_core]\nenabled = true\n\n[plugins.oop_extra]\nenabled = true\nallow = [\"widgets\"]\n",
            link_plugins.join("demo_core").display(),
            link_plugins.join("oop_extra").display(),
        ),
    )
    .unwrap();

    // Baseline server with `ui_assets_root = None`: on-disk `[plugins].paths` wins for `demo_core`.
    let db_unset = tmp.path().join("unset.db");
    let _ = impromptu_store::open_store_path(&db_unset).unwrap();
    let mut cfg_unset = ServerConfig::new(&db_unset)
        .with_ui_assets_root(None)
        .with_embedded_plugin_assets(test_embedded_plugin_packs());
    cfg_unset.port = 0;
    cfg_unset.hot_reload = false;
    cfg_unset.allow_unauthenticated = true;
    cfg_unset.config_path = Some(cfg_path.clone());
    let srv_unset = start_server(cfg_unset).await.unwrap();
    let mvp_unset: Value = serde_json::from_str(
        raw_http(srv_unset.addr(), "GET", "/api/mvp/plugins", &[], None)
            .await
            .body(),
    )
    .unwrap();
    let disk_core_sha = plugin_sha16(&mvp_unset, "demo_core").expect("unset demo_core");
    let unset_js = raw_http(
        srv_unset.addr(),
        "GET",
        &format!("/plugin-assets/demo_core/{disk_core_sha}/ui/dist/index.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(unset_js.status, 200);
    assert!(unset_js.body().contains("UNSTAGED_DISK_LEAK"));
    srv_unset.shutdown().await;

    // Server with `ui_assets_root` set to an absent directory: embedded `demo_core` MUST stay
    // isolated from un-staged `[plugins].paths`, while non-embedded `oop_extra` still loads.
    let overlay_root = tmp.path().join("ui-assets-absent");
    let db_iso = tmp.path().join("iso.db");
    let _ = impromptu_store::open_store_path(&db_iso).unwrap();
    let mut cfg_iso = ServerConfig::new(&db_iso)
        .with_ui_assets_root(Some(overlay_root.clone()))
        .with_embedded_plugin_assets(test_embedded_plugin_packs());
    cfg_iso.port = 0;
    cfg_iso.poll_ms = 25;
    cfg_iso.hot_reload = false;
    cfg_iso.allow_unauthenticated = true;
    cfg_iso.config_path = Some(cfg_path);
    cfg_iso.plugin_roots = vec![link_plugins.join("demo_core"), link_plugins.join("oop_extra")];
    let srv_iso = start_server(cfg_iso).await.unwrap();
    let addr = srv_iso.addr();

    let mvp_iso: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/mvp/plugins", &[], None)
            .await
            .body(),
    )
    .unwrap();
    let emb_core_sha = plugin_sha16(&mvp_iso, "demo_core").expect("isolated demo_core");
    assert_ne!(emb_core_sha, disk_core_sha, "must not advertise un-staged disk sha16");
    let emb_js = raw_http(
        addr,
        "GET",
        &format!("/plugin-assets/demo_core/{emb_core_sha}/ui/dist/index.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(emb_js.status, 200);
    assert!(emb_js.body().contains("embedded"));
    assert!(!emb_js.body().contains("UNSTAGED_DISK_LEAK"));

    // Direct request for the un-staged disk sha16 must 404.
    let leak_resp = raw_http(
        addr,
        "GET",
        &format!("/plugin-assets/demo_core/{disk_core_sha}/ui/dist/index.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(leak_resp.status, 404);

    // Non-embedded OOP plugin remains served from disk with immutable `sandboxed`/`ring2` trust
    // and zero `entryUrl`/`bootUrl` (even when also staged inside `UiAssetOverlay`).
    let oop_entry = mvp_iso["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "oop_extra")
        .expect("oop_extra entry");
    assert_eq!(oop_entry["trust"], "sandboxed");
    assert_eq!(oop_entry["ring"], "ring2");
    assert!(oop_entry.get("entryUrl").is_none() && oop_entry.get("bootUrl").is_none());
    assert_eq!(oop_entry["blocks"][0]["kind"], "oop_extra.panel");
    let core_entry = mvp_iso["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "demo_core")
        .expect("demo_core entry");
    assert_eq!(core_entry["trust"], "first-party");
    assert_eq!(core_entry["ring"], "ring1a");
    assert!(core_entry["entryUrl"].as_str().is_some());
    let oop_sha = plugin_sha16(&mvp_iso, "oop_extra").expect("oop_extra bundle");
    let oop_js = raw_http(
        addr,
        "GET",
        &format!("/plugin-assets/oop_extra/{oop_sha}/ui/dist/index.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(oop_js.status, 200);
    assert!(oop_js.body().contains("from_disk"));

    // Staging `oop_extra` in `UiAssetOverlay` updates its assets/blocks but NEVER promotes it to `first-party`.
    let ov_oop = overlay_root.join("plugins/oop_extra");
    std::fs::create_dir_all(ov_oop.join("ui/dist")).unwrap();
    std::fs::write(
        ov_oop.join("plugin.toml"),
        "name = \"oop_extra\"\nversion = \"0.1.0\"\n[ui]\n[[ui.blocks]]\nkind = \"oop_extra.panel\"\ntitle = \"Staged OOP\"\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
    )
    .unwrap();
    std::fs::write(ov_oop.join("ui/dist/index.js"), "export const oop = 'staged';\n").unwrap();
    let mvp_ov_oop: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/mvp/plugins", &[], None).await.body(),
    )
    .unwrap();
    let ov_oop_entry = mvp_ov_oop["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "oop_extra")
        .expect("staged oop_extra");
    assert_eq!(ov_oop_entry["trust"], "sandboxed");
    assert_eq!(ov_oop_entry["ring"], "ring2");
    assert!(ov_oop_entry.get("entryUrl").is_none() && ov_oop_entry.get("bootUrl").is_none());
    assert_eq!(ov_oop_entry["blocks"][0]["representations"].as_array().unwrap().len(), 1);
    assert_eq!(ov_oop_entry["blocks"][0]["representations"][0]["paradigm"], "imp.frame@1");
    std::fs::remove_dir_all(&overlay_root).unwrap();

    // Mutating un-staged disk `demo_core` must NOT flip `/readyz` `ui_version`.
    let r0: Value =
        serde_json::from_str(raw_http(addr, "GET", "/readyz", &[], None).await.body()).unwrap();
    let v0 = r0["ui_version"].as_str().unwrap().to_string();
    std::fs::write(
        disk_core.join("ui/panel.css"),
        ".demo-core { content: 'UNSTAGED_DISK_V2_MID_SYNC'; }\n",
    )
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    let r1: Value =
        serde_json::from_str(raw_http(addr, "GET", "/readyz", &[], None).await.body()).unwrap();
    assert_eq!(r1["ui_version"].as_str(), Some(v0.as_str()));

    // Populating `ui/dist/llms.txt` and `ui/dist/custom-elements.json` inside the overlay flips
    // `/readyz` `ui_version` (non-CSS channel).
    std::fs::create_dir_all(overlay_root.join("ui/dist")).unwrap();
    std::fs::write(overlay_root.join("ui/dist/llms.txt"), "# llms v1\n").unwrap();
    let r2: Value =
        serde_json::from_str(raw_http(addr, "GET", "/readyz", &[], None).await.body()).unwrap();
    let v2 = r2["ui_version"].as_str().unwrap().to_string();
    assert_ne!(v2, v0, "llms.txt must affect ui_version");

    std::fs::write(
        overlay_root.join("ui/dist/custom-elements.json"),
        "{\"schemaVersion\":\"1.0.0\"}\n",
    )
    .unwrap();
    let r3: Value =
        serde_json::from_str(raw_http(addr, "GET", "/readyz", &[], None).await.body()).unwrap();
    let v3 = r3["ui_version"].as_str().unwrap().to_string();
    assert_ne!(v3, v2, "custom-elements.json must affect ui_version");

    srv_iso.shutdown().await;
}

fn assert_no_store(raw_headers: &str, label: &str) {
    assert!(
        header_val(raw_headers, "cache-control")
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("no-store"),
        "{label} must set Cache-Control: no-store: {raw_headers}"
    );
}

/// Compares two sequential discovery responses for exact equality while allowing
/// `schema_version` to advance monotonically if background startup workers register
/// an ORM table on a fresh store between the two requests.
fn assert_handshake_eq_monotonic_schema(earlier: &Value, later: &Value) {
    let sv1 = earlier["schema_version"].as_u64().expect("earlier schema_version u64");
    let sv2 = later["schema_version"].as_u64().expect("later schema_version u64");
    assert!(sv1 >= 1 && sv2 >= sv1, "schema_version must be >= 1 and monotonic: {sv1} -> {sv2}");
    let mut a = earlier.clone();
    let mut b = later.clone();
    a.as_object_mut().unwrap().remove("schema_version");
    b.as_object_mut().unwrap().remove("schema_version");
    assert_eq!(a, b);
}

#[tokio::test]
async fn discovery_handshake_root_persistence_and_zero_leak() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = TempDir::new().unwrap();
    let store_dir = tmp.path().join("store");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&store_dir).unwrap();
    let db = store_dir.join("main.db");
    let seed = impromptu_store::open_store_path(&db).unwrap();
    let sync_meta = seed.sync_meta().unwrap();

    let secret = "top-secret-m1-1-token-value";
    let mut cfg = ServerConfig::new(&db)
        .with_ui_assets_root(None)
        .with_human_user("secretviewer");
    cfg.port = 0;
    cfg.auth_token = Some(secret.into());
    cfg.auth_dir = Some(auth_dir.clone());
    cfg.poll_ms = 25;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // Protected routes stay gated while both discovery endpoints are auth-exempt.
    assert_eq!(raw_http(addr, "GET", "/api/version", &[], None).await.status, 401);
    assert_eq!(raw_http(addr, "GET", "/api/state", &[], None).await.status, 401);

    let sv_before = seed.sync_meta().unwrap().schema_version;
    let wk = raw_http(addr, "GET", "/.well-known/impromptu", &[], None).await;
    let hello = raw_http(addr, "GET", "/api/hello", &[], None).await;
    let sv_after = seed.sync_meta().unwrap().schema_version;
    assert_eq!(wk.status, 200, "{}", wk.body());
    assert_eq!(hello.status, 200, "{}", hello.body());
    assert_no_store(&wk.headers, "GET /.well-known/impromptu");
    assert_no_store(&hello.headers, "GET /api/hello");

    let wk_json: Value = serde_json::from_str(wk.body()).unwrap();
    let hello_json: Value = serde_json::from_str(hello.body()).unwrap();
    assert_handshake_eq_monotonic_schema(&wk_json, &hello_json);

    let obj = wk_json.as_object().expect("handshake JSON object");
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut expected_keys = vec![
        "service",
        "instance_id",
        "display_name",
        "protocol_version",
        "min_protocol_version",
        "ui_version",
        "asset_manifest_hash",
        "schema_version",
        "min_client_schema",
        "base_path",
        "auth_modes",
        "capabilities",
        "limits",
        "push",
        "oidc",
    ];
    expected_keys.sort_unstable();
    assert_eq!(keys, expected_keys);

    assert_eq!(wk_json["service"], "impromptu");
    let instance_id = wk_json["instance_id"].as_str().unwrap().to_string();
    assert!(
        instance_id.starts_with("inst_")
            && instance_id.len() == 37
            && instance_id[5..]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "unexpected instance_id: {instance_id}"
    );
    assert!(wk_json["display_name"].is_null(), "unset instance_name must be null");
    assert_eq!(wk_json["protocol_version"], 1);
    assert_eq!(wk_json["min_protocol_version"], 1);
    assert!(!wk_json["ui_version"].as_str().unwrap().is_empty());
    assert_eq!(wk_json["asset_manifest_hash"].as_str().unwrap().len(), 16);
    let wk_sv = wk_json["schema_version"].as_u64().unwrap();
    let hello_sv = hello_json["schema_version"].as_u64().unwrap();
    assert!(
        sv_before <= wk_sv && wk_sv <= hello_sv && hello_sv <= sv_after,
        "schema_version out of live sync_meta bounds: {sv_before} <= {wk_sv} <= {hello_sv} <= {sv_after}"
    );
    assert_eq!(wk_json["min_client_schema"], 1);
    assert_eq!(wk_json["base_path"], "");
    assert_eq!(wk_json["auth_modes"], serde_json::json!(["bearer_token", "cookie"]));
    assert_eq!(
        wk_json["capabilities"],
        serde_json::json!(["ops.dedupe_v1", "frame.cap_v1", "blobs.v1", "feedback.v1"])
    );
    assert_eq!(
        wk_json["limits"],
        serde_json::json!({ "max_blob_bytes": 8 * 1024 * 1024, "sse_max_gap": 2000 })
    );
    assert_eq!(
        wk_json["push"],
        serde_json::json!({ "enabled": false, "modes": [], "webpush_vapid_pubkey": null })
    );
    assert!(wk_json["oidc"].is_null());

    // Zero secret, path, store_uid, or username leakage.
    let raw_body = wk.body();
    for forbidden in [
        secret,
        "secretviewer",
        sync_meta.store_uid.as_str(),
        &tmp.path().to_string_lossy(),
        &auth_dir.to_string_lossy(),
        "main.db",
    ] {
        assert!(
            !raw_body.contains(forbidden),
            "discovery payload leaked {forbidden:?}: {raw_body}"
        );
    }

    // Root /shell.html conditional GET stays deterministic right after fresh startup.
    let root_shell = raw_http(addr, "GET", "/shell.html", &[], None).await;
    assert_eq!(root_shell.status, 200, "{}", root_shell.body());
    let root_etag = header_val(&root_shell.headers, "etag").expect("/shell.html ETag");
    assert_shell_not_modified(addr, "/shell.html", root_etag, root_shell.body()).await;
    assert!(
        !root_shell.body().contains("imp-schema-version"),
        "static shell must omit live store schema_version"
    );

    // Verify 0700 auth_dir and 0600 instance_id file on disk.
    let id_path = auth_dir.join("instance_id");
    assert_eq!(std::fs::read_to_string(&id_path).unwrap().trim(), instance_id);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(&id_path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    srv.shutdown().await;

    // Restarting against the same auth_dir preserves instance_id; unauthenticated mode reports [].
    let mut cfg2 = ServerConfig::new(&db);
    cfg2.port = 0;
    cfg2.auth_dir = Some(auth_dir);
    cfg2.poll_ms = 25;
    let srv2 = start_server(cfg2).await.unwrap();
    let h2 = raw_http(srv2.addr(), "GET", "/api/hello", &[], None).await;
    assert_eq!(h2.status, 200);
    let h2_json: Value = serde_json::from_str(h2.body()).unwrap();
    assert_eq!(h2_json["instance_id"], instance_id);
    assert_eq!(h2_json["auth_modes"], serde_json::json!([]));
    srv2.shutdown().await;
}

#[tokio::test]
async fn discovery_and_routes_honor_base_path_subpath() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = TempDir::new().unwrap();
    let store_dir = tmp.path().join("store");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&store_dir).unwrap();
    let db = store_dir.join("sub.db");
    let _seed = impromptu_store::open_store_path(&db).unwrap();

    let token = "subpath-secret-tok";
    let mut cfg = ServerConfig::new(&db).with_ui_assets_root(None);
    cfg.port = 0;
    cfg.auth_token = Some(token.into());
    cfg.auth_dir = Some(auth_dir);
    cfg.base_path = "/imp/".into();
    cfg.instance_name = Some("Home Lab".into());
    cfg.public_url = Some("https://lab.example.com:443/imp/".into());
    cfg.hot_reload = false;
    cfg.poll_ms = 25;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let root_wk = raw_http(addr, "GET", "/.well-known/impromptu", &[], None).await;
    let sub_wk = raw_http(addr, "GET", "/imp/.well-known/impromptu", &[], None).await;
    let sub_hello = raw_http(addr, "GET", "/imp/api/hello", &[], None).await;
    for (label, resp) in [
        ("root well-known", &root_wk),
        ("sub well-known", &sub_wk),
        ("sub hello", &sub_hello),
    ] {
        assert_eq!(resp.status, 200, "{label}: {}", resp.body());
        assert_no_store(&resp.headers, label);
    }
    let j_root: Value = serde_json::from_str(root_wk.body()).unwrap();
    let j_sub: Value = serde_json::from_str(sub_wk.body()).unwrap();
    let j_hello: Value = serde_json::from_str(sub_hello.body()).unwrap();
    assert_handshake_eq_monotonic_schema(&j_root, &j_sub);
    assert_handshake_eq_monotonic_schema(&j_sub, &j_hello);
    assert_eq!(j_root["base_path"], "/imp");
    assert_eq!(j_root["display_name"], "Home Lab");
    let manifest_hash = j_root["asset_manifest_hash"].as_str().unwrap().to_string();

    // Unprefixed /api/hello and non-boundary /imp2/... do not match.
    assert_eq!(raw_http(addr, "GET", "/api/hello", &[], None).await.status, 404);
    assert_eq!(raw_http(addr, "GET", "/imp2/api/hello", &[], None).await.status, 404);
    assert_eq!(raw_http(addr, "GET", "/imp/api/state", &[], None).await.status, 401);

    // Unauthenticated /imp and /imp/ return login page targeting /imp/api/auth/login.
    for p in ["/imp", "/imp/"] {
        let login_page = raw_http(addr, "GET", p, &[], None).await;
        assert_eq!(login_page.status, 401, "{p}");
        assert!(login_page.body().contains("fetch('/imp/api/auth/login'"), "{p}");
        assert!(login_page.body().contains("location.replace('/imp/')"), "{p}");
        assert!(login_page.body().contains("href=\"/imp/favicon.svg?v="), "{p}");
    }

    // Query-token login redirects to /imp/ with Path=/imp cookie.
    let qlogin = raw_http(addr, "GET", &format!("/imp/?token={token}"), &[], None).await;
    assert_eq!(qlogin.status, 303);
    assert_eq!(header_val(&qlogin.headers, "location"), Some("/imp/"));
    assert!(
        header_val(&qlogin.headers, "set-cookie")
            .unwrap_or("")
            .contains("Path=/imp"),
        "{}",
        qlogin.headers
    );

    // POST /imp/api/auth/login and logout scope cookie Path=/imp.
    let login_payload = format!(r#"{{"token":"{token}"}}"#);
    let login = raw_http(
        addr,
        "POST",
        "/imp/api/auth/login",
        &[("content-type", "application/json")],
        Some(&login_payload),
    )
    .await;
    assert_eq!(login.status, 200);
    assert!(header_val(&login.headers, "set-cookie").unwrap_or("").contains("Path=/imp"));
    let logout = raw_http(addr, "POST", "/imp/api/auth/logout", &[], None).await;
    assert_eq!(logout.status, 200);
    assert!(
        header_val(&logout.headers, "set-cookie")
            .unwrap_or("")
            .contains("Path=/imp; Max-Age=0")
    );

    // Public immutable asset, manifest, and sw.js under /imp.
    let css = raw_http(
        addr,
        "GET",
        &format!("/imp/assets/{manifest_hash}/ui/theme.css"),
        &[],
        None,
    )
    .await;
    assert_eq!(css.status, 200);
    let sw = raw_http(addr, "GET", "/imp/sw.js", &[], None).await;
    assert_eq!(sw.status, 200);
    assert_eq!(header_val(&sw.headers, "service-worker-allowed"), Some("/imp/"));
    let inst_id = j_root["instance_id"].as_str().unwrap();
    let ui_ver = j_root["ui_version"].as_str().unwrap();
    assert!(sw.body().contains(inst_id), "/imp/sw.js missing instance_id");
    assert!(sw.body().contains(ui_ver), "/imp/sw.js missing ui_version");
    assert!(sw.body().contains("'/imp'"), "/imp/sw.js missing base_path");
    for ph in ["__IMP_UI_VERSION__", "__IMP_ASSET_MANIFEST_HASH__", "__IMP_INSTANCE_ID__", "__IMP_BASE_PATH__"] {
        assert!(!sw.body().contains(ph), "/imp/sw.js left raw placeholder {ph}");
    }

    // Auth-exempt, cacheable, non-personalized GET /imp/shell.html with SHA-256-hashed CSP.
    let static_shell = raw_http(addr, "GET", "/imp/shell.html", &[], None).await;
    assert_eq!(static_shell.status, 200, "{}", static_shell.body());
    assert_eq!(
        header_val(&static_shell.headers, "cache-control"),
        Some("public, max-age=0, must-revalidate")
    );
    assert!(header_val(&static_shell.headers, "set-cookie").is_none());
    let static_csp = header_val(&static_shell.headers, "content-security-policy").unwrap_or("");
    assert!(static_csp.contains("'sha256-"), "expected hashed CSP, got: {static_csp}");
    assert!(!static_csp.contains("'nonce-"), "static shell CSP must be nonce-free: {static_csp}");
    let ss_body = static_shell.body();
    assert!(ss_body.contains(&format!("name=\"imp-instance-id\" content=\"{inst_id}\"")));
    assert!(ss_body.contains("name=\"imp-base-path\" content=\"/imp\""));
    assert!(ss_body.contains(&format!("name=\"imp-ui-build-id\" content=\"{ui_ver}\"")));
    assert!(ss_body.contains("name=\"imp-static-shell\" content=\"1\""));
    assert!(ss_body.contains(&format!("/imp/assets/{manifest_hash}/ui/shell_boot.js")));
    assert!(!ss_body.contains("imp-user-name"), "static shell must omit user PII");
    assert!(!ss_body.contains("imp-mvp-plugins"), "static shell must omit plugin inventory");
    assert!(!ss_body.contains(token), "static shell must omit secrets");
    let etag = header_val(&static_shell.headers, "etag").expect("/imp/shell.html ETag");
    assert_shell_not_modified(addr, "/imp/shell.html", etag, ss_body).await;
    assert!(
        !ss_body.contains("imp-schema-version"),
        "static shell must omit live store schema_version"
    );
    let mf = raw_http(addr, "GET", "/imp/manifest.webmanifest", &[], None).await;
    assert_eq!(mf.status, 200);
    let mf_json: Value = serde_json::from_str(mf.body()).unwrap();
    assert_eq!(mf_json["id"], "/imp/");
    assert_eq!(mf_json["start_url"], "/imp/");
    assert_eq!(mf_json["scope"], "/imp/");
    assert!(mf_json["icons"][0]["src"].as_str().unwrap().starts_with("/imp/icon-"));

    // Authenticated shell, guardrails redirect, blob upload/fetch, and frame mint/fetch.
    let auth_hdr = format!("Bearer {token}");
    let shell = raw_http(addr, "GET", "/imp/", &[("authorization", &auth_hdr)], None).await;
    assert_eq!(shell.status, 200);
    assert!(shell.body().contains(&format!("/imp/assets/{manifest_hash}/ui/theme/index.js")));
    assert!(shell.body().contains("href=\"/imp/manifest.webmanifest"));
    assert!(shell.body().contains("href=\"/imp/favicon.svg?v="));
    assert!(shell.body().contains(&format!("name=\"imp-instance-id\" content=\"{inst_id}\"")));
    assert!(shell.body().contains("name=\"imp-base-path\" content=\"/imp\""));
    assert!(shell.body().contains("name=\"imp-schema-version\" content=\""));
    assert!(!shell.body().contains("name=\"imp-hot-reload\""));

    let plugins_resp =
        raw_http(addr, "GET", "/imp/api/mvp/plugins", &[("authorization", &auth_hdr)], None).await;
    assert_eq!(plugins_resp.status, 200, "{}", plugins_resp.body());
    let plugins_json: Value = serde_json::from_str(plugins_resp.body()).unwrap();
    assert_eq!(plugins_json["ui_version"], ui_ver);
    assert_eq!(plugins_json["asset_manifest_hash"], manifest_hash);
    assert_eq!(plugins_json["shell_url"], "/imp/shell.html");
    assert_eq!(plugins_json["auth_required"], true);
    let ui_assets = plugins_json["ui_assets"].as_array().expect("ui_assets array");
    assert!(!ui_assets.is_empty());
    assert!(ui_assets.iter().all(|u| u.as_str().unwrap_or("").starts_with("/imp/")));
    assert!(
        ui_assets.iter().any(|u| u.as_str().unwrap_or("").ends_with("/ui/shell_boot.js")),
        "ui_assets must include shell_boot.js"
    );

    let gr = raw_http(addr, "GET", "/imp/guardrails", &[("authorization", &auth_hdr)], None).await;
    assert_eq!(gr.status, 303);
    assert_eq!(header_val(&gr.headers, "location"), Some("/imp/?view=guardrails"));

    let blob_up = raw_http(
        addr,
        "POST",
        "/imp/api/blobs?filename=note.txt",
        &[("authorization", &auth_hdr), ("content-type", "text/plain")],
        Some("hello subpath"),
    )
    .await;
    assert_eq!(blob_up.status, 201, "{}", blob_up.body());
    let blob_json: Value = serde_json::from_str(blob_up.body()).unwrap();
    let blob_url = blob_json["url"].as_str().unwrap();
    assert!(blob_url.starts_with("/imp/api/blobs/"), "got: {blob_url}");
    let blob_get = raw_http(addr, "GET", blob_url, &[("authorization", &auth_hdr)], None).await;
    assert_eq!(blob_get.status, 200);
    assert_eq!(
        header_val(&blob_get.headers, "cache-control"),
        Some("private, max-age=31536000, immutable")
    );
    assert_eq!(blob_get.body(), "hello subpath");

    let origin = format!("http://{addr}");
    let frame_mint = raw_http(
        addr,
        "POST",
        "/imp/api/frame",
        &[
            ("authorization", &auth_hdr),
            ("content-type", "application/json"),
            ("origin", &origin),
        ],
        Some(r#"{"title":"T","srcHtml":"<p>ok</p>"}"#),
    )
    .await;
    assert_eq!(frame_mint.status, 201, "{}", frame_mint.body());
    let frame_json: Value = serde_json::from_str(frame_mint.body()).unwrap();
    let frame_url = frame_json["url"].as_str().unwrap();
    assert!(frame_url.starts_with("/imp/api/frame/"), "got: {frame_url}");
    let frame_get = raw_http(addr, "GET", frame_url, &[], None).await;
    assert_eq!(frame_get.status, 200, "{}", frame_get.body());
    let frame_csp = header_val(&frame_get.headers, "content-security-policy").unwrap_or("");
    assert!(
        frame_csp.contains(&format!("{origin}/imp/assets/{manifest_hash}/ui/")),
        "got CSP: {frame_csp}"
    );
    assert!(frame_get.body().contains(&format!("{origin}/imp/assets/{manifest_hash}/ui/theme.css")));

    srv.shutdown().await;
}

#[tokio::test]
async fn auth_dir_inside_store_tree_and_invalid_base_path_fail_closed() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = TempDir::new().unwrap();
    let primary_dir = tmp.path().join("primary");
    let secondary_dir = tmp.path().join("secondary");
    let safe_auth = tmp.path().join("auth");
    std::fs::create_dir_all(&primary_dir).unwrap();
    std::fs::create_dir_all(&secondary_dir).unwrap();
    let primary_db = primary_dir.join("store.db");
    let secondary_db = secondary_dir.join("extra.db");
    let _p = impromptu_store::open_store_path(&primary_db).unwrap();
    let _s = impromptu_store::open_store_path(&secondary_db).unwrap();

    // Equal to primary store parent, nested under primary, and nested under secondary all fail.
    let mut bad_dirs = vec![
        primary_dir.clone(),
        primary_dir.join("auth"),
        secondary_dir.join("nested/auth"),
    ];
    #[cfg(unix)]
    {
        let sym = tmp.path().join("sym_to_primary_auth");
        std::os::unix::fs::symlink(primary_dir.join("auth"), &sym).unwrap();
        bad_dirs.push(sym);
    }
    for bad in bad_dirs {
        let mut cfg = ServerConfig::new(&primary_db).with_store("extra", &secondary_db);
        cfg.port = 0;
        cfg.auth_dir = Some(bad.clone());
        let err = start_server(cfg)
            .await
            .err()
            .unwrap_or_else(|| panic!("expected rejection for auth_dir {}", bad.display()));
        assert!(err.contains("ui.auth_dir"), "unexpected error: {err}");
        assert!(!primary_dir.join("auth").exists());
        assert!(!secondary_dir.join("nested").exists());
    }

    // Invalid base_path fails closed at startup.
    for bad_bp in ["imp", "/imp//x", "/imp/../x", "/imp?a=1", "/imp#h", "/.well-known"] {
        let mut cfg = ServerConfig::new(&primary_db);
        cfg.port = 0;
        cfg.auth_dir = Some(safe_auth.clone());
        cfg.base_path = bad_bp.into();
        assert!(start_server(cfg).await.is_err(), "must reject base_path {bad_bp:?}");
    }

    // Runtime POST /api/store rejects switching to a store whose parent contains active auth_dir.
    let parent_db = tmp.path().join("enclosing.db");
    let _e = impromptu_store::open_store_path(&parent_db).unwrap();
    let mut cfg = ServerConfig::new(&primary_db);
    cfg.port = 0;
    cfg.auth_dir = Some(safe_auth);
    cfg.poll_ms = 25;
    let srv = start_server(cfg).await.unwrap();
    let switch_body = serde_json::json!({ "path": parent_db.to_string_lossy() }).to_string();
    let switch_resp = raw_http(
        srv.addr(),
        "POST",
        "/api/store",
        &[("content-type", "application/json")],
        Some(&switch_body),
    )
    .await;
    assert_eq!(switch_resp.status, 400, "{}", switch_resp.body());
    srv.shutdown().await;
}

#[tokio::test]
async fn trusted_proxies_gate_forwarded_headers_and_reject_spoofing() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = TempDir::new().unwrap();
    let store_dir = tmp.path().join("store");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&store_dir).unwrap();
    let db = store_dir.join("proxy.db");
    let _seed = impromptu_store::open_store_path(&db).unwrap();
    let token = "proxy-test-secret";
    let login_body = format!(r#"{{"token":"{token}"}}"#);
    let auth_hdr = format!("Bearer {token}");

    // 1. Untrusted peer (127.0.0.1 is NOT in 10.0.0.0/8), even with allow_remote = true.
    let mut untrusted_cfg = ServerConfig::new(&db).with_human_user("cfguser");
    untrusted_cfg.port = 0;
    untrusted_cfg.allow_remote = true;
    untrusted_cfg.auth_token = Some(token.into());
    untrusted_cfg.auth_dir = Some(auth_dir.clone());
    untrusted_cfg.trusted_proxies = vec!["10.0.0.0/8".parse().unwrap()];
    untrusted_cfg.poll_ms = 25;
    let usrv = start_server(untrusted_cfg).await.unwrap();
    let uaddr = usrv.addr();

    let spoof_proto = raw_http(
        uaddr,
        "POST",
        "/api/auth/login",
        &[
            ("content-type", "application/json"),
            ("x-forwarded-proto", "https"),
            ("x-forwarded-for", "not-an-ip, 203.0.113.1"),
            ("x-forwarded-prefix", "/../evil"),
        ],
        Some(&login_body),
    )
    .await;
    assert_eq!(spoof_proto.status, 200);
    assert!(
        !header_val(&spoof_proto.headers, "set-cookie")
            .unwrap_or("")
            .contains("; Secure"),
        "untrusted X-Forwarded-Proto must not set Secure: {}",
        spoof_proto.headers
    );

    let spoof_csrf = raw_http(
        uaddr,
        "POST",
        "/api/auth/login",
        &[
            ("content-type", "application/json"),
            ("origin", "https://evil.example"),
            ("x-forwarded-host", "evil.example"),
            ("x-forwarded-proto", "https"),
        ],
        Some(&login_body),
    )
    .await;
    assert_eq!(spoof_csrf.status, 403, "spoofed X-Forwarded-Host must be rejected");

    let spoof_user = raw_http(
        uaddr,
        "GET",
        "/",
        &[
            ("authorization", &auth_hdr),
            ("x-forwarded-user", "spoofed@example.com"),
            ("x-auth-request-user", "spoofed2@example.com"),
            ("remote-user", "spoofed3"),
        ],
        None,
    )
    .await;
    assert_eq!(spoof_user.status, 200);
    assert!(spoof_user.body().contains("content=\"cfguser\""));
    assert!(!spoof_user.body().contains("spoofed"));
    usrv.shutdown().await;

    // 2. Trusted loopback proxy (127.0.0.1/32) with allow_remote = false (loopback-behind-proxy).
    let mut trusted_cfg = ServerConfig::new(&db).with_human_user("cfguser");
    trusted_cfg.port = 0;
    trusted_cfg.allow_remote = false;
    trusted_cfg.auth_token = Some(token.into());
    trusted_cfg.auth_dir = Some(auth_dir);
    trusted_cfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
    trusted_cfg.poll_ms = 25;
    let tsrv = start_server(trusted_cfg).await.unwrap();
    let taddr = tsrv.addr();

    let ok_proxy = raw_http(
        taddr,
        "POST",
        "/api/auth/login",
        &[
            ("content-type", "application/json"),
            ("origin", "https://lab.example.com"),
            ("x-forwarded-host", "lab.example.com"),
            ("x-forwarded-proto", "https"),
            ("x-forwarded-for", "203.0.113.7"),
            ("x-forwarded-prefix", "/imp/"),
        ],
        Some(&login_body),
    )
    .await;
    assert_eq!(ok_proxy.status, 200, "{}", ok_proxy.body());
    assert!(
        header_val(&ok_proxy.headers, "set-cookie")
            .unwrap_or("")
            .contains("; Secure"),
        "trusted X-Forwarded-Proto: https must set Secure: {}",
        ok_proxy.headers
    );

    let mismatch_proxy = raw_http(
        taddr,
        "POST",
        "/api/auth/login",
        &[
            ("content-type", "application/json"),
            ("origin", "https://evil.example"),
            ("x-forwarded-host", "lab.example.com"),
            ("x-forwarded-proto", "https"),
        ],
        Some(&login_body),
    )
    .await;
    assert_eq!(mismatch_proxy.status, 403);

    // Malformed forwarded headers from a trusted peer are dropped safely (no panic, no Secure).
    let malformed = raw_http(
        taddr,
        "POST",
        "/api/auth/login",
        &[
            ("content-type", "application/json"),
            ("x-forwarded-proto", "ftp"),
            ("x-forwarded-host", "bad/host"),
            ("x-forwarded-for", "not-an-ip"),
            ("x-forwarded-prefix", "/../evil"),
        ],
        Some(&login_body),
    )
    .await;
    assert_eq!(malformed.status, 200);
    assert!(
        !header_val(&malformed.headers, "set-cookie")
            .unwrap_or("")
            .contains("; Secure")
    );

    let trusted_user = raw_http(
        taddr,
        "GET",
        "/",
        &[
            ("authorization", &auth_hdr),
            ("x-forwarded-user", "alice@example.com"),
        ],
        None,
    )
    .await;
    assert_eq!(trusted_user.status, 200);
    assert!(trusted_user.body().contains("content=\"alice\""));
    tsrv.shutdown().await;
}

fn diff_lines(before: &str, after: &str) -> String {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    let mut out = String::new();
    for i in 0..a.len().max(b.len()) {
        let (la, lb) = (a.get(i).copied(), b.get(i).copied());
        if la != lb {
            out.push_str(&format!("line {}: - {la:?}\nline {}: + {lb:?}\n", i + 1, i + 1));
        }
    }
    out
}

async fn assert_shell_not_modified(
    addr: std::net::SocketAddr,
    path: &str,
    etag: &str,
    prev_body: &str,
) {
    let resp = raw_http(addr, "GET", path, &[("if-none-match", etag)], None).await;
    assert_eq!(
        resp.status,
        304,
        "{path} ETag drifted: sent={etag} got={:?}\n{}",
        header_val(&resp.headers, "etag"),
        diff_lines(prev_body, resp.body()),
    );
    assert!(resp.bytes.is_empty(), "{path} 304 must have empty body");
    assert_eq!(header_val(&resp.headers, "etag"), Some(etag));
}

fn bump_store_schema_version(store: &impromptu_store::Store, table: &str) -> u64 {
    use impromptu_store::{ColSpec, ColType, TableSpec};
    let before = store.sync_meta().unwrap().schema_version;
    store
        .ensure_table_spec(&TableSpec::new(table, "id", vec![ColSpec::new("id", ColType::Text)]))
        .unwrap();
    let after = store.sync_meta().unwrap().schema_version;
    assert!(after > before, "expected {table} DDL to bump schema_version: {before} -> {after}");
    after
}

#[tokio::test]
async fn static_shell_etag_ignores_schema_ddl_and_rotates_on_asset_or_base_path_change() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = TempDir::new().unwrap();
    let store_dir = tmp.path().join("store");
    let auth_dir = tmp.path().join("auth");
    let overlay_dir = tmp.path().join("ui-assets");
    std::fs::create_dir_all(&store_dir).unwrap();
    let db = store_dir.join("shell_etag.db");
    let seed = impromptu_store::open_store_path(&db).unwrap();

    let token = "shell-etag-tok";
    let auth_hdr = format!("Bearer {token}");
    let make_cfg = |base_path: &str| {
        let mut cfg = ServerConfig::new(&db).with_ui_assets_root(Some(overlay_dir.clone()));
        cfg.port = 0;
        cfg.auth_token = Some(token.into());
        cfg.auth_dir = Some(auth_dir.clone());
        cfg.base_path = base_path.into();
        cfg.hot_reload = false;
        cfg.poll_ms = 25;
        cfg
    };

    // 1. Root /shell.html stays 304 across ORM DDL (like background startup ensure_model_tables),
    //    while mismatched If-None-Match returns 200 and live SSR GET / still carries schema_version.
    let root_srv = start_server(make_cfg("")).await.unwrap();
    let raddr = root_srv.addr();
    let r0 = raw_http(raddr, "GET", "/shell.html", &[], None).await;
    assert_eq!(r0.status, 200, "{}", r0.body());
    let r0_etag = header_val(&r0.headers, "etag").expect("/shell.html ETag").to_string();

    let sv_after = bump_store_schema_version(&seed, "shell_etag_ddl_root");
    assert_shell_not_modified(raddr, "/shell.html", &r0_etag, r0.body()).await;

    let r0_weak = format!("W/{r0_etag}");
    let r0_gz_304 = raw_http(
        raddr,
        "GET",
        "/shell.html",
        &[("if-none-match", &r0_weak), ("accept-encoding", "gzip")],
        None,
    )
    .await;
    assert_eq!(r0_gz_304.status, 304);
    assert_eq!(header_val(&r0_gz_304.headers, "etag"), Some(r0_weak.as_str()));

    let r0_miss =
        raw_http(raddr, "GET", "/shell.html", &[("if-none-match", "\"stale-mismatch\"")], None)
            .await;
    assert_eq!(r0_miss.status, 200);
    assert_eq!(header_val(&r0_miss.headers, "etag"), Some(r0_etag.as_str()));
    assert_eq!(r0_miss.body(), r0.body());
    assert!(!r0.body().contains("imp-schema-version"));

    let ssr = raw_http(raddr, "GET", "/", &[("authorization", &auth_hdr)], None).await;
    assert_eq!(ssr.status, 200);
    let sv_cap = seed.sync_meta().unwrap().schema_version;
    let ssr_sv: u64 = ssr
        .body()
        .split_once("name=\"imp-schema-version\" content=\"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .expect("live SSR / must emit imp-schema-version")
        .0
        .parse()
        .expect("numeric imp-schema-version");
    assert!(
        sv_after <= ssr_sv && ssr_sv <= sv_cap,
        "SSR imp-schema-version out of bounds: {sv_after} <= {ssr_sv} <= {sv_cap}"
    );

    // 2. Genuine UI asset change invalidates /shell.html ETag (200 + new ETag, then 304).
    let overlay_css = overlay_dir.join("ui/dist/theme.css");
    std::fs::create_dir_all(overlay_css.parent().unwrap()).unwrap();
    std::fs::write(&overlay_css, ":root { --imp-shell-etag-probe: 1; }\n").unwrap();
    let r1 = raw_http(raddr, "GET", "/shell.html", &[("if-none-match", &r0_etag)], None).await;
    assert_eq!(r1.status, 200, "asset change must return 200 for stale ETag");
    let r1_etag = header_val(&r1.headers, "etag").expect("updated /shell.html ETag").to_string();
    assert_ne!(r1_etag, r0_etag, "asset change must rotate /shell.html ETag");
    assert_eq!(
        raw_http(raddr, "GET", "/shell.html", &[("if-none-match", &r1_etag)], None).await.status,
        304
    );
    root_srv.shutdown().await;

    // 3. Changing base_path (same auth_dir/instance_id and assets) rotates ETag; /imp/shell.html
    //    stays 304 across ORM DDL and ?v= query, and rotates on a further asset change.
    let sub_srv = start_server(make_cfg("/imp")).await.unwrap();
    let saddr = sub_srv.addr();
    let s0 = raw_http(saddr, "GET", "/imp/shell.html", &[("if-none-match", &r1_etag)], None).await;
    assert_eq!(s0.status, 200, "base_path change must return 200 for root ETag");
    let s0_etag = header_val(&s0.headers, "etag").expect("/imp/shell.html ETag").to_string();
    assert_ne!(s0_etag, r1_etag, "base_path change must rotate /shell.html ETag");
    assert!(s0.body().contains("name=\"imp-base-path\" content=\"/imp\""));
    assert!(!s0.body().contains("imp-schema-version"));

    let _ = bump_store_schema_version(&seed, "shell_etag_ddl_sub");
    for path in ["/imp/shell.html", "/imp/shell.html?v=probe"] {
        assert_shell_not_modified(saddr, path, &s0_etag, s0.body()).await;
    }
    let s0_miss = raw_http(
        saddr,
        "GET",
        "/imp/shell.html",
        &[("if-none-match", "\"stale-mismatch\"")],
        None,
    )
    .await;
    assert_eq!(s0_miss.status, 200);
    assert_eq!(header_val(&s0_miss.headers, "etag"), Some(s0_etag.as_str()));

    std::fs::write(&overlay_css, ":root { --imp-shell-etag-probe: 22; }\n").unwrap();
    let s1 = raw_http(saddr, "GET", "/imp/shell.html", &[("if-none-match", &s0_etag)], None).await;
    assert_eq!(s1.status, 200, "subpath asset change must return 200 for stale ETag");
    let s1_etag =
        header_val(&s1.headers, "etag").expect("updated /imp/shell.html ETag").to_string();
    assert_ne!(s1_etag, s0_etag, "subpath asset change must rotate ETag");
    assert_eq!(
        raw_http(saddr, "GET", "/imp/shell.html", &[("if-none-match", &s1_etag)], None)
            .await
            .status,
        304
    );
    sub_srv.shutdown().await;
}

#[tokio::test]
async fn api_version_exposes_server_update_plugin_versions_and_read_only_scope() {
    use impromptu_ui::device_auth::{
        DeviceAuthStore, DeviceScope, PairStartInput, DEFAULT_PAIR_TTL_SECS,
    };
    use impromptu_ui::upgrade::{
        PluginVersionInput, PluginVersionRegistry, UpdateStatus, UpgradeFuture,
        UpstreamUpdateChecker, VersionUpdateState,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct CountingChecker {
        calls: Arc<AtomicUsize>,
        secret_path: String,
    }
    impl UpstreamUpdateChecker for CountingChecker {
        fn check(&self) -> UpgradeFuture<'_, UpdateStatus> {
            let calls = Arc::clone(&self.calls);
            let secret_path = self.secret_path.clone();
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                UpdateStatus {
                    available: true,
                    status: "available".into(),
                    current: Some("rev/100".into()),
                    latest: Some("rev/105".into()),
                    summary: Some(format!(
                        "Updated in {secret_path} via https://alice@example.com/r key=sk-test-1234567890abcdef"
                    )),
                    channel: "stable".into(),
                    can_apply: true,
                    logs: vec![format!("raw log {secret_path}")],
                    ..UpdateStatus::default()
                }
            })
        }
    }

    // 1. Unconfigured server returns server_version, server_update: null, read_only: false, no-store.
    let tmp = TempDir::new().unwrap();
    let db0 = tmp.path().join("ver_unconfigured.db");
    let _seed0 = impromptu_store::open_store_path(&db0).unwrap();
    let mut cfg0 = ServerConfig::new(&db0);
    cfg0.port = 0;
    cfg0.hot_reload = false;
    let srv0 = start_server(cfg0).await.unwrap();
    let r0 = raw_http(srv0.addr(), "GET", "/api/version", &[], None).await;
    assert_eq!(r0.status, 200);
    assert_eq!(header_val(&r0.headers, "cache-control"), Some("no-store"));
    let j0: Value = serde_json::from_str(r0.body()).unwrap();
    assert_eq!(j0["server_version"].as_str(), Some(impromptu_ui::upgrade::IMP_VERSION));
    assert_ne!(j0["server_version"].as_str(), Some("0.0.0"));
    if env!("CARGO_PKG_VERSION") != "0.0.0" {
        assert_eq!(j0["server_version"].as_str(), Some(env!("CARGO_PKG_VERSION")));
    }
    assert!(j0["server_update"].is_null(), "unconfigured server_update must be null: {j0}");
    assert_eq!(j0["read_only"], Value::Bool(false));
    assert!(j0["plugins"].is_array());
    srv0.shutdown().await;

    // 2. Configured checker (poll_secs = 0 -> zero ambient probes on GET /api/version),
    //    manifest [versioning] (valid + malformed + disabled), in-proc registry, OOP runtime
    //    registration, secret/path/userinfo scrubbing, and DeviceScope::ReadOnly fencing.
    let store_dir = tmp.path().join("store");
    let auth_dir = tmp.path().join("auth");
    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&store_dir).unwrap();
    std::fs::create_dir_all(&auth_dir).unwrap();
    let alpha_dir = plugins_dir.join("alpha");
    let broken_dir = plugins_dir.join("broken");
    let off_dir = plugins_dir.join("offplug");
    std::fs::create_dir_all(&alpha_dir).unwrap();
    std::fs::create_dir_all(&broken_dir).unwrap();
    std::fs::create_dir_all(&off_dir).unwrap();
    std::fs::write(
        alpha_dir.join("plugin.toml"),
        "name = \"alpha\"\nversion = \"1.0.0\"\n[versioning]\nlabel = \"Alpha Notes\"\navailable_version = \"1.2.0\"\nstatus = \"update_available\"\nsummary = \"Release at /srv/private/alpha token=https://bob@example.com/x\"\nrelease_url = \"https://releases.example.com/alpha/1.2.0\"\n",
    )
    .unwrap();
    std::fs::write(
        broken_dir.join("plugin.toml"),
        "name = \"broken\"\nversion = \"0.3.0\"\n[versioning]\nstatus = \"update_available\"\nrelease_url = \"http://insecure.example.com\"\nunknown_key = true\n",
    )
    .unwrap();
    std::fs::write(
        off_dir.join("plugin.toml"),
        "name = \"offplug\"\nversion = \"0.4.0\"\ndefault_enabled = false\n[versioning]\navailable_version = \"0.9.0\"\nstatus = \"update_available\"\n",
    )
    .unwrap();

    let registry = PluginVersionRegistry::new();
    registry
        .register(
            "inproc-demo",
            PluginVersionInput {
                label: Some("Inproc Demo".into()),
                installed_version: Some("2.0.0".into()),
                available_version: Some("2.1.0".into()),
                status: Some(VersionUpdateState::UpdateAvailable),
                summary: Some("Minor fix".into()),
                release_url: Some("https://releases.example.com/inproc/2.1.0".into()),
                ..Default::default()
            },
        )
        .unwrap();
    // Disabled plugin registration must not surface an active update.
    registry
        .register(
            "offplug",
            PluginVersionInput {
                installed_version: Some("0.4.0".into()),
                available_version: Some("0.9.0".into()),
                status: Some(VersionUpdateState::UpdateAvailable),
                ..Default::default()
            },
        )
        .unwrap();

    let db = store_dir.join("ver.db");
    let _seed = impromptu_store::open_store_path(&db).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let secret_path = "/opt/private/release/bin".to_string();
    let mut cfg = ServerConfig::new(&db)
        .with_update_checker(Arc::new(CountingChecker {
            calls: Arc::clone(&calls),
            secret_path: secret_path.clone(),
        }))
        .with_plugin_versions(registry);
    cfg.port = 0;
    cfg.hot_reload = false;
    cfg.upgrade.poll_secs = 0;
    cfg.plugin_roots = vec![alpha_dir.clone(), broken_dir.clone(), off_dir.clone()];
    cfg.device_auth = true;
    cfg.auth_dir = Some(auth_dir.clone());
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // Unauthenticated request stays 401.
    assert_eq!(raw_http(addr, "GET", "/api/version", &[], None).await.status, 401);

    let hello: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/hello", &[], None).await.body()).unwrap();
    let inst = hello["instance_id"].as_str().unwrap().to_string();
    let pair = |scope: DeviceScope, label: &'static str| {
        let auth_dir = auth_dir.clone();
        let inst = inst.clone();
        async move {
            let store = DeviceAuthStore::open(&auth_dir).unwrap();
            let offer = store
                .start_pairing(PairStartInput {
                    principal: "human:owner".into(),
                    scope,
                    label: Some(label.into()),
                    ttl_secs: DEFAULT_PAIR_TTL_SECS,
                    base_url: None,
                    instance_id: inst,
                })
                .unwrap();
            let body = serde_json::json!({ "code": offer.code, "platform": "android" }).to_string();
            let resp = raw_http(
                addr,
                "POST",
                "/api/auth/pair/exchange",
                &[("Content-Type", "application/json")],
                Some(&body),
            )
            .await;
            assert_eq!(resp.status, 200, "{}", resp.body());
            let j: Value = serde_json::from_str(resp.body()).unwrap();
            format!("Bearer {}", j["access_token"].as_str().unwrap())
        }
    };
    let owner_hdr = pair(DeviceScope::Owner, "owner").await;
    let ro_hdr = pair(DeviceScope::ReadOnly, "ro").await;

    // GET /api/version must NOT invoke checker.check().
    let pre = raw_http(addr, "GET", "/api/version", &[("Authorization", &owner_hdr)], None).await;
    assert_eq!(pre.status, 200);
    assert_eq!(calls.load(Ordering::SeqCst), 0, "zero ambient probe on GET /api/version");
    assert_eq!(header_val(&pre.headers, "cache-control"), Some("no-store"));
    assert!(
        header_val(&pre.headers, "vary").unwrap_or("").contains("Authorization"),
        "expected Vary to include Authorization: {}",
        pre.headers
    );

    // Read-only device cannot POST /api/update/check.
    let ro_chk = raw_http(
        addr,
        "POST",
        "/api/update/check",
        &[("Authorization", &ro_hdr), ("Content-Type", "application/json")],
        Some("{}"),
    )
    .await;
    assert_eq!(ro_chk.status, 403);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Owner triggers explicit POST /api/update/check.
    let own_chk = raw_http(
        addr,
        "POST",
        "/api/update/check",
        &[("Authorization", &owner_hdr), ("Content-Type", "application/json")],
        Some("{}"),
    )
    .await;
    assert_eq!(own_chk.status, 200);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let own_ver_res =
        raw_http(addr, "GET", "/api/version", &[("Authorization", &owner_hdr)], None).await;
    assert_eq!(own_ver_res.status, 200);
    let raw_body = own_ver_res.body();
    assert!(!raw_body.contains(&secret_path), "leaked server path: {raw_body}");
    assert!(!raw_body.contains("/srv/private/alpha"), "leaked plugin path: {raw_body}");
    assert!(!raw_body.contains(&plugins_dir.display().to_string()), "leaked plugin root: {raw_body}");
    assert!(!raw_body.contains("alice@"), "leaked server userinfo: {raw_body}");
    assert!(!raw_body.contains("bob@"), "leaked plugin userinfo: {raw_body}");
    assert!(!raw_body.contains("sk-test-1234567890abcdef"), "leaked secret key: {raw_body}");
    assert!(!raw_body.contains("raw log"), "leaked upgrade logs: {raw_body}");

    let own_j: Value = serde_json::from_str(raw_body).unwrap();
    assert_eq!(own_j["read_only"], Value::Bool(false));
    assert_eq!(own_j["server_update"]["status"], "update_available");
    assert_eq!(own_j["server_update"]["current_version"], "rev/100");
    assert_eq!(own_j["server_update"]["available_version"], "rev/105");
    assert_eq!(own_j["server_update"]["can_check"], Value::Bool(true));
    assert_eq!(own_j["server_update"]["can_apply"], Value::Bool(true));

    let find_p = |name: &str| {
        own_j["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"].as_str() == Some(name))
            .cloned()
            .unwrap_or_else(|| panic!("missing plugin {name} in {}", own_j["plugins"]))
    };
    let alpha = find_p("alpha");
    assert_eq!(alpha["version"], "1.0.0");
    assert_eq!(alpha["available_version"], "1.2.0");
    assert_eq!(alpha["update_available"], Value::Bool(true));
    assert_eq!(alpha["release_url"], "https://releases.example.com/alpha/1.2.0");
    let broken = find_p("broken");
    assert_eq!(broken["version"], "0.3.0");
    assert_eq!(broken["update_available"], Value::Bool(false));
    assert_eq!(broken["status"], "unconfigured");
    assert_eq!(broken["registered"], Value::Bool(false));
    let off = find_p("offplug");
    assert_eq!(off["enabled"], Value::Bool(false));
    assert_eq!(off["version"], "0.4.0");
    assert_eq!(off["update_available"], Value::Bool(false));
    assert!(off["available_version"].is_null());
    let inproc = find_p("inproc-demo");
    assert_eq!(inproc["version"], "2.0.0");
    assert_eq!(inproc["available_version"], "2.1.0");
    assert_eq!(inproc["update_available"], Value::Bool(true));

    // Read-only viewer gets read_only: true and can_check/can_apply: false.
    let ro_ver: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/version", &[("Authorization", &ro_hdr)], None)
            .await
            .body(),
    )
    .unwrap();
    assert_eq!(ro_ver["read_only"], Value::Bool(true));
    assert_eq!(ro_ver["server_update"]["can_check"], Value::Bool(false));
    assert_eq!(ro_ver["server_update"]["can_apply"], Value::Bool(false));

    // Runtime registration via ServerHandle overrides manifest [versioning] (e.g. up_to_date).
    srv.plugin_versions()
        .register_runtime_json(
            "alpha",
            serde_json::json!({ "installed_version": "1.2.0", "status": "up_to_date" }),
        )
        .unwrap();
    let after_rt: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/version", &[("Authorization", &owner_hdr)], None)
            .await
            .body(),
    )
    .unwrap();
    let alpha_rt = after_rt["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "alpha")
        .unwrap();
    assert_eq!(alpha_rt["version"], "1.2.0");
    assert_eq!(alpha_rt["status"], "up_to_date");
    assert_eq!(alpha_rt["update_available"], Value::Bool(false));

    srv.shutdown().await;
}

#[tokio::test]
async fn github_release_detector_etag_mock_http_and_api_version_wiring() {
    use axum::http::{header, HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use axum::Router;
    use impromptu_ui::upgrade::{
        default_oss_update_checker, DetectorConfig, GitHubReleaseDetector, UpdateDetector,
        UpgradeConfig, DEFAULT_GITHUB_RELEASE_REPO, IMP_VERSION,
    };
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    // 1. default_oss_update_checker policy: on by default, preserves apply_cmd,
    //    respects enabled=false and explicit detector/check_cmd overrides.
    assert!(default_oss_update_checker(&UpgradeConfig::default()).is_some());
    assert!(
        default_oss_update_checker(&UpgradeConfig {
            apply_cmd: Some(vec!["/bin/true".into()]),
            ..UpgradeConfig::default()
        })
        .is_some()
    );
    assert!(
        default_oss_update_checker(&UpgradeConfig {
            enabled: false,
            ..UpgradeConfig::default()
        })
        .is_none()
    );
    assert!(
        default_oss_update_checker(&UpgradeConfig {
            check_cmd: Some(vec!["/bin/true".into()]),
            ..UpgradeConfig::default()
        })
        .is_none()
    );
    assert!(
        default_oss_update_checker(&UpgradeConfig {
            detector: Some(DetectorConfig::Command {
                argv: vec!["/bin/true".into()],
                poll_secs: 60,
            }),
            ..UpgradeConfig::default()
        })
        .is_none()
    );

    // 2. Scripted axum mock GitHub Releases API server.
    struct MockReply {
        status: StatusCode,
        etag: Option<&'static str>,
        location: Option<&'static str>,
        body: String,
    }
    #[derive(Debug, Clone)]
    struct SeenReq {
        if_none_match: Option<String>,
        user_agent: Option<String>,
        accept: Option<String>,
    }

    let queue: Arc<Mutex<VecDeque<MockReply>>> = Arc::new(Mutex::new(VecDeque::new()));
    let seen: Arc<Mutex<Vec<SeenReq>>> = Arc::new(Mutex::new(Vec::new()));
    let q_h = Arc::clone(&queue);
    let s_h = Arc::clone(&seen);
    let app = Router::new().route(
        "/repos/danielsuo/impromptu/releases/latest",
        get(move |headers: HeaderMap| {
            let q_h = Arc::clone(&q_h);
            let s_h = Arc::clone(&s_h);
            async move {
                let get_h = |k: header::HeaderName| {
                    headers.get(k).and_then(|v| v.to_str().ok()).map(str::to_string)
                };
                s_h.lock().unwrap().push(SeenReq {
                    if_none_match: get_h(header::IF_NONE_MATCH),
                    user_agent: get_h(header::USER_AGENT),
                    accept: get_h(header::ACCEPT),
                });
                let reply = q_h.lock().unwrap().pop_front().expect("queued mock reply");
                let mut out = HeaderMap::new();
                out.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
                if let Some(etag) = reply.etag {
                    out.insert(header::ETAG, etag.parse().unwrap());
                }
                if let Some(loc) = reply.location {
                    out.insert(header::LOCATION, loc.parse().unwrap());
                }
                (reply.status, out, reply.body).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let push = |status, etag, location, body: String| {
        queue.lock().unwrap().push_back(MockReply { status, etag, location, body });
    };

    let det = GitHubReleaseDetector::with_api_base(DEFAULT_GITHUB_RELEASE_REPO, &base_url)
        .unwrap()
        .with_current_version("0.0.9");

    // 2a. Unexpected 304 without prior cache fails closed.
    push(StatusCode::NOT_MODIFIED, None, None, String::new());
    assert!(det.probe().await.unwrap_err().contains("304"));
    {
        let reqs = seen.lock().unwrap();
        assert_eq!(reqs[0].if_none_match, None);
        assert_eq!(reqs[0].user_agent.as_deref(), Some("impromptu/0.0.9"));
        assert_eq!(reqs[0].accept.as_deref(), Some("application/vnd.github+json"));
    }

    // 2b. 200 OK with weak ETag + numeric semver v0.0.10 > 0.0.9.
    push(
        StatusCode::OK,
        Some("W/\"rel-10\""),
        None,
        serde_json::json!({
            "tag_name": "v0.0.10",
            "name": "Impromptu v0.0.10",
            "draft": false,
            "prerelease": false,
            "html_url": "https://github.com/danielsuo/impromptu/releases/tag/v0.0.10",
        })
        .to_string(),
    );
    let c1 = det.probe().await.unwrap().expect("v0.0.10 > 0.0.9");
    assert_eq!(c1.current_rev.as_deref(), Some("0.0.9"));
    assert_eq!(c1.target_rev, "0.0.10");
    assert_eq!(c1.source, "github");
    assert_eq!(c1.summary.as_deref(), Some("Impromptu v0.0.10"));

    // 2c. 304 Not Modified sends If-None-Match and returns cached candidate.
    push(StatusCode::NOT_MODIFIED, Some("W/\"rel-10\""), None, String::new());
    assert_eq!(det.probe().await.unwrap(), Some(c1.clone()));
    assert_eq!(seen.lock().unwrap()[2].if_none_match.as_deref(), Some("W/\"rel-10\""));

    // 2d. 403 rate limit, 302 redirect (not followed), malformed JSON, and >256 KiB body
    //     all return Err without clobbering the cached ETag or candidate.
    push(StatusCode::FORBIDDEN, None, None, "{}".into());
    assert!(det.probe().await.unwrap_err().contains("403"));
    push(StatusCode::FOUND, None, Some("https://example.invalid/elsewhere"), String::new());
    assert!(det.probe().await.unwrap_err().contains("302"));
    push(StatusCode::OK, Some("W/\"bad\""), None, "{broken".into());
    assert!(det.probe().await.is_err());
    push(StatusCode::OK, Some("W/\"huge\""), None, " ".repeat(256 * 1024 + 1));
    assert!(det.probe().await.unwrap_err().contains("limit"));
    push(StatusCode::NOT_MODIFIED, None, None, String::new());
    assert_eq!(det.probe().await.unwrap(), Some(c1));
    assert_eq!(seen.lock().unwrap()[7].if_none_match.as_deref(), Some("W/\"rel-10\""));

    // 2e. Ignored mobile-v* / draft / prerelease cache as None; 200 without ETag clears ETag.
    push(
        StatusCode::OK,
        Some("W/\"mob-1\""),
        None,
        serde_json::json!({"tag_name": "mobile-v9.9.9"}).to_string(),
    );
    assert_eq!(det.probe().await.unwrap(), None);
    push(StatusCode::NOT_MODIFIED, None, None, String::new());
    assert_eq!(det.probe().await.unwrap(), None);
    assert_eq!(seen.lock().unwrap()[9].if_none_match.as_deref(), Some("W/\"mob-1\""));

    push(
        StatusCode::OK,
        None,
        None,
        serde_json::json!({"tag_name": "v9.9.9", "prerelease": true}).to_string(),
    );
    assert_eq!(det.probe().await.unwrap(), None);
    push(
        StatusCode::OK,
        None,
        None,
        serde_json::json!({"tag_name": "v9.9.9", "draft": true}).to_string(),
    );
    assert_eq!(det.probe().await.unwrap(), None);
    assert_eq!(seen.lock().unwrap()[11].if_none_match, None);

    // 3. End-to-end ServerConfig -> POST /api/update/check -> GET /api/version.
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("gh_ver.db");
    let _seed = impromptu_store::open_store_path(&db).unwrap();
    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.hot_reload = false;
    cfg.upgrade.poll_secs = 0;
    cfg.upgrade.detector = Some(DetectorConfig::GithubRelease {
        repo: DEFAULT_GITHUB_RELEASE_REPO.into(),
        api_base: base_url,
        poll_secs: 600,
    });
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // Same version -> up_to_date with current_version and channel="github".
    push(
        StatusCode::OK,
        Some("W/\"same\""),
        None,
        serde_json::json!({"tag_name": format!("v{IMP_VERSION}")}).to_string(),
    );
    let chk1 = raw_http(
        addr,
        "POST",
        "/api/update/check",
        &[("Content-Type", "application/json")],
        Some("{}"),
    )
    .await;
    assert_eq!(chk1.status, 200, "{}", chk1.body());
    let v1: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/version", &[], None).await.body(),
    )
    .unwrap();
    assert_eq!(v1["server_update"]["configured"], true);
    assert_eq!(v1["server_update"]["status"], "up_to_date");
    assert_eq!(v1["server_update"]["available"], false);
    assert_eq!(v1["server_update"]["current_version"], IMP_VERSION);
    assert_eq!(v1["server_update"]["channel"], "github");
    assert_eq!(v1["server_update"]["can_check"], true);
    assert_eq!(v1["server_update"]["can_apply"], false);

    // Newer release -> update_available with matching X.Y.Z and summary.
    push(
        StatusCode::OK,
        Some("W/\"new\""),
        None,
        serde_json::json!({
            "tag_name": "v99.0.1",
            "name": "Impromptu v99.0.1",
        })
        .to_string(),
    );
    let chk2 = raw_http(
        addr,
        "POST",
        "/api/update/check",
        &[("Content-Type", "application/json")],
        Some("{}"),
    )
    .await;
    assert_eq!(chk2.status, 200, "{}", chk2.body());
    let v2: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/version", &[], None).await.body(),
    )
    .unwrap();
    assert_eq!(v2["server_update"]["status"], "update_available");
    assert_eq!(v2["server_update"]["available"], true);
    assert_eq!(v2["server_update"]["current_version"], IMP_VERSION);
    assert_eq!(v2["server_update"]["available_version"], "99.0.1");
    assert_eq!(v2["server_update"]["summary"], "Impromptu v99.0.1");
    assert_eq!(v2["server_update"]["channel"], "github");
    assert_eq!(v2["server_update"]["can_apply"], false);

    // 500 error fails open to unknown while retaining current_version.
    push(StatusCode::INTERNAL_SERVER_ERROR, None, None, String::new());
    let chk3 = raw_http(
        addr,
        "POST",
        "/api/update/check",
        &[("Content-Type", "application/json")],
        Some("{}"),
    )
    .await;
    assert_eq!(chk3.status, 200, "{}", chk3.body());
    let v3: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/version", &[], None).await.body(),
    )
    .unwrap();
    assert_eq!(v3["server_update"]["status"], "unknown");
    assert_eq!(v3["server_update"]["available"], false);
    assert_eq!(v3["server_update"]["current_version"], IMP_VERSION);

    srv.shutdown().await;
    mock_task.abort();
}

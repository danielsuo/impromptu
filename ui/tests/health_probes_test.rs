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

    // 4. GET /sw.js serves the v2 Service Worker controller with no-cache, Service-Worker-Allowed: /,
    //    and strict bypass/deny guards (no raw placeholders).
    let sw = raw_http(addr, "GET", "/sw.js", &[], None).await;
    assert_eq!(sw.status, 200);
    assert_eq!(
        header_val(&sw.headers, "cache-control"),
        Some("no-cache"),
        "unexpected /sw.js headers: {}",
        sw.headers
    );
    assert_eq!(header_val(&sw.headers, "service-worker-allowed"), Some("/"));
    let sw_body = sw.body();
    assert!(
        !sw_body.contains("__IMP_ASSET_MANIFEST_HASH__")
            && !sw_body.contains("__IMP_UI_VERSION__"),
        "/sw.js must not leave raw placeholders"
    );
    for needle in [
        "imp-sw-v1:",
        "createSwController",
        "IMM_RE",
        "widget_frame",
        "healthz",
        "readyz",
        "no-store",
    ] {
        assert!(sw_body.contains(needle), "/sw.js missing required v2 guard '{needle}'");
    }

    // 5. Legacy v1 asset/tmux/windows/v2 routes must all return 404.
    let auth = [("authorization", "Bearer super-secret-probe-token")];
    for retired in [
        "/v2",
        "/tmux/api/state",
        "/api/windows",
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

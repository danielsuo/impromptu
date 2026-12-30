//! Health probes, discovery handshake, CEM/llms.txt, `impromptu-ui` binary lifecycle,
//! subpath, symlink confinement, and trusted-proxy tests for `StaticUiHost`.

use agent_test_common::http::raw_http;
use axum::body::Bytes;
use impromptu_ui::asset_pack::{embedded_asset_manifest, substitute_sw_placeholders};
use impromptu_ui::settings::{normalize_base_path, IpCidr};
use impromptu_ui::static_host::{StaticUiConfig, StaticUiHost};
use impromptu_ui::validate_auth_dir_outside_stores;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;

const EXPECTED_LLMS_TXT: &str = include_str!("../dist/llms.txt");
const EXPECTED_CEM_JSON: &str = include_str!("../dist/custom-elements.json");

fn header_val<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

async fn spawn_host(cfg: StaticUiConfig) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let host = StaticUiHost::builder(cfg)
        .embedded_asset("index.html", Bytes::from_static(b"<!doctype html><title>Imp</title>"))
        .embedded_asset("shell.html", Bytes::from_static(b"<!doctype html><title>Imp</title>"))
        .embedded_asset("sw.js", Bytes::from_static(impromptu_ui_assets::SW_JS))
        .build()
        .expect("build StaticUiHost");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            host.router().into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (addr, task)
}

fn find_bin_under(dir: &std::path::Path, depth: usize) -> Option<PathBuf> {
    let cand = dir.join("clients/web/impromptu-ui");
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
    for rel in ["clients/web/impromptu-ui", "impromptu-ui"] {
        let p = PathBuf::from(rel);
        if p.is_file() {
            return p;
        }
    }
    panic!("impromptu-ui binary not found in Cargo or test runfiles");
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


#[tokio::test]
async fn impromptu_ui_binary_serves_probes_subpath_cem_and_exits_on_sigterm() {
    let bin = find_impromptu_ui_bin();
    let mut child = Command::new(&bin)
        .args([
            "--listen",
            "127.0.0.1:0",
            "--base-path",
            "/imp",
            "--store",
            "default=http://127.0.0.1:9",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-ui");

    let stdout = child.stdout.take().expect("stdout");
    let mut first_line = String::new();
    BufReader::new(stdout).read_line(&mut first_line).expect("read bound URL");
    let url = first_line.trim();
    let addr_str = url
        .strip_prefix("http://")
        .and_then(|s| s.strip_suffix("/imp"))
        .unwrap_or_else(|| panic!("unexpected impromptu-ui URL line: {url:?}"));
    let addr: SocketAddr = addr_str.parse().expect("parse socket addr");

    for probe in ["/imp/healthz", "/imp/readyz"] {
        let r = raw_http(addr, "GET", probe, &[], None).await;
        assert_eq!(r.status, 200, "{probe}: {}", r.body());
        assert_eq!(header_val(&r.headers, "cache-control"), Some("no-store"));
        let v: Value = serde_json::from_str(r.body()).unwrap();
        assert_eq!(v["ok"], json!(true));
        assert_eq!(v["role"], json!("ui"));
    }

    let wk = raw_http(addr, "GET", "/.well-known/impromptu", &[], None).await;
    let hello = raw_http(addr, "GET", "/imp/api/hello", &[], None).await;
    assert_eq!(wk.status, 200);
    assert_eq!(hello.status, 200);
    assert_eq!(wk.body(), hello.body());
    let hv: Value = serde_json::from_str(hello.body()).unwrap();
    assert_eq!(hv["base_path"], json!("/imp"));

    let cfg_r = raw_http(addr, "GET", "/imp/config.json", &[], None).await;
    assert_eq!(cfg_r.status, 200);
    let cv: Value = serde_json::from_str(cfg_r.body()).unwrap();
    assert_eq!(cv["stores"][0]["id"], json!("default"));
    assert_eq!(cv["stores"][0]["url"], json!("http://127.0.0.1:9"));

    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let mf = embedded_asset_manifest();
    let ver_r = raw_http(addr, "GET", "/imp/api/version", &[], None).await;
    assert_eq!(ver_r.status, 200);
    let vv: Value = serde_json::from_str(ver_r.body()).unwrap();
    assert_eq!(vv["asset_manifest_hash"], json!(mf.asset_manifest_hash));
    assert_eq!(vv["ui_version"], json!(mf.ui_version));

    let llms = raw_http(addr, "GET", "/imp/llms.txt", &[], None).await;
    assert_eq!(llms.status, 200);
    assert_eq!(llms.body(), EXPECTED_LLMS_TXT);
    let cem = raw_http(addr, "GET", "/imp/custom-elements.json", &[], None).await;
    assert_eq!(cem.status, 200);
    assert_eq!(cem.body(), EXPECTED_CEM_JSON);

    let sw = raw_http(addr, "GET", "/imp/sw.js", &[], None).await;
    assert_eq!(sw.status, 200);
    let expected_sw = substitute_sw_placeholders(
        impromptu_ui_assets::SW_JS,
        &mf.ui_version,
        &mf.asset_manifest_hash,
        "",
        "/imp",
        false,
    )
    .expect("embedded SW_JS must contain placeholders");
    let sw_body = std::str::from_utf8(&sw.bytes).expect("/imp/sw.js must be valid UTF-8");
    for ph in [
        "__IMP_UI_VERSION__",
        "__IMP_ASSET_MANIFEST_HASH__",
        "__IMP_INSTANCE_ID__",
        "__IMP_BASE_PATH__",
        "__IMP_HOT_RELOAD__",
    ] {
        assert!(!sw_body.contains(ph), "/imp/sw.js left unsubstituted placeholder {ph}");
    }
    if sw.bytes.as_slice() != expected_sw.as_slice() {
        let first_diff = sw
            .bytes
            .iter()
            .zip(expected_sw.iter())
            .position(|(a, b)| a != b)
            .unwrap_or_else(|| sw.bytes.len().min(expected_sw.len()));
        panic!(
            "/imp/sw.js mismatch: got {}B, expected {}B, first diff at byte {first_diff}",
            sw.bytes.len(),
            expected_sw.len()
        );
    }

    let root = raw_http(addr, "GET", "/imp/", &[], None).await;
    assert_eq!(root.status, 200);
    let etag = header_val(&root.headers, "etag").expect("shell ETag");
    let nm = raw_http(addr, "GET", "/imp/", &[("If-None-Match", etag)], None).await;
    assert_eq!(nm.status, 304);
    assert!(nm.bytes.is_empty());

    assert_eq!(raw_http(addr, "GET", "/healthz", &[], None).await.status, 404);
    assert_eq!(raw_http(addr, "GET", "/imp/api/state", &[], None).await.status, 404);

    #[cfg(unix)]
    {
        let _ = Command::new("kill").args(["-TERM", &child.id().to_string()]).status();
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(st) = child.try_wait().expect("try_wait") {
                break st;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("impromptu-ui did not exit cleanly on SIGTERM within 5s");
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert!(status.success(), "expected clean SIGTERM exit, got {status:?}");
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[tokio::test]
async fn ui_dir_rejects_traversal_and_symlink_escapes() {
    let tmp = tempfile::tempdir().unwrap();
    let ui_dir = tmp.path().join("ui");
    let assets = ui_dir.join("assets");
    std::fs::create_dir_all(&assets).unwrap();
    std::fs::write(assets.join("ok.css"), "body{margin:0}").unwrap();
    let secret = tmp.path().join("secret.txt");
    std::fs::write(&secret, "top-secret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, assets.join("escape.css")).unwrap();

    let (addr, task) = spawn_host(StaticUiConfig {
        ui_dir: Some(ui_dir),
        ..StaticUiConfig::default()
    })
    .await;
    assert_eq!(raw_http(addr, "GET", "/assets/ok.css", &[], None).await.status, 200);
    for bad in [
        "/assets/../secret.txt",
        "/assets/%2e%2e/secret.txt",
        "/assets/escape.css",
    ] {
        let r = raw_http(addr, "GET", bad, &[], None).await;
        assert!(matches!(r.status, 400 | 403 | 404), "{bad} returned {}", r.status);
        assert!(!r.body().contains("top-secret"));
    }
    task.abort();
}

#[tokio::test]
async fn auth_dir_base_path_and_trusted_proxies_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let store_dir = tmp.path().join("store");
    std::fs::create_dir_all(&store_dir).unwrap();
    let db = store_dir.join("store.db");
    assert!(validate_auth_dir_outside_stores(&store_dir, [db.as_path()]).is_err());
    assert!(validate_auth_dir_outside_stores(&store_dir.join("nested/auth"), [db.as_path()]).is_err());
    assert!(validate_auth_dir_outside_stores(&tmp.path().join("auth"), [db.as_path()]).is_ok());

    for bad in ["imp", "/imp/../x", "/imp//x", "/imp?a=1", "/imp#x", "/imp\\x"] {
        assert!(normalize_base_path(bad).is_err(), "must reject base_path {bad:?}");
    }
    assert_eq!(normalize_base_path("/imp/").unwrap(), "/imp");
    assert_eq!(normalize_base_path("/").unwrap(), "");

    let body = r#"{"title":"T","srcHtml":"<p>ok</p>"}"#;
    let fwd_hdrs = [
        ("Origin", "https://ui.example"),
        ("Sec-Fetch-Site", "same-origin"),
        ("X-Forwarded-Host", "ui.example"),
        ("X-Forwarded-Proto", "https"),
        ("Content-Type", "application/json"),
    ];
    let (untrusted_addr, t1) = spawn_host(StaticUiConfig::default()).await;
    assert_eq!(
        raw_http(untrusted_addr, "POST", "/api/frame", &fwd_hdrs, Some(body)).await.status,
        403
    );
    t1.abort();

    let (trusted_addr, t2) = spawn_host(StaticUiConfig {
        trusted_proxies: vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()],
        ..StaticUiConfig::default()
    })
    .await;
    assert_eq!(
        raw_http(trusted_addr, "POST", "/api/frame", &fwd_hdrs, Some(body)).await.status,
        201
    );
    t2.abort();
}

//! End-to-end integration test for generic plugin attachment-source discovery, RPC dispatch,
//! blob persistence, host-side size caps, `plugins/fs` security boundaries, and live plugin/group
//! enable/disable transitions across `impromptu_ui`.

use agent_test_common::http::raw_http;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use impromptu_core::plugin::{register_builtin_plugin, BuiltinEntry};
use impromptu_core::rpc::RpcError;
use impromptu_turn::plugin::PluginBuilder;
use impromptu_ui::{start_server, ServerConfig};
use serde_json::{json, Value};
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

const FS_PLUGIN_TOML: &str = include_str!("../../plugins/fs/plugin.toml");

const NOTES_PLUGIN_TOML: &str = r#"
name = "notes"
version = "0.1.0"
rpc_version = 1
description = "Synthetic second attachment-source plugin for multi-source contract testing."
cmd = ["impromptu-notes"]
handshake = true
handshake_timeout_ms = 5000

[[groups]]
name = "notes"
scope = "agent"
kind = "capability"
default_enabled = true

[[ui.attachment_sources]]
id = "snippets"
label = "Snippets"
description = "Attach saved code snippets."
icon = "code"
group = "notes"
browse = true
upload = false
max_bytes = 64
order = 20
"#;

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

async fn req_json(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
    content_type: Option<&str>,
    want: u16,
) -> Value {
    let orig = format!("http://127.0.0.1:{}", addr.port());
    let mut hs = Vec::new();
    if !matches!(method, "GET" | "HEAD") {
        hs.push(("Origin", orig.as_str()));
    }
    if let Some(ct) = content_type {
        hs.push(("Content-Type", ct));
    } else if body.is_some() {
        hs.push(("Content-Type", "application/json"));
    }
    let r = raw_http(addr, method, path, &hs, body).await;
    assert_eq!(r.status, want, "{method} {path}: {}", r.body());
    serde_json::from_slice(&r.bytes).unwrap_or_else(|e| {
        panic!("{method} {path} returned non-JSON ({e}): {}", r.body())
    })
}

async fn wait_for_items(addr: SocketAddr, path: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut last = String::new();
    while Instant::now() < deadline {
        let r = raw_http(addr, "GET", path, &[], None).await;
        if r.status == 200 {
            return serde_json::from_slice(&r.bytes).unwrap();
        }
        last = format!("status={} body={}", r.status, r.body());
        if r.status != 503 {
            panic!("unexpected response waiting for {path}: {last}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {path}: {last}");
}

fn source_keys(val: &Value) -> Vec<String> {
    val.as_array()
        .expect("sources array")
        .iter()
        .filter_map(|s| s.get("key").and_then(Value::as_str).map(str::to_string))
        .collect()
}

#[tokio::test]
async fn attachment_sources_discover_dispatch_enforce_boundaries_and_toggle_live() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ws = tmp.path().join("workspace");
    let outside = tmp.path().join("outside");
    write_file(&outside.join("secret.txt"), b"outside-only");
    write_file(&ws.join("README.md"), b"# Project\nhello\n");
    write_file(&ws.join("src/lib.rs"), b"pub fn greet() {}\n");
    write_file(&ws.join("blob.bin"), b"bin\0data");
    write_file(&ws.join("huge.txt"), &vec![b'x'; 2 * 1024 * 1024 + 1]);
    write_file(&ws.join(".env"), b"SECRET=1\n");
    write_file(&ws.join("id_rsa"), b"PRIVATE KEY\n");
    write_file(&ws.join("key.pem"), b"PEM KEY\n");
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.join("secret.txt"), ws.join("escape.txt")).unwrap();

    let fs_dir = tmp.path().join("builtins/fs");
    let notes_dir = tmp.path().join("builtins/notes");
    write_file(&fs_dir.join("plugin.toml"), FS_PLUGIN_TOML.as_bytes());
    write_file(&notes_dir.join("plugin.toml"), NOTES_PLUGIN_TOML.as_bytes());

    let ws_for_fs = ws.to_string_lossy().into_owned();
    register_builtin_plugin(BuiltinEntry::new(
        "fs",
        "impromptu-fs",
        Some(FS_PLUGIN_TOML),
        move |launch, r, w| {
            let root = ws_for_fs.clone();
            async move {
                let cfg = launch.config_path();
                let mut env = launch.spec.env;
                env.insert("IMP_FS_ROOT".into(), root);
                impromptu_fs::run_plugin_io_with_env(cfg.as_deref(), env, r, w).await
            }
        },
    ));
    register_builtin_plugin(BuiltinEntry::new(
        "notes",
        "impromptu-notes",
        Some(NOTES_PLUGIN_TOML),
        |_launch, r, w| async move {
            PluginBuilder::new("notes")
                .rpc_method("attachments/list", |_params: Value| async move {
                    Ok::<Value, RpcError>(json!({
                        "ok": true,
                        "path": "",
                        "items": [
                            { "id": "hello", "label": "hello.txt", "kind": "file", "size_bytes": 5 },
                            { "id": "oversize", "label": "oversize.txt", "kind": "file", "size_bytes": 128 },
                        ],
                        "truncated": false,
                    }))
                })
                .rpc_method("attachments/read", |params: Value| async move {
                    let id = params.get("item_id").and_then(Value::as_str).unwrap_or("");
                    let payload = if id == "oversize" {
                        vec![b'z'; 128]
                    } else {
                        b"hello".to_vec()
                    };
                    Ok::<Value, RpcError>(json!({
                        "ok": true,
                        "attachment": {
                            "filename": format!("{id}.txt"),
                            "mime_type": "text/plain",
                            "size_bytes": payload.len(),
                            "data_base64": B64.encode(&payload),
                        },
                    }))
                })
                .serve_io(r, w)
                .await
        },
    ));

    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "").unwrap();
    let db = tmp.path().join("store.db");
    let _store = impromptu_store::open_store_path(&db).expect("open store");

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.config_path = Some(cfg_path.clone());
    cfg = cfg.with_builtin_plugin_roots([fs_dir, notes_dir]);
    let srv = start_server(cfg).await.expect("start ui server");
    let addr = srv.addr();

    // 1. Discovery across /api/attachments/sources, /api/mvp/plugins, and inline GET /.
    let sources_resp = req_json(addr, "GET", "/api/attachments/sources", None, None, 200).await;
    assert_eq!(source_keys(&sources_resp["sources"]), vec!["fs:files", "notes:snippets"]);
    assert_eq!(sources_resp["sources"][0]["label"], "Files");
    assert_eq!(sources_resp["sources"][0]["upload"], true);
    assert_eq!(sources_resp["sources"][1]["label"], "Snippets");
    assert_eq!(sources_resp["sources"][1]["icon"], "code");
    assert_eq!(sources_resp["sources"][1]["upload"], false);

    let mvp_resp = req_json(addr, "GET", "/api/mvp/plugins", None, None, 200).await;
    assert_eq!(
        source_keys(&mvp_resp["attachmentSources"]),
        vec!["fs:files", "notes:snippets"],
        "mvp={mvp_resp}"
    );

    let html_resp = raw_http(addr, "GET", "/", &[], None).await;
    assert_eq!(html_resp.status, 200);
    let html = html_resp.body();
    assert!(html.contains("fs:files"), "inline #imp-mvp-plugins missing fs:files");
    assert!(html.contains("notes:snippets"), "inline #imp-mvp-plugins missing notes:snippets");

    // 2. Browse root, browse subdir, and search via real plugins/fs RPC.
    let root_items = wait_for_items(addr, "/api/attachments/sources/fs/files/items").await;
    let root_ids: Vec<&str> = root_items["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["id"].as_str())
        .collect();
    assert!(root_ids.contains(&"README.md"), "root_ids={root_ids:?}");
    assert!(root_ids.contains(&"src"), "root_ids={root_ids:?}");
    assert!(!root_ids.contains(&".env"), "leaked .env: {root_ids:?}");
    assert!(!root_ids.contains(&"escape.txt"), "leaked escape.txt: {root_ids:?}");

    let sub_items = req_json(
        addr,
        "GET",
        "/api/attachments/sources/fs/files/items?path=src",
        None,
        None,
        200,
    )
    .await;
    assert_eq!(sub_items["items"][0]["id"], "src/lib.rs");

    let search_items = req_json(
        addr,
        "GET",
        "/api/attachments/sources/fs/files/items?q=lib",
        None,
        None,
        200,
    )
    .await;
    assert_eq!(search_items["items"][0]["id"], "src/lib.rs");

    // 3. Attach persists a real blob readable from /api/blobs/{id}.
    let attached = req_json(
        addr,
        "POST",
        "/api/attachments/sources/fs/files/attach",
        Some(r#"{"item_id":"README.md"}"#),
        None,
        201,
    )
    .await;
    assert_eq!(attached["ok"], true);
    assert_eq!(attached["filename"], "README.md");
    assert_eq!(attached["source"], "fs:files");
    assert_eq!(attached["path"], "README.md");
    assert_eq!(attached["size_bytes"], b"# Project\nhello\n".len());
    let blob_url = attached["url"].as_str().unwrap();
    let blob_resp = raw_http(addr, "GET", blob_url, &[], None).await;
    assert_eq!(blob_resp.status, 200);
    assert_eq!(blob_resp.bytes, b"# Project\nhello\n");

    // 4. Security failures map to typed HTTP status + reason.
    let outside_str = outside.join("secret.txt").to_string_lossy().into_owned();
    let mut bad_cases: Vec<(&str, u16, &str)> = vec![
        ("../outside/secret.txt", 403, "path_traversal"),
        (outside_str.as_str(), 403, "outside_workspace"),
        (".env", 403, "sensitive_file"),
        ("id_rsa", 403, "sensitive_file"),
        ("key.pem", 403, "sensitive_file"),
        ("src", 400, "is_directory"),
        ("blob.bin", 415, "unsupported_binary"),
        ("huge.txt", 413, "too_large"),
    ];
    #[cfg(unix)]
    bad_cases.push(("escape.txt", 403, "symlink_escape"));
    for (item_id, want_status, want_reason) in bad_cases {
        let body = serde_json::to_string(&json!({ "item_id": item_id })).unwrap();
        let err = req_json(
            addr,
            "POST",
            "/api/attachments/sources/fs/files/attach",
            Some(&body),
            None,
            want_status,
        )
        .await;
        assert_eq!(err["ok"], false, "item_id={item_id}");
        assert_eq!(err["reason"], want_reason, "item_id={item_id} err={err}");
        assert!(err["error"].as_str().is_some_and(|m| !m.is_empty()));
    }

    // 5. Local file upload validation + upload_unsupported on browse-only source.
    let up_ok = req_json(
        addr,
        "POST",
        "/api/attachments/sources/fs/files/upload?filename=local.txt",
        Some("from device"),
        Some("text/plain"),
        201,
    )
    .await;
    assert_eq!(up_ok["filename"], "local.txt");
    assert_eq!(up_ok["source"], "fs:files");

    let up_env = req_json(
        addr,
        "POST",
        "/api/attachments/sources/fs/files/upload?filename=.env",
        Some("SECRET=1"),
        Some("text/plain"),
        403,
    )
    .await;
    assert_eq!(up_env["reason"], "sensitive_file");

    let up_bin = req_json(
        addr,
        "POST",
        "/api/attachments/sources/fs/files/upload?filename=data.bin",
        Some("hello\0world"),
        Some("application/octet-stream"),
        415,
    )
    .await;
    assert_eq!(up_bin["reason"], "unsupported_binary");

    let big_body = "a".repeat(2 * 1024 * 1024 + 1);
    let up_big = req_json(
        addr,
        "POST",
        "/api/attachments/sources/fs/files/upload?filename=big.txt",
        Some(&big_body),
        Some("text/plain"),
        413,
    )
    .await;
    assert_eq!(up_big["reason"], "too_large");

    let up_missing = req_json(
        addr,
        "POST",
        "/api/attachments/sources/fs/files/upload",
        Some("hi"),
        Some("text/plain"),
        400,
    )
    .await;
    assert_eq!(up_missing["reason"], "missing_filename");

    let up_unsup = req_json(
        addr,
        "POST",
        "/api/attachments/sources/notes/snippets/upload?filename=s.txt",
        Some("hi"),
        Some("text/plain"),
        400,
    )
    .await;
    assert_eq!(up_unsup["reason"], "upload_unsupported");

    // 6. Second plugin works and host enforces declared max_bytes (64B) fail-closed.
    let _ = wait_for_items(addr, "/api/attachments/sources/notes/snippets/items").await;
    let note_ok = req_json(
        addr,
        "POST",
        "/api/attachments/sources/notes/snippets/attach",
        Some(r#"{"item_id":"hello"}"#),
        None,
        201,
    )
    .await;
    assert_eq!(note_ok["source"], "notes:snippets");
    let note_big = req_json(
        addr,
        "POST",
        "/api/attachments/sources/notes/snippets/attach",
        Some(r#"{"item_id":"oversize"}"#),
        None,
        413,
    )
    .await;
    assert_eq!(note_big["reason"], "too_large");

    // 7. Disabling `fs` group (co-toggling dependent `safe_fs`) removes `fs:files` immediately
    //    while keeping `notes:snippets` healthy.
    req_json(
        addr,
        "POST",
        "/api/plugins/groups/fs/toggle",
        Some(r#"{"enabled":false,"co_toggle":true}"#),
        None,
        200,
    )
    .await;
    let after_fs_off = req_json(addr, "GET", "/api/attachments/sources", None, None, 200).await;
    assert_eq!(source_keys(&after_fs_off["sources"]), vec!["notes:snippets"]);
    let mvp_fs_off = req_json(addr, "GET", "/api/mvp/plugins", None, None, 200).await;
    assert_eq!(source_keys(&mvp_fs_off["attachmentSources"]), vec!["notes:snippets"]);

    req_json(addr, "GET", "/api/attachments/sources/fs/files/items", None, None, 404).await;
    req_json(
        addr,
        "POST",
        "/api/attachments/sources/fs/files/attach",
        Some(r#"{"item_id":"README.md"}"#),
        None,
        404,
    )
    .await;
    req_json(
        addr,
        "POST",
        "/api/attachments/sources/fs/files/upload?filename=a.txt",
        Some("hi"),
        Some("text/plain"),
        404,
    )
    .await;
    req_json(addr, "GET", "/api/attachments/sources/notes/snippets/items", None, None, 200).await;

    // 8. Disabling `notes` too yields zero sources.
    req_json(
        addr,
        "POST",
        "/api/plugins/groups/notes/toggle",
        Some(r#"{"enabled":false}"#),
        None,
        200,
    )
    .await;
    let none_left = req_json(addr, "GET", "/api/attachments/sources", None, None, 200).await;
    assert!(source_keys(&none_left["sources"]).is_empty());

    // 9. Re-enabling `fs` restores `fs:files` and serves items again.
    req_json(
        addr,
        "POST",
        "/api/plugins/groups/fs/toggle",
        Some(r#"{"enabled":true,"co_toggle":true}"#),
        None,
        200,
    )
    .await;
    let restored = req_json(addr, "GET", "/api/attachments/sources", None, None, 200).await;
    assert_eq!(source_keys(&restored["sources"]), vec!["fs:files"]);
    let _ = wait_for_items(addr, "/api/attachments/sources/fs/files/items").await;

    // 10. Direct `[plugins.fs] enabled = false` in config.toml also hides `fs:files` immediately.
    fs::write(&cfg_path, "[plugins.fs]\nenabled = false\n[plugins.notes]\nenabled = false\n").unwrap();
    let cfg_off = req_json(addr, "GET", "/api/attachments/sources", None, None, 200).await;
    assert!(source_keys(&cfg_off["sources"]).is_empty(), "cfg_off={cfg_off}");

    srv.shutdown().await;
}

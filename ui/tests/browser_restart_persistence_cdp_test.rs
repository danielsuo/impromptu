use crate::impromptu_ui_common::*;
use impromptu_ui::{start_server, ServerConfig};
use serde_json::json;
use tempfile::tempdir;

async fn http_json(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    let (code, _raw, parsed) = http_send(addr, method, path, body).await;
    (code, parsed.unwrap_or(serde_json::Value::Null))
}

#[tokio::test]
async fn dev_rebuild_api_and_sse_stream_gate_auth_config_and_logs() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    use impromptu_ui::upgrade::DevConfig;
    use serde_json::Value;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpStream;

    // 1. Validate fail-closed `timeout_secs == 0`.
    assert!(
        DevConfig { timeout_secs: 0, ..Default::default() }.validate().is_err(),
        "DevConfig with timeout_secs=0 must fail closed"
    );

    // 2. Default disabled `[dev]` returns 403 on BOTH POST /api/dev/rebuild and GET /api/dev/rebuild/stream.
    let tmp = tempdir().unwrap();
    let db_off = tmp.path().join("dev_off.db");
    let mut cfg_off = ServerConfig::new(db_off);
    cfg_off.port = 0;
    let srv_off = start_server(cfg_off).await.unwrap();
    let (st_code, st_body) = http_json(srv_off.addr(), "GET", "/api/dev/rebuild/status", None).await;
    assert_eq!(st_code, 200);
    assert_eq!(st_body["enabled"], json!(false));
    let (post_off, _) = http_json(srv_off.addr(), "POST", "/api/dev/rebuild", None).await;
    assert_eq!(post_off, 403, "disabled [dev] rebuild must return 403");
    let (stream_off, _) = http_json(srv_off.addr(), "GET", "/api/dev/rebuild/stream", None).await;
    assert_eq!(stream_off, 403, "disabled [dev] rebuild SSE stream must return 403");
    srv_off.shutdown().await;

    // 3. Enabled `[dev]` with `bind = "127.0.0.1:0"` (host:port format!) allows loopback rebuild/stream,
    //    rejects non-loopback `Host:` headers with 403 (and redacts logs/error on status), and serializes
    //    with `state.upgrade_lock` (409 on concurrent rebuild or `/api/restart`).
    let db_on = tmp.path().join("dev_on.db");
    let mut cfg = ServerConfig::new(db_on);
    cfg.bind = "127.0.0.1:0".into();
    cfg.port = 0;
    cfg.allow_restart = true;
    cfg.dev = DevConfig {
        enabled: true,
        allow_remote: false,
        rebuild_cmd: Some(vec![
            "sh".into(),
            "-c".into(),
            "echo build-step-1; sleep 0.25; echo build-step-2 >&2; echo build-done".into(),
        ]),
        restart_after_rebuild: false,
        timeout_secs: 30,
    };
    let srv_on = start_server(cfg).await.unwrap();
    let addr = srv_on.addr();

    // Helper for raw HTTP request with custom `Host:` header (testing non-loopback rejection).
    let raw_http_status_and_body = |host_hdr: String, method: String, path: String| async move {
        let mut sock = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host_hdr}\r\nConnection: close\r\n\r\n"
        );
        sock.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut sock, &mut buf).await.unwrap();
        let text = String::from_utf8_lossy(&buf).to_string();
        let code: u16 = text
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        (code, body)
    };
    let (rem_stream_code, _) =
        raw_http_status_and_body("evil.example:7700".into(), "GET".into(), "/api/dev/rebuild/stream".into())
            .await;
    assert_eq!(rem_stream_code, 403, "remote Host on /api/dev/rebuild/stream must return 403");

    // Connect SSE stream BEFORE triggering POST /api/dev/rebuild.
    let mut sse_sock = TcpStream::connect(addr).await.unwrap();
    sse_sock
        .write_all(
            format!("GET /api/dev/rebuild/stream HTTP/1.1\r\nHost: {addr}\r\nAccept: text/event-stream\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut reader = BufReader::new(sse_sock);
    let mut hdr_line = String::new();
    reader.read_line(&mut hdr_line).await.unwrap();
    assert!(hdr_line.contains("200"), "loopback /api/dev/rebuild/stream with host:port bind must succeed: {hdr_line}");
    loop {
        hdr_line.clear();
        reader.read_line(&mut hdr_line).await.unwrap();
        if hdr_line == "\r\n" || hdr_line.is_empty() {
            break;
        }
    }

    let (post_code, post_body) = http_json(addr, "POST", "/api/dev/rebuild", None).await;
    assert_eq!(post_code, 202, "expected 202 Accepted on POST /api/dev/rebuild with host:port bind: {post_body}");

    // While rebuild is running, BOTH a second POST /api/dev/rebuild AND POST /api/restart must fail with 409 Conflict!
    let (dup_code, _) = http_json(addr, "POST", "/api/dev/rebuild", None).await;
    assert_eq!(dup_code, 409, "concurrent POST /api/dev/rebuild must return 409");
    let (rst_code, _) = http_json(addr, "POST", "/api/restart", None).await;
    assert_eq!(rst_code, 409, "concurrent POST /api/restart during dev rebuild must return 409 (upgrade_lock held)");

    let mut seen_events = Vec::new();
    let mut seen_lines = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut cur_event = String::new();
    while tokio::time::Instant::now() < deadline {
        let mut line = String::new();
        let n = tokio::time::timeout(std::time::Duration::from_secs(2), reader.read_line(&mut line))
            .await
            .expect("SSE read timeout")
            .unwrap();
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if let Some(ev) = trimmed.strip_prefix("event:") {
            cur_event = ev.trim().to_string();
        } else if let Some(data) = trimmed.strip_prefix("data:") {
            let v: Value = serde_json::from_str(data.trim()).unwrap_or(Value::Null);
            seen_events.push((cur_event.clone(), v.clone()));
            if cur_event == "rebuild_log" {
                if let Some(l) = v["line"].as_str() {
                    seen_lines.push(l.to_string());
                }
            } else if cur_event == "rebuild_done" {
                assert_eq!(v["status"], json!("succeeded"));
                assert_eq!(v["exit_code"], json!(0));
                break;
            }
        }
    }
    assert!(
        seen_events.iter().any(|(k, _)| k == "rebuild_done"),
        "expected rebuild_done SSE event, got: {seen_events:?}"
    );
    assert!(
        seen_lines.iter().any(|l| l.contains("build-step-1"))
            && seen_lines.iter().any(|l| l.contains("build-step-2"))
            && seen_lines.iter().any(|l| l.contains("build-done")),
        "expected live stdout + stderr lines in SSE stream, got: {seen_lines:?}"
    );

    // Non-loopback `Host:` on GET /api/dev/rebuild/status must redact `logs` & `error` and set `enabled: false`!
    let (rem_st_code, rem_st_raw) =
        raw_http_status_and_body("evil.example:7700".into(), "GET".into(), "/api/dev/rebuild/status".into())
            .await;
    assert_eq!(rem_st_code, 200);
    let rem_st: Value = serde_json::from_str(&rem_st_raw).expect("valid status json");
    assert_eq!(rem_st["enabled"], json!(false), "remote Host status must report enabled=false: {rem_st}");
    assert_eq!(rem_st["logs"], json!([]), "remote Host status must redact logs: {rem_st}");
    assert_eq!(rem_st["error"], Value::Null, "remote Host status must redact error: {rem_st}");
    srv_on.shutdown().await;

    // 4. Non-zero exit code reports `failed` with exact `exit_code`.
    let db_fail = tmp.path().join("dev_fail.db");
    let mut cfg_fail = ServerConfig::new(db_fail);
    cfg_fail.port = 0;
    cfg_fail.dev = DevConfig {
        enabled: true,
        allow_remote: false,
        rebuild_cmd: Some(vec!["sh".into(), "-c".into(), "echo failing-step >&2; exit 7".into()]),
        restart_after_rebuild: false,
        timeout_secs: 30,
    };
    let srv_fail = start_server(cfg_fail).await.unwrap();
    let (f_code, _) = http_json(srv_fail.addr(), "POST", "/api/dev/rebuild", None).await;
    assert_eq!(f_code, 202);
    let mut final_snap = Value::Null;
    for _ in 0..40 {
        let (_, snap) = http_json(srv_fail.addr(), "GET", "/api/dev/rebuild/status", None).await;
        if snap["running"] == json!(false) && snap["status"] != json!("idle") {
            final_snap = snap;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(final_snap["status"], json!("failed"), "expected failed status: {final_snap}");
    assert_eq!(final_snap["exit_code"], json!(7), "expected exit_code=7: {final_snap}");
    srv_fail.shutdown().await;
}


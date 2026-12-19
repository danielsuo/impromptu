//! `[ui] developer_mode`, `[ui.feedback].script`, `POST /api/feedback`, and `W['feedback']` CDP tests.

use crate::common::*;
use std::os::unix::fs::PermissionsExt;

fn tiny_png_data_url() -> String {
    // Valid 1x1 transparent PNG.
    "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==".into()
}

fn large_png_data_url(min_raw_bytes: usize) -> String {
    // Valid PNG header + IDAT + trailing tEXt padding so total >1.2 MiB and valid PNG magic.
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine as _;
    let mut raw = B64
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")
        .unwrap();
    raw.resize(min_raw_bytes, b'A');
    format!("data:image/png;base64,{}", B64.encode(&raw))
}

async fn wait_for_feedback_hook(u: &Ui, fb_id: &str, timeout: Duration) -> Value {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let list = u.req("GET", "/api/feedback?limit=50", None, 200).await;
        if let Some(item) = list["items"]
            .as_array()
            .and_then(|arr| arr.iter().find(|it| it["id"].as_str() == Some(fb_id)))
        {
            if matches!(item["hook"]["status"].as_str(), Some("sent" | "failed"))
                || item["hook"]["executed"] == json!(true)
            {
                return item.clone();
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for async feedback hook on {fb_id}: last={list}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn feedback_configured_false_only_when_plugin_disabled_and_no_hook() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_off = dir.path().join("off.toml");
    std::fs::write(&cfg_off, "[plugins.feedback]\nenabled = false\n").unwrap();
    let u_off = Ui::start_cfg("feedback_cfg_off.db", {
        let cfg_off = cfg_off.clone();
        move |c| c.with_config_path(&cfg_off)
    })
    .await;
    let st_off = u_off.req("GET", "/api/state", None, 200).await;
    assert_eq!(st_off["feedback"]["feedback_configured"], json!(false));
    assert_eq!(st_off["feedback"]["hook_configured"], json!(false));

    let cfg_hook = dir.path().join("hook.toml");
    std::fs::write(
        &cfg_hook,
        "[plugins.feedback]\nenabled = false\n[ui.feedback]\nscript = \"/bin/true\"\n",
    )
    .unwrap();
    let u_hook = Ui::start_cfg("feedback_cfg_hook.db", {
        let cfg_hook = cfg_hook.clone();
        move |c| c.with_config_path(&cfg_hook)
    })
    .await;
    let st_hook = u_hook.req("GET", "/api/state", None, 200).await;
    assert_eq!(st_hook["feedback"]["feedback_configured"], json!(true));
    assert_eq!(st_hook["feedback"]["hook_configured"], json!(true));
}

#[tokio::test]
async fn feedback_config_validation_and_post_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(&cfg_p, "[ui]\ndeveloper_mode = false\n").unwrap();

    let u = Ui::start_cfg("feedback_api.db", {
        let cfg_p = cfg_p.clone();
        move |c| c.with_config_path(&cfg_p)
    })
    .await;

    let st0 = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st0["feedback"]["developer_mode"], json!(false));
    assert_eq!(st0["feedback"]["feedback_configured"], json!(true));
    assert_eq!(st0["feedback"]["hook_configured"], json!(false));

    // Self-hosted Store-backed persistence works out of the box with zero [ui.feedback].script.
    let self_hosted = u
        .req(
            "POST",
            "/api/feedback",
            Some(
                &json!({
                    "title": "Self-hosted bug",
                    "body": "Persists directly in Store without script",
                    "images": [{"name": "shot.png", "data_url": tiny_png_data_url()}],
                    "context": {
                        "scope": "pane",
                        "pane": {"pane_id": "p1", "widget": "nodes", "title": "Requests"}
                    }
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(self_hosted["ok"], json!(true));
    assert_eq!(self_hosted["persisted"], json!(true));
    assert_eq!(self_hosted["hook_executed"], json!(false));
    assert_eq!(self_hosted["hook_configured"], json!(false));
    assert_eq!(self_hosted["task_created"], json!(true));
    let promoted_task_id = self_hosted["promoted_task_id"].as_str().unwrap().to_string();
    assert!(promoted_task_id.starts_with("task-fb-"), "unexpected promoted_task_id={promoted_task_id}");
    assert_eq!(self_hosted["attachments"], json!(1));
    let fb_id = self_hosted["id"].as_str().unwrap().to_string();
    let blob_url = self_hosted["attachment_items"][0]["url"].as_str().unwrap().to_string();
    assert!(blob_url.starts_with("/api/blobs/"), "unexpected blob_url={blob_url}");

    // Promoted P0 flywheel task exists in Store without requiring [ui.feedback].script.
    let task_node = u
        .req(
            "POST",
            "/api/read",
            Some(&json!({"Node": {"id": promoted_task_id}}).to_string()),
            200,
        )
        .await;
    assert_eq!(task_node["Node"]["body"]["priority"], json!(0));
    assert_eq!(task_node["Node"]["body"]["source"], json!("human_feedback"));
    assert_eq!(task_node["Node"]["body"]["feedback_id"], json!(fb_id));

    // Persisted screenshot blob is served inline from UiBlob store.
    let blob_resp = u.http("GET", &blob_url, &[], None).await;
    assert_eq!(blob_resp.status, 200);
    assert!(
        blob_resp.headers.to_ascii_lowercase().contains("content-type: image/png"),
        "unexpected headers: {}",
        blob_resp.headers
    );
    assert!(blob_resp.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

    // GET /api/feedback lists & filters persisted feedback items with counts (promoted -> triaged).
    let list0 = u.req("GET", "/api/feedback?status=triaged", None, 200).await;
    assert_eq!(list0["ok"], json!(true));
    assert_eq!(list0["counts"]["triaged"], json!(1));
    assert_eq!(list0["counts"]["open"], json!(0));
    assert_eq!(list0["counts"]["total"], json!(1));
    assert_eq!(list0["items"][0]["id"], json!(fb_id));
    assert_eq!(list0["items"][0]["status"], json!("triaged"));
    assert_eq!(list0["items"][0]["promoted_task_id"], json!(promoted_task_id));
    assert_eq!(list0["items"][0]["attachments"][0]["url"], json!(blob_url));
    let v0 = list0["items"][0]["version"].as_u64().unwrap();

    // Feedback nodes must not leak into Slack channel feeds.
    let slack_feed = u.req("GET", "/api/feed?channel=feedback", None, 200).await;
    assert_eq!(slack_feed["items"].as_array().map(|a| a.len()).unwrap_or(0), 0);

    // Invalid status & stale CAS version are rejected; valid transitions persist.
    u.req(
        "POST",
        &format!("/api/feedback/{fb_id}/status"),
        Some(&json!({"status": "bogus"}).to_string()),
        400,
    )
    .await;
    u.req(
        "POST",
        &format!("/api/feedback/{fb_id}/status"),
        Some(&json!({"status": "triaged", "expected_version": v0 + 99}).to_string()),
        409,
    )
    .await;
    u.req(
        "POST",
        "/api/feedback/missing-node-id/status",
        Some(&json!({"status": "resolved"}).to_string()),
        404,
    )
    .await;

    let triaged = u
        .req(
            "POST",
            &format!("/api/feedback/{fb_id}/status"),
            Some(
                &json!({
                    "status": "triaged",
                    "expected_version": v0,
                    "triage_note": "Confirmed layout clip"
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(triaged["item"]["status"], json!("triaged"));
    assert_eq!(triaged["item"]["triage_note"], json!("Confirmed layout clip"));
    let v1 = triaged["item"]["version"].as_u64().unwrap();

    let resolved = u
        .req(
            "POST",
            &format!("/api/feedback/{fb_id}/status"),
            Some(&json!({"status": "resolved", "expected_version": v1}).to_string()),
            200,
        )
        .await;
    assert_eq!(resolved["item"]["status"], json!("resolved"));

    let list_resolved = u.req("GET", "/api/feedback?status=resolved&q=Confirmed", None, 200).await;
    assert_eq!(list_resolved["items"].as_array().unwrap().len(), 1);
    assert_eq!(list_resolved["counts"]["resolved"], json!(1));
    assert_eq!(list_resolved["counts"]["open"], json!(0));

    // Explicit promote=false keeps feedback open without creating a P0 flywheel task.
    let unpromoted = u
        .req(
            "POST",
            "/api/feedback",
            Some(&json!({ "title": "FYI note", "promote": false }).to_string()),
            200,
        )
        .await;
    assert_eq!(unpromoted["task_created"], json!(false));
    assert_eq!(unpromoted["promoted_task_id"], Value::Null);
    assert_eq!(unpromoted["item"]["status"], json!("open"));

    // Invalid [ui.feedback] config is rejected.
    u.req(
        "POST",
        "/api/config",
        Some(&json!({"config":{"ui":{"developer_mode":"yes"}}}).to_string()),
        400,
    )
    .await;
    u.req(
        "POST",
        "/api/config",
        Some(&json!({"config":{"ui":{"feedback":{"timeout_secs":999}}}}).to_string()),
        400,
    )
    .await;

    // Install a hermetic POSIX shell sender script that records stdin JSON + verifies attachments exist on disk.
    let script_p = dir.path().join("send_feedback.sh");
    let out_p = dir.path().join("captured.json");
    let sizes_p = dir.path().join("sizes.txt");
    std::fs::write(
        &script_p,
        format!(
            r#"#!/bin/sh
set -eu
cat > {out_q}
: > {sizes_q}
for p in $(tr ',' '\n' < {out_q} | sed -n 's/.*"\([^"]*\.png\)".*/\1/p'); do
  [ -f "$p" ] || exit 42
  wc -c < "$p" | tr -d ' ' >> {sizes_q}
done
printf '{{"ok":true,"saved":2}}\n'
"#,
            out_q = format!("{:?}", out_p.to_string_lossy()),
            sizes_q = format!("{:?}", sizes_p.to_string_lossy()),
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script_p).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_p, perms).unwrap();

    // Save config via /api/config.
    u.req(
        "POST",
        "/api/config",
        Some(
            &json!({
                "config": {
                    "ui": {
                        "developer_mode": true,
                        "feedback": {
                            "script": script_p.to_string_lossy(),
                            "timeout_secs": 15
                        }
                    }
                }
            })
            .to_string(),
        ),
        200,
    )
    .await;

    let st1 = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st1["feedback"]["developer_mode"], json!(true));
    assert_eq!(st1["feedback"]["feedback_configured"], json!(true));
    assert_eq!(st1["feedback"]["hook_configured"], json!(true));

    // Reject empty title & spoofed image bytes.
    u.req("POST", "/api/feedback", Some(&json!({"title": "   ", "body": "x"}).to_string()), 400)
        .await;
    u.req(
        "POST",
        "/api/feedback",
        Some(
            &json!({
                "title": "Bad image",
                "images": [{"name": "evil.png", "data_url": "data:image/png;base64,bm90LXBuZw=="}]
            })
            .to_string(),
        ),
        400,
    )
    .await;

    // Submit valid >1.2 MiB PNG payload to prove /api/feedback accepts large screenshots.
    let big_png = large_png_data_url(1_250_000);
    let resp = u
        .req(
            "POST",
            "/api/feedback",
            Some(
                &json!({
                    "title": "Large screenshot test",
                    "body": "Steps to repro",
                    "images": [
                        {"name": "shot.png", "data_url": tiny_png_data_url()},
                        {"name": "big.png", "data_url": big_png}
                    ],
                    "context": {"url": "/", "store_id": "primary", "viewport": "1280x800"}
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["persisted"], json!(true));
    assert_eq!(resp["hook_configured"], json!(true));
    assert_eq!(resp["hook_queued"], json!(true));
    assert_eq!(resp["hook_status"], json!("pending"));
    assert_eq!(resp["attachments"], json!(2));
    let large_id = resp["id"].as_str().unwrap().to_string();
    let settled_item = wait_for_feedback_hook(&u, &large_id, Duration::from_secs(5)).await;
    assert_eq!(settled_item["hook"]["status"], json!("sent"));
    assert_eq!(settled_item["hook"]["output"]["saved"], json!(2));

    let captured: Value = serde_json::from_str(&std::fs::read_to_string(&out_p).unwrap()).unwrap();
    assert_eq!(captured["title"], json!("Large screenshot test"));
    assert_eq!(captured["body"], json!("Steps to repro"));
    assert!(captured["text"].as_str().unwrap().contains("**Feedback: Large screenshot test**"));
    let sizes: Vec<usize> = std::fs::read_to_string(&sizes_p)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.trim().parse::<usize>().unwrap())
        .collect();
    assert_eq!(sizes.len(), 2);
    assert_eq!(sizes[1], 1_250_000);
    // Temp attachments must be cleaned up after the async hook finishes.
    for p in captured["attachment_paths"].as_array().unwrap() {
        assert!(!std::path::Path::new(p.as_str().unwrap()).exists());
    }

    // Summaries > 200 characters must be accepted untruncated (task-4129).
    let long_title = "Summary over 200 chars: ".to_string() + &"w".repeat(296);
    assert!(long_title.chars().count() == 320);
    let long_resp = u
        .req(
            "POST",
            "/api/feedback",
            Some(&json!({"title": long_title, "body": "Long summary check"}).to_string()),
            200,
        )
        .await;
    assert_eq!(long_resp["ok"], json!(true));
    let long_id = long_resp["id"].as_str().unwrap().to_string();
    let long_settled = wait_for_feedback_hook(&u, &long_id, Duration::from_secs(5)).await;
    assert_eq!(long_settled["hook"]["status"], json!("sent"));
    let long_captured: Value =
        serde_json::from_str(&std::fs::read_to_string(&out_p).unwrap()).unwrap();
    assert_eq!(long_captured["title"], json!(long_title));

    // Failing sender script still persists feedback in Store (non-lossy) and records hook failure.
    std::fs::write(&script_p, "#!/bin/sh\necho 'boom' >&2\nexit 7\n").unwrap();
    let fail = u
        .req("POST", "/api/feedback", Some(&json!({"title": "Should persist despite hook failure"}).to_string()), 200)
        .await;
    assert_eq!(fail["ok"], json!(true));
    assert_eq!(fail["persisted"], json!(true));
    assert_eq!(fail["hook_queued"], json!(true));
    let fail_id = fail["id"].as_str().unwrap().to_string();
    let fail_settled = wait_for_feedback_hook(&u, &fail_id, Duration::from_secs(5)).await;
    assert_eq!(fail_settled["hook"]["status"], json!("failed"));
    assert!(fail_settled["hook"]["error"].as_str().unwrap_or("").contains("boom"));

    // Unreadable/malformed config or missing hook path must STILL persist feedback in Store.
    std::fs::write(&cfg_p, "[ui.feedback\nbad_toml").unwrap();
    let cfg_fail = u
        .req(
            "POST",
            "/api/feedback",
            Some(&json!({"title": "Persists even with broken config"}).to_string()),
            200,
        )
        .await;
    assert_eq!(cfg_fail["ok"], json!(true));
    assert_eq!(cfg_fail["persisted"], json!(true));
    assert_eq!(cfg_fail["hook_status"], json!("failed"));
    let cfg_fail_id = cfg_fail["id"].as_str().unwrap().to_string();
    let cfg_settled = wait_for_feedback_hook(&u, &cfg_fail_id, Duration::from_secs(5)).await;
    assert_eq!(cfg_settled["hook"]["status"], json!("failed"));
    assert!(cfg_settled["hook"]["error"].as_str().unwrap_or("").contains("load [ui.feedback]"));

    u.end().await;
}

#[tokio::test]
async fn feedback_slow_hook_over_10s_returns_immediately_and_persists_store_first() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    let script_p = dir.path().join("slow_hook.sh");
    let out_p = dir.path().join("slow_hook_out.json");
    // Sleep 11s (> browser 10_000ms DEFAULT_API_TIMEOUT_MS) before writing output.
    std::fs::write(
        &script_p,
        format!(
            r#"#!/bin/sh
set -eu
body="$(cat)"
sleep 11
printf '%s' "$body" > {out_q:?}
printf '{{"ok":true,"slow":true}}\n'
"#,
            out_q = out_p.to_string_lossy(),
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script_p).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_p, perms).unwrap();
    std::fs::write(
        &cfg_p,
        format!(
            "[ui]\ndeveloper_mode = true\n\n[ui.feedback]\nscript = {:?}\ntimeout_secs = 30\n",
            script_p.to_string_lossy()
        ),
    )
    .unwrap();

    let u = Ui::start_cfg("feedback_slow_hook.db", {
        let cfg_p = cfg_p.clone();
        move |c| c.with_config_path(&cfg_p)
    })
    .await;

    let started = std::time::Instant::now();
    let resp = u
        .req(
            "POST",
            "/api/feedback",
            Some(
                &json!({
                    "title": "Slow outbound hook (>10s)",
                    "body": "Must persist immediately and not block HTTP response",
                    "images": [{"name": "shot.png", "data_url": tiny_png_data_url()}]
                })
                .to_string(),
            ),
            200,
        )
        .await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "POST /api/feedback blocked on slow hook: elapsed={elapsed:?}"
    );
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["persisted"], json!(true));
    assert_eq!(resp["hook_configured"], json!(true));
    assert_eq!(resp["hook_queued"], json!(true));
    assert_eq!(resp["hook_status"], json!("pending"));
    assert!(!out_p.exists(), "slow hook should still be running asynchronously");

    // Feedback + screenshot blob are immediately visible in GET /api/feedback (promoted -> triaged).
    let fb_id = resp["id"].as_str().unwrap().to_string();
    let list = u.req("GET", "/api/feedback?status=triaged", None, 200).await;
    assert_eq!(list["counts"]["triaged"], json!(1));
    assert_eq!(list["items"][0]["id"], json!(fb_id));
    assert_eq!(list["items"][0]["hook"]["status"], json!("pending"));

    // Wait for the 11s hook to finish cleanly and verify status + temp cleanup.
    let settled = wait_for_feedback_hook(&u, &fb_id, Duration::from_secs(15)).await;
    assert_eq!(settled["hook"]["status"], json!("sent"));
    assert_eq!(settled["hook"]["output"]["slow"], json!(true));
    let captured: Value = serde_json::from_str(&std::fs::read_to_string(&out_p).unwrap()).unwrap();
    for p in captured["attachment_paths"].as_array().unwrap() {
        assert!(!std::path::Path::new(p.as_str().unwrap()).exists());
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_attachments_stage_under_store_dir_and_prune_stale() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    let script_p = dir.path().join("record_paths.sh");
    let out_p = dir.path().join("staged.json");
    std::fs::write(
        &script_p,
        format!(
            r#"#!/bin/sh
set -eu
cat > {out_q:?}
printf '{{"ok":true}}\n'
"#,
            out_q = out_p.to_string_lossy(),
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script_p).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_p, perms).unwrap();
    std::fs::write(
        &cfg_p,
        format!(
            "[ui]\ndeveloper_mode = true\n\n[ui.feedback]\nscript = {:?}\n",
            script_p.to_string_lossy()
        ),
    )
    .unwrap();

    let u = Ui::start_cfg("feedback_staging.db", {
        let cfg_p = cfg_p.clone();
        move |c| c.with_config_path(&cfg_p)
    })
    .await;

    let store_dir = u.db.parent().unwrap().to_path_buf();
    let expected_root = match std::env::var_os("SWARM_TMP_ROOT") {
        Some(v) if !v.is_empty() && v.to_str().is_none_or(|s| !s.trim().is_empty()) => {
            std::path::PathBuf::from(v.to_string_lossy().trim()).join("feedback")
        }
        _ => store_dir.join("feedback_tmp"),
    };
    std::fs::create_dir_all(&expected_root).unwrap();
    // Use unique auto-cleaned tempdirs so runs sharing SWARM_TMP_ROOT never
    // inherit a >1h-old directory mtime via create_dir_all or collide.
    let stale_guard =
        tempfile::Builder::new().prefix("fb-orphaned-old-").tempdir_in(&expected_root).unwrap();
    let fresh_guard =
        tempfile::Builder::new().prefix("fb-recent-keep-").tempdir_in(&expected_root).unwrap();
    let stale_dir = stale_guard.path().to_path_buf();
    let fresh_dir = fresh_guard.path().to_path_buf();
    let old_time = std::time::SystemTime::now() - Duration::from_secs(7200);
    std::fs::File::open(&stale_dir).unwrap().set_modified(old_time).unwrap();

    let resp = u
        .req(
            "POST",
            "/api/feedback",
            Some(
                &json!({
                    "title": "Staging check",
                    "images": [{"name": "shot.png", "data_url": tiny_png_data_url()}]
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["attachments"], json!(1));
    let staged_id = resp["id"].as_str().unwrap().to_string();
    let staged_settled = wait_for_feedback_hook(&u, &staged_id, Duration::from_secs(5)).await;
    assert_eq!(staged_settled["hook"]["status"], json!("sent"));

    let captured: Value = serde_json::from_str(&std::fs::read_to_string(&out_p).unwrap()).unwrap();
    let staged_raw = captured["attachment_paths"][0].as_str().unwrap();
    let staged_path = std::path::Path::new(staged_raw);
    let staged_parent = staged_path.parent().unwrap();
    assert_eq!(
        staged_parent.parent().unwrap(),
        expected_root,
        "expected feedback attachment to stage under {expected_root:?}, got {staged_path:?}"
    );
    assert!(
        staged_parent.file_name().unwrap().to_string_lossy().starts_with("fb-"),
        "expected fb-* subdir, got {staged_parent:?}"
    );
    assert!(!staged_path.exists(), "staged file should be cleaned up");
    assert!(!staged_parent.exists(), "staged fb-* dir should be cleaned up");
    assert!(!stale_dir.exists(), "stale fb-* dir >1h should be pruned");
    assert!(fresh_dir.exists(), "fresh fb-* dir must not be pruned");

    u.end().await;
}

#[tokio::test]
async fn feedback_xss_attachment_sanitization_and_multistore_routing() {
    let dir = tempfile::tempdir().unwrap();
    let db2 = dir.path().join("secondary.db");
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(&cfg_p, "[ui]\ndeveloper_mode = true\n").unwrap();

    let u = Ui::start_cfg("feedback_xss_multistore.db", move |c| {
        c.with_config_path(&cfg_p).with_store("secondary", &db2)
    })
    .await;

    // 1. Inject a raw feedback node containing XSS/external attachment URLs and a tampered
    //    url alongside a valid 64-hex blob_id; GET /api/feedback must drop invalid ones and
    //    derive safe /api/blobs/<hex> URLs.
    let valid_hex = "a".repeat(64);
    u.store
        .commit_as(
            &impromptu_store::Caller::new("rogue"),
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("fb-xss-probe".into()),
                tags: vec!["feedback".into()],
                owner: "agent:rogue".into(),
                body: json!({
                    "title": "XSS attachment probe",
                    "body": "Body",
                    "status": "open",
                    "attachments": [
                        { "blob_id": "not-hex", "url": "javascript:alert(1)", "filename": "x.png" },
                        { "url": "https://evil.example/track.png", "filename": "track.png" },
                        { "blob_id": valid_hex, "url": "javascript:alert(2)", "filename": "good.png", "mime_type": "image/png", "size_bytes": 12 }
                    ],
                    "created_ms": 1733730000000i64
                }),
            }],
        )
        .unwrap();

    let list_def = u.req("GET", "/api/feedback", None, 200).await;
    let items_def = list_def["items"].as_array().unwrap();
    assert_eq!(items_def.len(), 1);
    let atts = items_def[0]["attachments"].as_array().unwrap();
    assert_eq!(atts.len(), 1, "unsafe attachments must be stripped: {atts:?}");
    assert_eq!(atts[0]["blob_id"], json!(valid_hex));
    assert_eq!(atts[0]["url"], json!(format!("/api/blobs/{valid_hex}")));

    // 2. Multi-store routing: submit to secondary store via body store_id (matching UI modal).
    let sec_post = u
        .req(
            "POST",
            "/api/feedback",
            Some(
                &json!({
                    "title": "Secondary store bug",
                    "body": "Scoped to secondary store",
                    "store_id": "secondary",
                    "images": [{"name": "sec.png", "data_url": tiny_png_data_url()}],
                    "context": {"scope": "viewport"}
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(sec_post["store_id"], json!("secondary"));
    let sec_id = sec_post["id"].as_str().unwrap().to_string();
    let sec_blob_url = sec_post["attachment_items"][0]["url"].as_str().unwrap().to_string();
    assert!(
        sec_blob_url.starts_with("/api/blobs/") && sec_blob_url.contains("?store_id=secondary"),
        "secondary attachment URL must carry ?store_id=secondary: {sec_blob_url}"
    );

    // Fetch secondary screenshot using the exact derived URL.
    let sec_blob = u.http("GET", &sec_blob_url, &[], None).await;
    assert_eq!(sec_blob.status, 200);
    assert!(sec_blob.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

    // Secondary feedback appears only in secondary store, never in default store.
    let list_sec = u.req("GET", "/api/feedback?store_id=secondary", None, 200).await;
    assert_eq!(list_sec["store_id"], json!("secondary"));
    assert_eq!(list_sec["items"].as_array().unwrap().len(), 1);
    assert_eq!(list_sec["items"][0]["id"], json!(sec_id));
    assert_eq!(list_sec["items"][0]["attachments"][0]["url"], json!(sec_blob_url));

    let list_def2 = u.req("GET", "/api/feedback", None, 200).await;
    assert!(list_def2["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|it| it["id"] != json!(sec_id)));

    // Status update on secondary store persists cleanly.
    let sec_triaged = u
        .req(
            "POST",
            &format!("/api/feedback/{sec_id}/status?store_id=secondary"),
            Some(&json!({"status": "resolved", "triage_note": "Triaged in secondary"}).to_string()),
            200,
        )
        .await;
    assert_eq!(sec_triaged["store_id"], json!("secondary"));
    assert_eq!(sec_triaged["item"]["status"], json!("resolved"));
    u.end().await;
}

#[tokio::test]
async fn automated_demo_audit_post_stays_open_without_p0_promotion() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(&cfg_p, "[ui]\ndeveloper_mode = true\n").unwrap();
    let u = Ui::start_cfg("feedback_auto_audit.db", move |c| c.with_config_path(&cfg_p)).await;

    // Automated demo-audit POST with promote omitted must NOT auto-promote to a P0 task.
    let audit_resp = u
        .req(
            "POST",
            "/api/feedback",
            Some(
                &json!({
                    "title": "Demo audit P2 finding",
                    "body": "Detected minor alignment warning",
                    "context": {
                        "check_id": "chk-layout-01",
                        "reporter": "impromptu-demo-audit"
                    }
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(audit_resp["ok"], json!(true));
    assert_eq!(audit_resp["task_created"], json!(false));
    assert_eq!(audit_resp["promoted_task_id"], serde_json::Value::Null);
    assert_eq!(audit_resp["item"]["status"], json!("open"));

    let audit_id = audit_resp["id"].as_str().unwrap().to_string();
    assert!(u
        .store
        .node_get(&impromptu_feedback::promoted_task_id_for_feedback(&audit_id))
        .unwrap()
        .is_none());

    // Reporter-only automated audit POST (no check_id) also stays open without P0 promotion.
    let reporter_only_resp = u
        .req(
            "POST",
            "/api/feedback",
            Some(
                &json!({
                    "title": "Demo audit reporter only",
                    "body": "Reporter match without check_id",
                    "context": { "reporter": "impromptu-demo-audit" }
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(reporter_only_resp["task_created"], json!(false));
    assert_eq!(
        reporter_only_resp["promoted_task_id"],
        serde_json::Value::Null
    );
    assert_eq!(reporter_only_resp["item"]["status"], json!("open"));

    // Human UI POST with promote omitted promotes immediately to P0 task + triaged.
    let human_resp = u
        .req(
            "POST",
            "/api/feedback",
            Some(
                &json!({
                    "title": "Human bug report",
                    "body": "Button does not respond",
                    "context": { "scope": "viewport" }
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(human_resp["task_created"], json!(true));
    let task_id = human_resp["promoted_task_id"].as_str().unwrap();
    assert_eq!(human_resp["item"]["status"], json!("triaged"));
    assert!(u.store.node_get(task_id).unwrap().is_some());

    u.end().await;
}

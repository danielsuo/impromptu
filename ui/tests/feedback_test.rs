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
async fn feedback_widget_settings_devmode_fab_drag_capture_markup_and_submit_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    let script_p = dir.path().join("capture.py");
    let out_p = dir.path().join("cdp_feedback.json");
    std::fs::write(
        &script_p,
        format!(
            r#"#!/usr/bin/env python3
import json, os, sys
data = json.load(sys.stdin)
data["attachment_sizes"] = [os.path.getsize(p) for p in data.get("attachment_paths", [])]
with open({:?}, "w") as f:
    json.dump(data, f)
print(json.dumps({{"ok": True, "attachments": len(data["attachment_sizes"])}}))
"#,
            out_p.to_string_lossy()
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script_p).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_p, perms).unwrap();

    std::fs::write(
        &cfg_p,
        format!(
            "[ui]\ndeveloper_mode = false\n\n[ui.feedback]\nscript = {:?}\n",
            script_p.to_string_lossy()
        ),
    )
    .unwrap();

    let u = Ui::start_cfg("feedback_cdp.db", move |c| c.with_config_path(&cfg_p)).await;

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,860", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg["result"]
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])

                async def send_key(key, code, modifiers=0, vk=None):
                    vkey = vk if vk is not None else (ord(key.upper()) if len(key) == 1 else 27)
                    await call("Input.dispatchKeyEvent", {"type": "keyDown", "modifiers": modifiers, "key": key, "code": code, "windowsVirtualKeyCode": vkey})
                    await call("Input.dispatchKeyEvent", {"type": "keyUp", "modifiers": modifiers, "key": key, "code": code, "windowsVirtualKeyCode": vkey})

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Input.setIgnoreInputEvents", {"ignore": False})

                # Wait for feedback host + stage + settingsBtn + top-right Feedback button and confirm zero floating bottom-right FAB exists while developer_mode = false.
                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => { const fabCount = document.querySelectorAll('[data-fb-fab=\"1\"], .imp-fb-fab.is-floating').length; const hdrBtn = document.querySelector('header [data-feedback-btn=\"1\"]'); const hdrBtnRect = hdrBtn?.getBoundingClientRect(); const sb = document.getElementById('settingsBtn'); const panes = document.querySelectorAll('#stage .pane').length; const st = window.IMP?.state?.(); return { ready: Boolean(hdrBtn && hdrBtnRect && hdrBtnRect.width > 20 && sb && panes > 0 && st && st.ui_version && window.IMP_FEEDBACK && window.TMUX_WIDGETS?.feedback && window.IMP_OPEN_SETTINGS && window.IMP_SHORTCUTS && Array.isArray(window.IMP_WINDOWS_CACHE) && window.IMP_WINDOWS_CACHE.length > 0), fabCount }; })()",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]["ready"]:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"]["ready"] and r["result"]["value"]["fabCount"] == 0, r
                await asyncio.sleep(0.3)

                # Mod+Shift+f while developer_mode = false must keep modal closed and show a toast.
                await send_key("F", "KeyF", modifiers=10, vk=70)
                for _ in range(20):
                    r_toast = await call("Runtime.evaluate", {
                        "expression": "(() => ({ open: window.IMP_FEEDBACK.isOpen(), toast: document.querySelector('#floatingLayer [data-widget-kind=\"toast\"]')?.textContent || '' }))()",
                        "returnByValue": True,
                    })
                    if "Developer Mode" in r_toast["result"]["value"]["toast"]:
                        break
                    await asyncio.sleep(0.1)
                assert r_toast["result"]["value"]["open"] is False and "Developer Mode" in r_toast["result"]["value"]["toast"], r_toast

                # Open Settings via gear button, enable Developer Mode, verify ui.developer_mode syncs with zero floating pill.
                await call("Runtime.evaluate", {"expression": "document.getElementById('settingsBtn').click()", "returnByValue": True})
                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ ok: Boolean(document.querySelector('[data-settings-devmode=\"1\"]')) && Boolean(document.querySelector('[data-config-field=\"ui.developer_mode\"]')), panes: document.querySelectorAll('#stage .pane').length, kinds: Array.from(document.querySelectorAll('#stage [data-pane-kind]')).map(e => e.dataset.paneKind), toast: document.querySelector('#floatingLayer [data-widget-kind=\"toast\"]')?.textContent || '', errsCount: 0 }))()",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]["ok"]:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"]["ok"], f"Settings Developer Mode toggle missing: {r} click_res={click_res} errs={errs}"

                await call("Runtime.evaluate", {
                    "expression": "(() => { const c = document.querySelector('[data-settings-devmode=\"1\"]'); c.checked = true; c.dispatchEvent(new Event('change', {bubbles:true})); })()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => { const hdrBtn = document.querySelector('header [data-feedback-btn=\"1\"]'); const rect = hdrBtn?.getBoundingClientRect(); return { fabCount: document.querySelectorAll('[data-fb-fab=\"1\"], .imp-fb-fab.is-floating').length, devMode: window.IMP_FEEDBACK?.isDevMode?.(), text: hdrBtn?.textContent || '', x: rect?.left ?? 0, y: rect?.top ?? 0, w: rect?.width ?? 0, h: rect?.height ?? 0 }; })()",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]["devMode"] is True and r["result"]["value"]["w"] > 20:
                        break
                    await asyncio.sleep(0.15)
                btn_before = r["result"]["value"]
                assert btn_before["fabCount"] == 0 and btn_before["devMode"] is True, btn_before
                assert "Feedback" in btn_before["text"] and btn_before["w"] >= 28, btn_before

                # Click top-right Feedback button to open Feedback modal; screenshot starts collapsed by default, then click toggle to expand canvas.
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": btn_before["x"] + btn_before["w"] / 2, "y": btn_before["y"] + btn_before["h"] / 2, "button": "left", "clickCount": 1})
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": btn_before["x"] + btn_before["w"] / 2, "y": btn_before["y"] + btn_before["h"] / 2, "button": "left", "clickCount": 1})
                for _ in range(35):
                    r_settled = await call("Runtime.evaluate", {
                        "expression": "(() => ({ open: window.IMP_FEEDBACK.isOpen(), cap: document.querySelector('[data-fb-capture=\"1\"]')?.textContent || '', hasCanvas: Boolean(document.querySelector('[data-fb-canvas=\"1\"]')) }))()",
                        "returnByValue": True,
                    })
                    if r_settled["result"]["value"]["open"] and r_settled["result"]["value"]["cap"] == "Retake Viewport":
                        break
                    await asyncio.sleep(0.15)
                assert r_settled["result"]["value"]["open"] and r_settled["result"]["value"]["hasCanvas"] is False, r_settled
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').click()"})
                for _ in range(35):
                    r_canv = await call("Runtime.evaluate", {
                        "expression": "(() => { const c = document.querySelector('[data-fb-canvas=\"1\"]'); const s = document.querySelector('.w-fb-sheet'); const sr = s ? s.getBoundingClientRect() : null; const cr = c ? c.getBoundingClientRect() : null; return { open: window.IMP_FEEDBACK.isOpen(), w: c ? c.width : 0, h: c ? c.height : 0, natW: c ? Number(c.dataset.fbNaturalW || 0) : 0, natH: c ? Number(c.dataset.fbNaturalH || 0) : 0, sheetW: sr ? sr.width : 0, cssH: cr ? cr.height : 0 }; })()",
                        "returnByValue": True,
                    })
                    if r_canv["result"]["value"]["open"] and r_canv["result"]["value"]["w"] > 100:
                        break
                    await asyncio.sleep(0.15)
                cv = r_canv["result"]["value"]
                assert cv["open"] and cv["w"] > 100, cv
                # Desktop modal & screenshot stage should be generously sized + crisp resolution (>2000px captured PNG, >1500px backing canvas).
                assert cv["sheetW"] >= 960, f"Desktop modal too narrow: {cv}"
                assert cv["cssH"] >= 360, f"Desktop screenshot stage too short: {cv}"
                assert cv["natW"] >= 2000, f"Captured screenshot resolution too low: {cv}"
                assert cv["w"] >= 1300, f"Screenshot canvas backing resolution too low: {cv}"

                # Single-line SVG-icon toolbar without Pan or Zoom controls.
                tb_check = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const tb = document.querySelector('.w-fb-toolbar');
                      const btns = Array.from(tb.querySelectorAll('button'));
                      const tops = btns.map(b => b.getBoundingClientRect().top);
                      return {
                        noPan: !document.querySelector('[data-fb-tool="hand"]'),
                        noZoom: !document.querySelector('[data-fb-zoom-in]') && !document.querySelector('[data-fb-zoom-out]') && !document.querySelector('[data-fb-zoom-label]'),
                        cursor: document.querySelector('[data-fb-canvas="1"]').style.cursor,
                        rowSpread: Math.max(...tops) - Math.min(...tops),
                        scrollW: tb.scrollWidth,
                        clientW: tb.clientWidth,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert tb_check["noPan"] and tb_check["noZoom"], tb_check
                assert tb_check["cursor"] == "crosshair", tb_check
                assert tb_check["rowSpread"] <= 4 and tb_check["scrollW"] <= tb_check["clientW"] + 1, tb_check

                # Cycle color icon and draw an Arrow mark + Box + Redact mark on canvas, verify mark count, undo one, submit.
                color_before = (await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-fb-action=\"color\"]')?.getAttribute('data-fb-color')",
                    "returnByValue": True,
                }))["result"]["value"]
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-action=\"color\"]').click()", "returnByValue": True})
                color_after = (await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-fb-action=\"color\"]')?.getAttribute('data-fb-color')",
                    "returnByValue": True,
                }))["result"]["value"]
                assert color_before != color_after, (color_before, color_after)

                box_rect = (await call("Runtime.evaluate", {
                    "expression": "(() => { const r = document.querySelector('[data-fb-canvas=\"1\"]').getBoundingClientRect(); return { left: r.left, top: r.top, width: r.width, height: r.height }; })()",
                    "returnByValue": True,
                }))["result"]["value"]
                sx = box_rect["left"] + 40
                sy = box_rect["top"] + 40
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-tool=\"arrow\"]').click()", "returnByValue": True})
                await asyncio.sleep(0.05)
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": sx, "y": sy, "button": "left", "clickCount": 1})
                await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": sx + 80, "y": sy + 50, "button": "left"})
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": sx + 80, "y": sy + 50, "button": "left", "clickCount": 1})
                await asyncio.sleep(0.1)
                r_marks_after_box = await call("Runtime.evaluate", {
                    "expression": "({ txt: document.querySelector('[data-fb-shot-toggle=\"1\"]')?.textContent || '', elAt: document.elementFromPoint(" + str(sx) + "," + str(sy) + ")?.tagName, activeTag: document.activeElement?.tagName, box_rect: document.querySelector('[data-fb-canvas=\"1\"]').getBoundingClientRect().toJSON() })",
                    "returnByValue": True,
                })
                assert "1 mark)" in r_marks_after_box["result"]["value"]["txt"], (box_rect, r_marks_after_box)
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-tool=\"redact\"]').click()", "returnByValue": True})
                await asyncio.sleep(0.05)
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": sx + 20, "y": sy + 20, "button": "left", "clickCount": 1})
                await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": sx + 70, "y": sy + 60, "button": "left"})
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": sx + 70, "y": sy + 60, "button": "left", "clickCount": 1})
                await asyncio.sleep(0.1)
                r_marks = await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]')?.textContent || ''",
                    "returnByValue": True,
                })
                assert "2 marks" in r_marks["result"]["value"], (box_rect, r_marks_after_box, r_marks)
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-undo=\"1\"]').click()", "returnByValue": True})
                await asyncio.sleep(0.1)
                r_marks1 = await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]')?.textContent || ''",
                    "returnByValue": True,
                })
                assert "1 mark)" in r_marks1["result"]["value"], r_marks1

                await call("Runtime.evaluate", {
                    "expression": "(() => { const t = document.querySelector('[data-fb-title=\"1\"]'); const b = document.querySelector('[data-fb-body=\"1\"]'); t.value = 'CDP Feedback'; t.dispatchEvent(new Event('input', {bubbles:true})); b.value = 'Markup tested'; b.dispatchEvent(new Event('input', {bubbles:true})); document.querySelector('[data-fb-submit=\"1\"]').click(); })()",
                    "returnByValue": True,
                })
                for _ in range(50):
                    r_done = await call("Runtime.evaluate", {
                        "expression": "({ open: window.IMP_FEEDBACK.isOpen(), sent: [...document.querySelectorAll('#floatingLayer [data-widget-kind=\"toast\"] imp-toast')].some(el => el.dataset.fbToast === 'ok') })",
                        "returnByValue": True,
                    })
                    if r_done["result"]["value"]["open"] is False and r_done["result"]["value"]["sent"] is True:
                        break
                    await asyncio.sleep(0.15)
                assert r_done["result"]["value"]["open"] is False and r_done["result"]["value"]["sent"] is True, f"Feedback modal did not finish submit: {r_done}"

                # Also verify W['feedback'] works docked in a split pane via TMUX_SPLIT_KINDS.
                r_split = await call("Runtime.evaluate", {
                    "expression": "(() => (window.TMUX_SPLIT_KINDS || []).some(k => k.kind === 'feedback'))()",
                    "returnByValue": True,
                })
                assert r_split["result"]["value"] is True, "feedback missing from TMUX_SPLIT_KINDS"
                await call("Runtime.evaluate", {
                    "expression": "window.IMP.runCmd({ cmd: 'split-window', dir: 'horizontal', pane_kind: 'feedback', title: 'Feedback' })",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r_pane = await call("Runtime.evaluate", {
                        "expression": "document.querySelectorAll('#stage [data-pane-kind=\"feedback\"] [data-feedback-pane=\"1\"]').length",
                        "returnByValue": True,
                    })
                    if r_pane["result"]["value"] == 1:
                        break
                    await asyncio.sleep(0.15)
                assert r_pane["result"]["value"] == 1, "W['feedback'] did not mount inside a split pane"

                # Clear browser-local override and reload: config.toml developer_mode=true alone must hydrate devMode with zero floating FAB.
                await call("Runtime.evaluate", {"expression": "(() => { window.__preReload = true; localStorage.removeItem('impromptu.devMode'); })()", "returnByValue": True})
                await call("Page.reload")
                for _ in range(60):
                    r_boot = await call("Runtime.evaluate", {
                        "expression": "(() => { const fabCount = document.querySelectorAll('[data-fb-fab=\"1\"], .imp-fb-fab.is-floating').length; const hdrBtn = document.querySelector('header [data-feedback-btn=\"1\"]'); const rect = hdrBtn?.getBoundingClientRect(); return { reloaded: !window.__preReload, ready: Boolean(hdrBtn && window.IMP_FEEDBACK && window.IMP_SHORTCUTS && rect && rect.width > 20), fabCount, hdrBtnCount: document.querySelectorAll('header [data-feedback-btn=\"1\"]').length, devMode: window.IMP_FEEDBACK?.isDevMode?.() }; })()",
                        "returnByValue": True,
                    })
                    if r_boot["result"]["value"]["reloaded"] and r_boot["result"]["value"]["ready"] and r_boot["result"]["value"]["devMode"] is True:
                        break
                    await asyncio.sleep(0.15)
                assert r_boot["result"]["value"]["reloaded"] and r_boot["result"]["value"]["ready"] and r_boot["result"]["value"]["fabCount"] == 0 and r_boot["result"]["value"]["hdrBtnCount"] == 1 and r_boot["result"]["value"]["devMode"] is True, r_boot

                # With developer_mode=true and focus inside an input (e.g. Command Palette via Mod+;), Mod+Shift+f opens feedback modal with collapsed screenshot & title focus; Escape closes it.
                await send_key(";", "Semicolon", modifiers=2, vk=186)
                await asyncio.sleep(0.15)
                await send_key("F", "KeyF", modifiers=10, vk=70)
                for _ in range(35):
                    r_sc = await call("Runtime.evaluate", {
                        "expression": "(() => { const m = document.querySelector('[data-fb-modal=\"1\"]'); const cap = document.querySelector('[data-fb-modal=\"1\"] [data-fb-capture=\"1\"]')?.textContent || ''; return { open: Boolean(m && !m.hasAttribute('hidden')), titleFocused: document.activeElement === document.querySelector('[data-fb-modal=\"1\"] [data-fb-title=\"1\"]'), active: document.activeElement ? document.activeElement.outerHTML.slice(0, 120) : null, cap, hasCanvas: Boolean(document.querySelector('[data-fb-modal=\"1\"] [data-fb-canvas=\"1\"]')), toast: document.querySelector('#floatingLayer [data-widget-kind=\"toast\"]')?.textContent || '' }; })()",
                        "returnByValue": True,
                    })
                    if r_sc["result"]["value"]["open"] and r_sc["result"]["value"]["titleFocused"] and r_sc["result"]["value"]["cap"] == "Retake Viewport":
                        break
                    await asyncio.sleep(0.15)
                assert r_sc["result"]["value"]["open"] and r_sc["result"]["value"]["titleFocused"] and r_sc["result"]["value"]["hasCanvas"] is False, r_sc
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-modal=\"1\"] [data-fb-shot-toggle=\"1\"]').click()"})
                for _ in range(25):
                    r_sc_c = await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-fb-modal=\"1\"] [data-fb-canvas=\"1\"]')?.width || 0",
                        "returnByValue": True,
                    })
                    if r_sc_c["result"]["value"] > 100:
                        break
                    await asyncio.sleep(0.1)
                assert r_sc_c["result"]["value"] > 100, r_sc_c

                await send_key("Escape", "Escape", modifiers=0, vk=27)
                for _ in range(20):
                    r_esc = await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.isOpen()", "returnByValue": True})
                    if r_esc["result"]["value"] is False:
                        break
                    await asyncio.sleep(0.1)
                assert r_esc["result"]["value"] is False, "Escape did not close Feedback modal"

                # Pressing Mod+Shift+f toggles Feedback modal open and closed.
                await send_key("F", "KeyF", modifiers=10, vk=70)
                for _ in range(20):
                    r_tog1 = await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.isOpen()", "returnByValue": True})
                    if r_tog1["result"]["value"] is True:
                        break
                    await asyncio.sleep(0.1)
                assert r_tog1["result"]["value"] is True, "Mod+Shift+f did not reopen Feedback modal"
                await send_key("F", "KeyF", modifiers=10, vk=70)
                for _ in range(20):
                    r_tog2 = await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.isOpen()", "returnByValue": True})
                    if r_tog2["result"]["value"] is False:
                        break
                    await asyncio.sleep(0.1)
                assert r_tog2["result"]["value"] is False, "Mod+Shift+f did not toggle Feedback modal closed"
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP feedback test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let mut captured_opt: Option<Value> = None;
        for _ in 0..100 {
            if let Ok(s) = std::fs::read_to_string(&out_p) {
                if let Ok(v) = serde_json::from_str::<Value>(&s) {
                    captured_opt = Some(v);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let captured = captured_opt.expect("timed out waiting for valid captured JSON from async hook");
        assert_eq!(captured["title"], json!("CDP Feedback"));
        assert_eq!(captured["body"], json!("Markup tested"));
        assert!(captured["attachment_sizes"][0].as_u64().unwrap_or(0) > 1000);
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_fab_hover_red_crawling_and_reduced_motion_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(&cfg_p, "[ui]\ndeveloper_mode = true\n").unwrap();

    let u = Ui::start_cfg("feedback_fab_cdp.db", move |c| c.with_config_path(&cfg_p)).await;

    let mod_js = u.http("GET", "/components/feedback_fab.js", &[], None).await;
    assert_eq!(mod_js.status, 200);
    assert!(mod_js.body().contains("ImpFeedbackFab"));
    assert!(mod_js.body().contains("createBugIconSvg"));
    assert!(mod_js.body().contains("feedback-fab"));

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,860", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg["result"]
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Input.setIgnoreInputEvents", {"ignore": False})

                # Wait for both <imp-feedback-fab> component API and .w-fb-fab to be ready.
                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => {
                          const hdrBtn = document.querySelector('header [data-feedback-btn="1"]');
                          const comp = window.IMP_COMPONENTS;
                          const rect = hdrBtn?.getBoundingClientRect();
                          return {
                            ready: Boolean(
                              hdrBtn && rect && rect.width > 20
                              && document.querySelectorAll('[data-fb-fab="1"], .imp-fb-fab.is-floating').length === 0
                              && comp?.ImpFeedbackFab && comp?.createFeedbackFab && comp?.createBugIconSvg
                              && customElements.get('imp-feedback-fab')
                              && document.getElementById('imp-feedback-fab-css')
                              && typeof window.TMUX_WIDGETS?.['feedback-fab'] === 'function'
                            )
                          };
                        })()""",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]["ready"]:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"]["ready"], r

                def parse_rgb(s):
                    import math
                    inner = s.split("(", 1)[1].split(")", 1)[0]
                    if s.startswith(("oklab(", "oklch(")):
                        parts = [float(x.strip().rstrip("%")) for x in inner.split("/")[0].split()[:3]]
                        L = parts[0] / 100.0 if "%" in inner.split()[0] else parts[0]
                        a, b = (parts[1] * math.cos(math.radians(parts[2])), parts[1] * math.sin(math.radians(parts[2]))) if s.startswith("oklch(") else (parts[1], parts[2])
                        l_, m_, s_ = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3, (L - 0.1055613458 * a - 0.0638541728 * b) ** 3, (L - 0.0894841775 * a - 1.2914855480 * b) ** 3
                        f = lambda c: int(round(255 * (1.055 * (max(0.0, min(1.0, c)) ** (1 / 2.4)) - 0.055 if c > 0.0031308 else 12.92 * max(0.0, min(1.0, c)))))
                        return [f(+4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_), f(-1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_), f(-0.0041960863 * l_ - 0.7034186147 * m_ + 1.7076147010 * s_)]
                    return [int(float(x.strip())) for x in inner.split(",")[:3]]

                # 1. Verify top-right Feedback button turns red on hover while zero floating FAB exists in live shell.
                hdr_pos = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const b = document.querySelector('header [data-feedback-btn="1"]');
                      const r = b.getBoundingClientRect();
                      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": hdr_pos["x"], "y": hdr_pos["y"]})
                await asyncio.sleep(0.15)
                hdr_hover = (await call("Runtime.evaluate", {
                    "expression": "getComputedStyle(document.querySelector('header [data-feedback-btn=\"1\"]')).color",
                    "returnByValue": True,
                }))["result"]["value"]
                rh, gh, bh = parse_rgb(hdr_hover)
                assert rh > 180 and rh > gh * 1.5 and rh > bh * 1.5, hdr_hover

                # 2. Mount standalone W['feedback-fab'] (<imp-feedback-fab>) and verify classes + hover red + animation.
                imp_pos = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const host = document.createElement('div');
                      host.id = 'test-feedback-fab-host';
                      host.style.cssText = 'position:fixed;left:40px;top:40px;z-index:9999;';
                      document.body.appendChild(host);
                      window.TMUX_WIDGETS['feedback-fab'](host, { id: 'p-fab', kind: 'feedback-fab', title: 'FAB', spec: { floating: false } }, {});
                      const el = host.querySelector('imp-feedback-fab');
                      const btn = el.querySelector('.imp-fb-fab');
                      const svg = btn.querySelector('svg');
                      const rect = btn.getBoundingClientRect();
                      return {
                        viewBox: svg.getAttribute('viewBox'),
                        hasAnt: svg.querySelectorAll('.imp-bug-ant').length,
                        hasBody: svg.querySelectorAll('.imp-bug-body').length,
                        hasLegs: ['l1','l2','l3','r1','r2','r3'].every(k => Boolean(svg.querySelector('.imp-bug-leg-' + k))),
                        x: rect.left + rect.width / 2,
                        y: rect.top + rect.height / 2,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert imp_pos["viewBox"] == "0 0 24 24" and imp_pos["hasAnt"] == 2 and imp_pos["hasBody"] == 3 and imp_pos["hasLegs"], imp_pos

                await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": imp_pos["x"], "y": imp_pos["y"]})
                await asyncio.sleep(0.25)

                imp_hover = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const btn = document.querySelector('#test-feedback-fab-host .imp-fb-fab');
                      const cs = getComputedStyle(btn);
                      const l1 = getComputedStyle(btn.querySelector('.imp-bug-leg-l1'));
                      const l2 = getComputedStyle(btn.querySelector('.imp-bug-leg-l2'));
                      const r1 = getComputedStyle(btn.querySelector('.imp-bug-leg-r1'));
                      const r2 = getComputedStyle(btn.querySelector('.imp-bug-leg-r2'));
                      const body = getComputedStyle(btn.querySelector('.imp-bug-body'));
                      const ant = getComputedStyle(btn.querySelector('.imp-bug-ant-l'));
                      return {
                        color: cs.color,
                        border: cs.borderTopColor,
                        l1: l1.animationName, l1Delay: l1.animationDelay,
                        l2: l2.animationName, l2Delay: l2.animationDelay,
                        r1: r1.animationName, r1Delay: r1.animationDelay,
                        r2: r2.animationName, r2Delay: r2.animationDelay,
                        body: body.animationName,
                        ant: ant.animationName,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                r_c2, g_c2, b_c2 = parse_rgb(imp_hover["color"])
                assert r_c2 > 180 and r_c2 > g_c2 * 2 and r_c2 > b_c2 * 2, imp_hover
                assert imp_hover["l1"] == "imp-bug-leg-l" and imp_hover["l2"] == "imp-bug-leg-l", imp_hover
                assert imp_hover["r1"] == "imp-bug-leg-r" and imp_hover["r2"] == "imp-bug-leg-r", imp_hover
                assert imp_hover["body"] == "imp-bug-body-rock" and imp_hover["ant"] == "imp-bug-ant-l", imp_hover

                # 3. Verify prefers-reduced-motion: reduce disables motion while preserving red hover color.
                await call("Emulation.setEmulatedMedia", {
                    "features": [{"name": "prefers-reduced-motion", "value": "reduce"}]
                })
                await asyncio.sleep(0.15)
                imp_reduced = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const btn = document.querySelector('#test-feedback-fab-host .imp-fb-fab');
                      const cs = getComputedStyle(btn);
                      return {
                        color: cs.color,
                        border: cs.borderTopColor,
                        l1: getComputedStyle(btn.querySelector('.imp-bug-leg-l1')).animationName,
                        r1: getComputedStyle(btn.querySelector('.imp-bug-leg-r1')).animationName,
                        body: getComputedStyle(btn.querySelector('.imp-bug-body')).animationName,
                        ant: getComputedStyle(btn.querySelector('.imp-bug-ant-l')).animationName,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                r_cr, g_cr, b_cr = parse_rgb(imp_reduced["color"])
                assert r_cr > 180 and r_cr > g_cr * 2 and r_cr > b_cr * 2, imp_reduced
                assert imp_reduced["l1"] == "none" and imp_reduced["r1"] == "none" and imp_reduced["body"] == "none" and imp_reduced["ant"] == "none", imp_reduced
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP feedback-fab hover test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_toast_green_ok_and_red_err_colors_across_themes_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fb.sh");
    std::fs::write(
        &script,
        "#!/usr/bin/env bash\nPAYLOAD=$(cat)\nif grep -q 'FAIL' <<<\"$PAYLOAD\"; then echo 'boom' >&2; exit 1; fi\necho ok\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        format!("[ui]\ndeveloper_mode = true\n[ui.feedback]\nscript = {:?}\n", script),
    )
    .unwrap();

    let u = Ui::start_cfg("feedback_toast_themes.db", move |c| c.with_config_path(&cfg_p)).await;
    let py = r#"
import asyncio, base64, json, math, os, subprocess, sys, tempfile, urllib.request, websockets
url = sys.argv[1]
def parse_rgb(s):
    inner = s.split("(", 1)[1].split(")", 1)[0]
    if s.startswith(("oklab(", "oklch(")):
        parts = [float(x.strip().rstrip("%")) for x in inner.split("/")[0].split()[:3]]
        L = parts[0] / 100.0 if "%" in inner.split()[0] else parts[0]
        a, b = (parts[1] * math.cos(math.radians(parts[2])), parts[1] * math.sin(math.radians(parts[2]))) if s.startswith("oklch(") else (parts[1], parts[2])
        l_, m_, s_ = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3, (L - 0.1055613458 * a - 0.0638541728 * b) ** 3, (L - 0.0894841775 * a - 1.2914855480 * b) ** 3
        f = lambda c: int(round(255 * (1.055 * (max(0.0, min(1.0, c)) ** (1 / 2.4)) - 0.055 if c > 0.0031308 else 12.92 * max(0.0, min(1.0, c)))))
        return [f(+4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_), f(-1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_), f(-0.0041960863 * l_ - 0.7034186147 * m_ + 1.7076147010 * s_)]
    return [int(float(x.strip())) for x in inner.split(",")[:3]]

with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,860", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]; break
        assert ws_url
        page_ws = next(t["webSocketDebuggerUrl"] for t in json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read()) if t.get("type") == "page")
        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                seq = 0
                async def call(m, params=None):
                    nonlocal seq; seq += 1; cid = seq
                    await ws.send(json.dumps({"id": cid, "method": m, "params": params or {}}))
                    while True:
                        d = json.loads(await ws.recv())
                        if d.get("id") == cid: return d["result"]
                await call("Runtime.enable"); await call("Page.enable")
                for _ in range(40):
                    if (await call("Runtime.evaluate", {"expression": "Boolean(window.IMP_FEEDBACK && document.querySelector('header [data-feedback-btn=\"1\"]') && typeof window.TMUX_TOAST === 'function' && document.querySelector('#floatingLayer [data-widget-kind=\"toast\"]'))", "returnByValue": True}))["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {"expression": """(() => {
                  const origApi = window.IMP.api.bind(window.IMP);
                  window.__forceFbErr = false;
                  window.IMP.api = async (path, opts) => {
                    if (window.__forceFbErr && String(path).startsWith('/api/feedback')) {
                      return { ok: false, status: 502, data: { error: 'boom' } };
                    }
                    return origApi(path, opts);
                  };
                })()"""})
                for theme in ("light", "dark"):
                    await call("Runtime.evaluate", {"expression": f"document.documentElement.dataset.theme = '{theme}'"})
                    for title, expect_fb in (("OK toast check", "ok"), ("FAIL toast check", "err")):
                        await call("Runtime.evaluate", {"expression": f"window.__forceFbErr = {'true' if expect_fb == 'err' else 'false'};"})
                        await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"toast\"] imp-toast').forEach((n)=>n.click())"})
                        await call("Runtime.evaluate", {"expression": "document.querySelector('header [data-feedback-btn=\"1\"]').click()"})
                        await asyncio.sleep(0.12)
                        await call("Runtime.evaluate", {"expression": f"(() => {{ const i = document.querySelector('[data-fb-title=\"1\"]'); i.value = {json.dumps(title)}; i.dispatchEvent(new Event('input', {{ bubbles: true }})); document.querySelector('[data-fb-submit=\"1\"]').click(); }})()"})
                        found = None
                        for _ in range(40):
                            dom = (await call("Runtime.evaluate", {"expression": "[...document.querySelectorAll('#floatingLayer [data-widget-kind=\"toast\"] imp-toast')].map((el)=>{ const cs=getComputedStyle(el); return {fb:el.dataset.fbToast||'', bg:cs.backgroundColor, border:cs.borderTopColor, color:cs.color}; })", "returnByValue": True}))["result"]["value"]
                            if len(dom) == 1 and dom[0]["fb"] == expect_fb:
                                found = dom[0]; break
                            await asyncio.sleep(0.1)
                        assert found is not None, (theme, expect_fb, dom)
                        bg, bd, fg = parse_rgb(found["bg"]), parse_rgb(found["border"]), parse_rgb(found["color"])
                        if expect_fb == "ok":
                            assert bg[1] > bg[0] and bg[1] > bg[2] and bd[1] > bd[0] and fg[1] > fg[0], (theme, found, bg, bd, fg)
                        else:
                            assert bg[0] > bg[1] and bg[0] > bg[2] and bd[0] > bd[1] and fg[0] > fg[1], (theme, found, bg, bd, fg)
                        if theme == "light" and os.environ.get("IMP_SAVE_TOAST_SHOTS") == "1":
                            shot = await call("Page.captureScreenshot", {"format": "png"})
                            open(f"/tmp/fb_toast_{expect_fb}.png", "wb").write(base64.b64decode(shot["data"]))
        asyncio.run(run())
    finally:
        p.terminate(); p.wait(timeout=5)
"#;
    if let Some(out) = run_cdp_python_script(py, &[&format!("http://{}/", u.addr)]).await {
        assert!(
            out.status.success(),
            "stdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    u.end().await;
}

#[tokio::test]
async fn feedback_fab_floating_drag_release_zero_jump_cdp() {
    if !require_chrome_or_skip("feedback_test") {
        return;
    }
    let u = Ui::start_cfg("feedback_fab_zero_jump.db", |c| c).await;
    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=443,862", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]; break
        assert ws_url
        page_ws = next(t["webSocketDebuggerUrl"] for t in json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read()) if t.get("type") == "page")
        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                seq = 0
                async def call(m, params=None):
                    nonlocal seq; seq += 1; cid = seq
                    await ws.send(json.dumps({"id": cid, "method": m, "params": params or {}}))
                    while True:
                        d = json.loads(await ws.recv())
                        if d.get("id") == cid: return d["result"]
                await call("Runtime.enable"); await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 862, "deviceScaleFactor": 2, "mobile": True})
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                for _ in range(40):
                    if (await call("Runtime.evaluate", {"expression": "Boolean(window.IMP_COMPONENTS?.createFeedbackFab)", "returnByValue": True}))["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
                res = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const key = 'impromptu.testFloatingFabPos';
                        localStorage.removeItem(key);
                        const fab = window.IMP_COMPONENTS.createFeedbackFab({
                            floating: true,
                            draggable: true,
                            storageKey: key,
                        });
                        document.body.appendChild(fab);
                        const btn = fab.button;
                        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                        const snapRect = (el) => {
                            const r = el.getBoundingClientRect();
                            return { left: r.left, top: r.top, width: r.width, height: r.height };
                        };
                        const r0 = snapRect(btn);
                        const sx = r0.left + r0.width / 2;
                        const sy = r0.top + r0.height / 2;
                        const dx = -120;
                        const dy = -260;
                        btn.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 9, pointerType: 'touch', button: 0, clientX: sx, clientY: sy, bubbles: true }));
                        btn.dispatchEvent(new PointerEvent('pointermove', { pointerId: 9, pointerType: 'touch', button: 0, clientX: sx + dx, clientY: sy + dy, bubbles: true }));
                        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                        const rDrag = snapRect(btn);
                        btn.dispatchEvent(new PointerEvent('pointerup', { pointerId: 9, pointerType: 'touch', button: 0, clientX: sx + dx, clientY: sy + dy, bubbles: true }));
                        const rDrop0 = snapRect(btn);
                        await new Promise(r => setTimeout(r, 40));
                        const rDrop40 = snapRect(btn);
                        await new Promise(r => setTimeout(r, 120));
                        const rDrop160 = snapRect(btn);
                        const saved = localStorage.getItem(key);
                        fab.remove();
                        return { r0, rDrag, rDrop0, rDrop40, rDrop160, saved };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                for k in ("rDrop0", "rDrop40", "rDrop160"):
                    assert abs(res[k]["left"] - res["rDrag"]["left"]) <= 1.0 and abs(res[k]["top"] - res["rDrag"]["top"]) <= 1.0, (k, res)
                    assert abs(res[k]["left"] - res["rDrop0"]["left"]) <= 1.0 and abs(res[k]["top"] - res["rDrop0"]["top"]) <= 1.0, (k, res)
                assert res["saved"] is not None, res
        asyncio.run(run())
    finally:
        p.terminate(); p.wait(timeout=5)
"#;
    if let Some(out) = run_cdp_python_script(py, &[&format!("http://{}/", u.addr)]).await {
        assert!(
            out.status.success(),
            "stdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    u.end().await;
}

#[tokio::test]
async fn topbar_feedback_button_and_zero_floating_pill_cdp() {
    if !require_chrome_or_skip("feedback_test") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    let script_p = dir.path().join("send.sh");
    std::fs::write(&script_p, "#!/bin/sh\ncat >/dev/null\nprintf '{\"ok\":true}'\n").unwrap();
    let mut perms = std::fs::metadata(&script_p).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_p, perms).unwrap();
    std::fs::write(
        &cfg_p,
        format!(
            "[ui]\ndeveloper_mode = true\n[ui.feedback]\nscript = {:?}\n",
            script_p.to_string_lossy()
        ),
    )
    .unwrap();

    let u = Ui::start_cfg("topbar_feedback_cdp.db", move |c| c.with_config_path(&cfg_p)).await;
    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        page_ws = next(
            t["webSocketDebuggerUrl"]
            for t in json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
            if t.get("type") == "page"
        )

        async def run():
            async with websockets.connect(page_ws, max_size=16_000_000) as ws:
                seq = 0
                errs = []
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cid = seq
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        elif msg.get("method") == "Runtime.consoleAPICalled" and msg.get("params", {}).get("type") == "error":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP && window.IMP_FEEDBACK && document.querySelector('#stage .pane') && document.querySelector('header [data-feedback-btn=\"1\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"], "Topbar Feedback button did not mount"

                async def check_vp(w, h, theme, win_target=None):
                    if win_target:
                        await call("Runtime.evaluate", {
                            "expression": f"window.IMP.runCmd({{ cmd: 'select-window', target: {json.dumps(win_target)} }})",
                            "awaitPromise": True,
                        })
                        await asyncio.sleep(0.2)
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": w, "height": h, "deviceScaleFactor": 1 if w > 768 else 2, "mobile": w <= 768,
                    })
                    await call("Runtime.evaluate", {
                        "expression": f"document.documentElement.dataset.theme = {json.dumps(theme)}; window.dispatchEvent(new Event('resize'));",
                    })
                    await asyncio.sleep(0.2)
                    snap = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                          const hdr = document.querySelector('header');
                          const hr = hdr?.getBoundingClientRect();
                          const btn = document.querySelector('header [data-feedback-btn="1"]');
                          const br = btn?.getBoundingClientRect();
                          const slot = btn?.closest('.w-rollup-slot');
                          const sr = slot?.getBoundingClientRect();
                          const actions = Array.from(document.querySelectorAll('header .w-header-actions > .w-rollup-slot'))
                            .filter(el => getComputedStyle(el).display !== 'none' && el.getBoundingClientRect().width > 0);
                          const actionKinds = actions.map(el => el.dataset.widgetKind || '');
                          const auxEl = document.getElementById('auxToggleBtn');
                          const auxRect = auxEl ? auxEl.getBoundingClientRect() : null;
                          const lastSlot = actions[actions.length - 1] || null;
                          const fabs = document.querySelectorAll('[data-fb-fab="1"], .w-fb-fab, .imp-fb-fab.is-floating').length;
                          const clearance = getComputedStyle(document.documentElement).getPropertyValue('--imp-fab-clearance').trim();
                          return {
                            vw: window.innerWidth,
                            vh: window.innerHeight,
                            docOverflow: document.documentElement.scrollWidth - window.innerWidth,
                            fabs,
                            clearance,
                            hasBtn: Boolean(btn),
                            btnDisp: btn ? getComputedStyle(btn).display : '',
                            slotDisp: slot ? getComputedStyle(slot).display : '',
                            isRightmost: Boolean(slot && lastSlot === slot),
                            actionKinds,
                            auxRect: auxRect ? { l: auxRect.left, r: auxRect.right, t: auxRect.top, b: auxRect.bottom, h: auxRect.height } : null,
                            title: btn?.title || '',
                            aria: btn?.getAttribute('aria-label') || '',
                            text: btn?.textContent?.trim() || '',
                            rect: br ? { l: br.left, t: br.top, r: br.right, b: br.bottom, w: br.width, h: br.height } : null,
                            hdrRect: hr ? { t: hr.top, b: hr.bottom, r: hr.right, h: hr.height } : null,
                            slotRight: sr ? sr.right : 0,
                          };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    assert snap["fabs"] == 0, f"Floating pill still present at {w}x{h} ({theme}): {snap}"
                    assert snap["clearance"] in ("", "0px"), f"Unexpected FAB clearance: {snap}"
                    assert snap["hasBtn"] and snap["btnDisp"] != "none" and snap["slotDisp"] != "none", snap
                    assert snap["isRightmost"], f"Feedback button not rightmost in top-right header: {snap}"
                    kinds = snap["actionKinds"]
                    if w > 640:
                        assert "inbox-toggle" in kinds and "aux-toggle" in kinds and "theme-toggle" in kinds and "mobile-feedback" in kinds, snap
                        assert kinds.index("inbox-toggle") < kinds.index("aux-toggle") < kinds.index("theme-toggle") < kinds.index("mobile-feedback"), f"Unexpected topbar action order: {kinds}"
                        assert snap["auxRect"] and snap["auxRect"]["r"] <= snap["rect"]["l"] + 0.5, f"Aux overlaps or sits right of Feedback: {snap}"
                    else:
                        assert "theme-toggle" in kinds and "mobile-feedback" in kinds, snap
                        assert kinds.index("theme-toggle") < kinds.index("mobile-feedback"), f"Unexpected mobile topbar action order: {kinds}"
                    assert "Feedback" in snap["title"] and "Feedback" in snap["aria"], snap
                    assert snap["docOverflow"] <= 0, f"Horizontal overflow at {w}x{h}: {snap}"
                    svg_rect = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                          const s = document.querySelector('header [data-feedback-btn="1"] svg');
                          const sr = s?.getBoundingClientRect();
                          return sr ? { w: sr.width, h: sr.height } : null;
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    assert svg_rect and svg_rect["w"] >= 14 and svg_rect["h"] >= 14, f"Bug icon SVG invisible: {svg_rect}"
                    r = snap["rect"]
                    hr = snap["hdrRect"]
                    assert r["w"] >= 28 and r["h"] >= 28, snap
                    assert r["t"] >= 0 and r["b"] <= hr["b"] + 1 and r["r"] <= w + 1 and r["r"] >= w - 64, snap
                    if w > 1100:
                        assert "Feedback" in snap["text"] and r["w"] >= 70, snap
                    else:
                        assert r["w"] >= 33 and r["h"] >= 44, snap

                await check_vp(1920, 2092, "light", "Models")
                await check_vp(1920, 2092, "dark", "Models")
                await check_vp(1440, 900, "light", "Impromptu")
                await check_vp(1440, 900, "dark", "Agents")
                await check_vp(443, 511, "light", "Models")
                await check_vp(443, 511, "dark", "Models")

                # Verify IMP_BAR.mountRollup preserves declared item order on middle insertions without recreating existing slots.
                rollup_order = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const host = document.createElement('div');
                      window.IMP_BAR.mountRollup(host, [
                        { id: 'a', kind: 'theme-toggle' },
                        { id: 'c', kind: 'mobile-feedback' },
                      ], {}, { preserveDom: true });
                      const firstC = host.children[1];
                      window.IMP_BAR.mountRollup(host, [
                        { id: 'a', kind: 'theme-toggle' },
                        { id: 'b', kind: 'aux-toggle' },
                        { id: 'c', kind: 'mobile-feedback' },
                      ], {}, { preserveDom: true });
                      return {
                        ids: Array.from(host.children).map(el => el.dataset.slotId),
                        preservedC: host.children[2] === firstC,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert rollup_order == {"ids": ["a", "b", "c"], "preservedC": True}, rollup_order

                # Clicking top-right Feedback button opens modal cleanly, even when developer_mode is toggled off.
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.setDevMode(false); document.querySelector('header [data-feedback-btn=\"1\"]').click();"})
                for _ in range(30):
                    open_ok = (await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP_FEEDBACK.isOpen() && document.querySelector('.w-fb-veil.is-open'))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if open_ok:
                        break
                    await asyncio.sleep(0.1)
                assert open_ok, "Top-right Feedback button did not open Feedback modal when developer_mode=false"
                # Triggering imp:state while developer_mode=false must NOT close the open modal.
                await call("Runtime.evaluate", {"expression": "document.dispatchEvent(new CustomEvent('imp:state', { detail: {} }));"})
                await asyncio.sleep(0.1)
                still_open = (await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.isOpen()", "returnByValue": True}))["result"]["value"]
                assert still_open is True, "SSE imp:state closed topbar Feedback modal when developer_mode=false"
                assert not errs, f"JS console/runtime exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    if let Some(out) = run_cdp_python_script(py, &[&format!("http://{}/", u.addr)]).await {
        assert!(
            out.status.success(),
            "Chrome CDP topbar feedback regression failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    u.end().await;
}

#[tokio::test]
async fn feedback_self_hosted_submit_and_in_ui_triage_cdp() {
    if !require_chrome_or_skip("feedback_test") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    // Zero [ui.feedback].script configured — self-hosted persistence + triage only.
    std::fs::write(&cfg_p, "[ui]\ndeveloper_mode = true\n").unwrap();

    let u = Ui::start_cfg("feedback_self_hosted_triage_cdp.db", move |c| c.with_config_path(&cfg_p)).await;

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,860", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not expose DevTools WS URL"
        page_ws = next(
            t["webSocketDebuggerUrl"]
            for t in json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
            if t.get("type") == "page"
        )

        async def run():
            async with websockets.connect(page_ws, max_size=16_000_000) as ws:
                seq = 0
                errs = []
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cid = seq
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        elif msg.get("method") == "Runtime.consoleAPICalled" and msg.get("params", {}).get("type") == "error":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(60):
                    ready = (await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP && window.IMP_FEEDBACK && document.querySelector('header [data-feedback-btn=\"1\"]'))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ready:
                        break
                    await asyncio.sleep(0.15)
                assert ready, "UI did not finish mounting"

                # Open feedback modal with zero [ui.feedback].script configured.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('header [data-feedback-btn=\"1\"]').click();",
                })
                for _ in range(30):
                    modal_info = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                          const veil = document.querySelector('.w-fb-veil.is-open');
                          if (!veil) return null;
                          const submit = veil.querySelector('[data-fb-submit="1"]');
                          const sw = veil.querySelector('.w-fb-mode-switch');
                          return {
                            submitText: submit?.textContent?.trim() || '',
                            hasUnconfiguredPill: veil.textContent?.includes('sender unconfigured') || false,
                            modeSwitchHidden: Boolean(sw && sw.hasAttribute('hidden') && getComputedStyle(sw).display === 'none'),
                          };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if modal_info:
                        break
                    await asyncio.sleep(0.1)
                assert modal_info and "Send Feedback" in modal_info["submitText"], modal_info
                assert not modal_info["hasUnconfiguredPill"], modal_info
                assert modal_info["modeSwitchHidden"], modal_info

                # Wait for autoCapture screenshot to attach before submitting.
                for _ in range(40):
                    shot_ready = (await call("Runtime.evaluate", {
                        "expression": "(document.querySelector('[data-fb-capture=\"1\"]')?.textContent || '').includes('Retake')",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if shot_ready:
                        break
                    await asyncio.sleep(0.1)
                assert shot_ready, "autoCapture screenshot did not attach"

                # Fill title + body and submit without [ui.feedback].script.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const title = document.querySelector('[data-fb-title="1"]');
                      const body = document.querySelector('[data-fb-body="1"]');
                      title.value = 'Self-hosted CDP report';
                      title.dispatchEvent(new Event('input', { bubbles: true }));
                      body.value = 'Captured without external script.';
                      body.dispatchEvent(new Event('input', { bubbles: true }));
                      document.querySelector('[data-fb-submit="1"]').click();
                    })()""",
                })

                # Wait for POST /api/feedback persistence to appear in GET /api/feedback.
                for _ in range(40):
                    saved = (await call("Runtime.evaluate", {
                        "expression": "fetch('/api/feedback').then(r => r.json())",
                        "awaitPromise": True,
                        "returnByValue": True,
                    }))["result"]["value"]
                    if saved.get("items"):
                        break
                    await asyncio.sleep(0.15)
                assert len(saved["items"]) == 1, saved
                item_id = saved["items"][0]["id"]
                assert saved["items"][0]["status"] == "triaged", saved["items"][0]
                assert saved["items"][0]["promoted_task_id"].startswith("task-fb-"), saved["items"][0]
                assert len(saved["items"][0]["attachments"]) >= 1, saved["items"][0]
                assert saved["items"][0]["attachments"][0]["url"].startswith("/api/blobs/"), saved["items"][0]

                # Open dedicated Feedback Triage popup via IMP_FEEDBACK.openTriage().
                await call("Runtime.evaluate", {
                    "expression": "window.IMP_FEEDBACK.openTriage();",
                })
                for _ in range(40):
                    triage_ready = (await call("Runtime.evaluate", {
                        "expression": f"""(() => {{
                          const popup = document.querySelector('imp-popup[data-popup-kind="feedback-triage"].is-open');
                          const composeVeil = document.querySelector('.w-fb-veil.is-open');
                          const item = popup?.querySelector('[data-fb-triage-item="{item_id}"]');
                          const detail = popup?.querySelector('[data-fb-triage-detail="{item_id}"]');
                          const img = detail?.querySelector('[data-fb-triage-shots="1"] img');
                          return Boolean(popup && !composeVeil && window.IMP_FEEDBACK.isOpen() && item && detail && img && img.complete && img.naturalWidth > 0);
                        }})()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if triage_ready:
                        break
                    await asyncio.sleep(0.15)
                assert triage_ready, "Triage popup did not render persisted item and screenshot blob"

                # Verify standalone feedback-triage widget is registered for split panes / command palette.
                has_triage_widget = (await call("Runtime.evaluate", {
                    "expression": "Boolean((window.TMUX_SPLIT_KINDS || []).some(k => k.kind === 'feedback-triage') && typeof window.TMUX_WIDGETS?.['feedback-triage'] === 'function')",
                    "returnByValue": True,
                }))["result"]["value"]
                assert has_triage_widget, "feedback-triage widget not registered"

                # Add a triage note and click Resolve.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const note = document.querySelector('[data-fb-triage-note="1"]');
                      note.value = 'Fixed via triage UI';
                      note.dispatchEvent(new Event('input', { bubbles: true }));
                      document.querySelector('[data-fb-triage-action="resolved"]').click();
                    })()""",
                })
                for _ in range(40):
                    after_res = (await call("Runtime.evaluate", {
                        "expression": "fetch('/api/feedback?status=resolved').then(r => r.json())",
                        "awaitPromise": True,
                        "returnByValue": True,
                    }))["result"]["value"]
                    if after_res.get("counts", {}).get("resolved") == 1:
                        break
                    await asyncio.sleep(0.15)
                assert after_res["counts"]["resolved"] == 1, after_res
                assert after_res["items"][0]["triage_note"] == "Fixed via triage UI"

                # Wait for triage UI to finish refreshing its action buttons, then Archive.
                for _ in range(40):
                    can_arch = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-fb-triage-action=\"archived\"]:not([disabled])') && !document.querySelector('[data-fb-triage-action=\"resolved\"]'))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if can_arch:
                        break
                    await asyncio.sleep(0.1)
                assert can_arch, "Triage UI did not refresh to resolved state before Archive"
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-fb-triage-action=\"archived\"]').click();",
                })
                for _ in range(40):
                    after_arch = (await call("Runtime.evaluate", {
                        "expression": "fetch('/api/feedback?status=archived').then(r => r.json())",
                        "awaitPromise": True,
                        "returnByValue": True,
                    }))["result"]["value"]
                    if after_arch.get("counts", {}).get("archived") == 1:
                        break
                    await asyncio.sleep(0.15)
                assert after_arch["counts"]["archived"] == 1, after_arch

                # Verify switching back to Compose and closing the modal disposes triage listeners
                # (no background /api/feedback polling on imp:state while hidden/closed).
                await call("Runtime.evaluate", {
                    "expression": """(async () => {
                      const origFetch = window.fetch;
                      let fbPolls = 0;
                      window.fetch = function(url, opts) {
                        if (typeof url === 'string' && url.startsWith('/api/feedback')) fbPolls += 1;
                        return origFetch.apply(this, arguments);
                      };
                      window.__fbPolls = () => fbPolls;
                      window.__resetFbPolls = () => { fbPolls = 0; };
                      const mod = await import('/widgets/feedback/feedback_triage.js');
                      window.__safeUrl = mod.safeFeedbackAttachmentUrl;
                    })()""",
                    "awaitPromise": True,
                })
                safe_checks = (await call("Runtime.evaluate", {
                    "expression": """({
                      xssJs: window.__safeUrl({ blob_id: 'abc', url: 'javascript:alert(1)' }),
                      extUrl: window.__safeUrl({ url: 'https://evil.example/shot.png' }),
                      validHex: window.__safeUrl({ blob_id: 'a'.repeat(64), url: 'javascript:alert(2)' }, 'sec'),
                      validDefault: window.__safeUrl({ blob_id: 'b'.repeat(64), url: '/api/blobs/' + 'b'.repeat(64) }, 'default'),
                    })""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert safe_checks["xssJs"] is None, safe_checks
                assert safe_checks["extUrl"] is None, safe_checks
                assert safe_checks["validHex"] == f"/api/blobs/{'a'*64}?store_id=sec", safe_checks
                assert safe_checks["validDefault"] == f"/api/blobs/{'b'*64}", safe_checks

                # Click "New Report" inside triage popup -> closes triage popup, opens Compose modal,
                # and disposes triage listeners (zero /api/feedback polling on imp:state).
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      window.__resetFbPolls();
                      document.querySelector('[data-fb-triage-compose="1"]').click();
                    })()""",
                })
                for _ in range(40):
                    switched_compose = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('.w-fb-veil.is-open') && !document.querySelector('imp-popup[data-popup-kind=\"feedback-triage\"].is-open'))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if switched_compose:
                        break
                    await asyncio.sleep(0.1)
                assert switched_compose, "New Report did not switch from triage popup to Compose modal"
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const st = window.IMP.state();
                      if (Array.isArray(st?.nodes)) {
                        st.nodes.push({ id: 'synthetic-fb-check', kind: 'feedback', version: 99 });
                      }
                      document.dispatchEvent(new CustomEvent('imp:state', { detail: st }));
                    })()""",
                })
                await asyncio.sleep(0.15)
                polls_compose = (await call("Runtime.evaluate", {
                    "expression": "window.__fbPolls()",
                    "returnByValue": True,
                }))["result"]["value"]
                assert polls_compose == 0, f"triage listener still active after New Report switch: {polls_compose}"

                # Open Triage popup again, then close via IMP_FEEDBACK.close() and verify listener is disposed.
                await call("Runtime.evaluate", {
                    "expression": "window.IMP_FEEDBACK.openTriage();",
                })
                for _ in range(40):
                    triage_reopened = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('imp-popup[data-popup-kind=\"feedback-triage\"].is-open [data-fb-triage=\"1\"]'))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if triage_reopened:
                        break
                    await asyncio.sleep(0.1)
                assert triage_reopened, "Triage popup did not reopen"
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      window.IMP_FEEDBACK.close();
                      window.__resetFbPolls();
                      const st = window.IMP.state();
                      if (Array.isArray(st?.nodes)) {
                        st.nodes.push({ id: 'synthetic-fb-check-2', kind: 'feedback', version: 100 });
                      }
                      document.dispatchEvent(new CustomEvent('imp:state', { detail: st }));
                    })()""",
                })
                await asyncio.sleep(0.15)
                polls_closed = (await call("Runtime.evaluate", {
                    "expression": "window.__fbPolls()",
                    "returnByValue": True,
                }))["result"]["value"]
                assert polls_closed == 0, f"triage listener still active after triage popup close: {polls_closed}"

                assert not errs, f"JS console/runtime exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    if let Some(out) = run_cdp_python_script(py, &[&format!("http://{}/", u.addr)]).await {
        assert!(
            out.status.success(),
            "Chrome CDP self-hosted feedback & triage test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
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

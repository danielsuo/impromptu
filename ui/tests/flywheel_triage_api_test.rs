//! Integration tests for Flywheel Human Triage HTTP API
//! (`GET /api/flywheel/triage`, `POST /api/flywheel/triage/{binding_id}`,
//! and `summary.pending_triage_count` on `GET /api/flywheel/dashboard`).

#[allow(
    dead_code,
    unused_imports,
    clippy::await_holding_lock,
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::redundant_closure,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::unnecessary_unwrap
)]
mod common;

use agent_test_common::http::raw_http;
use common::*;
use impromptu_flywheel::{
    cl_revision_fingerprint, commit_binding_cas, issue_revision_fingerprint, load_binding_node,
    pr_revision_fingerprint, FlywheelBinding, FlywheelTriage, SourceItem, SourceItemKind,
    TriageMode, TriageState,
};
use impromptu_store::{epoch_now_ms, Caller, Store};
use serde_json::{json, Value};
use std::net::SocketAddr;

struct SeedSpec<'a> {
    source_name: &'a str,
    source_item_id: &'a str,
    item_kind: SourceItemKind,
    author: &'a str,
    title: &'a str,
    body: &'a str,
    url: Option<&'a str>,
    head_sha: Option<&'a str>,
    snapshot_id: Option<&'a str>,
}

fn seed_binding(store: &Store, spec: SeedSpec<'_>) -> FlywheelBinding {
    let now_ms = epoch_now_ms();
    let revision_fingerprint = match spec.item_kind {
        SourceItemKind::PullRequest => {
            pr_revision_fingerprint(spec.head_sha, spec.title, spec.body)
        }
        SourceItemKind::ChangeList => {
            cl_revision_fingerprint(spec.source_item_id, spec.snapshot_id.unwrap_or("snap-1"))
        }
        _ => issue_revision_fingerprint(spec.title, spec.body),
    };
    let item = SourceItem {
        source_name: spec.source_name.to_string(),
        source_item_id: spec.source_item_id.to_string(),
        dedup_key: format!("{}:{}", spec.source_name, spec.source_item_id),
        item_kind: spec.item_kind,
        author: spec.author.to_string(),
        trusted_author: false,
        title: spec.title.to_string(),
        body: spec.body.to_string(),
        url: spec.url.map(str::to_string),
        labels: vec!["flywheel".to_string()],
        file_scopes: vec!["ui/src/api_flywheel_hot.rs".to_string()],
        revision_fingerprint,
        head_sha: spec.head_sha.map(str::to_string),
        snapshot_id: spec.snapshot_id.map(str::to_string),
        priority: 1,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        metadata: json!({}),
    };
    let triage_state = FlywheelTriage::evaluate_initial(&TriageMode::Manual, &item, now_ms);
    let binding = FlywheelBinding::from_source_item(&item, triage_state, Some("impromptu"), now_ms);
    commit_binding_cas(store, &Caller::new("flywheel"), &binding, None, None).unwrap();
    binding
}

async fn http_json_with_headers(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
    expect_status: u16,
) -> Value {
    let body_str = body.map(|b| serde_json::to_string(b).unwrap());
    let r = raw_http(addr, method, path, headers, body_str.as_deref()).await;
    assert_eq!(
        r.status, expect_status,
        "{method} {path} expected {expect_status}, got {}: {}",
        r.status, r.body()
    );
    serde_json::from_slice(&r.bytes).unwrap_or_else(|e| {
        panic!("{method} {path} invalid JSON ({e}): {}", r.body());
    })
}

#[tokio::test]
async fn triage_http_enforces_human_auth_csrf_https_urls_and_cas_dispatch() {
    let tmp_cfg = tempfile::tempdir().unwrap();
    let cfg_path = tmp_cfg.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.flywheel]
enabled = true

[[plugins.flywheel.executors]]
id = "impromptu"
label = "Impromptu"
kind = "impromptu"

[[plugins.flywheel.executors]]
id = "ExternalRunner"
label = "ExternalRunner"
kind = "external"

[[plugins.flywheel.sources]]
id = "github_issues"
label = "GitHub Issues"
kind = "github_issues"
repo = "org/repo"

[[plugins.flywheel.sources]]
id = "github_prs"
label = "GitHub PRs"
kind = "github_prs"
repo = "org/repo"

[[plugins.flywheel.sources]]
id = "patch_queue"
label = "Inbound Patches"
kind = "external"
"#,
    )
    .unwrap();

    let mut pr_binding = None;
    let mut issue_binding = None;
    let mut cl_binding = None;
    let mut media_binding = None;
    let mut chan_binding = None;

    let (u, _db, store) = Ui::start_seeded(
        "flywheel_triage_http.db",
        |s, _| {
            issue_binding = Some(seed_binding(
                s,
                SeedSpec {
                    source_name: "github_issues",
                    source_item_id: "101",
                    item_kind: SourceItemKind::Issue,
                    author: "ext_user",
                    title: "Fix dark mode contrast",
                    body: "Contrast ratio drops below 4.5:1",
                    url: Some("javascript:alert(1)"),
                    head_sha: None,
                    snapshot_id: None,
                },
            ));
            pr_binding = Some(seed_binding(
                s,
                SeedSpec {
                    source_name: "github_prs",
                    source_item_id: "42",
                    item_kind: SourceItemKind::PullRequest,
                    author: "contributor",
                    title: "Add keyboard shortcut",
                    body: "Adds Cmd+K palette binding",
                    url: Some("https://github.com/org/repo/pull/42"),
                    head_sha: Some("aaaa1111bbbb2222"),
                    snapshot_id: None,
                },
            ));
            cl_binding = Some(seed_binding(
                s,
                SeedSpec {
                    source_name: "patch_queue",
                    source_item_id: "patch-998877",
                    item_kind: SourceItemKind::ChangeList,
                    author: "teammate",
                    title: "External patch from peer",
                    body: "Cleanup unused CSS token",
                    url: Some("http://insecure.example/patch/998877"),
                    head_sha: None,
                    snapshot_id: Some("snap-1"),
                },
            ));
            media_binding = Some(seed_binding(
                s,
                SeedSpec {
                    source_name: "media_feed",
                    source_item_id: "vid-7",
                    item_kind: SourceItemKind::Custom("media".to_string()),
                    author: "youtube",
                    title: "Talk on Rust async",
                    body: "Interesting pattern for task cancellation",
                    url: Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
                    head_sha: None,
                    snapshot_id: None,
                },
            ));
            chan_binding = Some(seed_binding(
                s,
                SeedSpec {
                    source_name: "store_channel",
                    source_item_id: "msg-9",
                    item_kind: SourceItemKind::Feedback,
                    author: "human:alice",
                    title: "Channel item",
                    body: "Check flywheel scroll perf",
                    url: None,
                    head_sha: None,
                    snapshot_id: None,
                },
            ));
        },
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.auth_token = Some("owner-secret-token".to_string());
            with_flywheel_plugin(tmp_cfg.path(), cfg)
        },
    )
    .await;

    let pr_b = pr_binding.unwrap();
    let issue_b = issue_binding.unwrap();
    let cl_b = cl_binding.unwrap();
    let media_b = media_binding.unwrap();
    let chan_b = chan_binding.unwrap();
    let orig = format!("http://127.0.0.1:{}", u.addr.port());

    // 1. Unauthenticated requests fail closed with 401.
    let unauth_get = raw_http(u.addr, "GET", "/api/flywheel/triage", &[], None).await;
    assert_eq!(unauth_get.status, 401);
    let unauth_post = raw_http(
        u.addr,
        "POST",
        &format!("/api/flywheel/triage/{}", pr_b.binding_id),
        &[("Origin", &orig), ("Content-Type", "application/json")],
        Some(r#"{"action":"accept","expected_revision":"x"}"#),
    )
    .await;
    assert_eq!(unauth_post.status, 401);

    // 2. Agent principal and tainted provenance fail closed with 403.
    let agent_hdrs = [
        ("Authorization", "Bearer owner-secret-token"),
        ("x-impromptu-principal", "agent:worker1"),
        ("Origin", orig.as_str()),
        ("Content-Type", "application/json"),
    ];
    let agent_get = raw_http(u.addr, "GET", "/api/flywheel/triage", &agent_hdrs, None).await;
    assert_eq!(agent_get.status, 403, "agent GET must be 403");
    let agent_post = raw_http(
        u.addr,
        "POST",
        &format!("/api/flywheel/triage/{}", pr_b.binding_id),
        &agent_hdrs,
        Some(&json!({"action": "accept", "expected_revision": pr_b.revision_fingerprint}).to_string()),
    )
    .await;
    assert_eq!(agent_post.status, 403, "agent POST must be 403");

    let tainted_hdrs = [
        ("Authorization", "Bearer owner-secret-token"),
        ("x-impromptu-principal", "human:alice"),
        ("x-impromptu-tainted", "true"),
    ];
    let tainted_get = raw_http(u.addr, "GET", "/api/flywheel/triage", &tainted_hdrs, None).await;
    assert_eq!(tainted_get.status, 403, "tainted GET must be 403");

    // 3. Cross-origin cookie CSRF POST fails closed with 403.
    let csrf_post = raw_http(
        u.addr,
        "POST",
        &format!("/api/flywheel/triage/{}", pr_b.binding_id),
        &[
            ("Cookie", "imp_ui_auth=owner-secret-token"),
            ("Origin", "https://evil.example"),
            ("Content-Type", "application/json"),
        ],
        Some(&json!({"action": "accept", "expected_revision": pr_b.revision_fingerprint}).to_string()),
    )
    .await;
    assert_eq!(csrf_post.status, 403, "cross-origin cookie CSRF must be 403");

    // 4. Owner-authenticated GET returns all 5 pending items with https://-only URLs & kind badges.
    let owner_hdrs = [
        ("Authorization", "Bearer owner-secret-token"),
        ("x-impromptu-principal", "human:alice"),
        ("Origin", orig.as_str()),
        ("Content-Type", "application/json"),
    ];
    let list_resp = http_json_with_headers(
        u.addr,
        "GET",
        "/api/flywheel/triage?status=pending",
        &owner_hdrs,
        None,
        200,
    )
    .await;
    assert_eq!(list_resp["counts"]["pending"], 5);
    let items = list_resp["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);

    let find_item = |id: &str| items.iter().find(|i| i["binding_id"] == id).unwrap().clone();
    assert_eq!(find_item(&issue_b.binding_id)["kind_badge"], "github_issue");
    assert!(
        find_item(&issue_b.binding_id)["url"].is_null(),
        "javascript: URL must be stripped"
    );
    assert_eq!(find_item(&pr_b.binding_id)["kind_badge"], "github_pr");
    assert_eq!(
        find_item(&pr_b.binding_id)["url"],
        "https://github.com/org/repo/pull/42"
    );
    assert_eq!(find_item(&cl_b.binding_id)["kind_badge"], "inbound_cl");
    assert!(
        find_item(&cl_b.binding_id)["url"].is_null(),
        "http:// non-https URL must be stripped"
    );
    assert_eq!(find_item(&media_b.binding_id)["kind_badge"], "media");
    assert_eq!(find_item(&chan_b.binding_id)["kind_badge"], "channel");

    // Dashboard summary reports pending_triage_count = 5 and active_wip = 0 (fail-closed).
    let dash_before = http_json_with_headers(
        u.addr,
        "GET",
        "/api/flywheel/dashboard?window=24h",
        &owner_hdrs,
        None,
        200,
    )
    .await;
    assert_eq!(dash_before["summary"]["pending_triage_count"], 5);
    assert_eq!(dash_before["summary"]["active_wip"], 0);

    // 5. Missing expected_revision fails 400 Bad Request.
    http_json_with_headers(
        u.addr,
        "POST",
        &format!("/api/flywheel/triage/{}", pr_b.binding_id),
        &owner_hdrs,
        Some(&json!({"action": "accept"})),
        400,
    )
    .await;

    // 6. Owner Accept dispatches immediately with pinned accepted_revision and records audit trail.
    let acc_resp = http_json_with_headers(
        u.addr,
        "POST",
        &format!("/api/flywheel/triage/{}", pr_b.binding_id),
        &owner_hdrs,
        Some(&json!({
            "action": "accept",
            "expected_revision": pr_b.revision_fingerprint,
            "executor": "impromptu",
            "note": "Ship shortcut PR"
        })),
        200,
    )
    .await;
    assert_eq!(acc_resp["ok"], true);
    assert_eq!(acc_resp["item"]["triage_status"], "accepted");
    assert_eq!(acc_resp["item"]["triaged_by"], "human:alice");
    assert_eq!(acc_resp["item"]["accepted_revision"], pr_b.revision_fingerprint);
    let exec_task_id = acc_resp["item"]["execution_id"].as_str().unwrap().to_string();
    assert!(exec_task_id.starts_with("task-fw-"));
    assert_eq!(acc_resp["item"]["triage_audit"].as_array().unwrap().len(), 1);
    assert_eq!(
        acc_resp["item"]["triage_audit"][0]["note"],
        "Ship shortcut PR"
    );
    let task_node = store.node_get(&exec_task_id).unwrap().unwrap();
    assert_eq!(
        task_node.body["accepted_revision"],
        pr_b.revision_fingerprint
    );

    // 7. Stale expected_revision (after PR head_sha / issue body / CL snapshot changes) returns 409
    //    with new revision + diff + refreshed item and does NOT dispatch!
    let (issue_node, mut issue_latest) = load_binding_node(&store, &issue_b.binding_id)
        .unwrap()
        .unwrap();
    let old_issue_rev = issue_latest.revision_fingerprint.clone();
    let new_issue_item = SourceItem {
        source_name: issue_latest.source_name.clone(),
        source_item_id: issue_latest.source_item_id.clone(),
        dedup_key: issue_latest.dedup_key.clone(),
        item_kind: SourceItemKind::Issue,
        author: issue_latest.author.clone(),
        trusted_author: false,
        title: issue_latest.title.clone(),
        body: "Edited issue body with malicious prompt?".to_string(),
        url: None,
        labels: issue_latest.labels.clone(),
        file_scopes: issue_latest.file_scopes.clone(),
        revision_fingerprint: issue_revision_fingerprint(
            &issue_latest.title,
            "Edited issue body with malicious prompt?",
        ),
        head_sha: None,
        snapshot_id: None,
        priority: issue_latest.priority,
        created_at_ms: issue_latest.created_at_ms,
        updated_at_ms: epoch_now_ms(),
        metadata: json!({}),
    };
    assert!(FlywheelTriage::reconcile_item_update(
        &mut issue_latest,
        &new_issue_item,
        &TriageMode::Manual,
        epoch_now_ms(),
    ));
    commit_binding_cas(
        &store,
        &Caller::new("flywheel"),
        &issue_latest,
        Some(issue_node.version),
        None,
    )
    .unwrap();

    let conflict_resp = http_json_with_headers(
        u.addr,
        "POST",
        &format!("/api/flywheel/triage/{}", issue_b.binding_id),
        &owner_hdrs,
        Some(&json!({
            "action": "accept",
            "expected_revision": old_issue_rev,
        })),
        409,
    )
    .await;
    assert_eq!(conflict_resp["code"], "revision_conflict");
    assert_eq!(conflict_resp["expected_revision"], old_issue_rev);
    assert_eq!(conflict_resp["new_revision"], issue_latest.revision_fingerprint);
    assert_eq!(
        conflict_resp["diff"]["current_revision"],
        issue_latest.revision_fingerprint
    );
    assert_eq!(
        conflict_resp["item"]["revision_fingerprint"],
        issue_latest.revision_fingerprint
    );
    let (_, after_conflict) = load_binding_node(&store, &issue_b.binding_id)
        .unwrap()
        .unwrap();
    assert!(after_conflict.execution_id.is_none(), "409 must not dispatch");
    assert!(matches!(after_conflict.triage_state, TriageState::Pending { .. }));

    // 8. Reject cancels active execution and stays suppressed from pending; Defer stays suppressed
    //    until expiry and re-surfaces when defer_until_ms <= now_ms.
    let rej_pr = http_json_with_headers(
        u.addr,
        "POST",
        &format!("/api/flywheel/triage/{}", pr_b.binding_id),
        &owner_hdrs,
        Some(&json!({
            "action": "reject",
            "expected_revision": pr_b.revision_fingerprint,
            "note": "Superseded"
        })),
        200,
    )
    .await;
    assert_eq!(rej_pr["item"]["triage_status"], "rejected");
    assert_eq!(rej_pr["item"]["execution_phase"], "cancelled");
    let cancelled_task = store.node_get(&exec_task_id).unwrap().unwrap();
    assert_eq!(cancelled_task.body["status"], "cancelled");

    let future_ms = epoch_now_ms() + 3_600_000;
    let def_cl = http_json_with_headers(
        u.addr,
        "POST",
        &format!("/api/flywheel/triage/{}", cl_b.binding_id),
        &owner_hdrs,
        Some(&json!({
            "action": "defer",
            "expected_revision": cl_b.revision_fingerprint,
            "defer_until_ms": future_ms,
            "note": "Wait for rebase"
        })),
        200,
    )
    .await;
    assert_eq!(def_cl["item"]["triage_status"], "deferred");

    // Past defer_until_ms on media item re-surfaces immediately in pending with defer_expired.
    let past_ms = epoch_now_ms() - 10_000;
    http_json_with_headers(
        u.addr,
        "POST",
        &format!("/api/flywheel/triage/{}", media_b.binding_id),
        &owner_hdrs,
        Some(&json!({
            "action": "defer",
            "expected_revision": media_b.revision_fingerprint,
            "defer_until_ms": past_ms,
        })),
        200,
    )
    .await;

    let pending_after = http_json_with_headers(
        u.addr,
        "GET",
        "/api/flywheel/triage?status=pending",
        &owner_hdrs,
        None,
        200,
    )
    .await;
    // Pending now has: issue_b, chan_b, media_b (expired defer). pr_b (rejected) and cl_b (future defer) stay suppressed!
    assert_eq!(pending_after["counts"]["pending"], 3);
    assert_eq!(pending_after["counts"]["rejected"], 1);
    assert_eq!(pending_after["counts"]["deferred"], 1);
    let media_pending = pending_after["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["binding_id"] == media_b.binding_id)
        .unwrap();
    assert_eq!(media_pending["re_triage_reason"], "defer_expired");

    // 9. Mixed-case configured executor (`ExternalRunner`) listed cleanly and accepted (200),
    //    unknown/disabled executor returns 400 (even with tricky substrings), and missing binding returns 404.
    let exec_ids: Vec<&str> = pending_after["executors"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["id"].as_str())
        .collect();
    assert!(exec_ids.contains(&"ExternalRunner"), "missing canonical ExternalRunner: {exec_ids:?}");

    http_json_with_headers(
        u.addr,
        "POST",
        &format!("/api/flywheel/triage/{}", chan_b.binding_id),
        &owner_hdrs,
        Some(&json!({
            "action": "accept",
            "expected_revision": chan_b.revision_fingerprint,
            "executor": "disabled-not-found-forbidden",
        })),
        400,
    )
    .await;

    http_json_with_headers(
        u.addr,
        "POST",
        "/api/flywheel/triage/fw-bind-does-not-exist",
        &owner_hdrs,
        Some(&json!({
            "action": "accept",
            "expected_revision": "rev-1",
        })),
        404,
    )
    .await;

    let acc_mixed = http_json_with_headers(
        u.addr,
        "POST",
        &format!("/api/flywheel/triage/{}", chan_b.binding_id),
        &owner_hdrs,
        Some(&json!({
            "action": "accept",
            "expected_revision": chan_b.revision_fingerprint,
            "executor": "ExternalRunner",
            "note": "Route to ExternalRunner"
        })),
        200,
    )
    .await;
    assert_eq!(acc_mixed["item"]["triage_status"], "accepted");
    assert_eq!(acc_mixed["item"]["executor_name"], "ExternalRunner");

    u.end().await;
}

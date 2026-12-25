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

    // 10. Legacy persisted health binding enriches on GET /api/tasks via flywheel/triage RPC,
    //     while a terminal auto-resolved health binding is excluded and returns 409 on Accept.
    let now_h = epoch_now_ms();
    let owner_c = Caller::human("owner").unwrap();
    store
        .commit_as(
            &owner_c,
            &[],
            &[
                impromptu_store::CommitOp::PutNode {
                    id: Some("task-77".into()),
                    tags: vec!["task".into(), "status:done".into()],
                    owner: "human:owner".into(),
                    body: json!({ "title": "Slow promote sample", "status": "done", "updated_at_ms": now_h }),
                },
                impromptu_store::CommitOp::PutNode {
                    id: Some("flywheel_health_snapshot:runtime-efficiency".into()),
                    tags: vec!["flywheel_health_snapshot".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "suite_id": "runtime-efficiency",
                        "label": "Runtime Efficiency",
                        "description": "Zero-LLM audit of recent Store telemetry.",
                        "kind": "runtime",
                        "gate": "triage",
                        "last_run_at_ms": now_h,
                        "last_status": "fail",
                        "open_violations": [{
                            "fingerprint": "eff:land:stage_bottleneck:promote",
                            "gate_id": "EFF-LAND-01",
                            "severity": "error",
                            "summary": "Landing stage 'promote' p90=200.0m (> 45m, p50=40.0m, N=10)",
                            "path": "store.db:tasks",
                            "detail": "window=24h stage=promote slowest=[task-77 (200.0m)].",
                            "binding_id": "flywheel_binding:legacy-land"
                        }]
                    }),
                },
                impromptu_store::CommitOp::PutNode {
                    id: Some("flywheel_binding:legacy-land".into()),
                    tags: vec!["flywheel_binding".into(), "triage:pending".into(), "phase:awaiting_triage".into(), "source:health:runtime-efficiency".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "binding_id": "flywheel_binding:legacy-land",
                        "source_name": "health:runtime-efficiency",
                        "source_item_id": "runtime-efficiency:rule:EFF-LAND-01:occ-1",
                        "dedup_key": "health:runtime-efficiency:rule:EFF-LAND-01",
                        "item_kind": { "custom": "health_finding" },
                        "author": "health:runtime-efficiency",
                        "trusted_author": true,
                        "title": "[health:runtime-efficiency/EFF-LAND-01] Landing stage 'promote' p90=200.0m (> 45m, p50=40.0m, N=10) (store.db:tasks)",
                        "body": "Suite: `runtime-efficiency` (runtime)\nGate: `EFF-LAND-01`\nSeverity: `error`\nFindings: `1` (occurrence #1)",
                        "file_scopes": ["store.db:tasks"],
                        "priority": 1,
                        "revision_fingerprint": "health:leg-land-1",
                        "triage_state": { "state": "pending" },
                        "execution_phase": "awaiting_triage",
                        "progress_comment_key": "fw-progress:leg-land",
                        "metadata": { "health_suite_id": "runtime-efficiency", "gate_id": "EFF-LAND-01", "finding_count": 1, "occurrence": 1, "severity": "error", "path": "store.db:tasks" },
                        "created_at_ms": now_h - 3_600_000,
                        "updated_at_ms": now_h - 3_600_000
                    }),
                },
                impromptu_store::CommitOp::PutNode {
                    id: Some("flywheel_binding:legacy-resolved".into()),
                    tags: vec!["flywheel_binding".into(), "triage:pending".into(), "phase:landed".into(), "source:health:runtime-efficiency".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "binding_id": "flywheel_binding:legacy-resolved",
                        "source_name": "health:runtime-efficiency",
                        "source_item_id": "runtime-efficiency:rule:EFF-KV-01:occ-1",
                        "dedup_key": "health:runtime-efficiency:rule:EFF-KV-01",
                        "item_kind": { "custom": "health_finding" },
                        "author": "health:runtime-efficiency",
                        "trusted_author": true,
                        "title": "[health:runtime-efficiency/EFF-KV-01] Resolved KV drop",
                        "body": "Suite: `runtime-efficiency` (runtime)\nGate: `EFF-KV-01`",
                        "priority": 1,
                        "revision_fingerprint": "health:leg-res-1",
                        "triage_state": { "state": "pending" },
                        "execution_phase": "landed",
                        "progress_comment_key": "fw-progress:leg-res",
                        "metadata": { "health_resolved": true },
                        "created_at_ms": now_h - 3_600_000,
                        "updated_at_ms": now_h - 1_000
                    }),
                },
            ],
        )
        .unwrap();

    let tasks_ny = http_json_with_headers(
        u.addr,
        "GET",
        "/api/tasks?view=needs_you&include_proposals=true",
        &owner_hdrs,
        None,
        200,
    )
    .await;
    let t_items = tasks_ny["triage_items"].as_array().unwrap();
    assert!(t_items.iter().all(|i| i["id"] != "flywheel_binding:legacy-resolved"));
    let leg = t_items.iter().find(|i| i["id"] == "flywheel_binding:legacy-land").unwrap();
    assert_eq!(leg["context"]["kind_label"], "Health check");
    assert_eq!(leg["context"]["rule_label"], "Landing time");
    assert_eq!(leg["context"]["blocks_landing"], false);
    assert_eq!(leg["context"]["related_tasks"][0]["id"], "task-77");
    assert_eq!(leg["context"]["related_tasks"][0]["title"], "Slow promote sample");
    assert_eq!(leg["context"]["last_seen_at"], now_h);

    http_json_with_headers(
        u.addr,
        "POST",
        "/api/flywheel/triage/flywheel_binding%3Alegacy-resolved",
        &owner_hdrs,
        Some(&json!({ "action": "accept", "expected_revision": "health:leg-res-1" })),
        409,
    )
    .await;

    u.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m1_2_http_unclamped_three_endpoint_triage_parity_snooze_expiry_and_tz() {
    use impromptu_flywheel::ExecutionPhase;
    use impromptu_store::CommitOp;

    let tmp_cfg = tempfile::tempdir().unwrap();
    let cfg_path = tmp_cfg.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.flywheel]
enabled = true

[plugins.flywheel.health]
enabled = true

[[plugins.flywheel.health.suites]]
id = "arch"
label = "Architecture"
kind = "static"
gate = "triage"
check_cmd = ["true"]
"#,
    )
    .unwrap();

    let base_now = epoch_now_ms();
    let hour = 3_600_000i64;
    let short_snooze_until = base_now + 3_500; // expires ~3.5s after start
    let long_snooze_until = base_now + 2 * hour;

    let (u, _db, _store) = Ui::start_seeded(
        "flywheel_m12_parity.db",
        |s, _| {
            let human = Caller::human("owner").unwrap();

            // Seed 1 active fix task + 1 completed fix task + 1 short-snooze binding.
            let mut ops = Vec::with_capacity(570);
            for (tid, st) in [("task-active-fix", "in_progress"), ("task-landed-fix", "done")] {
                ops.push(CommitOp::PutNode {
                    id: Some(tid.into()),
                    tags: vec![
                        "task".into(),
                        "channel:imp::flywheel".into(),
                        format!("status:{st}"),
                    ],
                    owner: human.principal.clone(),
                    body: json!({
                        "title": tid,
                        "status": st,
                        "submitted_cl": if st == "done" { json!(88) } else { Value::Null },
                        "channel": "imp::flywheel",
                        "created_ms": base_now - 600_000,
                        "updated_at_ms": base_now - 60_000,
                        "promoted_at_ms": if st == "done" { json!(base_now - 60_000) } else { Value::Null },
                    }),
                });
            }

            // Seed 560 bindings (> FAST_NODES_CLAMP = 500):
            // - 510 pending (350 health:arch, 160 github_issues)
            // - 10 expired deferred -> pending (6 health:arch, 4 github_issues)
            // - 1 short-lived future deferred (health:arch, expires after ~1.2s)
            // - 14 long future deferred -> snoozed (9 health:arch, 5 github_issues)
            // - 11 accepted w/ active task -> fixing (7 health:arch, 4 github_issues)
            // - 4 accepted w/ done task -> excluded from fixing (4 health:arch)
            // - 6 rejected -> dismissed (4 health:arch, 2 github_issues)
            // - 4 auto-resolved (pending + cancelled) -> excluded (4 health:arch)
            let mk_binding = |id: String,
                              src: &str,
                              triage_state: TriageState,
                              phase: ExecutionPhase,
                              exec_id: Option<&str>,
                              meta: Value| {
                let item = SourceItem {
                    source_name: src.to_string(),
                    source_item_id: id.clone(),
                    dedup_key: format!("{src}:{id}"),
                    item_kind: SourceItemKind::Issue,
                    title: format!("Item {id}"),
                    body: "detail".into(),
                    url: None,
                    author: "system".into(),
                    trusted_author: false,
                    priority: 1,
                    labels: vec![],
                    file_scopes: vec![],
                    revision_fingerprint: format!("rev-{id}"),
                    head_sha: None,
                    snapshot_id: None,
                    created_at_ms: base_now - 5_000,
                    updated_at_ms: base_now - 5_000,
                    metadata: meta,
                };
                let mut b = FlywheelBinding::from_source_item(&item, triage_state, None, base_now - 5_000);
                b.execution_phase = phase;
                b.execution_id = exec_id.map(str::to_string);
                CommitOp::PutNode {
                    id: Some(b.binding_id.clone()),
                    tags: b.node_tags(),
                    owner: human.principal.clone(),
                    body: serde_json::to_value(&b).unwrap(),
                }
            };

            for i in 0..510usize {
                let src = if i < 350 { "health:arch" } else { "github_issues" };
                ops.push(mk_binding(
                    format!("p-{i:04}"),
                    src,
                    TriageState::Pending {
                        re_triage_reason: None,
                        prior_revision: None,
                    },
                    ExecutionPhase::AwaitingTriage,
                    None,
                    json!({"rule_id": format!("G-{i}"), "severity": "error"}),
                ));
            }
            for i in 0..10usize {
                let src = if i < 6 { "health:arch" } else { "github_issues" };
                ops.push(mk_binding(
                    format!("ed-{i:04}"),
                    src,
                    TriageState::Deferred {
                        deferred_by: "human:owner".into(),
                        deferred_at: base_now - hour,
                        deferred_revision: Some("rev".into()),
                        until_ms: Some(base_now - 1_000),
                        reason: Some("expired".into()),
                    },
                    ExecutionPhase::AwaitingTriage,
                    None,
                    json!({"rule_id": format!("ED-{i}"), "severity": "error"}),
                ));
            }
            ops.push(mk_binding(
                "short-snooze".into(),
                "health:arch",
                TriageState::Deferred {
                    deferred_by: "human:owner".into(),
                    deferred_at: base_now,
                    deferred_revision: Some("rev".into()),
                    until_ms: Some(short_snooze_until),
                    reason: Some("brief snooze".into()),
                },
                ExecutionPhase::AwaitingTriage,
                None,
                json!({"rule_id": "G-SHORT", "severity": "error"}),
            ));
            for i in 0..14usize {
                let src = if i < 9 { "health:arch" } else { "github_issues" };
                ops.push(mk_binding(
                    format!("sn-{i:04}"),
                    src,
                    TriageState::Deferred {
                        deferred_by: "human:owner".into(),
                        deferred_at: base_now,
                        deferred_revision: Some("rev".into()),
                        until_ms: Some(long_snooze_until),
                        reason: None,
                    },
                    ExecutionPhase::AwaitingTriage,
                    None,
                    json!({"rule_id": format!("SN-{i}"), "severity": "error"}),
                ));
            }
            for i in 0..11usize {
                let src = if i < 7 { "health:arch" } else { "github_issues" };
                ops.push(mk_binding(
                    format!("fx-{i:04}"),
                    src,
                    TriageState::Accepted {
                        accepted_by: "human:owner".into(),
                        accepted_at: base_now - 2_000,
                        accepted_revision: "rev".into(),
                    },
                    ExecutionPhase::InProgress,
                    Some("task-active-fix"),
                    json!({"rule_id": format!("FX-{i}"), "severity": "error"}),
                ));
            }
            for i in 0..4usize {
                ops.push(mk_binding(
                    format!("dn-{i:04}"),
                    "health:arch",
                    TriageState::Accepted {
                        accepted_by: "human:owner".into(),
                        accepted_at: base_now - 4_000,
                        accepted_revision: "rev".into(),
                    },
                    ExecutionPhase::InProgress,
                    Some("task-landed-fix"),
                    json!({"rule_id": format!("DN-{i}"), "severity": "error"}),
                ));
            }
            for i in 0..6usize {
                let src = if i < 4 { "health:arch" } else { "github_issues" };
                ops.push(mk_binding(
                    format!("rj-{i:04}"),
                    src,
                    TriageState::Rejected {
                        rejected_by: "human:owner".into(),
                        rejected_at: base_now - 3_000,
                        rejected_revision: "rev".into(),
                        reason: Some("accepted risk".into()),
                    },
                    ExecutionPhase::Cancelled,
                    None,
                    json!({"rule_id": format!("RJ-{i}"), "severity": "error"}),
                ));
            }
            for i in 0..4usize {
                ops.push(mk_binding(
                    format!("ar-{i:04}"),
                    "health:arch",
                    TriageState::Pending {
                        re_triage_reason: None,
                        prior_revision: None,
                    },
                    ExecutionPhase::Cancelled,
                    None,
                    json!({
                        "rule_id": format!("AR-{i}"),
                        "severity": "error",
                        "health_resolved": true,
                        "auto_resolve_reason": "auto_resolved_clean_runs(count=2, rev=88)"
                    }),
                ));
            }

            // Batch commits in chunks within Store op budget.
            for chunk in ops.chunks(64) {
                s.commit_as(&human, &[], chunk).unwrap();
            }
        },
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.auth_token = Some("owner-secret-token".to_string());
            with_flywheel_plugin(tmp_cfg.path(), cfg)
        },
    )
    .await;

    let orig = format!("http://127.0.0.1:{}", u.addr.port());
    let owner_hdrs = [
        ("Authorization", "Bearer owner-secret-token"),
        ("x-impromptu-principal", "human:owner"),
        ("Origin", orig.as_str()),
    ];

    // If startup + seed ran fast (< short_snooze_until), verify pre-expiry parity first!
    if epoch_now_ms() + 1_000 < short_snooze_until {
        let dash = http_json_with_headers(
            u.addr,
            "GET",
            "/api/flywheel/dashboard?window=24h&tz_offset_min=-480",
            &owner_hdrs,
            None,
            200,
        )
        .await;
        let health =
            http_json_with_headers(u.addr, "GET", "/api/flywheel/health", &owner_hdrs, None, 200)
                .await;
        let tri_all = http_json_with_headers(
            u.addr,
            "GET",
            "/api/flywheel/triage?status=pending",
            &owner_hdrs,
            None,
            200,
        )
        .await;
        let tri_health = http_json_with_headers(
            u.addr,
            "GET",
            "/api/flywheel/triage?status=pending&source=health",
            &owner_hdrs,
            None,
            200,
        )
        .await;
        if epoch_now_ms() < short_snooze_until {
            let pre_all = json!({ "pending": 520, "fixing": 11, "snoozed": 15, "dismissed": 6 });
            let pre_health = json!({ "pending": 356, "fixing": 7, "snoozed": 10, "dismissed": 4 });
            assert_eq!(dash["tz_offset_min"], -480);
            assert_eq!(dash["triage_counts"], pre_all);
            assert_eq!(tri_all["triage_counts"], pre_all);
            assert_eq!(health["triage_counts"], pre_health);
            assert_eq!(health["open_triage_count"], 356);
            assert_eq!(tri_health["triage_counts"], pre_health);
        }
    }

    // Sleep past `short_snooze_until` with ZERO Store writes: all 3 endpoints must drop their
    // pre-expiry cache entry and promote `short-snooze` from `snoozed` -> `pending` in lockstep!
    let remain = (short_snooze_until - epoch_now_ms() + 80).max(1);
    tokio::time::sleep(std::time::Duration::from_millis(remain as u64)).await;

    let dash = http_json_with_headers(
        u.addr,
        "GET",
        "/api/flywheel/dashboard?window=24h&tz_offset_min=-480",
        &owner_hdrs,
        None,
        200,
    )
    .await;
    let health =
        http_json_with_headers(u.addr, "GET", "/api/flywheel/health", &owner_hdrs, None, 200).await;
    let tri_all = http_json_with_headers(
        u.addr,
        "GET",
        "/api/flywheel/triage?status=pending",
        &owner_hdrs,
        None,
        200,
    )
    .await;
    let tri_health = http_json_with_headers(
        u.addr,
        "GET",
        "/api/flywheel/triage?status=pending&source=health",
        &owner_hdrs,
        None,
        200,
    )
    .await;
    let post_all = json!({ "pending": 521, "fixing": 11, "snoozed": 14, "dismissed": 6 });
    let post_health = json!({ "pending": 357, "fixing": 7, "snoozed": 9, "dismissed": 4 });
    assert_eq!(dash["triage_counts"], post_all);
    assert_eq!(dash["summary"]["pending_triage_count"], 521);
    assert_eq!(tri_all["triage_counts"], post_all);
    assert_eq!(tri_all["counts"]["pending"], 521);
    assert_eq!(dash["health_triage_counts"], post_health);
    assert_eq!(health["triage_counts"], post_health);
    assert_eq!(health["open_triage_count"], 357);
    assert_eq!(tri_health["triage_counts"], post_health);

    // Tab filters `fixing`, `snoozed`, `dismissed` match `triage_counts` 1:1.
    for (tab, expected_len) in [("fixing", 11usize), ("snoozed", 14usize), ("dismissed", 6usize)] {
        let resp = http_json_with_headers(
            u.addr,
            "GET",
            &format!("/api/flywheel/triage?status={tab}"),
            &owner_hdrs,
            None,
            200,
        )
        .await;
        assert_eq!(resp["items"].as_array().unwrap().len(), expected_len, "tab={tab}");
        assert_eq!(resp["triage_counts"], post_all, "tab={tab}");
    }

    // Active accepted bindings are surfaced in `auto_fixing[]` and excluded from `attention_items[]`.
    assert_eq!(dash["auto_fixing_total"], 11);
    assert_eq!(dash["verdict"]["state"], "needs_you");
    assert_eq!(dash["verdict"]["severity"], "action_needed");
    assert_eq!(dash["verdict"]["needs_you_count"], 521);

    u.end().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m1_2_clean_run_auto_resolve_enforces_two_run_hysteresis_audit_and_human_immunity() {
    use impromptu_flywheel::{
        reconcile_after_health_run, reconcile_clean_health_bindings, run_health_suites,
        ExecutionPhase, FlywheelConfig, HealthConfig, HealthGateMode, HealthRunReq,
        HealthSuiteConfig, HealthSuiteKind, EVENT_TRACE_FLYWHEEL_TRIAGE,
    };
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let report_path = tmp.path().join("report.json");
    let script_path = tmp.path().join("check.sh");
    std::fs::write(
        &script_path,
        format!(
            "#!/bin/sh\nif [ -f \"{}.fail\" ]; then exit 2; fi\ncat \"{}\"\n",
            script_path.display(),
            report_path.display()
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();

    let cfg = FlywheelConfig {
        enabled: true,
        sources: vec![impromptu_flywheel::FlywheelSourceConfig {
            id: "self".into(),
            kind: Some("self".into()),
            ..Default::default()
        }],
        health: HealthConfig {
            enabled: true,
            suites: vec![HealthSuiteConfig {
                id: "arch".into(),
                label: Some("Arch".into()),
                kind: HealthSuiteKind::default(),
                gate: HealthGateMode::Triage,
                check_cmd: vec![script_path.display().to_string()],
                ..HealthSuiteConfig::default()
            }],
            ..HealthConfig::default()
        },
        ..FlywheelConfig::default()
    };

    let write_report = |rules: &[(&str, &str)]| {
        let violations: Vec<Value> = rules
            .iter()
            .map(|(rid, fp)| {
                json!({
                    "gate_id": rid,
                    "severity": "error",
                    "file": format!("{rid}.rs"),
                    "summary": format!("Violation {rid}"),
                    "fingerprint": fp,
                })
            })
            .collect();
        let status = if violations.is_empty() { "pass" } else { "fail" };
        std::fs::write(
            &report_path,
            serde_json::to_string(&json!({
                "schema_version": 1,
                "suite_id": "arch",
                "kind": "arch",
                "status": status,
                "metrics": [],
                "violations": violations,
            }))
            .unwrap(),
        )
        .unwrap();
    };

    let store = impromptu_store::in_memory_store();
    let sys = Caller::raw("store");
    let human = Caller::human("owner").unwrap();
    let t0 = 1_798_200_000_000i64;

    let set_rev = |rev: u64| {
        let ver = store
            .node_get("state:flywheel.promote_train.state")
            .unwrap()
            .map(|n| n.version);
        store
            .node_put(
                &sys,
                impromptu_store::NodePutReq {
                    id: Some("state:flywheel.promote_train.state".into()),
                    tags: vec!["state".into()],
                    body: json!({ "last_promoted_rev": rev }),
                    expected_version: ver,
                },
            )
            .unwrap();
    };

    let run_at = |at_ms: i64| {
        let store = store.clone();
        let human = human.clone();
        let cfg = cfg.clone();
        async move {
            let mut r = run_health_suites(
                &store,
                &human,
                &cfg,
                &HealthRunReq {
                    force: true,
                    ..HealthRunReq::default()
                },
                at_ms,
            )
            .await
            .unwrap();
            let auto = reconcile_after_health_run(
                &store,
                &human,
                &cfg,
                Some("arch"),
                at_ms,
                &mut r.triage_resolved,
            )
            .unwrap();
            (r, auto)
        }
    };

    // Run 1 (@200): emit 5 grouped error bindings:
    // G-PEND (untriaged pending), G-EXP (deferred, will expire), G-FUT (deferred into future),
    // G-OPEN (open-ended deferred), G-ACC (accepted), G-REJ (rejected).
    set_rev(200);
    write_report(&[
        ("G-PEND", "fp-pend"),
        ("G-EXP", "fp-exp"),
        ("G-FUT", "fp-fut"),
        ("G-OPEN", "fp-open"),
        ("G-ACC", "fp-acc"),
        ("G-REJ", "fp-rej"),
    ]);
    let (r1, a1) = run_at(t0).await;
    assert_eq!((r1.triage_emitted, r1.triage_resolved, a1.len()), (6, 0, 0));

    let by_rule = || -> std::collections::HashMap<String, FlywheelBinding> {
        impromptu_flywheel::load_all_bindings(&store)
            .unwrap()
            .into_iter()
            .map(|(_, b)| (b.metadata["rule_id"].as_str().unwrap().to_string(), b))
            .collect()
    };
    let mutate_rule = |rule: &str, f: Box<dyn FnOnce(&mut FlywheelBinding)>| {
        let (node, mut b) = impromptu_flywheel::load_all_bindings(&store)
            .unwrap()
            .into_iter()
            .find(|(_, b)| b.metadata["rule_id"].as_str() == Some(rule))
            .unwrap();
        f(&mut b);
        commit_binding_cas(&store, &human, &b, Some(node.version), None).unwrap();
    };
    mutate_rule(
        "G-EXP",
        Box::new(move |b| {
            b.triage_state = TriageState::Deferred {
                deferred_by: "human:owner".into(),
                deferred_at: t0 + 1_000,
                deferred_revision: Some(b.revision_fingerprint.clone()),
                until_ms: Some(t0 + 30_000), // expires before Run 2 (t0 + 60s)
                reason: Some("short defer".into()),
            };
        }),
    );
    mutate_rule(
        "G-FUT",
        Box::new(move |b| {
            b.triage_state = TriageState::Deferred {
                deferred_by: "human:owner".into(),
                deferred_at: t0 + 1_000,
                deferred_revision: Some(b.revision_fingerprint.clone()),
                until_ms: Some(t0 + 600_000), // still future during Runs 2-4, expires at t0 + 600s
                reason: Some("snooze 10m".into()),
            };
        }),
    );
    mutate_rule(
        "G-OPEN",
        Box::new(move |b| {
            b.triage_state = TriageState::Deferred {
                deferred_by: "human:owner".into(),
                deferred_at: t0 + 1_000,
                deferred_revision: Some(b.revision_fingerprint.clone()),
                until_ms: None,
                reason: Some("indefinite".into()),
            };
        }),
    );
    mutate_rule(
        "G-ACC",
        Box::new(move |b| {
            b.triage_state = TriageState::Accepted {
                accepted_by: "human:owner".into(),
                accepted_at: t0 + 1_000,
                accepted_revision: b.revision_fingerprint.clone(),
            };
            b.execution_phase = ExecutionPhase::InProgress;
            b.execution_id = Some("task-fix-acc".into());
        }),
    );
    mutate_rule(
        "G-REJ",
        Box::new(move |b| {
            b.triage_state = TriageState::Rejected {
                rejected_by: "human:owner".into(),
                rejected_at: t0 + 1_000,
                rejected_revision: b.revision_fingerprint.clone(),
                reason: Some("by design".into()),
            };
            b.execution_phase = ExecutionPhase::Cancelled;
        }),
    );

    // Run 2 (@201, clean #1): MUST NOT auto-resolve yet! Records `consecutive_clean_runs = 1`.
    set_rev(201);
    write_report(&[]);
    let (r2, a2) = run_at(t0 + 60_000).await;
    assert_eq!(r2.triage_resolved, 0, "single clean run must hold bindings open");
    assert!(a2.is_empty());
    let m2 = by_rule();
    for open_rule in ["G-PEND", "G-EXP", "G-FUT", "G-OPEN"] {
        assert_eq!(
            m2[open_rule].execution_phase,
            ExecutionPhase::AwaitingTriage,
            "{open_rule} must stay open after 1 clean run"
        );
    }
    assert_eq!(m2["G-PEND"].metadata["consecutive_clean_runs"], 1);
    assert_eq!(m2["G-EXP"].metadata["consecutive_clean_runs"], 1);
    assert_eq!(m2["G-FUT"].metadata["consecutive_clean_runs"], 1);

    // Run 3 (@201, runner crash `error`): non-executed run MUST NOT count as clean #2!
    std::fs::write(format!("{}.fail", script_path.display()), "1").unwrap();
    let (r3, a3) = run_at(t0 + 120_000).await;
    assert_eq!((r3.failures, r3.triage_resolved, a3.len()), (1, 0, 0));
    assert_eq!(by_rule()["G-PEND"].execution_phase, ExecutionPhase::AwaitingTriage);
    std::fs::remove_file(format!("{}.fail", script_path.display())).unwrap();

    // Run 4 (@202, clean #2): auto-resolves ONLY G-PEND + G-EXP with `Cancelled`,
    // audit receipt `auto_resolved_clean_runs(count=2, rev=202)`, and trace event!
    set_rev(202);
    let (r4, a4) = run_at(t0 + 180_000).await;
    assert_eq!(r4.triage_resolved, 2);
    assert_eq!(a4.len(), 2);
    let m4 = by_rule();
    for closed_rule in ["G-PEND", "G-EXP"] {
        let b = &m4[closed_rule];
        assert_eq!(b.execution_phase, ExecutionPhase::Cancelled, "{closed_rule}");
        assert_eq!(
            b.metadata["auto_resolve_reason"],
            "auto_resolved_clean_runs(count=2, rev=202)"
        );
        let last_audit = b.triage_audit.last().unwrap();
        assert_eq!(last_audit.action, "auto_resolve");
        assert_eq!(
            last_audit.note.as_deref(),
            Some("auto_resolved_clean_runs(count=2, rev=202)")
        );
    }
    // G-FUT (future snooze), G-OPEN (indefinite snooze), G-ACC (accepted), G-REJ (rejected)
    // remain strictly untouched in their human-chosen triage states!
    assert_eq!(m4["G-FUT"].execution_phase, ExecutionPhase::AwaitingTriage);
    assert_eq!(m4["G-FUT"].metadata["consecutive_clean_runs"], 2);
    assert_eq!(m4["G-OPEN"].execution_phase, ExecutionPhase::AwaitingTriage);
    assert_eq!(m4["G-ACC"].execution_phase, ExecutionPhase::InProgress);
    assert_eq!(m4["G-ACC"].triage_state.status_str(), "accepted");
    assert!(m4["G-ACC"].metadata.get("auto_resolve_reason").is_none());
    assert_eq!(m4["G-REJ"].execution_phase, ExecutionPhase::Cancelled);
    assert_eq!(m4["G-REJ"].triage_state.status_str(), "rejected");
    assert!(m4["G-REJ"].metadata.get("auto_resolve_reason").is_none());

    // Verify `trace.flywheel_triage` (`action == "auto_resolve"`) events were emitted.
    let events = store.events_since(0, Some(500)).unwrap();
    let auto_events: Vec<_> = events
        .iter()
        .filter(|e| {
            e.kind == EVENT_TRACE_FLYWHEEL_TRIAGE && e.payload["action"] == "auto_resolve"
        })
        .collect();
    assert_eq!(auto_events.len(), 2);
    assert!(auto_events.iter().all(|e| e.payload["consecutive_clean_runs"] == 2 && e.payload["rev"] == "202"));

    // Once `now_ms >= G-FUT.until_ms` (t0 + 600_000), `reconcile_clean_health_bindings` closes G-FUT
    // automatically on its already-accumulated 2 clean runs, while STILL preserving G-OPEN, G-ACC, G-REJ!
    let a5 =
        reconcile_clean_health_bindings(&store, &human, Some("arch"), t0 + 600_000).unwrap();
    assert_eq!(a5.len(), 1);
    assert_eq!(a5[0].binding_id, m4["G-FUT"].binding_id);
    let m5 = by_rule();
    assert_eq!(m5["G-FUT"].execution_phase, ExecutionPhase::Cancelled);
    assert_eq!(m5["G-OPEN"].execution_phase, ExecutionPhase::AwaitingTriage);
    assert_eq!(m5["G-ACC"].execution_phase, ExecutionPhase::InProgress);
    assert_eq!(m5["G-REJ"].triage_state.status_str(), "rejected");

    // Re-introducing `fp-pend` on a subsequent run surfaces a fresh open `Pending` card (never
    // touching `G-REJ` even if `fp-rej` recurs!).
    set_rev(203);
    write_report(&[("G-PEND", "fp-pend"), ("G-REJ", "fp-rej")]);
    let (_r6, _a6) = run_at(t0 + 660_000).await;
    let all6 = impromptu_flywheel::load_all_bindings(&store).unwrap();
    let open_pend: Vec<_> = all6
        .iter()
        .filter(|(_, b)| {
            b.metadata["rule_id"] == "G-PEND" && !b.execution_phase.is_terminal()
        })
        .collect();
    assert_eq!(open_pend.len(), 1, "recurring G-PEND must resurface as 1 open pending binding");
    assert_eq!(open_pend[0].1.triage_state.status_str(), "pending");
    let rej_bindings: Vec<_> = all6
        .iter()
        .filter(|(_, b)| b.metadata["rule_id"] == "G-REJ")
        .collect();
    let (_, orig_rej) = rej_bindings
        .iter()
        .find(|(_, b)| b.binding_id == m4["G-REJ"].binding_id)
        .unwrap();
    assert_eq!(orig_rej.triage_state.status_str(), "rejected");
    assert!(orig_rej.metadata.get("auto_resolve_reason").is_none());

    // Flap check on re-surfaced `G-PEND`: 1 clean -> 1 dirty -> 1 clean MUST stay open,
    // and only auto-resolve after a 2nd consecutive clean run (@207)!
    set_rev(204);
    write_report(&[]);
    let (r7, a7) = run_at(t0 + 720_000).await;
    assert_eq!((r7.triage_resolved, a7.len()), (0, 0), "1st clean run after reopen holds open");

    set_rev(205);
    write_report(&[("G-PEND", "fp-pend")]);
    let (_r8, a8) = run_at(t0 + 780_000).await;
    assert!(
        a8.iter().all(|r| !r.binding_id.contains("G-PEND")),
        "dirty flap on G-PEND must reset G-PEND clean streak: {a8:?}"
    );

    set_rev(206);
    write_report(&[]);
    let (r9, a9) = run_at(t0 + 840_000).await;
    assert_eq!((r9.triage_resolved, a9.len()), (0, 0), "1st clean run after flap still holds open");

    set_rev(207);
    let (r10, a10) = run_at(t0 + 900_000).await;
    assert_eq!((r10.triage_resolved, a10.len()), (1, 1), "2nd consecutive clean run after flap closes");
    assert_eq!(a10[0].note, "auto_resolved_clean_runs(count=2, rev=207)");
}

/// R1 regression test: `fail -> clean(1) -> fail` on a held-open `Pending` binding and
/// `fail -> snooze -> clean(1..2) -> fail` (before `until_ms`) on both grouped error rules and
/// metric ratchet breaches must keep `occ-1` open in place (preserving snooze + audit, refreshing
/// `Pending` findings), never leak a duplicate `occ-2`, repoint snapshot `binding_id` /
/// `ratchet_binding_id`, and keep per-suite `results[0].{triage_emitted, triage_resolved}` in 1:1
/// parity with top-level `HealthRunReport` counts.
#[tokio::test]
async fn r1_fail_clean_fail_preserves_snooze_and_held_open_pending_and_report_counts() {
    use impromptu_flywheel::{
        ExecutionPhase, FlywheelConfig, HealthConfig, HealthGateMode, HealthRunReq,
        HealthSuiteConfig, HealthSuiteKind, TriageAction, TriageReq, TriageState,
        build_triage_list_payload, handle_triage_rpc, load_all_bindings, load_binding_node,
        reconcile_health_run_report, run_health_suites,
    };

    let tmp = tempfile::tempdir().unwrap();
    let store = impromptu_store::in_memory_store();
    let sys = Caller::raw("store");
    let human = Caller::human("owner").unwrap();
    let report_file = tmp.path().join("report.json");
    let ratchet_file = tmp.path().join("health_ratchet.toml");
    std::fs::write(&ratchet_file, "schema_version = 1\n\n[metrics]\ndebt = 5\n").unwrap();

    let cfg = FlywheelConfig {
        enabled: true,
        sources: vec![impromptu_flywheel::FlywheelSourceConfig {
            id: "self".to_string(),
            kind: Some("self".to_string()),
            ..Default::default()
        }],
        health: HealthConfig {
            enabled: true,
            suites: vec![HealthSuiteConfig {
                id: "arch".to_string(),
                label: Some("Arch".to_string()),
                kind: HealthSuiteKind::Static,
                check_cmd: vec![
                    "/bin/cat".to_string(),
                    report_file.to_string_lossy().into_owned(),
                ],
                gate: HealthGateMode::Triage,
                ratchet_file: Some("health_ratchet.toml".to_string()),
                working_dir: Some(tmp.path().display().to_string()),
                timeout_secs: Some(10),
                enabled: true,
                ..HealthSuiteConfig::default()
            }],
            ..HealthConfig::default()
        },
        ..FlywheelConfig::default()
    };

    let write_report = |rules: &[(&str, &str, &str)], debt: f64| {
        let violations: Vec<Value> = rules
            .iter()
            .map(|(gate, fp, path)| {
                json!({
                    "gate_id": gate,
                    "severity": "error",
                    "fingerprint": fp,
                    "summary": format!("{gate} at {path}"),
                    "file": path,
                    "line": 1,
                })
            })
            .collect();
        let status = if violations.is_empty() && debt <= 5.0 {
            "pass"
        } else {
            "fail"
        };
        std::fs::write(
            &report_file,
            serde_json::to_string(&json!({
                "schema_version": 1,
                "suite_id": "arch",
                "kind": "arch",
                "status": status,
                "metrics": [{
                    "id": "debt",
                    "label": "Debt",
                    "value": debt,
                    "target": 0.0,
                    "direction": "down",
                }],
                "violations": violations,
            }))
            .unwrap(),
        )
        .unwrap();
    };
    let run_at = |at_ms: i64, rev: u64| {
        let store = store.clone();
        let sys = sys.clone();
        let human = human.clone();
        let cfg = cfg.clone();
        async move {
            let ver = store
                .node_get("state:flywheel.promote_train.state")
                .unwrap()
                .map(|n| n.version);
            store
                .node_put(
                    &sys,
                    impromptu_store::NodePutReq {
                        id: Some("state:flywheel.promote_train.state".into()),
                        tags: vec!["state".into()],
                        body: json!({"last_promoted_rev": rev}),
                        expected_version: ver,
                    },
                )
                .unwrap();
            let req = HealthRunReq {
                suite_id: Some("arch".to_string()),
                only_due: false,
                force: true,
                changed_paths: Vec::new(),
                path_changed_at_ms: std::collections::BTreeMap::new(),
                store_path: None,
            };
            let mut rep = run_health_suites(&store, &human, &cfg, &req, at_ms)
                .await
                .unwrap();
            let auto = reconcile_health_run_report(
                &store,
                &human,
                &cfg,
                Some("arch"),
                at_ms,
                &mut rep,
            )
            .unwrap();
            assert_eq!(
                (rep.results[0].triage_emitted, rep.results[0].triage_resolved),
                (rep.triage_emitted, rep.triage_resolved),
                "per-suite and top-level triage counts must match 1:1"
            );
            (rep, auto)
        }
    };

    let t0: i64 = impromptu_store::epoch_now_ms();
    let snooze_until = t0 + 600_000;

    // Run 1 (fail): emits `G-FLAP:occ-1` (kept Pending), `G-SNOOZE:occ-1` (snoozed), and
    // `ratchet:occ-1` (snoozed).
    write_report(
        &[
            ("G-FLAP", "fp-flap-a", "src/a.rs"),
            ("G-SNOOZE", "fp-snz-1", "src/s1.rs"),
        ],
        8.0,
    );
    let (r1, a1) = run_at(t0, 301).await;
    assert_eq!((r1.triage_emitted, r1.triage_resolved, a1.len()), (3, 0, 0));

    let bid_flap = load_all_bindings(&store)
        .unwrap()
        .into_iter()
        .find(|(_, b)| b.source_item_id == "arch:rule:G-FLAP:occ-1")
        .unwrap()
        .1
        .binding_id;
    let bid_snooze = load_all_bindings(&store)
        .unwrap()
        .into_iter()
        .find(|(_, b)| b.source_item_id == "arch:rule:G-SNOOZE:occ-1")
        .unwrap()
        .1
        .binding_id;
    let bid_ratchet = load_all_bindings(&store)
        .unwrap()
        .into_iter()
        .find(|(_, b)| b.source_item_id == "arch:ratchet:occ-1")
        .unwrap()
        .1
        .binding_id;

    for bid in [&bid_snooze, &bid_ratchet] {
        let (_, b) = load_binding_node(&store, bid).unwrap().unwrap();
        handle_triage_rpc(
            &store,
            &human,
            false,
            &cfg,
            &TriageReq {
                action: TriageAction::Defer,
                binding_id: Some(bid.clone()),
                source_name: None,
                source_item_id: None,
                expected_revision: Some(b.revision_fingerprint),
                executor: None,
                reason: Some("hold for M2".to_string()),
                until_ms: Some(snooze_until),
                status_filter: None,
                caller_principal: None,
            },
        )
        .unwrap();
    }

    // Run 2 (1st clean run): all 3 cards held open; emitted=0, resolved=0.
    write_report(&[], 4.0);
    let (r2, a2) = run_at(t0 + 10_000, 302).await;
    assert_eq!((r2.triage_emitted, r2.triage_resolved, a2.len()), (0, 0, 0));

    // Run 3 (fail again after 1 clean run, with a new file under `G-FLAP`):
    // - `G-FLAP:occ-1` stays the single Pending card (no `occ-2`), refreshed to `fp-flap-b`,
    //   `consecutive_clean_runs == 0`.
    // - `G-SNOOZE:occ-1` and `ratchet:occ-1` stay Deferred with `until_ms == snooze_until` and
    //   their audit trail intact (no `occ-2` leak!).
    // - Both top-level and per-suite `{triage_emitted, triage_resolved} == (0, 0)`.
    write_report(
        &[
            ("G-FLAP", "fp-flap-b", "src/b.rs"),
            ("G-SNOOZE", "fp-snz-1", "src/s1.rs"),
        ],
        9.0,
    );
    let (r3, a3) = run_at(t0 + 20_000, 303).await;
    assert_eq!((r3.triage_emitted, r3.triage_resolved, a3.len()), (0, 0, 0));
    let all_r3 = load_all_bindings(&store).unwrap();
    assert_eq!(all_r3.len(), 3, "zero duplicate occ-2 bindings may remain: {all_r3:?}");

    let (_, b_flap3) = load_binding_node(&store, &bid_flap).unwrap().unwrap();
    assert_eq!(b_flap3.execution_phase, ExecutionPhase::AwaitingTriage);
    assert!(matches!(b_flap3.triage_state, TriageState::Pending { .. }));
    assert_eq!(b_flap3.metadata["consecutive_clean_runs"], 0);
    assert_eq!(b_flap3.metadata["fingerprints"], json!(["fp-flap-b"]));
    assert_eq!(b_flap3.metadata["occurrence"], 1);

    for bid in [&bid_snooze, &bid_ratchet] {
        let (_, b) = load_binding_node(&store, bid).unwrap().unwrap();
        assert_eq!(b.execution_phase, ExecutionPhase::AwaitingTriage);
        assert!(
            matches!(
                b.triage_state,
                TriageState::Deferred {
                    until_ms: Some(u),
                    ref reason,
                    ..
                } if u == snooze_until && reason.as_deref() == Some("hold for M2")
            ),
            "snooze must survive fail->clean(1)->fail intact: {:?}",
            b.triage_state
        );
        assert_eq!(b.triage_audit.len(), 1);
        assert_eq!(b.metadata["consecutive_clean_runs"], 0);
    }

    // Snapshot `open_violations[*].binding_id` and `ratchet_binding_id` are repointed to `occ-1`.
    let snap3 = store
        .node_get("flywheel_health_snapshot:arch")
        .unwrap()
        .unwrap()
        .body;
    assert_eq!(snap3["ratchet_binding_id"], bid_ratchet);
    assert_eq!(snap3["resolved_fingerprints"]["ratchet_open:__metric_ratchet__"], 1);
    for v in snap3["open_violations"].as_array().unwrap() {
        let want = if v["gate_id"] == "G-FLAP" { &bid_flap } else { &bid_snooze };
        assert_eq!(v["binding_id"], *want);
        assert_eq!(v["occurrence"], 1);
    }

    // Runs 4 & 5 (two consecutive clean runs before `snooze_until`):
    // - `G-FLAP:occ-1` auto-resolves on run 5 (`Cancelled`, `count=2, rev=305`).
    // - `G-SNOOZE:occ-1` and `ratchet:occ-1` stay Deferred (snooze still in future).
    write_report(&[], 3.0);
    let (r4, a4) = run_at(t0 + 30_000, 304).await;
    assert_eq!((r4.triage_emitted, r4.triage_resolved, a4.len()), (0, 0, 0));
    let (r5, a5) = run_at(t0 + 40_000, 305).await;
    assert_eq!((r5.triage_emitted, r5.triage_resolved, a5.len()), (0, 1, 1));
    assert_eq!(a5[0].binding_id, bid_flap);
    assert_eq!(a5[0].note, "auto_resolved_clean_runs(count=2, rev=305)");

    // Run 6 (fail again BEFORE `snooze_until`, after 2 clean runs!):
    // - `G-FLAP` genuinely resolved on run 5, so its re-introduction emits fresh `occ-2` (emitted=1).
    // - `G-SNOOZE:occ-1` and `ratchet:occ-1` are STILL before `snooze_until`, so both keep their
    //   active snooze with zero duplicate `occ-2` and `triage_resolved == 0`!
    write_report(
        &[
            ("G-FLAP", "fp-flap-b", "src/b.rs"),
            ("G-SNOOZE", "fp-snz-2", "src/s2.rs"),
        ],
        7.5,
    );
    let (r6, a6) = run_at(t0 + 50_000, 306).await;
    assert_eq!((r6.triage_emitted, r6.triage_resolved, a6.len()), (1, 0, 0));
    let all_r6 = load_all_bindings(&store).unwrap();
    assert_eq!(all_r6.len(), 4, "only G-FLAP gets occ-2; snoozed items stay on occ-1");
    assert_eq!(
        load_binding_node(&store, &bid_flap).unwrap().unwrap().1.execution_phase,
        ExecutionPhase::Cancelled
    );
    assert!(all_r6.iter().any(|(_, b)| {
        b.source_item_id == "arch:rule:G-FLAP:occ-2"
            && b.execution_phase == ExecutionPhase::AwaitingTriage
    }));
    for bid in [&bid_snooze, &bid_ratchet] {
        let (_, b) = load_binding_node(&store, bid).unwrap().unwrap();
        assert_eq!(b.execution_phase, ExecutionPhase::AwaitingTriage);
        assert!(matches!(
            b.triage_state,
            TriageState::Deferred { until_ms: Some(u), .. } if u == snooze_until
        ));
        assert_eq!(b.metadata["consecutive_clean_runs"], 0);
    }

    // Steady-state subsequent fail (run 7, still before `snooze_until`) updates in place with (0, 0),
    // and triage payload reports `pending == 1` (`G-FLAP:occ-2`), `snoozed == 2` (`G-SNOOZE`, `ratchet`).
    let (r7, a7) = run_at(t0 + 60_000, 307).await;
    assert_eq!((r7.triage_emitted, r7.triage_resolved, a7.len()), (0, 0, 0));
    let payload7 = build_triage_list_payload(&store, &cfg, None, None).unwrap();
    assert_eq!(
        payload7["triage_counts"],
        json!({"pending": 1, "fixing": 0, "snoozed": 2, "dismissed": 0})
    );

    // Runs 8 & 9 (two clean runs spanning snooze expiry): all 3 open cards auto-resolve cleanly.
    write_report(&[], 2.0);
    let (r8, a8) = run_at(t0 + 590_000, 308).await;
    assert_eq!((r8.triage_emitted, r8.triage_resolved, a8.len()), (0, 0, 0));
    let (r9, a9) = run_at(snooze_until + 10_000, 309).await;
    assert_eq!((r9.triage_emitted, r9.triage_resolved, a9.len()), (0, 3, 3));
}

#[tokio::test]
async fn views_action_relays_flywheel_triage_cas_external_door_and_multistore() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let views_dir = tmp.path().join("views-plugin");
    let sec_dir = tmp.path().join("secondary");
    std::fs::create_dir_all(&views_dir).unwrap();
    std::fs::create_dir_all(&sec_dir).unwrap();
    std::fs::write(
        views_dir.join("plugin.toml"),
        "name = \"views\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"impromptu-views\"]\nscope = \"store\"\n",
    )
    .unwrap();
    std::fs::write(
        &cfg_path,
        r#"
[plugins.views]
enabled = true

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
"#,
    )
    .unwrap();

    let sec_db = sec_dir.join("store.db");
    let sec_store = impromptu_store::open_store_path(&sec_db).unwrap();
    let s_local = seed_binding(
        &sec_store,
        SeedSpec {
            source_name: "github_issues",
            source_item_id: "201",
            item_kind: SourceItemKind::Issue,
            author: "alice",
            title: "Secondary local issue",
            body: "Local fix",
            url: None,
            head_sha: None,
            snapshot_id: None,
        },
    );
    let mut s_ext_pending = seed_binding(
        &sec_store,
        SeedSpec {
            source_name: "github_issues",
            source_item_id: "202",
            item_kind: SourceItemKind::Issue,
            author: "bob",
            title: "Secondary external pending",
            body: "External dispatch",
            url: None,
            head_sha: None,
            snapshot_id: None,
        },
    );
    s_ext_pending.executor_name = Some("ExternalRunner".to_string());
    commit_binding_cas(&sec_store, &Caller::new("flywheel"), &s_ext_pending, None, None).unwrap();

    let mut s_ext_active = seed_binding(
        &sec_store,
        SeedSpec {
            source_name: "github_issues",
            source_item_id: "203",
            item_kind: SourceItemKind::Issue,
            author: "carol",
            title: "Secondary external active",
            body: "Already running externally",
            url: None,
            head_sha: None,
            snapshot_id: None,
        },
    );
    s_ext_active.executor_name = Some("ExternalRunner".to_string());
    s_ext_active.execution_id = Some("ext-run-203".to_string());
    s_ext_active.triage_state = TriageState::Accepted {
        accepted_by: "human:owner".to_string(),
        accepted_at: epoch_now_ms(),
        accepted_revision: s_ext_active.revision_fingerprint.clone(),
    };
    commit_binding_cas(&sec_store, &Caller::new("flywheel"), &s_ext_active, None, None).unwrap();

    let mut p_local = None;
    let (u, _p_db, p_store) = Ui::start_seeded(
        "views_fw_triage_primary.db",
        |s, _| {
            p_local = Some(seed_binding(
                s,
                SeedSpec {
                    source_name: "github_issues",
                    source_item_id: "101",
                    item_kind: SourceItemKind::Issue,
                    author: "dana",
                    title: "Primary local issue",
                    body: "Primary fix",
                    url: None,
                    head_sha: None,
                    snapshot_id: None,
                },
            ));
        },
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.auth_token = Some("views-fw-secret".to_string());
            cfg.plugin_roots.push(views_dir.clone());
            cfg = cfg
                .with_store("secondary", &sec_db)
                .with_embedded_plugin_assets([impromptu_ui::EmbeddedPluginAssetPack {
                    plugin: "flywheel",
                    assets: impromptu_flywheel::EMBEDDED_UI_ASSETS,
                }]);
            cfg = with_flywheel_plugin(tmp.path(), cfg);
            let fw_dir = tmp.path().join("flywheel-plugin");
            cfg.plugin_roots.retain(|p| p != &fw_dir);
            cfg.builtin_plugin_roots.push(fw_dir);
            cfg
        },
    )
    .await;
    let p_local = p_local.unwrap();
    let orig = format!("http://127.0.0.1:{}", u.addr.port());
    let get_hdrs = [("Authorization", "Bearer views-fw-secret")];
    let post_hdrs = [
        ("Authorization", "Bearer views-fw-secret"),
        ("Origin", orig.as_str()),
        ("Content-Type", "application/json"),
    ];

    // Wait for real flywheel OOP plugin to become ready.
    for _ in 0..80 {
        let r = raw_http(u.addr, "GET", "/api/flywheel/triage?store_id=secondary", &get_hdrs, None).await;
        if r.status == 200 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // Real shipped flywheel.view.json renders secondary's expected_revision and binds it on all 4 triage commands.
    let ren = http_json_with_headers(
        u.addr,
        "GET",
        "/api/views/render?class_id=flywheel.flywheel&store_id=secondary",
        &get_hdrs,
        None,
        200,
    )
    .await;
    let cmds = ren.pointer("/ui_document/commands").and_then(Value::as_array).unwrap();
    for cid in ["act.triage_accept", "act.triage_defer", "act.triage_reject", "act.triage_reopen"] {
        let cmd = cmds.iter().find(|c| c["id"] == cid).unwrap_or_else(|| panic!("missing {cid}"));
        assert_eq!(
            cmd.pointer("/op/call/args/expected_revision/$ref"),
            Some(&json!("form.selected.expected_revision")),
            "{cid} must bind expected_revision: {cmd}",
        );
    }
    let attn = ren.pointer("/ui_document/form/src_attention/default").and_then(Value::as_array).unwrap();
    let row = attn.iter().find(|r| r["binding_id"] == s_local.binding_id).expect("s_local in secondary render");
    let rendered_rev = row["expected_revision"].as_str().expect("expected_revision on attention row").to_string();
    assert_eq!(rendered_rev, s_local.revision_fingerprint);

    // Missing and stale expected_revision fail closed (400 / 409) without server-side auto-fill.
    let missing = raw_http(
        u.addr,
        "POST",
        "/api/views/action?store_id=secondary",
        &post_hdrs,
        Some(&json!({
            "class_id": "flywheel.flywheel", "method": "flywheel.triage.accept", "door": "two-way",
            "args": { "binding_id": s_local.binding_id },
        }).to_string()),
    )
    .await;
    assert_eq!(missing.status, 400, "{}", missing.body());
    let stale = http_json_with_headers(
        u.addr,
        "POST",
        "/api/views/action?store_id=secondary",
        &post_hdrs,
        Some(&json!({
            "class_id": "flywheel.flywheel", "method": "flywheel.triage.accept", "door": "two-way",
            "args": { "binding_id": s_local.binding_id, "expected_revision": "stale-rev" },
        })),
        409,
    )
    .await;
    assert_eq!(stale["code"], "revision_conflict");

    // All 4 triage actions succeed end-to-end on secondary using the rendered expected_revision.
    for (act, expect_state) in [
        ("defer", "deferred"),
        ("reopen", "pending"),
        ("reject", "rejected"),
        ("reopen", "pending"),
        ("accept", "accepted"),
    ] {
        let out = http_json_with_headers(
            u.addr,
            "POST",
            "/api/views/action?store_id=secondary",
            &post_hdrs,
            Some(&json!({
                "class_id": "flywheel.flywheel",
                "method": format!("flywheel.triage.{act}"),
                "door": "two-way",
                "args": { "binding_id": s_local.binding_id, "expected_revision": rendered_rev },
            })),
            200,
        )
        .await;
        assert_eq!(out["item"]["triage_status"], expect_state, "{act}: {out}");
        assert_eq!(
            load_binding_node(&sec_store, &s_local.binding_id).unwrap().unwrap().1.triage_state.status_str(),
            expect_state,
        );
    }
    assert_eq!(
        load_binding_node(&p_store, &p_local.binding_id).unwrap().unwrap().1.triage_state.status_str(),
        "pending",
    );

    // External-executor accept and active reject block unconfirmed/offline two-way and succeed when confirmed one-way.
    for (method, bid, rev, before, after) in [
        ("flywheel.triage.accept", &s_ext_pending.binding_id, &s_ext_pending.revision_fingerprint, "pending", "accepted"),
        ("flywheel.triage.reject", &s_ext_active.binding_id, &s_ext_active.revision_fingerprint, "accepted", "rejected"),
    ] {
        let off = raw_http(
            u.addr, "POST", "/api/views/action?store_id=secondary", &post_hdrs,
            Some(&json!({
                "class_id": "flywheel.flywheel", "method": method, "door": "two-way", "offline": true,
                "args": { "binding_id": bid, "expected_revision": rev },
            }).to_string()),
        ).await;
        assert_eq!(off.status, 403, "{method} offline: {}", off.body());
        assert!(off.body().contains("E_OFFLINE_ONE_WAY"), "{}", off.body());

        let tw = raw_http(
            u.addr, "POST", "/api/views/action?store_id=secondary", &post_hdrs,
            Some(&json!({
                "class_id": "flywheel.flywheel", "method": method, "door": "two-way",
                "args": { "binding_id": bid, "expected_revision": rev },
            }).to_string()),
        ).await;
        assert_eq!(tw.status, 403, "{method} two-way: {}", tw.body());
        assert!(tw.body().contains("E_CAPABILITY_DENIED"), "{}", tw.body());
        assert_eq!(load_binding_node(&sec_store, bid).unwrap().unwrap().1.triage_state.status_str(), before);

        let ok = http_json_with_headers(
            u.addr, "POST", "/api/views/action?store_id=secondary", &post_hdrs,
            Some(&json!({
                "class_id": "flywheel.flywheel", "method": method, "door": "one-way", "confirmed": true,
                "args": { "binding_id": bid, "expected_revision": rev },
            })),
            200,
        ).await;
        assert_eq!(ok["receipt"]["door"], "one_way", "{method}: {ok}");
        assert_eq!(load_binding_node(&sec_store, bid).unwrap().unwrap().1.triage_state.status_str(), after);
    }

    // Switching active store to secondary still routes explicit ?store_id=default action to primary.
    let sw = raw_http(
        u.addr, "POST", "/api/store", &post_hdrs,
        Some(&json!({ "path": sec_db.to_string_lossy() }).to_string()),
    ).await;
    assert_eq!(sw.status, 200, "switch store: {}", sw.body());
    let p_def = http_json_with_headers(
        u.addr, "POST", "/api/views/action?store_id=default", &post_hdrs,
        Some(&json!({
            "class_id": "flywheel.flywheel", "method": "flywheel.triage.defer", "door": "two-way",
            "args": { "binding_id": p_local.binding_id, "expected_revision": p_local.revision_fingerprint },
        })),
        200,
    ).await;
    assert_eq!(p_def["item"]["triage_status"], "deferred");
    assert_eq!(
        load_binding_node(&p_store, &p_local.binding_id).unwrap().unwrap().1.triage_state.status_str(),
        "deferred",
    );
}

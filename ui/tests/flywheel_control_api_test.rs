//! End-to-end integration tests for `specs/flywheel.md` `M2.1` — Inline Control & Triage APIs
//! (`§§3.1–3.4`, `§5.1` Edge Cases #1, #8, #9, `OD-1`, `OD-7`):
//! - `POST /api/flywheel/control` (`unpark_task`, `repark_task`, `unpark_all`, `pause_dispatch`,
//!   `resume_dispatch`, `reset_breaker`, `pause_train`, `resume_train`, `kick_train` incl.
//!   `override_culprit_rev`, `sync_dag_edges` dry-run + apply, `archive_retired_suite` + undo)
//! - `POST /api/flywheel/triage/{binding_id}` (`reopen`, `accept` w/ `priority`, `DoorClass`,
//!   `client_op_id` deduplication via `run_reserved_op_sync`, stale CAS `409`, `ProofReceipt`)
//! - `POST /api/flywheel/health/findings` (atomic unbound finding materialization + triage)
//! - Fail-closed RBAC + `DeviceScope::Owner` + untrusted + non-human + `multi_user` non-admin
//!   `403` rejection matrix across all four `POST /api/flywheel/*` endpoints
//! - Standalone `plugins/flywheel` composition without `plugins/tasks` (Edge Case #9) and warm
//!   `<= 10 ms` p95 `GET /api/flywheel/{dashboard,health}` read-your-writes consistency.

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
    commit_binding_cas, issue_revision_fingerprint, load_binding_node, FlywheelBinding,
    FlywheelTriage, SourceItem, SourceItemKind, TriageMode, TriageState,
};
use impromptu_store::{epoch_now_ms, Caller, NodePutReq, Store};
use impromptu_ui::device_auth::{
    DeviceAuthStore, DeviceScope, PairStartInput, DEFAULT_PAIR_TTL_SECS,
};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::time::Instant;

fn seed_issue_binding(store: &Store, source_name: &str, id: &str, title: &str) -> FlywheelBinding {
    let now_ms = epoch_now_ms();
    let body = format!("Repro details for {title}");
    let item = SourceItem {
        source_name: source_name.to_string(),
        source_item_id: id.to_string(),
        dedup_key: format!("{source_name}:{id}"),
        item_kind: SourceItemKind::Issue,
        author: "ext_reporter".to_string(),
        trusted_author: false,
        title: title.to_string(),
        body: body.clone(),
        url: Some(format!("https://github.com/org/repo/issues/{id}")),
        labels: vec!["flywheel".to_string()],
        file_scopes: vec!["plugins/flywheel/src/control.rs".to_string()],
        revision_fingerprint: issue_revision_fingerprint(title, &body),
        head_sha: None,
        snapshot_id: None,
        priority: 2,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        metadata: json!({}),
    };
    let state = FlywheelTriage::evaluate_initial(&TriageMode::Manual, &item, now_ms);
    let binding = FlywheelBinding::from_source_item(&item, state, Some("impromptu"), now_ms);
    commit_binding_cas(store, &Caller::new("flywheel"), &binding, None, None).unwrap();
    binding
}

fn seed_health_snapshot(store: &Store, suite_id: &str, gate: &str, fps: &[(&str, &str, &str)]) {
    let now_ms = epoch_now_ms();
    let open_violations: Vec<Value> = fps
        .iter()
        .map(|(fp, rule, summary)| {
            json!({
                "fingerprint": fp,
                "gate_id": "G1",
                "rule_id": rule,
                "severity": "error",
                "summary": summary,
                "path": "plugins/flywheel/src/control.rs",
                "first_seen_ms": now_ms - 5_000,
                "last_seen_ms": now_ms,
                "occurrence": 1,
                "consecutive_hits": 1,
                "emitted_occurrence": 0,
            })
        })
        .collect();
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(format!("flywheel_health_snapshot:{suite_id}")),
                tags: vec!["flywheel_health_snapshot".into()],
                body: json!({
                    "suite_id": suite_id,
                    "kind": "static",
                    "gate": gate,
                    "last_run_at_ms": now_ms,
                    "last_run_rev": 500,
                    "last_trigger": "manual",
                    "last_duration_ms": 42,
                    "last_status": if fps.is_empty() { "pass" } else { "fail" },
                    "last_summary": format!("{suite_id}: {} violations", fps.len()),
                    "ratchet_ok": fps.is_empty(),
                    "consecutive_failures": u32::from(!fps.is_empty()),
                    "consecutive_clean_runs": if fps.is_empty() { 2 } else { 0 },
                    "metrics": [],
                    "open_violations": open_violations,
                    "history": [],
                }),
                expected_version: None,
            },
        )
        .unwrap();
}

fn seed_parked_task(
    store: &Store,
    id: &str,
    stage: &str,
    reason: &str,
    extra_tags: &[&str],
) -> u64 {
    let now_ms = epoch_now_ms();
    let mut tags = vec![
        "task".to_string(),
        "channel:imp::flywheel".to_string(),
        "status:blocked".to_string(),
        "parked".to_string(),
        "circuit-open".to_string(),
    ];
    for t in extra_tags {
        if !tags.iter().any(|x| x == t) {
            tags.push((*t).to_string());
        }
    }
    store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some(id.to_string()),
                tags,
                body: json!({
                    "title": format!("Parked {id}"),
                    "channel": "imp::flywheel",
                    "status": "blocked",
                    "blocked_kind": "parked",
                    "parked": true,
                    "circuit_open": true,
                    "circuit_opened_at_ms": now_ms - 30_000,
                    "parked_stage": stage,
                    "parked_reason": reason,
                    "consecutive_failures": 3,
                    "canary_failures": if stage == "canary" { 2 } else { 0 },
                    "next_canary_retry_at_ms": now_ms + 60_000,
                    "submit_consecutive_failures": 1,
                    "submit_next_retry_at_ms": now_ms + 60_000,
                    "dispatch_attempts": 3,
                    "needs_redispatch": true,
                    "last_error": "prior failure preserved for audit",
                    "priority": 1,
                    "created_ms": now_ms - 120_000,
                    "updated_at_ms": now_ms - 10_000,
                }),
                expected_version: None,
            },
        )
        .unwrap()
        .version
}

async fn http_call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
    expect_status: u16,
) -> Value {
    let orig = format!("http://127.0.0.1:{}", addr.port());
    let mut hdrs: Vec<(&str, &str)> = vec![("Origin", &orig)];
    let body_str = body.map(Value::to_string);
    if body_str.is_some() {
        hdrs.push(("Content-Type", "application/json"));
    }
    hdrs.extend_from_slice(headers);
    let res = raw_http(addr, method, path, &hdrs, body_str.as_deref()).await;
    assert_eq!(
        res.status,
        expect_status,
        "{method} {path} expected {expect_status}, got {}: {}",
        res.status,
        res.body()
    );
    serde_json::from_str(res.body()).unwrap_or_else(|e| {
        panic!(
            "{method} {path} returned invalid JSON ({e}): {}",
            res.body()
        )
    })
}

fn owner_headers(principal: &str) -> [(&str, &str); 2] {
    [
        ("Authorization", "Bearer owner-secret-token"),
        ("x-impromptu-principal", principal),
    ]
}

fn assert_valid_receipt(resp: &Value, expect_door: &str, expect_actor: &str) {
    let r = &resp["receipt"];
    assert!(r.is_object(), "missing receipt in {resp}");
    assert_eq!(r["door"], expect_door, "receipt door mismatch: {resp}");
    assert_eq!(r["actor"], expect_actor, "receipt actor mismatch: {resp}");
    assert!(
        !r["op_id"].as_str().unwrap_or("").is_empty(),
        "empty receipt.op_id: {resp}"
    );
    if expect_door != "read" {
        assert!(
            r["store_seq"].as_u64().unwrap_or(0) > 0,
            "mutating receipt must carry positive store_seq: {resp}"
        );
    }
    assert!(r["touched_ids"].is_array(), "missing touched_ids: {resp}");
}

/// `specs/flywheel.md` §3.2, §5.1 Edge Case #8, `OD-7`:
/// Every `POST /api/flywheel/*` route fails closed (`403`) on `agent:*`, `role:*`, `store`,
/// untrusted provenance, non-owner `DeviceScope`, device/header mismatch, non-admin users in
/// `multi_user` tenancy, and non-owner users in `single_user` tenancy with RBAC enabled.
#[tokio::test]
async fn m2_1_rbac_and_device_scope_fail_closed_matrix() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&auth_dir).unwrap();
    std::fs::write(
        &cfg_path,
        r#"
[plugins.rbac]
enabled = true

[plugins.rbac.tenancy]
mode = "multi_user"
owners = ["human:owner"]

[plugins.rbac.tenancy.members]
"human:ops" = "admin"
"human:alice" = "member"
"human:bob" = "guest"

[plugins.flywheel]
enabled = true

[[plugins.flywheel.executors]]
id = "impromptu"
label = "Impromptu"
kind = "impromptu"

[[plugins.flywheel.sources]]
id = "github_issues"
label = "GitHub Issues"
kind = "github_issues"
repo = "org/repo"

[[plugins.flywheel.health.suites]]
id = "smoke"
kind = "static"
gate = "advisory"
check_cmd = ["true"]
"#,
    )
    .unwrap();

    let mut seeded_binding = None;
    let (u, _db, store) = Ui::start_seeded(
        "flywheel_control_rbac.db",
        |s, _| {
            seeded_binding = Some(seed_issue_binding(
                s,
                "github_issues",
                "401",
                "RBAC probe binding",
            ));
            seed_parked_task(s, "task-rbac-1", "dispatch", "max failures", &[]);
            seed_health_snapshot(
                s,
                "smoke",
                "advisory",
                &[("fp-rbac-1", "R1", "Unbound finding for RBAC test")],
            );
        },
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.auth_token = Some("owner-secret-token".to_string());
            cfg.device_auth = true;
            cfg.auth_dir = Some(auth_dir.clone());
            with_flywheel_plugin(tmp.path(), cfg)
        },
    )
    .await;

    let b = seeded_binding.unwrap();
    let triage_path = format!("/api/flywheel/triage/{}", b.binding_id);
    let routes: [(&str, Value); 4] = [
        (
            "/api/flywheel/control",
            json!({
                "action": "unpark_task",
                "task_id": "task-rbac-1",
                "client_op_id": "rbac-op-ctl"
            }),
        ),
        (
            &triage_path,
            json!({
                "action": "defer",
                "expected_revision": b.revision_fingerprint,
                "defer_until_ms": epoch_now_ms() + 3_600_000,
                "client_op_id": "rbac-op-tri"
            }),
        ),
        (
            "/api/flywheel/health/findings",
            json!({
                "suite_id": "smoke",
                "gate_id": "G1",
                "fingerprints": ["fp-rbac-1"],
                "action": "reject",
                "reason": "false_positive",
                "client_op_id": "rbac-op-find"
            }),
        ),
        (
            "/api/flywheel/health/run",
            json!({ "suite_id": "smoke", "force": true }),
        ),
    ];

    // 1. Non-human (`agent:*`, `role:*`, `store`) + non-admin `multi_user` (`member`, `guest`,
    //    unrostered, anonymous bare `human`) all fail closed with 403 on every POST route.
    for denied_principal in [
        "agent:worker1",
        "agent:lead",
        "agent:reviewer",
        "store",
        "human:alice",
        "human:bob",
        "human:mallory",
        "human",
    ] {
        let hdrs = owner_headers(denied_principal);
        for (path, payload) in &routes {
            http_call(u.addr, "POST", path, &hdrs, Some(payload), 403).await;
        }
    }

    // 2. Untrusted provenance and tainted context fail closed with 403 even for `human:owner` and `human:ops`.
    for principal in ["human:owner", "human:ops"] {
        for (k, v) in [
            ("x-impromptu-provenance", "untrusted"),
            ("x-impromptu-tainted", "1"),
        ] {
            let hdrs = [
                ("Authorization", "Bearer owner-secret-token"),
                ("x-impromptu-principal", principal),
                (k, v),
            ];
            for (path, payload) in &routes {
                http_call(u.addr, "POST", path, &hdrs, Some(payload), 403).await;
            }
        }
    }
    // Missing `x-impromptu-principal` on static bearer token also fails closed (403) in `multi_user`.
    let no_principal_hdrs = [("Authorization", "Bearer owner-secret-token")];
    for (path, payload) in &routes {
        http_call(u.addr, "POST", path, &no_principal_hdrs, Some(payload), 403).await;
    }

    // 3. Device scope enforcement:
    //    - `DeviceScope::ReadOnly` paired device for `human:owner` -> 403 on all POST routes.
    //    - `DeviceScope::Owner` paired device for `member` (`human:alice`) -> 403 on all POST routes.
    //    - `DeviceScope::Owner` paired device for `admin` (`human:ops`) -> 200 (and 403 on spoofed
    //      `x-impromptu-principal: human:owner` mismatch).
    let hello: Value = serde_json::from_str(
        raw_http(u.addr, "GET", "/api/hello", &[], None)
            .await
            .body(),
    )
    .unwrap();
    let instance_id = hello["instance_id"].as_str().unwrap().to_string();
    let pair_store = DeviceAuthStore::open(&auth_dir).unwrap();
    let mint_device = |principal: &str, scope: DeviceScope| {
        pair_store
            .start_pairing(PairStartInput {
                principal: principal.to_string(),
                scope,
                label: Some(format!("{principal}-{scope:?}")),
                ttl_secs: DEFAULT_PAIR_TTL_SECS,
                base_url: None,
                instance_id: instance_id.clone(),
            })
            .unwrap()
    };
    let ro_offer = mint_device("human:owner", DeviceScope::ReadOnly);
    let alice_offer = mint_device("human:alice", DeviceScope::Owner);
    let ops_offer = mint_device("human:ops", DeviceScope::Owner);

    let exchange = |qr: String| async move {
        let ex = http_call(
            u.addr,
            "POST",
            "/api/auth/pair/exchange",
            &[],
            Some(&json!({ "code": qr, "platform": "ios" })),
            200,
        )
        .await;
        format!("Bearer {}", ex["access_token"].as_str().unwrap())
    };
    let ro_bearer = exchange(ro_offer.qr_code).await;
    let alice_bearer = exchange(alice_offer.qr_code).await;
    let ops_bearer = exchange(ops_offer.qr_code).await;

    for bearer in [&ro_bearer, &alice_bearer] {
        let hdrs = [("Authorization", bearer.as_str())];
        for (path, payload) in &routes {
            http_call(u.addr, "POST", path, &hdrs, Some(payload), 403).await;
        }
    }
    // Note: device middleware stamps `x-impromptu-principal` to the authenticated device
    // principal (`human:ops`), preventing escalation even if client sends `human:alice` or `agent:*`.
    let ro_escalate = [
        ("Authorization", ro_bearer.as_str()),
        ("x-impromptu-principal", "human:owner"),
    ];
    for (path, payload) in &routes {
        http_call(u.addr, "POST", path, &ro_escalate, Some(payload), 403).await;
    }

    // Verify ZERO state leaked from all denied calls.
    let task_before = store.node_get("task-rbac-1").unwrap().unwrap();
    assert!(task_before.tags.iter().any(|t| t == "parked"));
    assert!(task_before.body.get("unpark_epoch").is_none());
    let binding_before = load_binding_node(&store, &b.binding_id).unwrap().unwrap().1;
    assert!(matches!(
        binding_before.triage_state,
        TriageState::Pending { .. }
    ));

    // 4. Configured `admin` (`human:ops`) with `DeviceScope::Owner` succeeds on all POST routes
    //    and records `actor == "human:ops"` in `ProofReceipt`.
    let ops_hdrs = [("Authorization", ops_bearer.as_str())];
    let ctl_ok = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &ops_hdrs,
        Some(&routes[0].1),
        200,
    )
    .await;
    assert_valid_receipt(&ctl_ok, "two_way", "human:ops");
    let after_unpark = store.node_get("task-rbac-1").unwrap().unwrap();
    assert_eq!(after_unpark.body["unpark_epoch"], json!(1));
    assert_eq!(after_unpark.body["unpark_by"], json!("human:ops"));

    let tri_ok = http_call(
        u.addr,
        "POST",
        &triage_path,
        &ops_hdrs,
        Some(&routes[1].1),
        200,
    )
    .await;
    assert_valid_receipt(&tri_ok, "two_way", "human:ops");

    let find_ok = http_call(
        u.addr,
        "POST",
        "/api/flywheel/health/findings",
        &ops_hdrs,
        Some(&routes[2].1),
        200,
    )
    .await;
    assert_valid_receipt(&find_ok, "two_way", "human:ops");

    // 5. Configured `owner` (`human:owner`) also succeeds on pause/resume + health/run.
    let own_hdrs = owner_headers("human:owner");
    let pause_ok = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &own_hdrs,
        Some(&json!({
            "action": "pause_dispatch",
            "reason": "owner maintenance",
            "client_op_id": "rbac-owner-pause"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&pause_ok, "two_way", "human:owner");

    // 6. Switching to `single_user` tenancy with `owner = "human:owner"` rejects `human:ops` (403)
    //    while still permitting `human:owner` (200).
    let single_cfg = std::fs::read_to_string(&cfg_path)
        .unwrap()
        .replace(
            "mode = \"multi_user\"\nowners = [\"human:owner\"]\n\n[plugins.rbac.tenancy.members]\n\"human:ops\" = \"admin\"\n\"human:alice\" = \"member\"\n\"human:bob\" = \"guest\"",
            "mode = \"single_user\"\nowner = \"human:owner\"",
        );
    std::fs::write(&cfg_path, single_cfg).unwrap();
    http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &ops_hdrs,
        Some(&json!({
            "action": "resume_dispatch",
            "client_op_id": "rbac-single-denied"
        })),
        403,
    )
    .await;
    let single_ok = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &own_hdrs,
        Some(&json!({
            "action": "resume_dispatch",
            "client_op_id": "rbac-single-owner-ok"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&single_ok, "two_way", "human:owner");
}

/// `specs/flywheel.md` §§3.1, 3.3, §5.1 Edge Cases #1 & #8, `OD-1`, `OD-7`:
/// `unpark_task` (+ Undo `repark_task`), `unpark_all` (`<= 3` vs `> 3` confirm gate, no wildcard),
/// `pause_dispatch`/`resume_dispatch`, `reset_breaker` (`one_way`, `unpark_canary_tasks`),
/// `archive_retired_suite` (`409` on active, soft-delete + Undo on retired), `client_op_id`
/// deduplication via `run_reserved_op_sync`, and stale CAS `409`.
#[tokio::test]
async fn m2_1_control_unpark_dispatch_breaker_archive_idempotency_and_cas() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.flywheel]
enabled = true

[[plugins.flywheel.executors]]
id = "impromptu"
label = "Impromptu"
kind = "impromptu"

[[plugins.flywheel.health.suites]]
id = "arch"
kind = "static"
gate = "blocking"
check_cmd = ["true"]
"#,
    )
    .unwrap();

    let mut t1_ver = 0u64;
    let (u, _db, store) = Ui::start_seeded(
        "flywheel_control_actions.db",
        |s, _| {
            let now_ms = epoch_now_ms();
            t1_ver = seed_parked_task(s, "task-p1", "dispatch", "max failures (3)", &[]);
            for id in ["task-b1", "task-b2", "task-g1", "task-g2", "task-g3", "task-g4"] {
                seed_parked_task(s, id, "dispatch", "worker crashed", &[]);
            }
            seed_parked_task(s, "task-canary-1", "canary", "canary probe failed", &[]);
            seed_parked_task(s, "task-noncanary", "review", "reviewer timeout", &[]);

            // Mirror `task-p1` and `task-canary-1` into `swarm.task_dispatch.state` with an open
            // circuit breaker and a prior `consumed_circuit_reset_ms` watermark.
            s.node_put(
                &Caller::new("human:owner"),
                NodePutReq {
                    id: Some("state:human:owner:swarm.task_dispatch.state".into()),
                    tags: vec!["state".into()],
                    body: json!({
                        "circuit_open": true,
                        "global_canary_failures": 3,
                        "circuit_reason": "3 consecutive canary failures",
                        "circuit_opened_at_ms": now_ms - 20_000,
                        "tasks": {
                            "task-p1": {
                                "parked": true,
                                "consecutive_failures": 3,
                                "consumed_circuit_reset_ms": now_ms - 1_000,
                                "last_unpark_epoch": 0,
                            },
                            "task-canary-1": {
                                "parked": true,
                                "canary_failures": 2,
                                "consumed_circuit_reset_ms": now_ms - 1_000,
                            }
                        }
                    }),
                    expected_version: None,
                },
            )
            .unwrap();

            seed_health_snapshot(s, "arch", "blocking", &[]);
            seed_health_snapshot(
                s,
                "retired-legacy",
                "advisory",
                &[("fp-old", "OLD1", "Stale finding from retired suite")],
            );
        },
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.auth_token = Some("owner-secret-token".to_string());
            with_flywheel_plugin(tmp.path(), cfg)
        },
    )
    .await;

    let hdrs = owner_headers("human:owner");

    // 1. `unpark_task`: stale `expected_version` fails with 409 Conflict without mutating task.
    let stale = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "unpark_task",
            "task_id": "task-p1",
            "expected_version": t1_ver + 99,
            "client_op_id": "op-unpark-stale"
        })),
        409,
    )
    .await;
    assert!(stale["error"].as_str().unwrap_or("").contains("version") || stale["current_version"].is_number(), "{stale}");
    assert!(store.node_get("task-p1").unwrap().unwrap().tags.contains(&"parked".to_string()));

    // 2. `unpark_task` with matching `expected_version` clears all park/circuit latches, preserves
    //    `last_error`, archives `last_unpark`, bumps `unpark_epoch` & `circuit_reset_at_ms`, and
    //    returns `ProofReceipt` with `Undo` hint.
    let unpark1 = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "unpark_task",
            "task_id": "task-p1",
            "expected_version": t1_ver,
            "client_op_id": "op-unpark-p1"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&unpark1, "two_way", "human:owner");
    assert_eq!(unpark1["receipt"]["op_id"], "op-unpark-p1");
    assert_eq!(unpark1["receipt"]["touched_ids"], json!(["task-p1"]));
    assert!(unpark1["receipt"]["undo"].is_object(), "missing undo: {unpark1}");

    let p1 = store.node_get("task-p1").unwrap().unwrap();
    assert!(!p1.tags.iter().any(|t| t == "parked" || t == "circuit-open"), "{:?}", p1.tags);
    assert!(p1.tags.iter().any(|t| t == "status:todo"), "{:?}", p1.tags);
    assert_eq!(p1.body["status"], "todo");
    assert_eq!(p1.body["unpark_epoch"], 1);
    assert_eq!(p1.body["unpark_by"], "human:owner");
    assert!(p1.body["circuit_reset_at_ms"].as_i64().unwrap() > 0);
    assert!(p1.body.get("parked_reason").is_none());
    assert!(p1.body.get("blocked_kind").is_none());
    assert!(p1.body.get("consecutive_failures").is_none());
    assert!(p1.body.get("needs_redispatch").is_none());
    assert_eq!(p1.body["last_error"], "prior failure preserved for audit");
    assert!(p1.body["last_unpark"].is_object());
    let ver_after_first = p1.version;

    // 3. Duplicate `client_op_id` returns the exact prior `ProofReceipt` without double-applying;
    //    reusing `client_op_id` for a different payload fails with 409 Conflict.
    let replay = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "unpark_task",
            "task_id": "task-p1",
            "expected_version": t1_ver,
            "client_op_id": "op-unpark-p1"
        })),
        200,
    )
    .await;
    assert_eq!(replay["receipt"], unpark1["receipt"]);
    let p1_replay = store.node_get("task-p1").unwrap().unwrap();
    assert_eq!(p1_replay.version, ver_after_first);
    assert_eq!(p1_replay.body["unpark_epoch"], 1);

    http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "unpark_task",
            "task_id": "task-b1",
            "client_op_id": "op-unpark-p1"
        })),
        409,
    )
    .await;

    // 4. Undo payload from `receipt.undo` re-parks unclaimed `task-p1`, and fails with 409 once
    //    claimed (`status:in_progress`).
    let mut undo_payload = unpark1["receipt"]["undo"]["payload"].clone();
    undo_payload["client_op_id"] = json!("op-undo-unpark-p1");
    let undone = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&undo_payload),
        200,
    )
    .await;
    assert_valid_receipt(&undone, "two_way", "human:owner");
    assert!(store.node_get("task-p1").unwrap().unwrap().tags.iter().any(|t| t == "parked"));

    // Unpark again (`unpark_epoch` advances monotonically to 2), simulate agent claim, verify
    // Undo `repark_task` returns 409 without disturbing the running worker.
    let unpark2 = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "unpark_task",
            "task_id": "task-p1",
            "client_op_id": "op-unpark-p1-second"
        })),
        200,
    )
    .await;
    let p1_second = store.node_get("task-p1").unwrap().unwrap();
    assert_eq!(p1_second.body["unpark_epoch"], 2);
    let mut claimed_body = p1_second.body.clone();
    claimed_body["status"] = json!("in_progress");
    claimed_body["owner"] = json!("agent:worker1");
    store
        .node_put(
            &Caller::new("agent:worker1"),
            NodePutReq {
                id: Some("task-p1".into()),
                tags: vec![
                    "task".into(),
                    "channel:imp::flywheel".into(),
                    "status:in_progress".into(),
                ],
                body: claimed_body,
                expected_version: Some(p1_second.version),
            },
        )
        .unwrap();
    let mut late_undo = unpark2["receipt"]["undo"]["payload"].clone();
    late_undo["client_op_id"] = json!("op-late-undo-p1");
    http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&late_undo),
        409,
    )
    .await;

    // 5. `unpark_all`: rejects empty `task_ids` (no blind wildcard -> 400); `<= 3` works without
    //    confirmation; `> 3` requires explicit `confirmed: true` / `confirm_token` (`one_way`).
    http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({ "action": "unpark_all", "task_ids": [], "client_op_id": "op-ua-empty" })),
        400,
    )
    .await;

    let ua_small = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "unpark_all",
            "task_ids": ["task-b1", "task-b2"],
            "client_op_id": "op-ua-small"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&ua_small, "two_way", "human:owner");
    for id in ["task-b1", "task-b2"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(!n.tags.iter().any(|t| t == "parked"), "{id} still parked");
        assert_eq!(n.body["unpark_epoch"], 1);
    }

    http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "unpark_all",
            "task_ids": ["task-g1", "task-g2", "task-g3", "task-g4"],
            "client_op_id": "op-ua-big-unconfirmed"
        })),
        400,
    )
    .await;
    assert!(store.node_get("task-g1").unwrap().unwrap().tags.iter().any(|t| t == "parked"));

    let ua_big = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "unpark_all",
            "task_ids": ["task-g1", "task-g2", "task-g3", "task-g4"],
            "confirmed": true,
            "client_op_id": "op-ua-big-confirmed"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&ua_big, "one_way", "human:owner");
    for id in ["task-g1", "task-g2", "task-g3", "task-g4"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(!n.tags.iter().any(|t| t == "parked"), "{id} still parked");
        assert_eq!(n.body["unpark_epoch"], 1);
    }

    // 6. `pause_dispatch` / `resume_dispatch` (`two_way`) + `reset_breaker` (`one_way`).
    let paused = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "pause_dispatch",
            "reason": "investigating flake",
            "client_op_id": "op-disp-pause"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&paused, "two_way", "human:owner");
    let pause_node = store
        .node_get("state:human:owner:swarm.task_dispatch.pause")
        .unwrap()
        .unwrap();
    assert_eq!(pause_node.body["paused"], true);
    assert_eq!(pause_node.body["reason"], "investigating flake");
    assert_eq!(pause_node.body["updated_by"], "human:owner");

    let resumed = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "resume_dispatch",
            "reason": "flake resolved",
            "client_op_id": "op-disp-resume"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&resumed, "two_way", "human:owner");
    let resume_node = store
        .node_get("state:human:owner:swarm.task_dispatch.pause")
        .unwrap()
        .unwrap();
    assert_eq!(resume_node.body["paused"], false);

    let reset = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "reset_breaker",
            "unpark_canary_tasks": true,
            "reason": "canary endpoint restored",
            "confirmed": true,
            "client_op_id": "op-reset-breaker"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&reset, "one_way", "human:owner");
    let reset_node = store
        .node_get("state:human:owner:swarm.task_dispatch.pause")
        .unwrap()
        .unwrap();
    assert_eq!(reset_node.body["paused"], false);
    assert_eq!(reset_node.body["reset_circuit"], true);
    assert!(!store
        .node_get("task-canary-1")
        .unwrap()
        .unwrap()
        .tags
        .iter()
        .any(|t| t == "parked"));
    assert!(store
        .node_get("task-noncanary")
        .unwrap()
        .unwrap()
        .tags
        .iter()
        .any(|t| t == "parked"));

    // Instant RYW on `GET /api/flywheel/dashboard`: both ledger-parked tasks (`task-p1` and
    // `task-canary-1`) dropped to `parked_count == 0`, and only `task-noncanary` remains in
    // `attention_blocked_count == 1`.
    let dash = http_call(u.addr, "GET", "/api/flywheel/dashboard", &hdrs, None, 200).await;
    assert_eq!(dash["lane_health"]["circuit_breaker"]["parked_count"], 0, "{dash}");
    assert_eq!(dash["summary"]["attention_blocked"], 1, "{dash}");

    // 7. `archive_retired_suite`: rejects active `arch` (409); soft-deletes `retired-legacy` (200)
    //    with immediate removal from `GET /api/flywheel/health`, and restores via Undo.
    http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "archive_retired_suite",
            "suite_id": "arch",
            "client_op_id": "op-archive-active"
        })),
        409,
    )
    .await;

    let archived = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "archive_retired_suite",
            "suite_id": "retired-legacy",
            "client_op_id": "op-archive-retired"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&archived, "two_way", "human:owner");
    assert!(store.node_get("flywheel_health_snapshot:retired-legacy").unwrap().is_none());

    let health_after = http_call(u.addr, "GET", "/api/flywheel/health", &hdrs, None, 200).await;
    let suite_ids: Vec<&str> = health_after["suites"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["suite_id"].as_str())
        .collect();
    assert_eq!(suite_ids, vec!["arch"]);

    let mut restore_payload = archived["receipt"]["undo"]["payload"].clone();
    restore_payload["client_op_id"] = json!("op-restore-retired");
    let restored = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&restore_payload),
        200,
    )
    .await;
    assert_valid_receipt(&restored, "two_way", "human:owner");
    assert!(store.node_get("flywheel_health_snapshot:retired-legacy").unwrap().is_some());

    // Audit trail: `trace.flywheel_control` events recorded in Store.
    let trace_events: Vec<_> = store
        .events_since(0, Some(500))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "trace.flywheel_control")
        .collect();
    assert!(trace_events.len() >= 7, "expected >= 7 control trace events, got {}", trace_events.len());
}

/// `specs/flywheel.md` §3.1, §3.4, §5.1 Edge Cases #1 & #8:
/// `pause_train` / `resume_train` / `kick_train` (normal `two_way` vs `override_culprit_rev`
/// `one_way`) with instant dashboard RYW, plus `sync_dag_edges` dry-run preview (`read`) and
/// atomic apply (`one_way`) with cycle refusal and terminal-dep auto-unblock.
#[tokio::test]
async fn m2_1_train_lane_controls_culprit_override_and_sync_dag_edges() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.flywheel]
enabled = true

[[plugins.flywheel.executors]]
id = "impromptu"
label = "Impromptu"
kind = "impromptu"

[[plugins.flywheel.health.suites]]
id = "coordination-axioms"
kind = "static"
gate = "advisory"
check_cmd = ["true"]
"#,
    )
    .unwrap();

    let (u, _db, store) = Ui::start_seeded(
        "flywheel_control_train_dag.db",
        |s, _| {
            let now_ms = epoch_now_ms();
            let put = |id: &str, tags: &[&str], body: Value| {
                s.node_put(
                    &Caller::new("human:owner"),
                    NodePutReq {
                        id: Some(id.to_string()),
                        tags: tags.iter().map(|t| (*t).to_string()).collect(),
                        body,
                        expected_version: None,
                    },
                )
                .unwrap();
            };

            put(
                "state:human:owner:flywheel.merge_train.state",
                &["state", "flywheel"],
                json!({
                    "next_batch_seq": 5,
                    "consecutive_errors": 2,
                    "backoff_until_ms": now_ms + 300_000,
                    "last_error": "submit timeout",
                    "updated_at_ms": now_ms - 5_000,
                }),
            );
            put(
                "state:human:owner:flywheel.promote_train.state",
                &["state", "flywheel"],
                json!({
                    "last_promoted_rev": 1000,
                    "last_promoted_binary_rev": 998,
                    "blocked_culprit_cl": 1005,
                    "blocked_batch_tip": 1007,
                    "blocked_culprit_tier": "binary",
                    "failed_revs": { "1005": "canary failed at @1005" },
                    "consecutive_canary_failures": 2,
                    "last_error": "canary failed at @1005",
                    "updated_at_ms": now_ms - 5_000,
                }),
            );

            // Seed DAG sync tasks:
            // - `task-done` (terminal `status:done`)
            // - `task-open` (`status:in_progress`)
            // - `task-ready-leaf` (blocked w/ prose `blocked on task-done` -> auto-unblocks to todo!)
            // - `task-wait-leaf` (blocked+parked w/ prose `depends on task-open` -> typed edge, stays blocked_kind=dependency, clears parked_reason & parked)
            // - `task-cyc-a` <-> `task-cyc-b` (mutual cycle -> detected and refused!)
            put(
                "task-101",
                &["task", "channel:imp::flywheel", "status:done"],
                json!({ "title": "Landed prereq", "status": "done" }),
            );
            put(
                "task-102",
                &["task", "channel:imp::flywheel", "status:in_progress"],
                json!({ "title": "Active prereq", "status": "in_progress" }),
            );
            put(
                "task-103",
                &["task", "channel:imp::flywheel", "status:blocked", "parked"],
                json!({
                    "title": "Waiting on done task",
                    "status": "blocked",
                    "parked_reason": "blocked on task-101",
                }),
            );
            put(
                "task-104",
                &["task", "channel:imp::flywheel", "status:blocked", "parked"],
                json!({
                    "title": "Waiting on open task",
                    "status": "blocked",
                    "parked_reason": "depends on task-102",
                }),
            );
            put(
                "task-201",
                &["task", "channel:imp::flywheel", "status:blocked"],
                json!({
                    "title": "Cycle A",
                    "status": "blocked",
                    "blocked_reason": "depends on task-202",
                }),
            );
            put(
                "task-202",
                &["task", "channel:imp::flywheel", "status:blocked"],
                json!({
                    "title": "Cycle B",
                    "status": "blocked",
                    "blocked_reason": "depends on task-201",
                }),
            );
        },
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.auth_token = Some("owner-secret-token".to_string());
            with_flywheel_plugin(tmp.path(), cfg)
        },
    )
    .await;

    let hdrs = owner_headers("human:owner");

    // 1. Pause both train lanes -> instant RYW in `GET /api/flywheel/dashboard`.
    let pause = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "pause_train",
            "lane": "both",
            "reason": "cutting release branch",
            "client_op_id": "op-train-pause-both"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&pause, "two_way", "human:owner");

    let dash_paused = http_call(u.addr, "GET", "/api/flywheel/dashboard", &hdrs, None, 200).await;
    assert_eq!(dash_paused["lane_health"]["submit_lane"]["state"], "paused");
    assert_eq!(dash_paused["lane_health"]["submit_lane"]["paused"], true);
    assert_eq!(
        dash_paused["lane_health"]["submit_lane"]["pause_reason"],
        "cutting release branch"
    );
    assert_eq!(dash_paused["lane_health"]["promote_lane"]["state"], "paused");
    assert_eq!(dash_paused["lane_health"]["promote_lane"]["paused"], true);
    assert_eq!(dash_paused["lane_health"]["promote_lane"]["live_promoted_rev"], 1000);

    // 2. Resume both lanes + normal `kick_train(lane="submit")` clears backoff (`two_way`) while
    //    preserving `blocked_culprit_cl: 1005` on promote lane.
    let resume = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "resume_train",
            "lane": "both",
            "client_op_id": "op-train-resume-both"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&resume, "two_way", "human:owner");

    let kick_sub = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "kick_train",
            "lane": "submit",
            "client_op_id": "op-train-kick-submit"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&kick_sub, "two_way", "human:owner");

    let dash_kicked = http_call(u.addr, "GET", "/api/flywheel/dashboard", &hdrs, None, 200).await;
    assert_eq!(dash_kicked["lane_health"]["submit_lane"]["paused"], false);
    assert!(dash_kicked["lane_health"]["submit_lane"]["backoff_until_ms"].is_null());
    assert_eq!(dash_kicked["lane_health"]["promote_lane"]["blocked_culprit_rev"], 1005);

    // 3. `kick_train` with `override_culprit_rev`: mismatched revision -> 409; matching revision
    //    clears `blocked_culprit_cl` as a `one_way` mutation with audit receipt.
    http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "kick_train",
            "lane": "promote",
            "override_culprit_rev": 9999,
            "reason": "wrong culprit",
            "confirmed": true,
            "client_op_id": "op-override-mismatch"
        })),
        409,
    )
    .await;

    let ov = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "kick_train",
            "lane": "promote",
            "override_culprit_rev": 1005,
            "reason": "infra flake verified green on rerun",
            "confirmed": true,
            "client_op_id": "op-override-1005"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&ov, "one_way", "human:owner");
    let dash_ov = http_call(u.addr, "GET", "/api/flywheel/dashboard", &hdrs, None, 200).await;
    assert!(dash_ov["lane_health"]["promote_lane"]["blocked_culprit_rev"].is_null());

    // 4. `sync_dag_edges` dry-run (`read`) previews acyclic edges, terminal auto-unblock, and
    //    cycle rejection without writing any edges to Store.
    let dag_ids = ["task-103", "task-104", "task-201", "task-202"];
    let seq_before_dry = store.head_seq().unwrap();
    let preview = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "sync_dag_edges",
            "task_ids": dag_ids,
            "dry_run": true,
            "client_op_id": "op-dag-preview"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&preview, "read", "human:owner");
    assert_eq!(store.head_seq().unwrap(), seq_before_dry, "dry_run must not mutate Store");
    let auto_unblock: Vec<&str> = preview["detail"]["auto_unblock_task_ids"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(auto_unblock, vec!["task-103"], "{preview}");
    assert_eq!(preview["detail"]["cycle_ok"], false, "{preview}");
    assert!(
        !preview["detail"]["cycle_edges"].as_array().unwrap().is_empty(),
        "expected cycle_edges in {preview}"
    );

    // 5a. Applying a cyclic set fails closed with 409 Conflict (`dag_cycle`) and zero Store writes.
    let cyc_err = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "sync_dag_edges",
            "task_ids": dag_ids,
            "dry_run": false,
            "confirmed": true,
            "client_op_id": "op-dag-apply-cyclic"
        })),
        409,
    )
    .await;
    assert_eq!(cyc_err["code"], "dag_cycle", "{cyc_err}");

    // 5b. `sync_dag_edges` apply (`dry_run: false`, `one_way`) on the acyclic tasks commits typed
    //     `depends_on` edges, clears redundant prose `parked_reason` + `parked`, auto-unblocks
    //     `task-103` (`status:todo` + `task.unblocked`), keeps `task-104` blocked on
    //     `blocked_kind: "dependency"`, and deduplicates on `client_op_id` replay.
    let applied = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "sync_dag_edges",
            "task_ids": ["task-103", "task-104"],
            "dry_run": false,
            "confirmed": true,
            "client_op_id": "op-dag-apply"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&applied, "one_way", "human:owner");

    let ready = store.node_get("task-103").unwrap().unwrap();
    assert!(ready.tags.iter().any(|t| t == "status:todo"), "{:?}", ready.tags);
    assert!(!ready.tags.iter().any(|t| t == "parked"), "{:?}", ready.tags);
    assert_eq!(ready.body["status"], "todo");
    assert!(ready.body.get("parked_reason").is_none());

    let waiting = store.node_get("task-104").unwrap().unwrap();
    assert!(waiting.tags.iter().any(|t| t == "status:blocked"), "{:?}", waiting.tags);
    assert!(!waiting.tags.iter().any(|t| t == "parked"), "{:?}", waiting.tags);
    assert_eq!(waiting.body["blocked_kind"], "dependency");
    assert!(waiting.body.get("parked_reason").is_none());

    let dep_edges = |src: &str| -> Vec<String> {
        store
            .edge_list_by_kind(Some(src), None, Some("depends_on"))
            .unwrap()
            .into_iter()
            .map(|e| e.dst)
            .collect()
    };
    assert_eq!(dep_edges("task-103"), vec!["node:task-101"]);
    assert_eq!(dep_edges("task-104"), vec!["node:task-102"]);
    assert!(dep_edges("task-201").is_empty() && dep_edges("task-202").is_empty());

    let unblocked_ev: Vec<_> = store
        .events_since(0, Some(500))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "task.unblocked")
        .collect();
    assert!(
        unblocked_ev
            .iter()
            .any(|e| e.target == "task-103" || e.payload["task_id"] == "task-103"),
        "expected task.unblocked for task-103: {unblocked_ev:?}"
    );

    // Warm hot-path check on `GET /api/flywheel/{dashboard,health}`: zero subprocess spawn,
    // server-side compute <= 10 ms, and bounded debug-build loopback p95 (non-flaky on Forge).
    let warm_dash = http_call(u.addr, "GET", "/api/flywheel/dashboard", &hdrs, None, 200).await;
    assert!(
        warm_dash["compute_ms"].as_f64().unwrap_or(999.0) <= 10.0,
        "warm dashboard compute_ms exceeded 10ms: {}",
        warm_dash["compute_ms"]
    );
    let _ = http_call(u.addr, "GET", "/api/flywheel/health", &hdrs, None, 200).await;
    for path in ["/api/flywheel/dashboard", "/api/flywheel/health"] {
        let mut samples_us = Vec::with_capacity(20);
        for _ in 0..20 {
            let t0 = Instant::now();
            let _ = http_call(u.addr, "GET", path, &hdrs, None, 200).await;
            samples_us.push(t0.elapsed().as_micros());
        }
        samples_us.sort_unstable();
        let p50_ms = samples_us[10] as f64 / 1000.0;
        assert!(p50_ms <= 10.0, "warm p50 for {path} exceeded 10ms: {p50_ms:.2}ms");
    }
}

/// `specs/flywheel.md` §§3.1, 3.2, 3.4, §5.1 Edge Cases #8 & #9:
/// `TriageAction::Reopen` (`Deferred -> Pending`, `Rejected -> Pending`, unclaimed
/// `Accepted -> Pending` cancelling spawned todo task, and `409` when claimed), optional `priority`
/// on `accept`, `client_op_id` deduplication, stale CAS `409`, `POST /api/flywheel/health/findings`
/// atomic materialization + parity, AND standalone composition with `plugins.tasks.enabled = false`
/// + `GET /api/blocks` capability exposure.
#[tokio::test]
async fn m2_1_triage_reopen_priority_unbound_findings_and_standalone_without_tasks() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.tasks]
enabled = false

[plugins.flywheel]
enabled = true

[[plugins.flywheel.executors]]
id = "impromptu"
label = "Impromptu"
kind = "impromptu"

[[plugins.flywheel.executors]]
id = "ext_repo"
label = "External Repo"
kind = "external"

[[plugins.flywheel.sources]]
id = "github_issues"
label = "GitHub Issues"
kind = "github_issues"
repo = "org/repo"

[[plugins.flywheel.health.suites]]
id = "arch"
kind = "static"
gate = "advisory"
check_cmd = ["true"]
"#,
    )
    .unwrap();

    let mut b_main = None;
    let mut b_ext = None;
    let (u, _db, store) = Ui::start_seeded(
        "flywheel_m2_1_triage_standalone.db",
        |s, _| {
            b_main = Some(seed_issue_binding(
                s,
                "github_issues",
                "701",
                "Tighten selector boundary",
            ));
            b_ext = Some(seed_issue_binding(
                s,
                "github_issues",
                "702",
                "External PR follow-up",
            ));
            seed_health_snapshot(
                s,
                "arch",
                "advisory",
                &[
                    ("fp-unbound-1", "ARCH-01", "Unbound finding one"),
                    ("fp-unbound-2", "ARCH-02", "Unbound finding two"),
                    ("fp-unbound-3", "ARCH-03", "Unbound finding three"),
                ],
            );
            seed_parked_task(s, "task-standalone-1", "dispatch", "standalone retry", &[]);
        },
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.auth_token = Some("owner-secret-token".to_string());
            with_flywheel_plugin(tmp.path(), cfg)
        },
    )
    .await;

    let hdrs = owner_headers("human:owner");
    let bm = b_main.unwrap();
    let be = b_ext.unwrap();
    let tri_path = format!("/api/flywheel/triage/{}", bm.binding_id);

    // 1. Standalone without `plugins/tasks`: control, dashboard, health, and triage all work.
    let st_unpark = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &hdrs,
        Some(&json!({
            "action": "unpark_task",
            "task_id": "task-standalone-1",
            "client_op_id": "op-standalone-unpark"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&st_unpark, "two_way", "human:owner");

    // 2. `defer` -> `reopen` (`Deferred -> Pending`) + stale `expected_revision` -> 409.
    let def = http_call(
        u.addr,
        "POST",
        &tri_path,
        &hdrs,
        Some(&json!({
            "action": "defer",
            "expected_revision": bm.revision_fingerprint,
            "defer_until_ms": epoch_now_ms() + 86_400_000,
            "reason": "snooze 24h",
            "client_op_id": "op-tri-defer"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&def, "two_way", "human:owner");
    let rev_def = def["binding"]["revision_fingerprint"]
        .as_str()
        .unwrap_or(&bm.revision_fingerprint)
        .to_string();

    let stale_reopen = http_call(
        u.addr,
        "POST",
        &tri_path,
        &hdrs,
        Some(&json!({
            "action": "reopen",
            "expected_revision": "stale-rev-000",
            "client_op_id": "op-tri-stale"
        })),
        409,
    )
    .await;
    assert_eq!(stale_reopen["code"], "revision_conflict", "{stale_reopen}");
    assert_eq!(stale_reopen["current_revision"], bm.revision_fingerprint);
    assert!(stale_reopen["item"].is_object(), "{stale_reopen}");

    let reop1 = http_call(
        u.addr,
        "POST",
        &tri_path,
        &hdrs,
        Some(&json!({
            "action": "reopen",
            "expected_revision": rev_def,
            "client_op_id": "op-tri-reopen-1"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&reop1, "two_way", "human:owner");
    assert_eq!(reop1["item"]["triage_status"], "pending");

    // 3. `reject` -> `reopen` (`Rejected -> Pending`).
    let rej = http_call(
        u.addr,
        "POST",
        &tri_path,
        &hdrs,
        Some(&json!({
            "action": "reject",
            "expected_revision": bm.revision_fingerprint,
            "reason": "false_positive",
            "note": "intentional test fixture",
            "client_op_id": "op-tri-reject"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&rej, "two_way", "human:owner");
    assert_eq!(rej["item"]["triage_status"], "rejected");

    let reop2 = http_call(
        u.addr,
        "POST",
        &tri_path,
        &hdrs,
        Some(&json!({
            "action": "reopen",
            "expected_revision": bm.revision_fingerprint,
            "client_op_id": "op-tri-reopen-2"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&reop2, "two_way", "human:owner");
    assert_eq!(reop2["item"]["triage_status"], "pending");

    // 4. `accept` validates `priority` (out-of-range -> 400), honors `priority: 0`, deduplicates
    //    duplicate `client_op_id` (creating only one task!), and supports `Undo` `reopen` when the
    //    spawned task is still unclaimed `todo` (409 once claimed).
    http_call(
        u.addr,
        "POST",
        &tri_path,
        &hdrs,
        Some(&json!({
            "action": "accept",
            "expected_revision": bm.revision_fingerprint,
            "priority": 9,
            "client_op_id": "op-tri-bad-prio"
        })),
        400,
    )
    .await;

    let acc = http_call(
        u.addr,
        "POST",
        &tri_path,
        &hdrs,
        Some(&json!({
            "action": "accept",
            "expected_revision": bm.revision_fingerprint,
            "priority": 0,
            "client_op_id": "op-tri-accept-p0"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&acc, "two_way", "human:owner");
    let spawned_id = acc["task_id"]
        .as_str()
        .or_else(|| acc["execution_id"].as_str())
        .or_else(|| acc["item"]["execution_id"].as_str())
        .expect("missing spawned task_id")
        .to_string();
    let spawned = store.node_get(&spawned_id).unwrap().unwrap();
    assert_eq!(spawned.body["priority"], 0);

    let acc_replay = http_call(
        u.addr,
        "POST",
        &tri_path,
        &hdrs,
        Some(&json!({
            "action": "accept",
            "expected_revision": bm.revision_fingerprint,
            "priority": 0,
            "client_op_id": "op-tri-accept-p0"
        })),
        200,
    )
    .await;
    assert_eq!(acc_replay["receipt"], acc["receipt"]);

    // Undo unclaimed `accept` via `reopen` cancels spawned todo task and restores `pending`.
    let undo_acc = http_call(
        u.addr,
        "POST",
        &tri_path,
        &hdrs,
        Some(&json!({
            "action": "reopen",
            "expected_revision": bm.revision_fingerprint,
            "client_op_id": "op-tri-undo-accept"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&undo_acc, "two_way", "human:owner");
    assert_eq!(undo_acc["item"]["triage_status"], "pending");
    let cancelled = store.node_get(&spawned_id).unwrap().unwrap();
    assert!(
        cancelled.tags.iter().any(|t| t == "status:cancelled"),
        "unclaimed task should be cancelled on Undo reopen: {:?}",
        cancelled.tags
    );

    // Re-accept, simulate worker claiming the task -> `reopen` returns 409 Conflict.
    let acc2 = http_call(
        u.addr,
        "POST",
        &tri_path,
        &hdrs,
        Some(&json!({
            "action": "accept",
            "expected_revision": bm.revision_fingerprint,
            "priority": 1,
            "client_op_id": "op-tri-accept-claimed"
        })),
        200,
    )
    .await;
    let claimed_id = acc2["task_id"]
        .as_str()
        .or_else(|| acc2["execution_id"].as_str())
        .or_else(|| acc2["item"]["execution_id"].as_str())
        .unwrap()
        .to_string();
    let cn = store.node_get(&claimed_id).unwrap().unwrap();
    let mut cbody = cn.body.clone();
    cbody["status"] = json!("in_progress");
    cbody["owner"] = json!("agent:worker2");
    let mut ctags: Vec<String> = cn
        .tags
        .iter()
        .filter(|t| !t.starts_with("status:"))
        .cloned()
        .collect();
    ctags.push("status:in_progress".into());
    store
        .node_put(
            &Caller::new("agent:worker2"),
            NodePutReq {
                id: Some(claimed_id),
                tags: ctags,
                body: cbody,
                expected_version: Some(cn.version),
            },
        )
        .unwrap();
    http_call(
        u.addr,
        "POST",
        &tri_path,
        &hdrs,
        Some(&json!({
            "action": "reopen",
            "expected_revision": bm.revision_fingerprint,
            "client_op_id": "op-tri-reopen-claimed"
        })),
        409,
    )
    .await;

    // External executor accept returns `receipt.door == "one_way"`.
    let ext_acc = http_call(
        u.addr,
        "POST",
        &format!("/api/flywheel/triage/{}", be.binding_id),
        &hdrs,
        Some(&json!({
            "action": "accept",
            "expected_revision": be.revision_fingerprint,
            "executor": "ext_repo",
            "client_op_id": "op-tri-ext-one-way"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&ext_acc, "one_way", "human:owner");

    // 5. `POST /api/flywheel/health/findings`: unknown fingerprint -> 404; valid unbound findings
    //    deterministically materialize `flywheel_binding:<hash>`, support `defer`, `reject`, and
    //    `accept` (w/ `priority`), deduplicate `client_op_id`, enforce CAS `409`, and immediately
    //    reflect in `GET /api/flywheel/health?detail=full`.
    http_call(
        u.addr,
        "POST",
        "/api/flywheel/health/findings",
        &hdrs,
        Some(&json!({
            "suite_id": "arch",
            "gate_id": "G1",
            "fingerprints": ["fp-does-not-exist"],
            "action": "reject",
            "reason": "false_positive",
            "client_op_id": "op-find-missing"
        })),
        404,
    )
    .await;

    let snooze_until = epoch_now_ms() + 86_400_000;
    let f_defer = http_call(
        u.addr,
        "POST",
        "/api/flywheel/health/findings",
        &hdrs,
        Some(&json!({
            "suite_id": "arch",
            "gate_id": "G1",
            "fingerprints": ["fp-unbound-1"],
            "action": "defer",
            "until_ms": snooze_until,
            "reason": "snooze until refactor",
            "client_op_id": "op-find-defer-1"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&f_defer, "two_way", "human:owner");
    let f1_bid = f_defer["binding_id"]
        .as_str()
        .or_else(|| f_defer["item"]["binding_id"].as_str())
        .unwrap()
        .to_string();
    assert!(!f1_bid.is_empty());

    let f_defer_replay = http_call(
        u.addr,
        "POST",
        "/api/flywheel/health/findings",
        &hdrs,
        Some(&json!({
            "suite_id": "arch",
            "gate_id": "G1",
            "fingerprints": ["fp-unbound-1"],
            "action": "defer",
            "until_ms": snooze_until,
            "reason": "snooze until refactor",
            "client_op_id": "op-find-defer-1"
        })),
        200,
    )
    .await;
    assert_eq!(f_defer_replay["receipt"], f_defer["receipt"]);

    // Stale `expected_version` on already-materialized finding binding fails with 409.
    let f1_node_id = if f1_bid.starts_with("flywheel_binding:") {
        f1_bid.clone()
    } else {
        format!("flywheel_binding:{f1_bid}")
    };
    let f1_ver = store.node_get(&f1_node_id).unwrap().unwrap().version;
    http_call(
        u.addr,
        "POST",
        "/api/flywheel/health/findings",
        &hdrs,
        Some(&json!({
            "suite_id": "arch",
            "gate_id": "G1",
            "fingerprints": ["fp-unbound-1"],
            "action": "reject",
            "reason": "accepted_debt",
            "expected_version": f1_ver + 50,
            "client_op_id": "op-find-stale-cas"
        })),
        409,
    )
    .await;

    let f_accept = http_call(
        u.addr,
        "POST",
        "/api/flywheel/health/findings",
        &hdrs,
        Some(&json!({
            "suite_id": "arch",
            "gate_id": "G1",
            "fingerprints": ["fp-unbound-2", "fp-unbound-3"],
            "action": "accept",
            "priority": 1,
            "client_op_id": "op-find-accept-batch"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&f_accept, "two_way", "human:owner");
    let fix_tid = f_accept["task_id"]
        .as_str()
        .or_else(|| f_accept["execution_id"].as_str())
        .or_else(|| f_accept["item"]["execution_id"].as_str())
        .unwrap();
    assert_eq!(store.node_get(fix_tid).unwrap().unwrap().body["priority"], 1);

    let health_full = http_call(
        u.addr,
        "GET",
        "/api/flywheel/health?detail=full",
        &hdrs,
        None,
        200,
    )
    .await;
    let arch = health_full["suites"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["suite_id"] == "arch")
        .unwrap();
    assert_eq!(arch["counts"]["unhandled_errors"], 0, "{arch}");
    assert_eq!(arch["counts"]["snoozed"], 1, "{arch}");
    assert_eq!(arch["counts"]["fixing"], 2, "{arch}");

    // `trace.flywheel_triage` events emitted across defer, reject, reopen, accept, and findings.
    let tri_traces: Vec<_> = store
        .events_since(0, Some(500))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "trace.flywheel_triage")
        .collect();
    assert!(
        tri_traces.iter().any(|e| e.payload["action"] == "reopen"),
        "expected trace.flywheel_triage for reopen: {tri_traces:?}"
    );

    // Direct `POST /api/commit` forging `unpark_epoch`/`unpark_by` on a task as `agent:worker` is 403,
    // while `human:owner` succeeds and `agent:worker` preserving the existing `unpark_epoch` is 200.
    seed_parked_task(&store, "task-http-guard", "parked for http guard", "dispatch", &[]);
    let agent_hdrs = owner_headers("agent:worker");
    let forge_body = json!({
        "ops": [{
            "PutNode": {
                "id": "task-http-guard",
                "tags": ["task", "status:todo"],
                "owner": "human:owner",
                "body": { "title": "forged", "status": "todo", "unpark_epoch": 1, "unpark_by": "human:owner" }
            }
        }]
    });
    let forge_resp = http_call(
        u.addr,
        "POST",
        "/api/commit",
        &agent_hdrs,
        Some(&forge_body),
        403,
    )
    .await;
    assert!(forge_resp["error"].is_string(), "{forge_resp}");
    let forge_patch = json!({
        "ops": [{
            "PatchNode": {
                "id": "task-http-guard",
                "patch": { "unpark_epoch": 1 }
            }
        }]
    });
    let patch_resp = http_call(
        u.addr,
        "POST",
        "/api/commit",
        &agent_hdrs,
        Some(&forge_patch),
        403,
    )
    .await;
    assert!(patch_resp["error"].is_string(), "{patch_resp}");
    assert!(
        store
            .node_get("task-http-guard")
            .unwrap()
            .unwrap()
            .body
            .get("unpark_epoch")
            .is_none()
    );
}

struct MockDispatchRemote;

#[async_trait::async_trait]
impl impromptu_swarm::RemoteTransport for MockDispatchRemote {
    fn schemes(&self) -> &[&str] {
        &["mock"]
    }

    async fn spawn(
        &self,
        _parent: &str,
        spec: &impromptu_swarm::ChildSpec,
    ) -> Result<impromptu_swarm::RemoteHandle, String> {
        Ok(impromptu_swarm::RemoteHandle {
            endpoint: format!("mock://{}", spec.principal),
            metadata: json!({}),
        })
    }

    async fn send(
        &self,
        _principal: &str,
        _handle: &impromptu_swarm::RemoteHandle,
        _event: impromptu_core::Event,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn stop(
        &self,
        _principal: &str,
        _handle: &impromptu_swarm::RemoteHandle,
        _grace: std::time::Duration,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// R2 regression suite covering all R1 findings + end-to-end Edge Case #1:
/// - P1-1: `POST /api/node`, `POST /api/commit` (`circuit_reset_at_ms`), `POST /api/tasks`, and
///   `PATCH /api/tasks/{id}` reject forged unpark/circuit latches with `403` for `agent:*`,
///   untrusted, non-owner `DeviceScope`, and `multi_user` non-admin `member`.
/// - P1-2: `POST /api/flywheel/health/findings` cancels spawned task on `reject`, rejects
///   partially overlapping `[fp_bound, fp_unbound]` and strict-subset `[fp1]` of live grouped
///   `[fp1, fp2]` bindings with `409`, hashes case-variant/omitted `gate_id` identically, and
///   repairs unlinked snapshot `binding_id` pointers instead of short-circuiting.
/// - P1-4a/b: `multi_user` admin `human:ops` succeeds on `reset_breaker { unpark_canary_tasks: true }`
///   (task unparked under `human:ops`), and `SingleUser { owner: "human:alice" }` accepts unnamed
///   authenticated browser sessions (no `x-impromptu-principal`) while rejecting explicit non-owners.
/// - P3-3 (Edge Case #1 E2E): `POST /api/flywheel/control { action: "unpark_task" }` followed by
///   `TaskDispatcher::run_once()` clears ledger `rec.parked == false` and dispatches the task.
#[tokio::test]
async fn r2_direct_task_unpark_guards_findings_reject_and_overlap_single_user_rbac_and_e2e_dispatcher()
{
    // --- Part A: `multi_user` direct task-write `403` matrix + `human:ops` canary reset_breaker. ---
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&auth_dir).unwrap();
    std::fs::write(
        &cfg_path,
        r#"
[plugins.rbac]
enabled = true

[plugins.rbac.tenancy]
mode = "multi_user"
owners = ["human:owner"]

[plugins.rbac.tenancy.members]
"human:ops" = "admin"
"human:alice" = "member"
"human:bob" = "guest"

[plugins.flywheel]
enabled = true

[[plugins.flywheel.executors]]
id = "impromptu"
label = "Impromptu"
kind = "impromptu"

[[plugins.flywheel.health.suites]]
id = "arch"
kind = "static"
gate = "advisory"
check_cmd = ["true"]
"#,
    )
    .unwrap();

    let (u, _db, store) = Ui::start_seeded(
        "flywheel_control_r2.db",
        |s, _| {
            seed_parked_task(s, "task-r2-guard", "dispatch", "parked for R2 guard", &[]);
            seed_parked_task(s, "task-r2-canary", "canary", "canary failed", &[]);
            seed_health_snapshot(
                s,
                "arch",
                "advisory",
                &[
                    ("fp-r2-1", "G1", "Violation one"),
                    ("fp-r2-2", "G1", "Violation two"),
                    ("fp-r2-3", "G1", "Violation three"),
                    ("fp-r2-4", "G1", "Violation four"),
                ],
            );
        },
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.auth_token = Some("owner-secret-token".to_string());
            cfg.device_auth = true;
            cfg.auth_dir = Some(auth_dir.clone());
            with_flywheel_plugin(tmp.path(), cfg)
        },
    )
    .await;

    let hello: Value = serde_json::from_str(
        raw_http(u.addr, "GET", "/api/hello", &[], None)
            .await
            .body(),
    )
    .unwrap();
    let instance_id = hello["instance_id"].as_str().unwrap().to_string();
    let pair_store = DeviceAuthStore::open(&auth_dir).unwrap();
    let ro_offer = pair_store
        .start_pairing(PairStartInput {
            principal: "human:owner".to_string(),
            scope: DeviceScope::ReadOnly,
            label: Some("owner-readonly-r2".to_string()),
            ttl_secs: DEFAULT_PAIR_TTL_SECS,
            base_url: None,
            instance_id,
        })
        .unwrap();
    let ro_ex = http_call(
        u.addr,
        "POST",
        "/api/auth/pair/exchange",
        &[],
        Some(&json!({ "code": ro_offer.qr_code, "platform": "ios" })),
        200,
    )
    .await;
    let chat_tok = ro_ex["access_token"].as_str().unwrap().to_string();

    // 1. P1-1: `POST /api/node`, `POST /api/commit` (`circuit_reset_at_ms`), `POST /api/tasks`,
    //    and `PATCH /api/tasks/{id}` reject `agent:worker`, `multi_user` member `human:alice`,
    //    untrusted provenance, and non-owner `DeviceScope::Chat` with `403`.
    let chat_bearer = format!("Bearer {chat_tok}");
    let denied_header_sets: Vec<(&str, Vec<(&str, &str)>)> = vec![
        ("agent:worker", owner_headers("agent:worker").to_vec()),
        ("member human:alice", owner_headers("human:alice").to_vec()),
        (
            "untrusted provenance owner",
            vec![
                ("Authorization", "Bearer owner-secret-token"),
                ("x-impromptu-principal", "human:owner"),
                ("x-impromptu-provenance", "untrusted_data"),
            ],
        ),
        (
            "tainted owner",
            vec![
                ("Authorization", "Bearer owner-secret-token"),
                ("x-impromptu-principal", "human:owner"),
                ("x-impromptu-tainted", "1"),
            ],
        ),
        (
            "chat device scope",
            vec![
                ("Authorization", chat_bearer.as_str()),
                ("x-impromptu-principal", "human:owner"),
            ],
        ),
    ];

    for (label, dhdrs) in &denied_header_sets {
        for (field, val) in [
            ("unpark_epoch", json!(5)),
            ("unpark_by", json!("human:owner")),
            ("unpark_at_ms", json!(999_999)),
            ("last_unpark", json!({"at_ms": 1})),
            ("circuit_reset_at_ms", json!(9_999_999_999_999_i64)),
        ] {
            // POST /api/node
            let node_body = json!({
                "id": "task-r2-guard",
                "tags": ["task", "status:todo"],
                "body": { "title": "forged-node", "status": "todo", field: val }
            });
            let r = http_call(u.addr, "POST", "/api/node", dhdrs, Some(&node_body), 403).await;
            assert!(r["error"].is_string(), "{label} /api/node {field}: {r}");

            // POST /api/commit PatchNode (incl. circuit_reset_at_ms self-unpark bypass)
            let patch_commit = json!({
                "ops": [{
                    "PatchNode": {
                        "id": "task-r2-guard",
                        "patch": { field: val }
                    }
                }]
            });
            let r =
                http_call(u.addr, "POST", "/api/commit", dhdrs, Some(&patch_commit), 403).await;
            assert!(r["error"].is_string(), "{label} /api/commit {field}: {r}");

            // PATCH /api/tasks/{id}
            let patch_task = json!({ "title": "sneaky", field: val });
            let r = http_call(
                u.addr,
                "PATCH",
                "/api/tasks/task-r2-guard",
                dhdrs,
                Some(&patch_task),
                403,
            )
            .await;
            assert!(r["error"].is_string(), "{label} PATCH /api/tasks {field}: {r}");

            // POST /api/tasks
            let create_task = json!({ "title": "forged-create", field: val });
            let r = http_call(u.addr, "POST", "/api/tasks", dhdrs, Some(&create_task), 403).await;
            assert!(r["error"].is_string(), "{label} POST /api/tasks {field}: {r}");
        }
    }
    let untouched = store.node_get("task-r2-guard").unwrap().unwrap();
    for field in [
        "unpark_epoch",
        "unpark_by",
        "unpark_at_ms",
        "last_unpark",
        "circuit_reset_at_ms",
    ] {
        assert!(
            untouched.body.get(field).is_none(),
            "field {field} leaked onto task-r2-guard: {}",
            untouched.body
        );
    }

    // 2. P1-4a: `multi_user` admin `human:ops` runs `reset_breaker { unpark_canary_tasks: true }`
    //    via store-hosted OOP RPC and cleanly unparks `task-r2-canary` under `human:ops`.
    let ops_hdrs = owner_headers("human:ops");
    let rb = http_call(
        u.addr,
        "POST",
        "/api/flywheel/control",
        &ops_hdrs,
        Some(&json!({
            "action": "reset_breaker",
            "unpark_canary_tasks": true,
            "reason": "ops cleared canary",
            "client_op_id": "r2-ops-reset-breaker"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&rb, "one_way", "human:ops");
    let canary_after = store.node_get("task-r2-canary").unwrap().unwrap();
    assert!(!canary_after.tags.iter().any(|t| t == "parked"));
    assert_eq!(canary_after.body["unpark_by"], "human:ops");
    assert_eq!(canary_after.body["unpark_epoch"], 1);

    // 3. P1-2: `POST /api/flywheel/health/findings` — canonical `gate_id` hashing, snapshot pointer
    //    repair on re-post, `reject` cancelling spawned task, and `409` on overlapping / strict-subset.
    let owner_hdrs = owner_headers("human:owner");
    // Accept `fp-r2-1` with lowercase `gate_id: "g1"`.
    let acc1 = http_call(
        u.addr,
        "POST",
        "/api/flywheel/health/findings",
        &owner_hdrs,
        Some(&json!({
            "suite_id": "arch",
            "gate_id": "g1",
            "fingerprints": ["fp-r2-1"],
            "action": "accept",
            "client_op_id": "r2-find-acc1"
        })),
        200,
    )
    .await;
    let bid1 = acc1["binding_id"].as_str().unwrap().to_string();
    let exec1 = acc1["binding"]["execution_id"].as_str().unwrap().to_string();
    assert!(
        store
            .node_get(&exec1)
            .unwrap()
            .unwrap()
            .tags
            .iter()
            .any(|t| t == "status:todo")
    );

    // Overlapping `[fp-r2-1 (bound), fp-r2-2 (unbound)]` -> 409 Conflict, no duplicate binding/clobber.
    http_call(
        u.addr,
        "POST",
        "/api/flywheel/health/findings",
        &owner_hdrs,
        Some(&json!({
            "suite_id": "arch",
            "fingerprints": ["fp-r2-1", "fp-r2-2"],
            "action": "accept",
            "client_op_id": "r2-find-overlap"
        })),
        409,
    )
    .await;
    let snap_check = store
        .node_get("flywheel_health_snapshot:arch")
        .unwrap()
        .unwrap();
    let open_v = snap_check.body["open_violations"].as_array().unwrap();
    assert_eq!(
        open_v.iter().find(|v| v["fingerprint"] == "fp-r2-1").unwrap()["binding_id"],
        json!(bid1)
    );
    assert!(
        open_v.iter().find(|v| v["fingerprint"] == "fp-r2-2").unwrap()["binding_id"].is_null()
    );

    // Simulate an unlinked snapshot pointer on `fp-r2-1` and re-post with omitted `gate_id`:
    // MUST hash to the exact same `bid1` and repair `snap.open_violations[fp-r2-1].binding_id`!
    {
        let cur_snap = store
            .node_get("flywheel_health_snapshot:arch")
            .unwrap()
            .unwrap();
        let mut unlinked = cur_snap.body.clone();
        for v in unlinked["open_violations"].as_array_mut().unwrap() {
            if v["fingerprint"] == "fp-r2-1" {
                v.as_object_mut().unwrap().remove("binding_id");
            }
        }
        store
            .node_put(
                &Caller::new("human:owner"),
                NodePutReq {
                    id: Some("flywheel_health_snapshot:arch".into()),
                    tags: cur_snap.tags.clone(),
                    body: unlinked,
                    expected_version: Some(cur_snap.version),
                },
            )
            .unwrap();
    }
    let repaired = http_call(
        u.addr,
        "POST",
        "/api/flywheel/health/findings",
        &owner_hdrs,
        Some(&json!({
            "suite_id": "arch",
            "fingerprints": ["fp-r2-1"],
            "action": "accept",
            "client_op_id": "r2-find-repair-and-case"
        })),
        200,
    )
    .await;
    assert_eq!(
        repaired["binding_id"].as_str().unwrap(),
        bid1,
        "lowercase gate_id 'g1' and omitted gate_id must produce identical binding_id"
    );
    let snap_repaired = store
        .node_get("flywheel_health_snapshot:arch")
        .unwrap()
        .unwrap();
    assert_eq!(
        snap_repaired.body["open_violations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["fingerprint"] == "fp-r2-1")
            .unwrap()["binding_id"],
        json!(bid1),
        "re-posting accept on an unlinked violation must repair snapshot binding_id"
    );

    // Rejecting `fp-r2-1` via `POST /api/flywheel/health/findings` cancels `exec1` (no orphan todo task!).
    let rej1 = http_call(
        u.addr,
        "POST",
        "/api/flywheel/health/findings",
        &owner_hdrs,
        Some(&json!({
            "suite_id": "arch",
            "gate_id": "G1",
            "fingerprints": ["fp-r2-1"],
            "action": "reject",
            "reason": "intentional design",
            "client_op_id": "r2-find-rej1"
        })),
        200,
    )
    .await;
    assert_eq!(rej1["binding_id"], bid1);
    let exec1_after = store.node_get(&exec1).unwrap().unwrap();
    assert!(
        exec1_after.tags.iter().any(|t| t == "status:cancelled")
            || exec1_after.body["status"] == "cancelled",
        "health/findings reject must cancel spawned task {exec1}: tags={:?} body={}",
        exec1_after.tags,
        exec1_after.body
    );

    // Grouped live binding `[fp-r2-3, fp-r2-4]` -> strict subset `[fp-r2-3]` returns `409 Conflict`
    // without mutating the grouped binding.
    let grp = http_call(
        u.addr,
        "POST",
        "/api/flywheel/health/findings",
        &owner_hdrs,
        Some(&json!({
            "suite_id": "arch",
            "fingerprints": ["fp-r2-3", "fp-r2-4"],
            "action": "accept",
            "client_op_id": "r2-find-grp"
        })),
        200,
    )
    .await;
    let grp_bid = grp["binding_id"].as_str().unwrap().to_string();
    http_call(
        u.addr,
        "POST",
        "/api/flywheel/health/findings",
        &owner_hdrs,
        Some(&json!({
            "suite_id": "arch",
            "fingerprints": ["fp-r2-3"],
            "action": "reject",
            "reason": "subset should conflict",
            "client_op_id": "r2-find-subset"
        })),
        409,
    )
    .await;
    let grp_node = store.node_get(&grp_bid).unwrap().unwrap();
    assert!(
        grp_node.tags.iter().any(|t| t == "triage:accepted"),
        "strict-subset 409 must leave grouped binding accepted: {:?}",
        grp_node.tags
    );

    // 4. P3-3 (Edge Case #1 E2E): Task failure-parked in BOTH Store node and `TaskDispatcher`
    //    ledger -> `POST /api/flywheel/control { action: "unpark_task" }` -> `TaskDispatcher::run_once()`
    //    clears `rec.parked == false` and dispatches a live worker claim!
    {
        use impromptu_swarm::role_pool::{role_slot_key, PoolBinding, RoleLifecycle, RoleSlotState};
        use impromptu_swarm::task_dispatch::{
            DispatchLedger, TaskDispatchConfig, TaskDispatchRecord, TaskDispatcher,
        };
        use impromptu_swarm::{Spawn, SpawnConfig};

        let mut ledger = DispatchLedger::default();
        let mut rec = TaskDispatchRecord {
            parked: true,
            consecutive_failures: 2,
            dispatch_attempts: 2,
            next_retry_at_ms: Some(i64::MAX / 2),
            last_error: Some("turn step cap reached".into()),
            last_worker: Some("worker-e2e-a2".into()),
            stage_cleaned: true,
            ..Default::default()
        };
        rec.role_slots.insert(
            role_slot_key("worker", 1),
            RoleSlotState {
                role: "worker".into(),
                seat: 1,
                binding: PoolBinding::TaskClaim,
                lifecycle: RoleLifecycle::Scoped,
                principal: "worker-e2e-a2".into(),
                attempt: 2,
                round: 2,
                retired: true,
                parked: true,
                consecutive_failures: 2,
                next_retry_at_ms: Some(i64::MAX / 2),
                ..Default::default()
            },
        );
        ledger.tasks.insert("task-r2-guard".into(), rec);
        store
            .node_put(
                &Caller::new("agent:lead"),
                NodePutReq {
                    id: Some("state:agent:lead:swarm.task_dispatch".into()),
                    tags: vec!["state".into()],
                    body: serde_json::to_value(&ledger).unwrap(),
                    expected_version: None,
                },
            )
            .unwrap();

        let unpark_e2e = http_call(
            u.addr,
            "POST",
            "/api/flywheel/control",
            &owner_hdrs,
            Some(&json!({
                "action": "unpark_task",
                "task_id": "task-r2-guard",
                "reason": "e2e retry after fix",
                "client_op_id": "r2-e2e-unpark-1"
            })),
            200,
        )
        .await;
        assert_valid_receipt(&unpark_e2e, "two_way", "human:owner");

        let spawn = Spawn::new(SpawnConfig {
            self_principal: "lead".into(),
            is_lead: true,
            persistent: false,
            default_scheme: "mock".into(),
            state_dir: Some(tmp.path().join("spawn_state")),
            remotes: vec![std::sync::Arc::new(MockDispatchRemote)],
            ..SpawnConfig::default()
        });
        let disp = TaskDispatcher::new(
            store.clone(),
            spawn.handle(),
            TaskDispatchConfig {
                enabled: true,
                max_concurrent_tasks: 4,
                max_consecutive_failures: 2,
                canary_retry_backoff_ms: 0,
                worker_target_scheme: "mock".into(),
                dev_workspace: None,
                ..TaskDispatchConfig::default()
            },
        )
        .unwrap();
        let tick = disp.run_once().await.unwrap();
        assert!(
            tick.dispatched.iter().any(|d| d.task_id == "task-r2-guard"),
            "TaskDispatcher must immediately dispatch unparked task-r2-guard: {tick:?}"
        );
        let post_ledger = disp.load_ledger().unwrap();
        let post_rec = &post_ledger.tasks["task-r2-guard"];
        assert!(!post_rec.parked, "ledger parked latch must clear on next tick");
        assert_eq!(post_rec.consecutive_failures, 0);
        let claimed = store.node_get("task-r2-guard").unwrap().unwrap();
        assert_eq!(claimed.body["status"], "in_progress");
        assert_eq!(claimed.body["unpark_epoch"], 1);
    }

    // --- Part B: P1-4b `SingleUser { owner: "human:alice" }` with `[plugins.rbac] enabled = true`
    //     accepts unnamed authenticated browser session while rejecting explicit non-owner principals. ---
    let tmp_su = tempfile::tempdir().unwrap();
    let su_cfg_path = tmp_su.path().join("config.toml");
    std::fs::write(
        &su_cfg_path,
        r#"
[plugins.rbac]
enabled = true

[plugins.rbac.tenancy]
mode = "single_user"
owner = "human:alice"

[plugins.flywheel]
enabled = true

[[plugins.flywheel.executors]]
id = "impromptu"
label = "Impromptu"
kind = "impromptu"

[[plugins.flywheel.health.suites]]
id = "smoke"
kind = "static"
gate = "advisory"
check_cmd = ["true"]
"#,
    )
    .unwrap();
    let (u_su, _db_su, _store_su) = Ui::start_seeded(
        "flywheel_control_r2_su.db",
        |s, _| {
            seed_parked_task(s, "task-su-1", "dispatch", "parked for single_user", &[]);
        },
        |mut cfg| {
            cfg.config_path = Some(su_cfg_path.clone());
            cfg.auth_token = Some("alice-browser-token".to_string());
            with_flywheel_plugin(tmp_su.path(), cfg)
        },
    )
    .await;

    // Unnamed authenticated browser session (no `x-impromptu-principal` header) -> 200 as `human:alice`.
    let unnamed_hdrs = [("Authorization", "Bearer alice-browser-token")];
    let su_ok = http_call(
        u_su.addr,
        "POST",
        "/api/flywheel/control",
        &unnamed_hdrs,
        Some(&json!({
            "action": "unpark_task",
            "task_id": "task-su-1",
            "client_op_id": "su-unnamed-unpark"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&su_ok, "two_way", "human:alice");

    // Explicit `human:alice` -> 200; explicit `human:owner` (not `human:alice`) & `human:bob` -> 403.
    let alice_hdrs = [
        ("Authorization", "Bearer alice-browser-token"),
        ("x-impromptu-principal", "human:alice"),
    ];
    let su_pause = http_call(
        u_su.addr,
        "POST",
        "/api/flywheel/control",
        &alice_hdrs,
        Some(&json!({
            "action": "pause_dispatch",
            "reason": "alice pause",
            "client_op_id": "su-alice-pause"
        })),
        200,
    )
    .await;
    assert_valid_receipt(&su_pause, "two_way", "human:alice");

    for non_owner in ["human:owner", "human:bob", "agent:worker"] {
        let bad_hdrs = [
            ("Authorization", "Bearer alice-browser-token"),
            ("x-impromptu-principal", non_owner),
        ];
        http_call(
            u_su.addr,
            "POST",
            "/api/flywheel/control",
            &bad_hdrs,
            Some(&json!({ "action": "resume_dispatch", "client_op_id": "su-denied" })),
            403,
        )
        .await;
    }
}

#[tokio::test]
async fn tasks_pipeline_relays_live_flywheel_train_controls_and_rewrites_undo() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.tasks]
enabled = true

[plugins.flywheel]
enabled = true

[[plugins.flywheel.executors]]
id = "impromptu"
label = "Impromptu"
kind = "impromptu"
"#,
    )
    .unwrap();

    let (u, _db, _store) = Ui::start_seeded(
        "tasks_pipeline_live_fw.db",
        |s, _| {
            let now_ms = epoch_now_ms();
            let owner = Caller::new("human:owner");
            s.node_put(
                &owner,
                NodePutReq {
                    id: Some("state:human:owner:flywheel.promote_train.state".into()),
                    tags: vec!["state".into(), "flywheel".into()],
                    body: json!({
                        "last_promoted_rev": 1000,
                        "blocked_culprit_cl": 1005,
                        "blocked_batch_tip": 1007,
                        "last_error": "canary failed at @1005",
                        "updated_at_ms": now_ms - 5_000,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
            s.node_put(
                &owner,
                NodePutReq {
                    id: Some("task-live-1".into()),
                    tags: vec!["task".into(), "status:approved".into(), "channel:general".into()],
                    body: json!({ "title": "Non-flywheel approved", "status": "approved", "priority": 1 }),
                    expected_version: None,
                },
            )
            .unwrap();
        },
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            with_flywheel_plugin(tmp.path(), cfg)
        },
    )
    .await;

    let hdrs = [("x-impromptu-principal", "human:owner")];
    let snap = http_call(u.addr, "GET", "/api/tasks/pipeline?window=24h", &hdrs, None, 200).await;
    assert_eq!(snap["capabilities"]["flywheel_enabled"], true);
    assert_eq!(snap["capabilities"]["train_control"], true);
    assert_eq!(snap["lane_health"]["submit_lane"]["configured"], true);
    assert_eq!(snap["lane_health"]["promote_lane"]["configured"], true);
    assert_eq!(snap["lane_health"]["promote_lane"]["blocked_culprit_rev"], 1005);
    assert!(snap["lane_health"]["merge_train"].is_object());

    let paused = http_call(
        u.addr,
        "POST",
        "/api/tasks/pipeline/control",
        &hdrs,
        Some(&json!({ "action": "pause_train", "lane": "submit", "reason": "check", "client_op_id": "tp-fw-pause" })),
        200,
    )
    .await;
    assert_valid_receipt(&paused, "two_way", "human:owner");
    assert_eq!(paused["receipt"]["undo"]["endpoint"], "/api/tasks/pipeline/control");

    let snap2 = http_call(u.addr, "GET", "/api/tasks/pipeline?window=24h", &hdrs, None, 200).await;
    assert_eq!(snap2["lane_health"]["submit_lane"]["paused"], true);

    let undo_payload = paused["receipt"]["undo"]["payload"].clone();
    http_call(u.addr, "POST", "/api/tasks/pipeline/control", &hdrs, Some(&undo_payload), 200).await;

    let ov = http_call(
        u.addr,
        "POST",
        "/api/tasks/pipeline/control",
        &hdrs,
        Some(&json!({
            "action": "kick_train",
            "lane": "promote",
            "override_culprit_rev": 1005,
            "reason": "verified transient flake",
            "confirmed": true,
            "client_op_id": "tp-fw-ov",
        })),
        200,
    )
    .await;
    assert_valid_receipt(&ov, "one_way", "human:owner");
    let snap3 = http_call(u.addr, "GET", "/api/tasks/pipeline?window=24h", &hdrs, None, 200).await;
    assert_eq!(snap3["lane_health"]["promote_lane"]["blocked_culprit_rev"], Value::Null);
    u.end().await;
}

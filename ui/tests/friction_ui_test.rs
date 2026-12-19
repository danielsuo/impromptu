//! Integration & real Chrome CDP tests for Track #17 (`CL-17B`):
//! Proactive learning & friction-diagnosis UI (`ui/widgets/friction/`) and
//! HTTP endpoints (`GET /api/friction`, `POST /api/friction/dismiss`,
//! `POST /api/friction/crystallize`) backed by OOP `impromptu-tape` RPC
//! `tape/diagnose_friction` and `Lightbulb` `idea` Nodes + promote/dismiss edges.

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
use impromptu_store::NodeQuery;
use impromptu_tape::traces_db_path_for_store;
use impromptu_tape::TraceDb;
use serde_json::{json, Value};

fn seed_friction_traces(store_path: &std::path::Path) {
    let trace_path = traces_db_path_for_store(store_path);
    let db = TraceDb::open(&trace_path).expect("open traces.db");
    // Seed real trace events (`turn.start`, `tool.call`, `tool.done` with `ok: false`)
    // so `tape/diagnose_friction` produces signals, suggestions, AND contextual tips.
    for i in 1u64..=4 {
        db.append(
            "worker1",
            i,
            0,
            "tool.call",
            json!({
                "name": "run_shell",
                "args": { "command": "cargo test --all" },
            }),
        )
        .unwrap();
        db.append(
            "worker1",
            i,
            1,
            "tool.done",
            json!({
                "name": "run_shell",
                "ok": false,
                "error": format!("command failed with exit 127 (attempt {i})"),
            }),
        )
        .unwrap();
    }
    db.append(
        "worker1",
        5,
        0,
        "turn.start",
        json!({
            "input": "Actually please don't hardcode paths; instead use the workspace helper.",
        }),
    )
    .unwrap();
    db.append(
        "worker1",
        6,
        0,
        "turn.start",
        json!({
            "input": "No, stop guessing flags and check the skill docs first.",
        }),
    )
    .unwrap();
}

#[tokio::test]
async fn friction_api_healthy_zero_noise_dismiss_and_crystallize() {
    // 1. Healthy empty store (no traces.db) -> zero friction, zero active insights.
    let (u_healthy, _db_h, _store_h) = Ui::start_seeded(
        "friction_healthy.db",
        |_, _| {},
        with_tape_plugin,
    )
    .await;
    let healthy_resp = raw_http(u_healthy.addr, "GET", "/api/friction", &[], None).await;
    assert_eq!(healthy_resp.status, 200, "healthy /api/friction failed: {}", healthy_resp.body());
    let hj: Value = serde_json::from_str(healthy_resp.body()).unwrap();
    assert_eq!(hj["active_count"], 0);
    assert_eq!(hj["report"]["friction_score"], 0);
    assert!(hj["report"]["signals"].as_array().unwrap().is_empty());
    u_healthy.end().await;

    // 2. Seeded friction TraceDb with live OOP `impromptu-tape` plugin!
    let (u, db_path, store) = Ui::start_seeded(
        "friction_seeded.db",
        |_, _| {},
        with_tape_plugin,
    )
    .await;
    seed_friction_traces(&db_path);

    // Wait briefly if OOP tape plugin is finishing startup, then verify diagnosis report.
    let mut report_j = Value::Null;
    for _ in 0..30 {
        let r = raw_http(u.addr, "GET", "/api/friction", &[], None).await;
        assert_eq!(r.status, 200);
        let j: Value = serde_json::from_str(r.body()).unwrap();
        if j["rpc_available"] == true && j["active_count"].as_u64().unwrap_or(0) > 0 {
            report_j = j;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        report_j["rpc_available"], true,
        "OOP tape/diagnose_friction RPC did not respond: {report_j}"
    );
    assert!(
        report_j["report"]["friction_score"].as_u64().unwrap_or(0) > 0,
        "expected non-zero friction_score: {report_j}"
    );
    let initial_active = report_j["active_count"].as_u64().unwrap();
    assert!(initial_active >= 2, "expected >= 2 active insights: {report_j}");
    let suggestions = report_j["report"]["suggestions"].as_array().unwrap();
    let tips = report_j["report"]["tips"].as_array().unwrap();
    assert!(!suggestions.is_empty(), "expected suggestions in {report_j}");
    assert!(!tips.is_empty(), "expected tips in {report_j}");

    // 3. Dismiss a tip with whitespace-padded key -> normalized/trimmed before persistence
    //    as an `idea` Node with `status:dismissed` and a `dismissed_by` Edge.
    let tip0 = &tips[0];
    let tip_key = tip0["key"].as_str().unwrap().to_string();
    let dismiss_body = json!({
        "key": format!("  {tip_key}  "),
        "kind": "tip",
        "title": tip0["title"],
    })
    .to_string();
    let d_resp = raw_http(
        u.addr,
        "POST",
        "/api/friction/dismiss",
        &[("content-type", "application/json")],
        Some(&dismiss_body),
    )
    .await;
    assert_eq!(d_resp.status, 200, "dismiss failed: {}", d_resp.body());
    let dj: Value = serde_json::from_str(d_resp.body()).unwrap();
    assert_eq!(dj["key"], tip_key, "dismissed key should be trimmed");
    assert_eq!(dj["status"], "dismissed");
    let dismissed_idea_id = dj["node_id"].as_str().unwrap().to_string();

    // Confirm `idea` Node with `status:dismissed` + `dismissed_by` edge exists and active_count dropped by 1.
    let dis_nodes = store
        .node_query(NodeQuery {
            tags: vec!["idea".into(), "status:dismissed".into()],
            limit: Some(50),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(dis_nodes.len(), 1);
    let dis_edges = store.edge_list(Some(&dismissed_idea_id), None).unwrap();
    assert!(
        dis_edges.iter().any(|e| e.kind == "dismissed_by"),
        "expected dismissed_by edge on {dismissed_idea_id}: {dis_edges:?}"
    );
    let after_dismiss: Value =
        serde_json::from_str(raw_http(u.addr, "GET", "/api/friction", &[], None).await.body())
            .unwrap();
    assert_eq!(after_dismiss["active_count"].as_u64().unwrap(), initial_active - 1);
    assert_eq!(after_dismiss["dismissed_count"].as_u64().unwrap(), 1);

    // 4. Restore (undismiss) -> active_count returns to initial_active.
    let undismiss_body = json!({ "key": tip_key, "undismiss": true }).to_string();
    let ud_resp = raw_http(
        u.addr,
        "POST",
        "/api/friction/dismiss",
        &[("content-type", "application/json")],
        Some(&undismiss_body),
    )
    .await;
    assert_eq!(ud_resp.status, 200);
    let after_restore: Value =
        serde_json::from_str(raw_http(u.addr, "GET", "/api/friction", &[], None).await.body())
            .unwrap();
    assert_eq!(after_restore["active_count"].as_u64().unwrap(), initial_active);

    // 5. Crystallize a suggestion -> commits real `kind = "decision"` node in Store + auto-dismisses it!
    let sug0 = &suggestions[0];
    let sug_key = sug0["key"].as_str().unwrap().to_string();
    let cryst_body = json!({
        "title": sug0["title"],
        "rationale": sug0["rationale"],
        "action_hint": sug0["action_hint"],
        "suggestion_kind": sug0["kind"],
        "signal_kinds": sug0["signal_kinds"],
        "dismiss_key": sug_key,
    })
    .to_string();
    let c_resp = raw_http(
        u.addr,
        "POST",
        "/api/friction/crystallize",
        &[("content-type", "application/json")],
        Some(&cryst_body),
    )
    .await;
    assert_eq!(c_resp.status, 201, "crystallize failed: {}", c_resp.body());
    let cj: Value = serde_json::from_str(c_resp.body()).unwrap();
    assert!(cj["node"]["tags"].as_array().unwrap().iter().any(|t| t == "decision"));
    assert_eq!(cj["node"]["body"]["source"], "friction_diagnosis");
    assert_eq!(cj["dismissed_key"], sug_key);

    // 5b. R1 P2.9: Dismiss and crystallize on a pre-existing `kind:idea` Node MUST preserve
    //     non-`status:*` custom tags and `owner`, and crystallize commits `decision` + promoted
    //     `idea` + `promoted_to` edge + `decision.created` event atomically in one commit batch.
    {
        use impromptu_store::{Caller, NodePutReq};
        let idea_owner = Caller::new("agent:worker7");
        store
            .node_put(
                &idea_owner,
                NodePutReq {
                    id: Some("idea_custom-preserve".into()),
                    tags: vec![
                        "kind:idea".into(),
                        "status:open".into(),
                        "scope:shell".into(),
                        "team:core".into(),
                    ],
                    body: json!({
                        "key": "custom-preserve",
                        "kind": "rule",
                        "title": "Preserve custom tags & owner",
                        "status": "open",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        let d_body = json!({ "key": "custom-preserve" }).to_string();
        assert_eq!(
            raw_http(
                u.addr,
                "POST",
                "/api/friction/dismiss",
                &[("content-type", "application/json")],
                Some(&d_body),
            )
            .await
            .status,
            200
        );
        let after_dis = store.node_get("idea_custom-preserve").unwrap().unwrap();
        assert_eq!(after_dis.owner, "agent:worker7");
        assert!(after_dis.tags.iter().any(|t| t == "status:dismissed"));
        assert!(!after_dis.tags.iter().any(|t| t == "status:open"));
        assert!(after_dis.tags.iter().any(|t| t == "scope:shell"));
        assert!(after_dis.tags.iter().any(|t| t == "team:core"));

        let seq_before = store.head_seq().unwrap();
        let cr_body = json!({
            "title": "Atomic promote decision",
            "rationale": "Promote custom idea atomically",
            "action_hint": "Keep tags and owner intact",
            "suggestion_kind": "rule",
            "dismiss_key": "custom-preserve",
        })
        .to_string();
        let cr_resp = raw_http(
            u.addr,
            "POST",
            "/api/friction/crystallize",
            &[("content-type", "application/json")],
            Some(&cr_body),
        )
        .await;
        assert_eq!(cr_resp.status, 201, "atomic crystallize failed: {}", cr_resp.body());
        let cr_json: Value = serde_json::from_str(cr_resp.body()).unwrap();
        let dec_id = cr_json["node"]["id"].as_str().unwrap();
        let after_prom = store.node_get("idea_custom-preserve").unwrap().unwrap();
        assert_eq!(after_prom.owner, "agent:worker7");
        assert!(after_prom.tags.iter().any(|t| t == "status:promoted"));
        assert!(!after_prom.tags.iter().any(|t| t == "status:dismissed"));
        assert!(after_prom.tags.iter().any(|t| t == "scope:shell"));
        assert!(after_prom.tags.iter().any(|t| t == "team:core"));
        assert_eq!(after_prom.body["promoted_to"], json!(dec_id));
        let edges = store.edge_list(Some("idea_custom-preserve"), None).unwrap();
        let want_dst = format!("node:{dec_id}");
        assert!(edges.iter().any(|e| e.kind == "promoted_to" && e.dst == want_dst));
        let evs = store.events_since(seq_before, Some(32)).unwrap();
        assert!(evs.iter().any(|e| e.kind == "decision.created" && e.target == want_dst));
    }
    let promoted_idea_id = cj["idea_id"].as_str().expect("promoted idea_id");
    let promoted_idea = store.node_get(promoted_idea_id).unwrap().expect("promoted idea node");
    assert!(promoted_idea.has_tag("idea") && promoted_idea.has_tag("status:promoted"));
    let decision_id = cj["node"]["id"].as_str().unwrap();
    let prom_edges = store.edge_list(Some(promoted_idea_id), None).unwrap();
    let expected_dst = format!("node:{decision_id}");
    assert!(
        prom_edges
            .iter()
            .any(|e| e.kind == "promoted_to" && e.dst == expected_dst),
        "expected promoted_to edge {promoted_idea_id} -> {decision_id}: {prom_edges:?}"
    );

    let decision_nodes = store
        .node_query(NodeQuery {
            tags: vec!["decision".into()],
            limit: Some(50),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(decision_nodes.len(), 2, "expected 2 crystallized decision nodes in Store");
    assert!(decision_nodes.iter().any(|n| n.id == decision_id));

    u.end().await;
}

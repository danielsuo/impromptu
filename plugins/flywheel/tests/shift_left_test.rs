//! Tests for `ShiftLeftSubscriber` (`[flywheel.shift_left]`):
//! - threshold & sub-threshold (`shift_left: false` / `count < 2`) handling for `review.shift_left`,
//! - rolling `window_ms` pruning and per-fingerprint `cooldown_ms` gating,
//! - open `audit-key:shift-left:<fp>` / `FlywheelBinding` deduplication and idempotent replay,
//! - incident & escape paths (`review.fast_track_invalidated`, `trace.flywheel_promote_train`
//!   rollback, `trace.flywheel_landing_blocked`, resolved `P0` `source:human_feedback` tasks),
//! - `manual` vs `auto` triage modes + OOP `event/handle` + `flywheel/shift_left_status` RPC.

use impromptu_core::plugin::{StateGetParams, StateGetResult, METHOD_STATE_GET};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::Context;
use impromptu_flywheel::promote_train::{
    BatchTier, DiffRangeResult, PromoteCmdError, PromoteRunner, PromoteStepOutcome, PromoteTrain,
    SubmitOutcome, SubmitRunner,
};
use impromptu_flywheel::shift_left::classify_promote_failure;
use impromptu_flywheel::ui_assets::RepoChangedFile;
use impromptu_flywheel::{
    load_all_bindings, query_shift_left_status, run_plugin_io_with_store, FlywheelConfig,
    LandingGate, ShiftLeftConfig, ShiftLeftSourceKind, ShiftLeftSubscriber, TriageModeKind,
    TriageState, AUDIT_KEY_TAG_PREFIX, EVENT_REVIEW_DEFECT_RECORDED,
    EVENT_REVIEW_FAST_TRACK_INVALIDATED, EVENT_REVIEW_SHIFT_LEFT,
    EVENT_TRACE_FLYWHEEL_LANDING_BLOCKED, EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN,
    EVENT_TRACE_FLYWHEEL_SHIFT_LEFT_PROPOSED, FLYWHEEL_BINDING_TAG,
    METHOD_FLYWHEEL_SHIFT_LEFT_STATUS, SHIFT_LEFT_SOURCE_NAME, SHIFT_LEFT_STATE_NODE_ID,
};
use impromptu_store::{
    human_caller, Caller, Handle, MemoryBackend, Node, NodePutReq, NodeQuery, Store, StoreBackend,
    StoreEvent, StoreHooks, EVENT_STORE_COMMIT_AFTER,
};
use serde_json::{json, Value};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::BufReader;

fn hooked_store(cfg: FlywheelConfig) -> Store {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut ctx = Context::new();
    ctx.install(&LandingGate::new(cfg)).unwrap();
    let hooks = StoreHooks::new("default", backend.clone(), ctx).unwrap();
    Store::from_backend_unhooked(backend).with_hooks(hooks)
}

fn make_event(seq: u64, kind: &str, actor: &str, target: &str, payload: Value, ts: i64) -> StoreEvent {
    StoreEvent {
        seq,
        kind: kind.to_string(),
        actor: actor.to_string(),
        target: target.to_string(),
        payload,
        created_at: ts,
        client_op_id: None,
    }
}

fn close_binding_and_task(store: &Store, binding_id: &str) {
    let human = human_caller();
    let bnode = store.node_get(binding_id).unwrap().expect("binding exists");
    let mut b: impromptu_flywheel::FlywheelBinding =
        serde_json::from_value(bnode.body.clone()).unwrap();
    let task_id = b.execution_id.clone();
    b.triage_state = TriageState::Rejected {
        rejected_by: "human:owner".into(),
        rejected_at: 1_800_000_005_000,
        rejected_revision: b.revision_fingerprint.clone(),
        reason: Some("closed for test".into()),
    };
    let mut btags = bnode.tags.clone();
    btags.retain(|t| !t.starts_with("triage:"));
    btags.push("triage:rejected".into());
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some(binding_id.to_string()),
                tags: btags,
                body: serde_json::to_value(&b).unwrap(),
                expected_version: Some(bnode.version),
            },
        )
        .unwrap();

    if let Some(tid) = task_id {
        if let Some(tnode) = store.node_get(&tid).unwrap() {
            let mut body = tnode.body.clone();
            if let Some(obj) = body.as_object_mut() {
                obj.insert("status".into(), json!("done"));
            }
            let mut tags: Vec<String> = tnode
                .tags
                .into_iter()
                .filter(|t| !t.starts_with("status:"))
                .collect();
            tags.push("status:done".into());
            store
                .node_put(
                    &human,
                    NodePutReq {
                        id: Some(tid),
                        tags,
                        body,
                        expected_version: Some(tnode.version),
                    },
                )
                .unwrap();
        }
    }
}

#[tokio::test]
async fn sub_threshold_and_shift_left_false_stay_silent_then_propose_once_idempotently() {
    let cfg = FlywheelConfig::default();
    let store = hooked_store(cfg.clone());
    let sub = ShiftLeftSubscriber::new(cfg.clone());
    let store_caller = Caller::store();
    let t0 = 1_800_000_000_000;

    // 1. Sub-threshold (`count = 1`, `shift_left = false`) -> silent, 0 bindings.
    let ev1 = make_event(
        1,
        EVENT_REVIEW_SHIFT_LEFT,
        "agent:rev1",
        "node:rollup:missing_edge_test",
        json!({
            "defect_class": "missing_edge_test",
            "count": 1,
            "threshold": 2,
            "task_ids": ["task-1"],
            "review_ids": ["rev-1"],
            "reviewers": ["agent:rev1"],
            "last_seen_ms": t0,
            "shift_left": false,
            "trigger_task_id": "task-1",
            "trigger_review_id": "rev-1",
            "trigger_reviewer": "agent:rev1",
        }),
        t0,
    );
    let p1 = sub.process_store_event(&store, &store_caller, &ev1, t0).await.unwrap();
    assert!(p1.is_none(), "count=1 / shift_left=false must stay silent");
    assert!(load_all_bindings(&store).unwrap().is_empty());

    // 2. Threshold crossed (`count = 2`, `shift_left = true`) -> proposes exactly 1 binding.
    let t1 = t0 + 60_000;
    let ev2 = make_event(
        2,
        EVENT_REVIEW_SHIFT_LEFT,
        "agent:rev2",
        "node:rollup:missing_edge_test",
        json!({
            "defect_class": "missing_edge_test",
            "count": 2,
            "threshold": 2,
            "task_ids": ["task-1", "task-2"],
            "review_ids": ["rev-1", "rev-2"],
            "reviewers": ["agent:rev1", "agent:rev2"],
            "last_seen_ms": t1,
            "shift_left": true,
            "trigger_task_id": "task-2",
            "trigger_review_id": "rev-2",
            "trigger_reviewer": "agent:rev2",
        }),
        t1,
    );
    let p2 = sub
        .process_store_event(&store, &store_caller, &ev2, t1)
        .await
        .unwrap()
        .expect("threshold crossing must emit proposal");
    assert_eq!(p2.fingerprint, "defect:missing_edge_test");
    assert_eq!(p2.audit_key, format!("{AUDIT_KEY_TAG_PREFIX}defect:missing_edge_test"));
    assert_eq!(p2.source_kind, ShiftLeftSourceKind::ReviewShiftLeft);
    assert_eq!(p2.count, 2);
    assert!(!p2.auto_accepted);
    assert!(p2.task_id.is_none());
    assert_eq!(p2.target_paths, vec!["verifiers/doctor.sh", "eval/"]);

    let bindings = load_all_bindings(&store).unwrap();
    assert_eq!(bindings.len(), 1);
    let (_, b) = &bindings[0];
    assert_eq!(b.source_name, SHIFT_LEFT_SOURCE_NAME);
    assert_eq!(b.dedup_key, "shift-left:defect:missing_edge_test");
    assert!(matches!(b.triage_state, TriageState::Pending { .. }));
    assert!(b.labels.contains(&format!("{AUDIT_KEY_TAG_PREFIX}defect:missing_edge_test")));
    assert_eq!(b.file_scopes, vec!["verifiers/doctor.sh", "eval/"]);

    // 3. Replay identical event AND add a 3rd occurrence while binding is still open -> NO duplicate!
    assert!(sub.process_store_event(&store, &store_caller, &ev2, t1 + 1000).await.unwrap().is_none());
    let ev3 = make_event(
        3,
        EVENT_REVIEW_DEFECT_RECORDED,
        "agent:rev3",
        "node:task-3",
        json!({
            "task_id": "task-3",
            "review_id": "rev-3",
            "reviewer": "agent:rev3",
            "verdict": "changes",
            "defect_class": "missing_edge_test",
            "created_ms": t1 + 2000,
        }),
        t1 + 2000,
    );
    assert!(
        sub.process_store_event(&store, &store_caller, &ev3, t1 + 2000)
            .await
            .unwrap()
            .is_none(),
        "open shift-left binding must dedup additional occurrences"
    );
    assert_eq!(load_all_bindings(&store).unwrap().len(), 1);

    let status = query_shift_left_status(&store, &cfg, t1 + 2000).unwrap();
    assert_eq!(status.tracked_fingerprints, 1);
    assert_eq!(status.total_proposals_emitted, 1);
    assert_eq!(status.entries[0].occurrences.len(), 3);
}

#[tokio::test]
async fn rolling_window_expiry_and_cooldown_gate_reproposals() {
    let cfg = FlywheelConfig {
        shift_left: ShiftLeftConfig {
            enabled: true,
            min_occurrences: 2,
            window_ms: 100_000,
            cooldown_ms: 500_000,
            triage: TriageModeKind::Auto,
        },
        ..Default::default()
    };
    let store = hooked_store(cfg.clone());
    let sub = ShiftLeftSubscriber::new(cfg.clone());
    let store_caller = Caller::store();
    let t0 = 1_800_000_000_000;

    // Occurrence 1 at t0.
    let ev1 = make_event(
        1,
        EVENT_REVIEW_DEFECT_RECORDED,
        "agent:r1",
        "node:task-1",
        json!({
            "task_id": "task-1",
            "verdict": "changes",
            "defect_class": "raw_magic_string",
            "created_ms": t0,
        }),
        t0,
    );
    assert!(sub.process_store_event(&store, &store_caller, &ev1, t0).await.unwrap().is_none());

    // Occurrence 2 arrives AFTER window_ms expired -> occurrence 1 pruned, count=1 -> silent!
    let t_expired = t0 + 150_000;
    let ev2 = make_event(
        2,
        EVENT_REVIEW_DEFECT_RECORDED,
        "agent:r1",
        "node:task-2",
        json!({
            "task_id": "task-2",
            "verdict": "changes",
            "defect_class": "raw_magic_string",
            "created_ms": t_expired,
        }),
        t_expired,
    );
    assert!(
        sub.process_store_event(&store, &store_caller, &ev2, t_expired)
            .await
            .unwrap()
            .is_none(),
        "expired occurrence outside window_ms must be pruned"
    );

    // Occurrence 3 within window of occurrence 2 -> auto-dispatches task + binding!
    let t_hit = t_expired + 10_000;
    let ev3 = make_event(
        3,
        EVENT_REVIEW_DEFECT_RECORDED,
        "agent:r2",
        "node:task-3",
        json!({
            "task_id": "task-3",
            "verdict": "changes",
            "defect_class": "raw_magic_string",
            "created_ms": t_hit,
        }),
        t_hit,
    );
    let prop1 = sub
        .process_store_event(&store, &store_caller, &ev3, t_hit)
        .await
        .unwrap()
        .expect("2 in-window occurrences must propose");
    assert!(prop1.auto_accepted);
    let tid1 = prop1.task_id.clone().expect("auto triage creates task");
    let tnode = store.node_get(&tid1).unwrap().expect("task node exists");
    assert!(tnode.tags.contains(&format!("{AUDIT_KEY_TAG_PREFIX}defect:raw_magic_string")));
    assert_eq!(tnode.body["channel"], json!("imp::flywheel"));

    // Close the binding + task, then send new occurrences WITHIN cooldown -> suppressed!
    close_binding_and_task(&store, &prop1.binding_id);
    let t_cool = t_hit + 50_000;
    let ev4 = make_event(
        4,
        EVENT_REVIEW_DEFECT_RECORDED,
        "agent:r3",
        "node:task-4",
        json!({
            "task_id": "task-4",
            "verdict": "changes",
            "defect_class": "raw_magic_string",
            "created_ms": t_cool,
        }),
        t_cool,
    );
    assert!(
        sub.process_store_event(&store, &store_caller, &ev4, t_cool)
            .await
            .unwrap()
            .is_none(),
        "cooldown_ms must block repeat proposal right after closure"
    );

    // Advance past cooldown_ms (and keep at least 2 occurrences inside window_ms) -> epoch-2!
    let t_after_cool = t_hit + 600_000;
    let ev5 = make_event(
        5,
        EVENT_REVIEW_DEFECT_RECORDED,
        "agent:r4",
        "node:task-5",
        json!({
            "task_id": "task-5",
            "verdict": "changes",
            "defect_class": "raw_magic_string",
            "created_ms": t_after_cool,
        }),
        t_after_cool,
    );
    assert!(sub.process_store_event(&store, &store_caller, &ev5, t_after_cool).await.unwrap().is_none());
    let ev6 = make_event(
        6,
        EVENT_REVIEW_DEFECT_RECORDED,
        "agent:r5",
        "node:task-6",
        json!({
            "task_id": "task-6",
            "verdict": "changes",
            "defect_class": "raw_magic_string",
            "created_ms": t_after_cool + 1000,
        }),
        t_after_cool + 1000,
    );
    let prop2 = sub
        .process_store_event(&store, &store_caller, &ev6, t_after_cool + 1000)
        .await
        .unwrap()
        .expect("after cooldown expires, fresh in-window occurrences emit epoch-2");
    assert_ne!(prop2.binding_id, prop1.binding_id);
    assert_eq!(load_all_bindings(&store).unwrap().len(), 2);
}

#[tokio::test]
async fn incident_escape_signals_propose_verifiers_and_ignore_non_incidents() {
    let cfg = FlywheelConfig::default();
    let store = hooked_store(cfg.clone());
    let sub = ShiftLeftSubscriber::new(cfg.clone());
    let store_caller = Caller::store();
    let human = human_caller();
    let t0 = 1_800_000_000_000;

    // A. `review.fast_track_invalidated` (x2) -> `incident:fast_track_escape`
    let ft1 = make_event(
        1,
        EVENT_REVIEW_FAST_TRACK_INVALIDATED,
        "agent:swarm",
        "node:task-ft-1",
        json!({ "task_id": "task-ft-1", "change_id": "c1", "scope": "ui", "reason": "diff grew" }),
        t0,
    );
    let ft2 = make_event(
        2,
        EVENT_REVIEW_FAST_TRACK_INVALIDATED,
        "agent:swarm",
        "node:task-ft-2",
        json!({ "task_id": "task-ft-2", "change_id": "c2", "scope": "ui", "reason": "diff grew" }),
        t0 + 1000,
    );
    assert!(sub.process_store_event(&store, &store_caller, &ft1, t0).await.unwrap().is_none());
    let ft_prop = sub
        .process_store_event(&store, &store_caller, &ft2, t0 + 1000)
        .await
        .unwrap()
        .expect("2 fast-track invalidations must propose");
    assert_eq!(ft_prop.source_kind, ShiftLeftSourceKind::FastTrackEscape);
    assert_eq!(ft_prop.fingerprint, "incident:fast_track_escape:ui");

    // B. `trace.flywheel_promote_train`: non-rollback ignored; x2 rollbacks propose!
    let pt_ok = make_event(
        3,
        EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN,
        "store",
        "batch-1",
        json!({ "outcome": "promoted", "rev": 100 }),
        t0 + 2000,
    );
    assert!(sub.process_store_event(&store, &store_caller, &pt_ok, t0 + 2000).await.unwrap().is_none());
    let pt_rb1 = make_event(
        4,
        EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN,
        "store",
        "batch-2",
        json!({ "outcome": "rollback", "culprit_class": "ui_panic", "task_id": "task-rb-1", "culprit_cl": 101 }),
        t0 + 3000,
    );
    let pt_rb2 = make_event(
        5,
        EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN,
        "store",
        "batch-3",
        json!({ "outcome": "canary_failed", "culprit_class": "ui_panic", "task_id": "task-rb-2", "culprit_cl": 102 }),
        t0 + 4000,
    );
    assert!(sub.process_store_event(&store, &store_caller, &pt_rb1, t0 + 3000).await.unwrap().is_none());
    let rb_prop = sub
        .process_store_event(&store, &store_caller, &pt_rb2, t0 + 4000)
        .await
        .unwrap()
        .expect("2 canary rollbacks must propose");
    assert_eq!(rb_prop.source_kind, ShiftLeftSourceKind::CanaryRollback);
    assert_eq!(rb_prop.fingerprint, "incident:canary_rollback:ui_panic");

    // C. `trace.flywheel_landing_blocked` (x2)
    let lb1 = make_event(
        6,
        EVENT_TRACE_FLYWHEEL_LANDING_BLOCKED,
        "store",
        "node:task-lb-1",
        json!({ "task_id": "task-lb-1", "gate": "ratchet_regression" }),
        t0 + 5000,
    );
    let lb2 = make_event(
        7,
        EVENT_TRACE_FLYWHEEL_LANDING_BLOCKED,
        "store",
        "node:task-lb-2",
        json!({ "task_id": "task-lb-2", "gate": "ratchet_regression" }),
        t0 + 6000,
    );
    assert!(sub.process_store_event(&store, &store_caller, &lb1, t0 + 5000).await.unwrap().is_none());
    let lb_prop = sub
        .process_store_event(&store, &store_caller, &lb2, t0 + 6000)
        .await
        .unwrap()
        .expect("2 landing blocks must propose");
    assert_eq!(lb_prop.source_kind, ShiftLeftSourceKind::LandingBlocked);
    assert_eq!(lb_prop.fingerprint, "incident:landing_blocked:ratchet_regression");

    // D. Resolved P0 `source:human_feedback` tasks (P2 or todo ignored; 2 resolved P0s propose!)
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("fb-p2".into()),
                tags: vec![
                    "task".into(),
                    "source:human_feedback".into(),
                    "priority:2".into(),
                    "status:done".into(),
                    "defect:css_clip".into(),
                ],
                body: json!({ "title": "Minor CSS clip", "status": "done", "priority": 2, "updated_at_ms": t0 + 7000 }),
                expected_version: None,
            },
        )
        .unwrap();
    let ev_p2 = make_event(8, "node.put", "human:owner", "fb-p2", json!({}), t0 + 7000);
    assert!(sub.process_store_event(&store, &store_caller, &ev_p2, t0 + 7000).await.unwrap().is_none());

    for (idx, id) in [(9u64, "fb-p0-1"), (10u64, "fb-p0-2")] {
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec![
                        "task".into(),
                        "source:human_feedback".into(),
                        "priority:0".into(),
                        "status:done".into(),
                        "defect:css_clip".into(),
                    ],
                    body: json!({
                        "title": "P0 UI clip in prod",
                        "status": "done",
                        "priority": 0,
                        "updated_at_ms": t0 + 8000 + idx as i64 * 1000,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        let ev = make_event(
            idx,
            "node.put",
            "human:owner",
            id,
            json!({}),
            t0 + 8000 + idx as i64 * 1000,
        );
        let res = sub
            .process_store_event(&store, &store_caller, &ev, t0 + 8000 + idx as i64 * 1000)
            .await
            .unwrap();
        if idx == 9 {
            assert!(res.is_none());
        } else {
            let p = res.expect("2 resolved P0 human_feedback tasks must propose");
            assert_eq!(p.source_kind, ShiftLeftSourceKind::HumanFeedbackIncident);
            assert_eq!(p.fingerprint, "feedback:css_clip");
        }
    }

    // Open `audit-key:shift-left:<fp>` task node directly in Store blocks another proposal too!
    close_binding_and_task(&store, &ft_prop.binding_id);
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("manual-guard-task".into()),
                tags: vec![
                    "task".into(),
                    "status:in_progress".into(),
                    format!("{AUDIT_KEY_TAG_PREFIX}incident:fast_track_escape:ui"),
                ],
                body: json!({ "title": "Manual guard in flight", "status": "in_progress" }),
                expected_version: None,
            },
        )
        .unwrap();
    let ft_extra = make_event(
        11,
        EVENT_REVIEW_FAST_TRACK_INVALIDATED,
        "agent:swarm",
        "node:task-ft-3",
        json!({ "task_id": "task-ft-3", "change_id": "c3", "scope": "ui" }),
        t0 + 2_000_000_000,
    );
    assert!(
        sub.process_store_event(&store, &store_caller, &ft_extra, t0 + 2_000_000_000)
            .await
            .unwrap()
            .is_none(),
        "open audit-key task node must block duplicate proposal"
    );
}

#[tokio::test]
async fn oop_plugin_event_handle_and_shift_left_status_rpc_round_trip() {
    let cfg = FlywheelConfig::default();
    let store = hooked_store(cfg.clone());
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "[flywheel]\nenabled = true\n[flywheel.shift_left]\nenabled = true\n").unwrap();

    let (cw, sr) = tokio::io::duplex(64 * 1024);
    let (sw, cr) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(run_plugin_io_with_store(
        BufReader::new(sr),
        sw,
        store.clone(),
        human_caller(),
        cfg,
    ));

    // Provide a host `state/get` handler on the client peer so `ShiftLeftSubscriber::on_after`
    // can inspect `flywheel:shift_left:state` and bindings over real JSON-RPC!
    let store_state = store.clone();
    let mut reg = RpcRegistry::new();
    reg.register_rpc(METHOD_STATE_GET, move |params: StateGetParams| {
        let st = store_state.clone();
        async move {
            let key = params.key.trim();
            if let Some(id) = key.strip_prefix("node:") {
                let node = st.node_get(id).map_err(|e| {
                    impromptu_core::rpc::RpcError::new(
                        impromptu_core::rpc::RpcErrorCode::InternalError,
                        e.to_string(),
                    )
                })?;
                return Ok(StateGetResult {
                    value: node.map(|n| serde_json::to_value(n).unwrap()),
                });
            }
            if let Some(rest) = key.strip_prefix("nodes?") {
                let mut tags = Vec::new();
                let mut limit = None;
                for part in rest.split('&') {
                    if let Some(t) = part.strip_prefix("tag=") {
                        if !t.is_empty() {
                            tags.push(t.to_string());
                        }
                    } else if let Some(l) = part.strip_prefix("limit=") {
                        limit = l.parse::<usize>().ok();
                    }
                }
                let nodes = st
                    .node_query(NodeQuery { tags, limit, ..Default::default() })
                    .map_err(|e| {
                        impromptu_core::rpc::RpcError::new(
                            impromptu_core::rpc::RpcErrorCode::InternalError,
                            e.to_string(),
                        )
                    })?;
                return Ok(StateGetResult {
                    value: Some(serde_json::to_value(nodes).unwrap()),
                });
            }
            Ok(StateGetResult { value: None })
        }
    })
    .unwrap();

    let client = RpcPeer::spawn(BufReader::new(cr), cw, reg);
    let hello_resp = client
        .call(
            impromptu_turn::contract::METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION,
                "agent_id": "store",
                "host": { "config_path": cfg_path.to_string_lossy(), "principal": "store" },
                "config": {},
                "group_configs": {}
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("hello");
    assert!(
        hello_resp["events"]
            .as_array()
            .is_some_and(|evs| evs.iter().any(|e| e["pattern"] == json!(EVENT_STORE_COMMIT_AFTER))),
        "flywheel OOP plugin must subscribe to store.commit.after"
    );

    let now_ms = impromptu_store::epoch_now_ms();
    let ev = make_event(
        1,
        EVENT_REVIEW_SHIFT_LEFT,
        "agent:rev",
        "node:rollup:untyped_api",
        json!({
            "defect_class": "untyped_api",
            "count": 2,
            "threshold": 2,
            "task_ids": ["t-a", "t-b"],
            "review_ids": ["r-a", "r-b"],
            "last_seen_ms": now_ms,
            "shift_left": true,
        }),
        now_ms,
    );
    let handle_resp = client
        .call(
            impromptu_turn::contract::METHOD_EVENT_HANDLE,
            json!({
                "kind": EVENT_STORE_COMMIT_AFTER,
                "payload": serde_json::to_value(&ev).unwrap(),
                "parts": [],
                "state": {}
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("event/handle");

    let emits = handle_resp["emit"].as_array().expect("emit array");
    let apply = emits
        .iter()
        .find(|e| e["kind"] == json!(impromptu_store::EVENT_STORE_COMMIT_APPLY))
        .expect("StoreAfterCommit emitted");
    let req: impromptu_store::StoreAfterCommit =
        serde_json::from_value(apply["payload"].clone()).unwrap();
    assert!(
        req.on_ok_emit
            .iter()
            .any(|e| e.kind == EVENT_TRACE_FLYWHEEL_SHIFT_LEFT_PROPOSED),
        "on_ok_emit must announce shift-left proposal"
    );
    store
        .commit_as(&Caller::store(), &req.preconditions, &req.ops)
        .unwrap();

    assert!(store.node_get(SHIFT_LEFT_STATE_NODE_ID).unwrap().is_some());
    assert_eq!(load_all_bindings(&store).unwrap().len(), 1);

    let status = client
        .call(METHOD_FLYWHEEL_SHIFT_LEFT_STATUS, json!({}), Some(Duration::from_secs(5)), None)
        .await
        .expect("flywheel/shift_left_status RPC");
    assert_eq!(status["enabled"], json!(true));
    assert_eq!(status["tracked_fingerprints"], json!(1));
    assert_eq!(status["total_proposals_emitted"], json!(1));

    client
        .notify(impromptu_turn::contract::METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" }))
        .await
        .expect("shutdown");
    drop(client);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv).await.expect("shutdown");
}

#[tokio::test]
async fn defect_recorded_plus_shift_left_same_review_id_does_not_double_count_min_3() {
    let cfg = FlywheelConfig {
        shift_left: ShiftLeftConfig {
            enabled: true,
            min_occurrences: 3,
            window_ms: 86_400_000,
            cooldown_ms: 86_400_000,
            triage: TriageModeKind::Auto,
        },
        ..Default::default()
    };
    let store = hooked_store(cfg.clone());
    let sub = ShiftLeftSubscriber::new(cfg.clone());
    let store_caller = Caller::store();
    let t0 = 1_800_000_000_000;

    // Review 1: review.defect_recorded only -> count 1, silent.
    let d1 = make_event(
        1,
        EVENT_REVIEW_DEFECT_RECORDED,
        "agent:r1",
        "t-1",
        json!({
            "task_id": "t-1",
            "review_id": "rev-1",
            "reviewer": "agent:r1",
            "verdict": "changes",
            "defect_class": "missing_edge_test",
            "task_revision": "r1",
            "created_ms": t0,
        }),
        t0,
    );
    assert!(sub.process_store_event(&store, &store_caller, &d1, t0).await.unwrap().is_none());

    // Review 2: workflow::task_review emits BOTH review.defect_recorded AND review.shift_left
    // (with hardcoded threshold=2) in the same commit for review_id="rev-2".
    // Must deduplicate by review_id so occurrences.len() == 2 (< min_occurrences 3) and stay silent!
    let d2 = make_event(
        2,
        EVENT_REVIEW_DEFECT_RECORDED,
        "agent:r2",
        "t-2",
        json!({
            "task_id": "t-2",
            "review_id": "rev-2",
            "reviewer": "agent:r2",
            "verdict": "changes",
            "defect_class": "missing_edge_test",
            "task_revision": "r1",
            "created_ms": t0 + 1000,
        }),
        t0 + 1000,
    );
    assert!(sub.process_store_event(&store, &store_caller, &d2, t0 + 1000).await.unwrap().is_none());

    let sl2 = make_event(
        3,
        EVENT_REVIEW_SHIFT_LEFT,
        "agent:r2",
        "node:rollup:missing_edge_test",
        json!({
            "defect_class": "missing_edge_test",
            "count": 2,
            "threshold": 2,
            "task_ids": ["t-1", "t-2"],
            "review_ids": ["rev-1", "rev-2"],
            "trigger_task_id": "t-2",
            "trigger_review_id": "rev-2",
            "shift_left": true,
            "last_seen_ms": t0 + 1000,
        }),
        t0 + 1000,
    );
    assert!(
        sub.process_store_event(&store, &store_caller, &sl2, t0 + 1000)
            .await
            .unwrap()
            .is_none(),
        "review.defect_recorded + review.shift_left on same review_ids must not bypass min_occurrences=3"
    );
    let st_mid = query_shift_left_status(&store, &cfg, t0 + 1500).unwrap();
    assert_eq!(st_mid.entries[0].occurrences.len(), 2);
    assert_eq!(st_mid.total_proposals_emitted, 0);

    // Review 3: distinct review_id="rev-3" pushes count to 3 -> fires 1 proposal with count == 3,
    // and auto-accepted task has accepted_revision + flywheel_binding edge!
    let d3 = make_event(
        4,
        EVENT_REVIEW_DEFECT_RECORDED,
        "agent:r3",
        "t-3",
        json!({
            "task_id": "t-3",
            "review_id": "rev-3",
            "reviewer": "agent:r3",
            "verdict": "changes",
            "defect_class": "missing_edge_test",
            "task_revision": "r1",
            "created_ms": t0 + 2000,
        }),
        t0 + 2000,
    );
    let prop = sub
        .process_store_event(&store, &store_caller, &d3, t0 + 2000)
        .await
        .unwrap()
        .expect("3rd distinct review_id must emit proposal");
    assert_eq!(prop.count, 3);
    let tid = prop.task_id.expect("auto triage task_id");
    let tnode = store.node_get(&tid).unwrap().expect("auto task node");
    assert!(tnode.body.get("accepted_revision").and_then(Value::as_str).is_some());
    let edges = store
        .edge_list_by_kind(Some(&prop.binding_id), None, Some(FLYWHEEL_BINDING_TAG))
        .unwrap();
    assert!(edges.iter().any(|e| e.src == prop.binding_id && e.dst == Handle::Node(tid.clone()).as_str()));

    // Verify P2 >500 unrelated bindings & closed-task dedup: close `tid` BEFORE pipeline poll
    // flips binding.execution_phase, then verify a 4th distinct occurrence (with cooldown=0)
    // is NOT blocked by >500 unrelated bindings or stale binding execution_phase.
    let mut cfg_no_cd = cfg.clone();
    cfg_no_cd.shift_left.cooldown_ms = 0;
    let sub_no_cd = ShiftLeftSubscriber::new(cfg_no_cd);
    let mut close_tags = tnode.tags.clone();
    close_tags.retain(|t| t != "status:todo");
    close_tags.push("status:done".to_string());
    let mut close_body = tnode.body.clone();
    close_body["status"] = json!("done");
    store
        .node_put(
            &human_caller(),
            NodePutReq {
                id: Some(tid.clone()),
                tags: close_tags,
                body: close_body,
                expected_version: Some(tnode.version),
            },
        )
        .unwrap();
    let d4 = make_event(
        5,
        EVENT_REVIEW_DEFECT_RECORDED,
        "agent:r4",
        "t-4",
        json!({
            "task_id": "t-4",
            "review_id": "rev-4",
            "reviewer": "agent:r4",
            "verdict": "changes",
            "defect_class": "missing_edge_test",
            "task_revision": "r1",
            "created_ms": t0 + 3000,
        }),
        t0 + 3000,
    );
    let prop2 = sub_no_cd
        .process_store_event(&store, &store_caller, &d4, t0 + 3000)
        .await
        .unwrap()
        .expect("closed auto task must allow re-proposal when cooldown=0 even before binding phase flips");
    assert_ne!(prop2.binding_id, prop.binding_id);
}

#[tokio::test]
async fn p0_human_feedback_tasks_cluster_by_scope_and_file_scopes() {
    let cfg = FlywheelConfig {
        shift_left: ShiftLeftConfig {
            enabled: true,
            min_occurrences: 2,
            window_ms: 86_400_000,
            cooldown_ms: 86_400_000,
            triage: TriageModeKind::Manual,
        },
        ..Default::default()
    };
    let store = hooked_store(cfg.clone());
    let sub = ShiftLeftSubscriber::new(cfg.clone());
    let owner = human_caller();
    let store_caller = Caller::store();
    let t0 = 1_800_000_000_000;

    // Exact shape produced by FeedbackFlywheel::build_promotion_plan (scope:<s >, file_scopes, updated_ms, distinct titles).
    for (idx, title) in ["Settings toggle clips on Safari", "Settings modal stuck loading"].iter().enumerate() {
        let tid = format!("fb-p0-{idx}");
        let ts = t0 + (idx as i64) * 1000;
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some(tid.clone()),
                    tags: vec![
                        "task".into(),
                        "status:done".into(),
                        "source:human_feedback".into(),
                        "priority:0".into(),
                        "scope:ui/settings".into(),
                    ],
                    body: json!({
                        "kind": "task",
                        "title": title,
                        "status": "done",
                        "priority": 0,
                        "source": "human_feedback",
                        "file_scopes": ["ui/settings"],
                        "updated_ms": ts,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        let ev = make_event(
            (idx + 1) as u64,
            "node.put",
            "human:owner",
            &tid,
            json!({ "id": tid }),
            ts,
        );
        let res = sub.process_store_event(&store, &store_caller, &ev, ts).await.unwrap();
        if idx == 0 {
            assert!(res.is_none(), "single P0 feedback task must stay silent");
        } else {
            let prop = res.expect("2nd P0 feedback task in same scope:ui/settings must propose");
            assert_eq!(prop.source_kind, ShiftLeftSourceKind::HumanFeedbackIncident);
            assert_eq!(prop.fingerprint, "feedback:ui_settings");
            assert_eq!(prop.count, 2);
        }
    }
}

struct NoopSubmit;
impl SubmitRunner for NoopSubmit {
    fn run_submit<'a>(
        &'a self,
        _task: &'a Node,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, SubmitOutcome> {
        Box::pin(async { SubmitOutcome::Submitted { submitted_cl: 1, receipt: json!({ "ok": true }) } })
    }
}

struct RollbackPromoteRunner {
    fail_cls: Vec<u64>,
}

impl PromoteRunner for RollbackPromoteRunner {
    fn diff_range<'a>(
        &'a self,
        _from_rev: u64,
        _to_rev: u64,
        batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<DiffRangeResult, String>> {
        Box::pin(async move {
            let files = vec![RepoChangedFile::new("plugins/flywheel/src/lib.rs", false)];
            let per_rev = batch_cls.iter().map(|cl| (*cl, files.clone())).collect();
            Ok(DiffRangeResult { files, per_rev })
        })
    }
    fn verify_docs<'a>(
        &'a self,
        _from_rev: u64,
        _to_rev: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async { Ok(json!({})) })
    }
    fn promote_ui<'a>(
        &'a self,
        _from_rev: u64,
        _to_rev: u64,
        _min_binary_cl: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async { Ok(json!({})) })
    }
    fn verify_canary_rev<'a>(
        &'a self,
        rev: u64,
        _tier: BatchTier,
        _min_binary_cl: u64,
        _tip_task: &'a Node,
        batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            if batch_cls.contains(&103) {
                return Err(PromoteCmdError::Fatal("canary failed at cl/103".to_string()));
            }
            Ok(json!({ "canary": rev }))
        })
    }
    fn promote_main_rev<'a>(
        &'a self,
        rev: u64,
        _tier: BatchTier,
        _min_binary_cl: u64,
        _tip_task: &'a Node,
        batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            if let Some(bad) = batch_cls.iter().find(|c| self.fail_cls.contains(c)) {
                return Err(PromoteCmdError::Fatal(format!("promote main failed at cl/{bad}")));
            }
            Ok(json!({ "promoted": rev }))
        })
    }
    fn rollback_main<'a>(
        &'a self,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn promote_train_rollbacks_emit_trace_events_consumed_by_shift_left() {
    let mut cfg = FlywheelConfig {
        scope_channels: vec!["imp::flywheel".into()],
        shift_left: ShiftLeftConfig {
            enabled: true,
            min_occurrences: 2,
            window_ms: 86_400_000,
            cooldown_ms: 86_400_000,
            triage: TriageModeKind::Manual,
        },
        ..Default::default()
    };
    cfg.landing.submit_cmd = Some(vec!["mock-submit".into()]);
    cfg.promotion.dev_url = Some("http://127.0.0.1:7701".into());
    cfg.promotion.main_url = Some("http://127.0.0.1:7700".into());
    cfg.promotion.stage_dev_cmd = Some(vec!["mock-stage-dev".into()]);
    cfg.promotion.promote_main_cmd = Some(vec!["mock-promote-main".into()]);
    cfg.promotion.auto_bisect = true;
    cfg.promotion.max_canary_failures = 1;

    let store = hooked_store(cfg.clone());
    let owner = human_caller();

    // 1. Single-CL fatal rollback (cl/101) with fast_track_approval -> emits rollback trace with fast_track_task_ids.
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("pt-rb-1".into()),
                tags: vec!["task".into(), "status:approved".into(), "channel:imp::flywheel".into()],
                body: json!({
                    "title": "Fast-tracked bad CL 101",
                    "status": "approved",
                    "submitted_cl": 101,
                    "fast_track_approval": { "change_id": "101" },
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let train = PromoteTrain::with_runners(
        store.clone(),
        owner.clone(),
        Arc::new(RwLock::new(cfg.clone())),
        Arc::new(NoopSubmit),
        Arc::new(RollbackPromoteRunner { fail_cls: vec![101, 103] }),
    );
    let out1 = train.run_promote_once().await.unwrap();
    assert!(matches!(out1, PromoteStepOutcome::Failed { .. }), "out1={out1:?}");

    // 2. Multi-CL bisect isolation (cl/102 clean, cl/103 culprit) -> emits bisect_culprit trace.
    for (tid, cl) in [("pt-ok-2", 102u64), ("pt-rb-3", 103u64)] {
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some(tid.into()),
                    tags: vec!["task".into(), "status:approved".into(), "channel:imp::flywheel".into()],
                    body: json!({
                        "title": format!("CL {cl}"),
                        "status": "approved",
                        "submitted_cl": cl,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    let out2 = train.run_promote_once().await.unwrap();
    assert!(
        matches!(out2, PromoteStepOutcome::Bisected { culprit_cl: 103, .. }),
        "out2={out2:?}"
    );

    let trace_evs: Vec<StoreEvent> = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN)
        .collect();
    assert_eq!(trace_evs.len(), 2, "expected 2 promote rollback traces, got {trace_evs:?}");
    assert_eq!(trace_evs[0].payload["outcome"], json!("rollback"));
    assert_eq!(trace_evs[0].payload["fast_track_task_ids"], json!(["pt-rb-1"]));
    assert_eq!(trace_evs[0].payload.get("culprit_class"), Some(&Value::Null));
    assert_eq!(trace_evs[0].payload["failed_targets"], json!([]));
    assert_eq!(trace_evs[1].payload["outcome"], json!("bisect_culprit"));
    assert_eq!(trace_evs[1].payload["task_ids"], json!(["pt-rb-3"]));
    assert_eq!(trace_evs[1].payload.get("culprit_class"), Some(&Value::Null));
    assert_eq!(trace_evs[1].payload["failed_targets"], json!([]));

    // Feed both real emitted traces to ShiftLeftSubscriber -> proposes CanaryRollback verifier ratchet!
    let sub = ShiftLeftSubscriber::new(cfg.clone());
    let store_caller = Caller::store();
    let now = impromptu_store::epoch_now_ms();
    assert!(sub.process_store_event(&store, &store_caller, &trace_evs[0], now).await.unwrap().is_none());
    let prop = sub
        .process_store_event(&store, &store_caller, &trace_evs[1], now + 100)
        .await
        .unwrap()
        .expect("2 real PromoteTrain rollback traces must propose CanaryRollback ratchet");
    assert_eq!(prop.source_kind, ShiftLeftSourceKind::CanaryRollback);
    assert_eq!(prop.fingerprint, "incident:canary_rollback:binary");
}

struct ScriptedCanaryRunner {
    canary_errors: std::collections::BTreeMap<u64, String>,
}

impl PromoteRunner for ScriptedCanaryRunner {
    fn diff_range<'a>(
        &'a self,
        _from_rev: u64,
        _to_rev: u64,
        batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<DiffRangeResult, String>> {
        Box::pin(async move {
            let files = vec![RepoChangedFile::new("plugins/flywheel/src/lib.rs", false)];
            let per_rev = batch_cls.iter().map(|cl| (*cl, files.clone())).collect();
            Ok(DiffRangeResult { files, per_rev })
        })
    }
    fn verify_docs<'a>(
        &'a self,
        _from_rev: u64,
        _to_rev: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async { Ok(json!({})) })
    }
    fn promote_ui<'a>(
        &'a self,
        _from_rev: u64,
        _to_rev: u64,
        _min_binary_cl: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async { Ok(json!({})) })
    }
    fn verify_canary_rev<'a>(
        &'a self,
        rev: u64,
        _tier: BatchTier,
        _min_binary_cl: u64,
        _tip_task: &'a Node,
        batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            for cl in batch_cls {
                if let Some(err) = self.canary_errors.get(cl) {
                    return Err(PromoteCmdError::Fatal(err.clone()));
                }
            }
            Ok(json!({ "canary": rev }))
        })
    }
    fn promote_main_rev<'a>(
        &'a self,
        rev: u64,
        _tier: BatchTier,
        _min_binary_cl: u64,
        _tip_task: &'a Node,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move { Ok(json!({ "promoted": rev })) })
    }
    fn rollback_main<'a>(
        &'a self,
        _cfg: &'a FlywheelConfig,
    ) -> impromptu_flywheel::promote_train::BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn promote_train_distinct_binary_test_failures_do_not_collide_until_same_target_repeats() {
    let mut cfg = FlywheelConfig {
        scope_channels: vec!["imp::flywheel".into()],
        shift_left: ShiftLeftConfig {
            enabled: true,
            min_occurrences: 2,
            window_ms: 86_400_000,
            cooldown_ms: 86_400_000,
            triage: TriageModeKind::Manual,
        },
        ..Default::default()
    };
    cfg.landing.submit_cmd = Some(vec!["mock-submit".into()]);
    cfg.promotion.dev_url = Some("http://127.0.0.1:7701".into());
    cfg.promotion.main_url = Some("http://127.0.0.1:7700".into());
    cfg.promotion.stage_dev_cmd = Some(vec!["mock-stage-dev".into()]);
    cfg.promotion.promote_main_cmd = Some(vec!["mock-promote-main".into()]);
    cfg.promotion.auto_bisect = true;
    cfg.promotion.max_canary_failures = 1;

    let swarm_err = concat!(
        "stage_dev exited 1: deploying dev for rev 201\n",
        r#"Error: "bazel test --test_output=errors //org/team/impromptu/plugins/swarm/... failed (exit status: 3): "#,
        r#"INFO: Build completed, 1 test FAILED\n"#,
        r#"//org/team/impromptu/plugins/swarm:wake_router_test   PASSED in 1.4s\n"#,
        r#"//org/team/impromptu/plugins/swarm:rules_test         NO STATUS\n"#,
        r#"//org/team/impromptu/plugins/swarm:node_watch_test    FAILED in 10.6s\n"#,
        r#"Invocation failed with message: tests failed; dev LKG rollback: restored 2 binaries""#,
    );
    let deploy_err = concat!(
        "stage_dev exited 1: deploying dev for rev 203\n",
        r#"Error: "bazel test --test_output=errors //org/team/impromptu/vendor/deploy/... failed (exit status: 3): "#,
        r#"INFO: Build completed, 1 test FAILED\n"#,
        r#"//org/team/impromptu/vendor/deploy:deploy_test        PASSED in 19.5s\n"#,
        r#"//org/team/impromptu/vendor/deploy:ui_assets_test     FAILED in 32.6s\n"#,
        r#"Invocation failed with message: tests failed; dev LKG rollback: restored 2 binaries""#,
    );
    let swarm_err_repeat = concat!(
        "stage_dev exited 1: deploying dev for rev 204\n",
        "Error: \"bazel test failed (exit status: 3):\\n",
        "FAIL: //org/team/impromptu/plugins/swarm:node_watch_test (Exit 101)\\n",
        "//org/team/impromptu/plugins/swarm:node_watch_test    (cached) FAILED in 6.3s\\n\"",
    );

    let store = hooked_store(cfg.clone());
    let owner = human_caller();
    let put_approved = |tid: &str, cl: u64| {
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some(tid.into()),
                    tags: vec![
                        "task".into(),
                        "status:approved".into(),
                        "channel:imp::flywheel".into(),
                    ],
                    body: json!({
                        "title": format!("Change {cl}"),
                        "status": "approved",
                        "submitted_cl": cl,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    };

    let train = PromoteTrain::with_runners(
        store.clone(),
        owner.clone(),
        Arc::new(RwLock::new(cfg.clone())),
        Arc::new(NoopSubmit),
        Arc::new(ScriptedCanaryRunner {
            canary_errors: [
                (201, swarm_err.to_string()),
                (203, deploy_err.to_string()),
                (204, swarm_err_repeat.to_string()),
            ]
            .into_iter()
            .collect(),
        }),
    );

    put_approved("pt-t-201", 201);
    assert!(matches!(train.run_promote_once().await.unwrap(), PromoteStepOutcome::Failed { .. }));

    put_approved("pt-t-202", 202);
    put_approved("pt-t-203", 203);
    assert!(matches!(
        train.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Bisected { culprit_cl: 203, .. }
    ));

    put_approved("pt-t-204", 204);
    assert!(matches!(train.run_promote_once().await.unwrap(), PromoteStepOutcome::Failed { .. }));

    let trace_evs: Vec<StoreEvent> = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN)
        .collect();
    assert_eq!(trace_evs.len(), 3);
    assert_eq!(trace_evs[0].payload["tier"], json!("binary"));
    assert_eq!(
        trace_evs[0].payload["culprit_class"],
        json!("test_plugins_swarm_node_watch_test")
    );
    assert_eq!(
        trace_evs[0].payload["failed_targets"],
        json!(["plugins/swarm:node_watch_test"])
    );
    assert_eq!(trace_evs[1].payload["tier"], json!("binary"));
    assert_eq!(trace_evs[1].payload["outcome"], json!("bisect_culprit"));
    assert_eq!(
        trace_evs[1].payload["culprit_class"],
        json!("test_vendor_deploy_ui_assets_test")
    );
    assert_eq!(
        trace_evs[1].payload["failed_targets"],
        json!(["vendor/deploy:ui_assets_test"])
    );

    let sub = ShiftLeftSubscriber::new(cfg.clone());
    let store_caller = Caller::store();
    let now = impromptu_store::epoch_now_ms();
    assert!(sub.process_store_event(&store, &store_caller, &trace_evs[0], now).await.unwrap().is_none());
    assert!(
        sub.process_store_event(&store, &store_caller, &trace_evs[1], now + 100)
            .await
            .unwrap()
            .is_none(),
        "distinct failing targets on binary tier must not collapse into a single 2x proposal"
    );
    let mid = query_shift_left_status(&store, &cfg, now + 100).unwrap();
    assert_eq!(mid.tracked_fingerprints, 2);
    assert!(mid.entries.iter().all(|e| e.fingerprint != "incident:canary_rollback:binary"));

    let prop = sub
        .process_store_event(&store, &store_caller, &trace_evs[2], now + 200)
        .await
        .unwrap()
        .expect("second failure of the same target must propose CanaryRollback");
    assert_eq!(prop.source_kind, ShiftLeftSourceKind::CanaryRollback);
    assert_eq!(
        prop.fingerprint,
        "incident:canary_rollback:test_plugins_swarm_node_watch_test"
    );
    assert_eq!(prop.sample_task_ids, vec!["pt-t-204", "pt-t-201"]);
}

#[test]
fn classify_promote_failure_handles_targets_statuses_truncation_and_gates() {
    // Build vs timeout vs test, plus FAIL: upgraded to TIMEOUT and external @repo// label.
    let build = classify_promote_failure(
        "//org/impromptu/plugins/a:alpha_test FAILED TO BUILD\n//org/impromptu/plugins/a:beta_test NO STATUS\n",
    );
    assert_eq!(build.culprit_class.as_deref(), Some("build_plugins_a_alpha_test"));
    assert_eq!(build.failed_targets, vec!["plugins/a:alpha_test"]);

    let timeout = classify_promote_failure(
        "FAIL: @repo//org/impromptu/plugins/a:slow_test (timeout)\n@repo//org/impromptu/plugins/a:slow_test TIMEOUT in 300.0s\n",
    );
    assert_eq!(timeout.culprit_class.as_deref(), Some("timeout_plugins_a_slow_test"));
    assert_eq!(timeout.failed_targets, vec!["plugins/a:slow_test"]);

    let root_label = classify_promote_failure("stage_dev exited 1: //org/impromptu:root_test FAILED");
    assert_eq!(root_label.culprit_class.as_deref(), Some("test_root_test"));
    assert_eq!(root_label.failed_targets, vec!["root_test"]);

    // Multi-target classification is order-independent and distinguishes status kinds.
    let multi_ab = classify_promote_failure(
        "//plugins/swarm:role_pool_test FAILED in 34.2s\n//plugins/swarm:rules_test FAILED in 5.2s\n",
    );
    let multi_ba = classify_promote_failure(
        "//plugins/swarm:rules_test FAILED in 5.2s\n//plugins/swarm:role_pool_test FAILED in 34.2s\n",
    );
    assert_eq!(multi_ab, multi_ba);
    assert!(multi_ab.culprit_class.as_deref().unwrap().starts_with("test_multi_2_"));
    assert_eq!(
        multi_ab.failed_targets,
        vec!["plugins/swarm:role_pool_test", "plugins/swarm:rules_test"]
    );
    let multi_build = classify_promote_failure(
        "//plugins/swarm:role_pool_test FAILED TO BUILD\n//plugins/swarm:rules_test FAILED TO BUILD\n",
    );
    assert!(multi_build.culprit_class.as_deref().unwrap().starts_with("build_multi_2_"));
    assert_ne!(multi_ab.culprit_class, multi_build.culprit_class);

    // > 48-char target names sharing a long prefix stay <= 48 chars without colliding.
    let long_a = classify_promote_failure(
        "//org/impromptu/plugins/services/nested:very_long_shared_prefix_integration_alpha_test FAILED in 1s",
    );
    let long_b = classify_promote_failure(
        "//org/impromptu/plugins/services/nested:very_long_shared_prefix_integration_beta_test FAILED in 1s",
    );
    let slug_a = long_a.culprit_class.unwrap();
    let slug_b = long_b.culprit_class.unwrap();
    assert!(slug_a.len() <= 48, "slug_a={slug_a}");
    assert!(slug_b.len() <= 48, "slug_b={slug_b}");
    assert_ne!(slug_a, slug_b);

    // Cargo/libtest lines (ignoring `test result: FAILED.`), and build labels win when both appear.
    let libtest = classify_promote_failure(
        "stage_dev exited 1: Error: \"test dag::unblocks_last - should panic ... FAILED\\ntest result: FAILED. 0 passed; 1 failed\\nerror: test failed\"",
    );
    assert_eq!(libtest.culprit_class.as_deref(), Some("test_dag_unblocks_last"));
    assert_eq!(libtest.failed_targets, vec!["dag::unblocks_last"]);
    let libtest_before_err = classify_promote_failure(
        "test dag::unblocks_last ... FAILED\nerror: test failed, to rerun pass `--test dag`",
    );
    assert_eq!(libtest_before_err.culprit_class.as_deref(), Some("test_dag_unblocks_last"));
    let both = classify_promote_failure(
        "test dag::unblocks_last ... FAILED\n//plugins/swarm:node_watch_test FAILED in 2s\n",
    );
    assert_eq!(both.culprit_class.as_deref(), Some("test_plugins_swarm_node_watch_test"));

    // Non-target error classes ignore informational preamble before `Error:` / `error:`.
    let cases = [
        (
            "ui_promote exited 1: Error: \"live :7700 UI probes failed after overlay swap: GET /api/state failed\"",
            Some("ui_probe_failed"),
        ),
        (
            "stage_dev exited 2: error: unexpected argument '--promoter' found\nUsage: deploy sync",
            Some("cli_arg_error"),
        ),
        (
            "promote_main exited 1: Error: \"failed to delegate: Text file busy (os error 26)\"",
            Some("exec_file_busy"),
        ),
        (
            "stage_dev exited 1: preamble /readyz returned 200 and build failed note\nError: \"verifiers/doctor.sh --strict failed (exit status: 1)\"",
            Some("gate_doctor"),
        ),
        (
            "stage_dev exited 1: Error: \"verifiers/pre_push_audit.sh --fast failed\"",
            Some("gate_pre_push_audit"),
        ),
        (
            "stage_dev exited 1: Error: \"ui/scripts/build_frontend.sh --check failed\"",
            Some("gate_frontend_build"),
        ),
        (
            "stage_dev exited 1: Error: \"dev :7701 warm-up probes failed (GET /readyz ok=false)\"",
            Some("health_probe_failed"),
        ),
        (
            "stage_dev exited 1: Error: \"dev :7701 restart failed (unit inactive)\"",
            Some("restart_failed"),
        ),
        (
            "stage_dev exited 1: Error: \"dev gate task panicked: boom\"",
            Some("panic"),
        ),
        (
            "stage_dev exited 1: Error: \"could not compile `impromptu_flywheel`\"",
            Some("build_failed"),
        ),
        (
            "stage_dev exited 1: Error: \"test result: FAILED. 10 passed; 1 failed\"",
            Some("tests_failed"),
        ),
        (
            "stage_dev exited 1: Error: \"probe timed out after 30s\"",
            Some("timeout"),
        ),
        (
            "stage_dev exited 1: preamble /readyz failed\nError: \"opaque vendor failure\"",
            Some("stage_dev_exit_1"),
        ),
        (
            "promote_main failed to run '/missing/bin': No such file or directory",
            Some("promote_main_spawn_failed"),
        ),
        ("canary failed at cl/103", None),
    ];
    for (input, expected) in cases {
        let got = classify_promote_failure(input);
        assert_eq!(got.culprit_class.as_deref(), expected, "input={input}");
        assert!(got.failed_targets.is_empty(), "input={input}");
    }
}

#[tokio::test]
async fn rollback_fingerprint_precedence_rejects_bare_tier_and_classifies_legacy_events() {
    let cfg = FlywheelConfig {
        shift_left: ShiftLeftConfig {
            enabled: true,
            min_occurrences: 2,
            window_ms: 86_400_000,
            cooldown_ms: 86_400_000,
            triage: TriageModeKind::Manual,
        },
        ..Default::default()
    };
    let store = hooked_store(cfg.clone());
    let sub = ShiftLeftSubscriber::new(cfg.clone());
    let caller = Caller::store();
    let t0 = impromptu_store::epoch_now_ms();

    let events = [
        // Explicit non-tier culprit_class wins over failed_targets, reason, error, and tier.
        json!({
            "outcome": "rollback",
            "tier": "binary",
            "culprit_class": "custom_gate",
            "failed_targets": ["//plugins/a:one_test"],
            "reason": "ignored_reason",
            "error": "//plugins/b:two_test FAILED",
            "task_id": "t1",
            "target_rev": 1
        }),
        // Bare BatchTier culprit_class ("BINARY") is skipped in favor of failed_targets.
        json!({
            "outcome": "canary_failed",
            "tier": "binary",
            "culprit_class": "BINARY",
            "failed_targets": ["//org/impromptu/plugins/a:one_test"],
            "reason": "ignored_reason",
            "task_id": "t2",
            "target_rev": 2
        }),
        // Bare tier ("ui-only") and empty failed_targets fall through to reason before error/tier.
        json!({
            "outcome": "canary_failed",
            "tier": "ui_only",
            "culprit_class": "ui-only",
            "failed_targets": [],
            "reason": "overlay_digest_mismatch",
            "error": "ui_promote exited 1: Error: \"ui probes failed\"",
            "task_id": "t3",
            "target_rev": 3
        }),
        // Legacy event (no culprit_class/failed_targets, bare-tier reason) classifies from error.
        json!({
            "outcome": "bisect_culprit",
            "tier": "binary",
            "reason": "docs_only",
            "error": "stage_dev exited 1: Error: \"//org/impromptu/plugins/b:two_test FAILED in 1s\"",
            "task_id": "t4",
            "culprit_cl": 4
        }),
        // No attribution fields and no tier falls back to canary_rollback.
        json!({
            "outcome": "rollback",
            "task_id": "t5",
            "target_rev": 5
        }),
    ];

    for (idx, payload) in events.into_iter().enumerate() {
        let ev = make_event(
            (idx + 1) as u64,
            EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN,
            "store",
            &format!("batch:{}", idx + 1),
            payload,
            t0 + (idx as i64) * 10,
        );
        assert!(sub.process_store_event(&store, &caller, &ev, ev.created_at).await.unwrap().is_none());
    }

    let status = query_shift_left_status(&store, &cfg, t0 + 100).unwrap();
    let fps: Vec<&str> = status.entries.iter().map(|e| e.fingerprint.as_str()).collect();
    assert_eq!(
        fps,
        vec![
            "incident:canary_rollback:canary_rollback",
            "incident:canary_rollback:custom_gate",
            "incident:canary_rollback:overlay_digest_mismatch",
            "incident:canary_rollback:test_plugins_a_one_test",
            "incident:canary_rollback:test_plugins_b_two_test",
        ]
    );
}

#[tokio::test]
async fn classify_promote_failure_attributes_health_probe_http_and_separates_from_stage_exit() {
    let models_404_a = concat!(
        "stage_dev exited 1: deploying & verifying :7701 dev for rev 301\n",
        r#"Error: "isolated promoter ephemeral UI server failed (ephemeral `imp ui` at http://127.0.0.1:40567 failed health probes (bound in 2.01s of 60s): GET /api/models returned HTTP 404; server log tail:\n"#,
        r#"[ui] WARNING: ui.auth_dir must be outside mounted store parent directory\n"#,
        r#"store-ui listening on http://127.0.0.1:40567); restored 2 isolated promoter binary(ies) from .lkg""#,
    );
    let models_404_b = concat!(
        "stage_dev exited 1: deploying & verifying :7701 dev for rev 302\n",
        r#"Error: "isolated promoter ephemeral UI server failed (ephemeral `imp ui` at http://127.0.0.1:46245 failed health probes (bound in 2.08s of 60s): GET /api/models returned HTTP 404; server log tail:\n"#,
        r#"GET /favicon.ico returned HTTP 404\n"#,
        r#"store-ui listening on http://127.0.0.1:46245); restored 2 isolated promoter binary(ies) from .lkg""#,
    );

    let cases = [
        (models_404_a, Some("health_probe_404_api_models")),
        (models_404_b, Some("health_probe_404_api_models")),
        (
            "stage_dev exited 1: Error: \"ephemeral `imp ui` failed health probes: GET /api/models/catalog?include_unavailable=1 returned HTTP 404\"",
            Some("health_probe_404_api_models_catalog"),
        ),
        (
            "stage_dev exited 1: Error: \"dev :7701 warm-up probes failed (GET /healthz returned unexpected HTTP 503)\"",
            Some("health_probe_503_healthz"),
        ),
        (
            "stage_dev exited 1: Error: \"isolated promoter ephemeral :40567 probe failed (GET / returned HTTP 500)\"",
            Some("health_probe_500_root"),
        ),
        (
            "stage_dev exited 1: Error: \"timed out after 30s waiting for http://127.0.0.1:7701/readyz (/readyz returned HTTP 503)\"",
            Some("health_probe_503_readyz"),
        ),
        (
            "stage_dev exited 1: Error: \"GET http://127.0.0.1:7701/readyz returned HTTP 503 (expected 200)\"",
            Some("health_probe_503_readyz"),
        ),
        (
            "stage_dev exited 1: Error: \"dev :7701 /readyz returned HTTP 404 Not Found\"",
            Some("health_probe_404_readyz"),
        ),
        (
            "stage_dev exited 1: Error: \"GET http://127.0.0.1:7701/readyz returned HTTP 200 but unhealthy payload (ok=false)\"",
            Some("health_probe_failed"),
        ),
        (
            "stage_dev exited 1: Error: \"ephemeral `imp ui` failed health probes: GET /api/models/catalog response missing 'models' array\"",
            Some("health_probe_failed"),
        ),
        (
            "stage_dev exited 1: Error: \"GET /api/models/catalog still warming (warming=true)\"",
            Some("health_probe_failed"),
        ),
        (
            "stage_dev exited 1: Error: \"ephemeral `imp ui` failed health probes: GET / returned invalid or empty UI shell HTML\"",
            Some("health_probe_failed"),
        ),
        (
            "stage_dev exited 1: Error: \"apply failed health probe (boom); rolled back to prev\"",
            Some("health_probe_failed"),
        ),
        (
            "stage_dev exited 1: health probe failed at rev 203",
            Some("health_probe_failed"),
        ),
        // Server log tail must not hijack the probe route/status or mask an opaque error.
        (
            "stage_dev exited 1: Error: \"failed health probes: GET /readyz ok=false; server log tail:\\nGET /favicon.ico returned HTTP 404\"",
            Some("health_probe_failed"),
        ),
        (
            "stage_dev exited 1: Error: \"opaque startup failure; server log tail:\\nGET /readyz returned HTTP 503\"",
            Some("stage_dev_exit_1"),
        ),
        // Non-probe boundaries: restart_failed, /api/models/refresh, file suffix, cache_probe, build-info, UI asset probe.
        (
            "stage_dev exited 1: Error: \"dev :7701 restart failed (POST http://127.0.0.1:7701/api/restart returned HTTP 500)\"",
            Some("restart_failed"),
        ),
        (
            "stage_dev exited 1: Error: \"POST /api/models/refresh failed\"",
            Some("stage_dev_exit_1"),
        ),
        (
            "stage_dev exited 1: Error: \"reading plugins/foo/healthz.rs failed\"",
            Some("stage_dev_exit_1"),
        ),
        (
            "stage_dev exited 1: Error: \"cache_probe failed: prefix mismatch\"",
            Some("stage_dev_exit_1"),
        ),
        (
            "stage_dev exited 1: Error: \"failed to probe --build-info on /bin/imp: bad json\"",
            Some("stage_dev_exit_1"),
        ),
        (
            "ui_promote exited 1: Error: \"ephemeral UI asset probe failed for rev 401: missing manifest\"",
            Some("ui_probe_failed"),
        ),
    ];
    for (input, expected) in cases {
        let got = classify_promote_failure(input);
        assert_eq!(got.culprit_class.as_deref(), expected, "input={input}");
        assert!(got.failed_targets.is_empty(), "input={input}");
    }

    // Long probe paths sharing a prefix stay <= 48 chars without colliding.
    let long_a = classify_promote_failure(
        "stage_dev exited 1: Error: \"failed health probes: GET /api/very/long/nested/shared/prefix/endpoint/alpha returned HTTP 404\"",
    )
    .culprit_class
    .unwrap();
    let long_b = classify_promote_failure(
        "stage_dev exited 1: Error: \"failed health probes: GET /api/very/long/nested/shared/prefix/endpoint/beta returned HTTP 404\"",
    )
    .culprit_class
    .unwrap();
    assert!(long_a.len() <= 48, "long_a={long_a}");
    assert!(long_b.len() <= 48, "long_b={long_b}");
    assert_ne!(long_a, long_b);

    // Distinct probe/stage failures do not collide; repeating the same 404 proposes once.
    let cfg = FlywheelConfig {
        shift_left: ShiftLeftConfig {
            enabled: true,
            min_occurrences: 2,
            window_ms: 86_400_000,
            cooldown_ms: 86_400_000,
            triage: TriageModeKind::Manual,
        },
        ..Default::default()
    };
    let store = hooked_store(cfg.clone());
    let sub = ShiftLeftSubscriber::new(cfg);
    let caller = Caller::store();
    let t0 = impromptu_store::epoch_now_ms();
    let mk_rb = |seq: u64, tid: &str, rev: u64, err: &str| {
        let cls = classify_promote_failure(err);
        make_event(
            seq,
            EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN,
            "human:owner",
            &format!("batch:{seq}"),
            json!({
                "outcome": "canary_failed",
                "rollback": false,
                "canary_failed": true,
                "tier": "binary",
                "culprit_class": cls.culprit_class,
                "failed_targets": cls.failed_targets,
                "task_id": tid,
                "target_rev": rev,
                "error": err,
            }),
            t0 + (seq as i64) * 10,
        )
    };
    let e1 = mk_rb(1, "hp-1", 301, models_404_a);
    let e2 = mk_rb(
        2,
        "hp-2",
        302,
        "stage_dev exited 1: Error: \"dev :7701 warm-up probes failed (GET /readyz ok=false)\"",
    );
    let e3 = mk_rb(
        3,
        "hp-3",
        303,
        "stage_dev exited 1: Error: \"opaque vendor failure\"",
    );
    let e4 = mk_rb(4, "hp-4", 304, models_404_b);
    assert!(sub.process_store_event(&store, &caller, &e1, e1.created_at).await.unwrap().is_none());
    assert!(sub.process_store_event(&store, &caller, &e2, e2.created_at).await.unwrap().is_none());
    assert!(sub.process_store_event(&store, &caller, &e3, e3.created_at).await.unwrap().is_none());
    let prop = sub
        .process_store_event(&store, &caller, &e4, e4.created_at)
        .await
        .unwrap()
        .expect("second GET /api/models 404 must propose CanaryRollback");
    assert_eq!(
        prop.fingerprint,
        "incident:canary_rollback:health_probe_404_api_models"
    );
    assert_eq!(prop.sample_task_ids, vec!["hp-4", "hp-1"]);
}

fn find_doctor_sh_for_probe_guard() -> Option<std::path::PathBuf> {
    if let Some(p) = std::env::var_os("IMP_DOCTOR_SH").map(std::path::PathBuf::from) {
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(mdir) = option_env!("CARGO_MANIFEST_DIR") {
        let p = std::path::PathBuf::from(mdir)
            .parent()?
            .parent()?
            .join("verifiers/doctor.sh");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[test]
fn doctor_probe_route_compat_guard_enforces_parity_and_expand_contract() {
    use std::fs;
    use std::path::Path;
    use std::process::{Command, Stdio};

    let explicit_py = std::env::var("PYTHON3_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let py_bin = match explicit_py.as_deref() {
        Some(raw) => {
            let p = Path::new(raw);
            if p.is_relative() && p.components().count() > 1 {
                // Keep symlink path (avoid canonicalize) so single-file launchers retain runfiles.
                std::env::current_dir()
                    .unwrap()
                    .join(p)
                    .to_string_lossy()
                    .into_owned()
            } else {
                raw.to_string()
            }
        }
        None => "python3".to_string(),
    };
    let py_ok = Command::new(&py_bin)
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !py_ok {
        assert!(
            explicit_py.is_none(),
            "explicit PYTHON3_BIN={py_bin} failed to execute `PYTHON3_BIN -`"
        );
        eprintln!("skipping doctor.sh #11r subprocess check: {py_bin} unavailable in sandbox");
        return;
    }
    let doctor_sh = find_doctor_sh_for_probe_guard()
        .expect("could not locate verifiers/doctor.sh for #11r self-test");

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let base = tmp.path().join("base");
    let bin = tmp.path().join("bin");
    let write = |root: &Path, rel: &str, body: &str| {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    };

    // Minimal --ui-only fixture + vendor-neutral downstream stack (`acme/deploy/src`).
    write(
        &ws,
        "ui/tests/common.rs",
        "// IMP_REQUIRE_CDP require_chrome_or_skip Some(77)\n",
    );
    write(
        &ws,
        "plugins/flywheel/skills/flywheel/references/ui-architecture.md",
        "# UI Architecture\n",
    );
    write(
        &ws,
        "plugins/flywheel/skills/flywheel/references/ui-feature-map.md",
        "# Feature Map\nui/theme/ ui/core/ ui/components/ ui/static/ ui/skills/\n",
    );
    fs::create_dir_all(ws.join("acme/plugins")).unwrap();
    fs::create_dir_all(ws.join(".jj")).unwrap();

    // Hermetic fake `jj` serving `diff --summary`, `diff --git`, and `file show` from `FAKE_JJ_BASE`.
    let fake_jj = bin.join("jj");
    let fake_jj_tmp = bin.join("jj.tmp");
    write(
        &bin,
        "jj.tmp",
        r#"#!/usr/bin/env bash
set -euo pipefail
sub=""
mode=""
after_dd=0
paths=()
for a in "$@"; do
  if [[ "$after_dd" == "1" ]]; then paths+=("$a"); continue; fi
  case "$a" in
    --) after_dd=1 ;;
    diff) sub="diff" ;;
    file) sub="file" ;;
    --summary) mode="summary" ;;
    --git) mode="git" ;;
  esac
done
if [[ "$sub" == "diff" && "$mode" == "summary" ]]; then
  printf '%b' "${FAKE_JJ_SUMMARY:-}"
  exit 0
fi
if [[ "$sub" == "diff" && "$mode" == "git" ]]; then
  if [[ -n "${FAKE_JJ_DIFF_GIT+x}" ]]; then
    printf '%b' "${FAKE_JJ_DIFF_GIT}"
    exit 0
  fi
  for p in "${paths[@]}"; do
    printf 'diff --git a/%s b/%s\n--- a/%s\n+++ b/%s\n@@ -1,1 +1,0 @@\n-format!("/api/")\n' "$p" "$p" "$p" "$p"
  done
  exit 0
fi
if [[ "$sub" == "file" ]]; then
  if [[ "${FAKE_JJ_SHOW_FAIL:-0}" == "1" ]]; then
    echo "simulated jj file show failure" >&2
    exit 1
  fi
  rel="${paths[0]}"
  if [[ ! -f "${FAKE_JJ_BASE}/${rel}" ]]; then
    echo "missing base file: ${rel}" >&2
    exit 1
  fi
  cat "${FAKE_JJ_BASE}/${rel}"
  exit 0
fi
echo "unexpected jj args: $*" >&2
exit 2
"#,
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_jj_tmp, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::rename(&fake_jj_tmp, &fake_jj).unwrap();

    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let run_doctor = |strict: bool, summary: &str, show_fail: bool| -> (bool, String) {
        let mut cmd = Command::new("bash");
        cmd.arg(&doctor_sh)
            .arg("--root")
            .arg(&ws)
            .arg("--ui-only")
            .arg("--skip-build-fe")
            .arg("--verbose");
        if strict {
            cmd.arg("--strict");
        } else {
            cmd.env("STRICT_ARCH", "0");
        }
        cmd.env("PATH", &path_env)
            .env("PYTHON3_BIN", &py_bin)
            .env("FAKE_JJ_BASE", &base)
            .env("FAKE_JJ_SUMMARY", summary)
            .env("FAKE_JJ_SHOW_FAIL", if show_fail { "1" } else { "0" })
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("IMP_CHANGED_FILES")
            .env_remove("NODE_BIN")
            .env_remove("TSC_BIN");
        let out = cmd.output().expect("run doctor.sh");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), text)
    };

    let server_rs = r#"
fn server() {
    Router::new()
        .route("/healthz", get(hz))
        .route("/readyz", axum::routing::get(rz))
        .fallback(handle_static_asset);
}
"#;
    let api_with_both = r#"
fn routes() {
    Router::new()
        .route("/api/state", get(st))
        .route("/api/models", get(m))
        .route(
            /* "/api/ignored" */
            "/api/models/catalog",
            axum::routing::get(cat),
        )
        .route("/api/restart", post(|map| { let _ = map.get("k"); }))
        .route("/api/tasks/{id}", get(task))
        .route("/api/quota/history", get(qh));
}
"#;
    let api_catalog_only = r#"
fn routes() {
    Router::new()
        .route("/api/state", get(st))
        .route("/api/models/catalog", get(cat))
        .route("/api/restart", post(|map| { let _ = map.get("k"); }))
        .route("/api/tasks/{id}", get(task));
}
#[cfg(test)]
mod tests {
    fn fake() {
        Router::new().route("/api/models", get(m));
    }
}
"#;
    let deploy_old = r#"
const MODELS: &str = "/api/models";
async fn probe(client: &Client, base: &str, base_url: &str, port: u16) {
    let _ = client.get(format!("{base}{MODELS}"));
    let _ = client.head(format!("{base}/healthz"));
    let _ = client.get(format!("{base}/"));
    let _ = client.get(format!("{base}/api/tasks/123"));
    for path in ["/readyz", "/healthz"] {
        let _ = client.get(format!("{base_url}{path}"));
    }
    let state_url = format!("http://127.0.0.1:{port}/api/state");
    let _ = state_url;
    let url = format!("{base}/api/restart");
    let _ = client.post(&url);
    // Ignored non-probes:
    let _ = format!("https://example.org/api/external");
    let _ = format!("{base}/repos/org/repo");
    let _ = format!("{base}/");
    let _ = format!("{base}/api/unmounted unhealthy (HTTP 500)");
    /* let _ = client.get(format!("{base}/api/commented")); */
}
#[cfg(test)]
mod tests {
    fn t(client: &Client, base: &str) {
        let _ = client.get(format!("{base}/api/test_only"));
    }
}
"#;
    let deploy_new = r#"
async fn probe(client: &Client, base: &str, base_url: &str, port: u16) {
    let _ = client.get(format!("{base}/api/models/catalog?include_unavailable=1"));
    let _ = client.head(format!("{base}/healthz"));
    let _ = client.get(format!("{base}/"));
    let _ = client.get(format!("{base}/api/tasks/123"));
    for path in ["/readyz", "/healthz"] {
        let _ = client.get(format!("{base_url}{path}"));
    }
    let state_url = format!("http://127.0.0.1:{port}/api/state");
    let _ = state_url;
    let url = format!("{base}/api/restart");
    let _ = client.post(&url);
}
"#;

    // OSS probe callers + ignored non-stack directory (no plugins/ or arch_ratchet.toml).
    write(
        &ws,
        "imp/src/widgets.rs",
        "async fn w(u: &str) { let h = format!(\"{}/healthz\", u); crate::event_router::probe_http_ok(&h, d).await; }\n",
    );
    write(
        &ws,
        "plugins/flywheel/src/ui_fast.rs",
        "async fn f(client: &Client, u: &str) { let url = format!(\"{}/readyz\", u); let _ = client.get(&url); }\n",
    );
    write(
        &ws,
        "not_a_stack/deploy/src/lib.rs",
        "fn n(client: &Client, base: &str) { let _ = client.get(format!(\"{base}/api/nope\")); }\n",
    );
    write(
        &ws,
        "acme/deploy/src/probe_test.rs",
        "fn t(client: &Client, base: &str) { let _ = client.get(format!(\"{base}/api/test_file\")); }\n",
    );
    #[cfg(unix)]
    {
        let ext_stack = tmp.path().join("ext_stack");
        fs::create_dir_all(ext_stack.join("plugins")).unwrap();
        write(
            &ext_stack,
            "deploy/src/lib.rs",
            "fn s(client: &Client, base: &str) { let _ = client.get(format!(\"{base}/api/sym_nope\")); }\n",
        );
        std::os::unix::fs::symlink(&ext_stack, ws.join("sym_stack")).unwrap();
    }
    write(&ws, "ui/src/server.rs", server_rs);
    write(&ws, "ui/src/api.rs", api_with_both);
    write(&ws, "acme/deploy/src/lib.rs", deploy_old);
    write(&base, "ui/src/api.rs", api_with_both);
    write(&base, "acme/deploy/src/lib.rs", deploy_old);

    // 1. Clean baseline passes (all probe idioms match; non-probes & non-stack ignored).
    let (ok, out) = run_doctor(true, "", false);
    assert!(ok, "clean baseline must pass:\n{out}");

    // 2. Phase 1 (expand: switch probe to /api/models/catalog, keep /api/models, add new file A) passes.
    write(&ws, "acme/deploy/src/lib.rs", deploy_new);
    write(
        &ws,
        "acme/deploy/src/extra.rs",
        "fn e(client: &Client, base: &str) { let _ = client.get(format!(\"{base}/api/state\")); }\n",
    );
    let (ok, out) = run_doctor(
        true,
        "M ui/src/api.rs\\nM acme/deploy/src/lib.rs\\nA acme/deploy/src/extra.rs\\n",
        false,
    );
    assert!(ok, "phase 1 expand + newly added probe file must pass:\n{out}");

    // 3. Single-change / stacked probe switch + route deletion fails in --strict AND STRICT_ARCH=0
    //    (even when /api/models remains inside #[cfg(test)] and .fallback is mounted).
    write(&ws, "ui/src/api.rs", api_catalog_only);
    for strict in [true, false] {
        let (ok, out) = run_doctor(
            strict,
            "M ui/src/api.rs\\nM acme/deploy/src/lib.rs\\n",
            false,
        );
        assert!(!ok, "single-change skew must fail (strict={strict}):\n{out}");
        assert!(out.contains("[probe-route-compat]"), "out={out}");
        assert!(out.contains("GET /api/models"), "out={out}");
        assert!(!out.contains("/api/quota/history"), "unprobed route flagged:\n{out}");
    }

    // 3b. Moving /api/models to another ui/src/*.rs file while switching the probe passes.
    write(
        &ws,
        "ui/src/api_models.rs",
        "fn r() { Router::new().route(\"/api/models\", get(m).post(pm)); }\n",
    );
    let (ok, out) = run_doctor(
        true,
        "M ui/src/api.rs\\nA ui/src/api_models.rs\\nM acme/deploy/src/lib.rs\\n",
        false,
    );
    assert!(ok, "moving probed route across ui/src files must pass:\n{out}");
    fs::remove_file(ws.join("ui/src/api_models.rs")).unwrap();

    // 4. Phase 2 (contract: base already moved probe; only ui/src/api.rs drops /api/models) passes.
    write(&base, "acme/deploy/src/lib.rs", deploy_new);
    let (ok, out) = run_doctor(true, "M ui/src/api.rs\\n", false);
    assert!(ok, "phase 2 contract deletion must pass:\n{out}");

    // 5. Deleted/renamed probe file in the same change as route deletion fails.
    write(
        &base,
        "acme/deploy/src/old_probe.rs",
        "fn p(client: &Client, base: &str) { let _ = client.get(format!(\"{base}/api/models\")); }\n",
    );
    let (ok, out) = run_doctor(
        true,
        "M ui/src/api.rs\\nR acme/deploy/src/{old_probe.rs => extra.rs}\\n",
        false,
    );
    assert!(!ok && out.contains("GET /api/models"), "renamed probe skew must fail:\n{out}");

    // 6. Fixing a probe that targeted a route already unmounted in base passes.
    write(
        &base,
        "acme/deploy/src/lib.rs",
        "fn p(client: &Client, base: &str) { let _ = client.get(format!(\"{base}/api/typo\")); }\n",
    );
    let (ok, out) = run_doctor(
        true,
        "M ui/src/api.rs\\nM acme/deploy/src/lib.rs\\n",
        false,
    );
    assert!(ok, "fixing pre-existing unmounted probe must pass:\n{out}");

    // 7. VCS `file show` failure on a modified probe file fails closed.
    let (ok, out) = run_doctor(
        true,
        "M ui/src/api.rs\\nM acme/deploy/src/lib.rs\\n",
        true,
    );
    assert!(
        !ok && out.contains("[probe-route-compat]") && out.contains("simulated jj file show failure"),
        "jj file show error must fail closed:\n{out}"
    );

    // 8. Same-change GET -> POST method flip fails (prevents HTTP 405 from live promoter).
    write(&base, "acme/deploy/src/lib.rs", deploy_old);
    write(
        &ws,
        "ui/src/api.rs",
        &api_with_both.replace(
            r#".route("/api/models", get(m))"#,
            r#".route("/api/models", post(m))"#,
        ),
    );
    write(
        &ws,
        "acme/deploy/src/lib.rs",
        &deploy_old.replace(
            r#"client.get(format!("{base}{MODELS}"))"#,
            r#"client.post(format!("{base}{MODELS}"))"#,
        ),
    );
    let (ok, out) = run_doctor(
        true,
        "M ui/src/api.rs\\nM acme/deploy/src/lib.rs\\n",
        false,
    );
    assert!(!ok && out.contains("GET /api/models"), "method flip skew must fail:\n{out}");

    // 9. Static parity: GET /api/restart fails despite `map.get("k")` inside POST closure,
    //    and missing .fallback fails GET /.
    write(&ws, "ui/src/api.rs", api_catalog_only);
    write(
        &ws,
        "acme/deploy/src/lib.rs",
        &deploy_new.replace("client.post(&url)", "client.get(&url)"),
    );
    let (ok, out) = run_doctor(true, "", false);
    assert!(!ok && out.contains("GET /api/restart"), "static method mismatch must fail:\n{out}");

    write(&ws, "acme/deploy/src/lib.rs", deploy_new);
    write(&ws, "ui/src/server.rs", &server_rs.replace(".fallback(handle_static_asset)", ""));
    let (ok, out) = run_doctor(true, "", false);
    assert!(!ok && out.contains("GET /"), "missing fallback for GET / must fail:\n{out}");
}

#[test]
fn classify_promote_failure_attributes_coordination_axiom_doctor_gates() {
    for gate in [
        "[commit-before-ratchet] plugins/x/src/lib.rs:1: unapproved hook",
        "[typed-edge-writes] plugins/x/src/lib.rs:2: untyped PutEdge",
        "[role-prompt-budget] agents/lead/AGENT.md: 61 lines exceeds budget",
        "[stock-prompt-ban] adapter/swarm/src/start_swarm.rs:1: inline STOCK_PROMPT_MARKERS is banned",
    ] {
        let cls = classify_promote_failure(&format!("promotion verify failed:\n{gate}"));
        assert_eq!(
            cls.culprit_class.as_deref(),
            Some("gate_doctor"),
            "gate line: {gate}"
        );
    }
}

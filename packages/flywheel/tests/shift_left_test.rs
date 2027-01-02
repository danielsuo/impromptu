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

fn self_sources(triage: TriageModeKind) -> Vec<impromptu_flywheel::FlywheelSourceConfig> {
    vec![impromptu_flywheel::FlywheelSourceConfig {
        id: "self".into(),
        kind: Some("self".into()),
        triage,
        ..Default::default()
    }]
}

fn self_enabled_config() -> FlywheelConfig {
    FlywheelConfig {
        sources: self_sources(TriageModeKind::Manual),
        shift_left: ShiftLeftConfig {
            enabled: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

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
    let cfg = self_enabled_config();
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
    assert_eq!(p2.target_paths, vec!["tools/verify/doctor.sh", "tools/eval/"]);

    let bindings = load_all_bindings(&store).unwrap();
    assert_eq!(bindings.len(), 1);
    let (_, b) = &bindings[0];
    assert_eq!(b.source_name, SHIFT_LEFT_SOURCE_NAME);
    assert_eq!(b.dedup_key, "shift-left:defect:missing_edge_test");
    assert!(matches!(b.triage_state, TriageState::Pending { .. }));
    assert!(b.labels.contains(&format!("{AUDIT_KEY_TAG_PREFIX}defect:missing_edge_test")));
    assert_eq!(b.file_scopes, vec!["tools/verify/doctor.sh", "tools/eval/"]);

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
        sources: self_sources(TriageModeKind::Auto),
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
    let cfg = self_enabled_config();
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
    let cfg = self_enabled_config();
    let store = hooked_store(cfg.clone());
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[flywheel]\nenabled = true\n[[flywheel.sources]]\nid = \"self\"\nkind = \"self\"\n[flywheel.shift_left]\nenabled = true\n",
    )
    .unwrap();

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
            impromptu_core::plugin::METHOD_PLUGIN_HELLO,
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
            impromptu_core::plugin::METHOD_EVENT_HANDLE,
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
        .notify(impromptu_core::plugin::METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" }))
        .await
        .expect("shutdown");
    drop(client);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv).await.expect("shutdown");
}

#[tokio::test]
async fn defect_recorded_plus_shift_left_same_review_id_does_not_double_count_min_3() {
    let cfg = FlywheelConfig {
        sources: self_sources(TriageModeKind::Auto),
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
        sources: self_sources(TriageModeKind::Manual),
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
            let files = vec![RepoChangedFile::new("packages/flywheel/src/lib.rs", false)];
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
        sources: self_sources(TriageModeKind::Manual),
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
    cfg.promotion.binary_promote_cooldown_secs = 0;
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
    by_rev: bool,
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
            let files = vec![RepoChangedFile::new("packages/flywheel/src/lib.rs", false)];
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
            if self.by_rev {
                if let Some(err) = self.canary_errors.get(&rev) {
                    return Err(PromoteCmdError::Fatal(err.clone()));
                }
            } else {
                for cl in batch_cls {
                    if let Some(err) = self.canary_errors.get(cl) {
                        return Err(PromoteCmdError::Fatal(err.clone()));
                    }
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
        sources: self_sources(TriageModeKind::Manual),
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
    cfg.promotion.binary_promote_cooldown_secs = 0;
    cfg.promotion.max_canary_failures = 1;

    let swarm_err = concat!(
        "stage_dev exited 1: deploying dev for rev 201\n",
        r#"Error: "bazel test --test_output=errors //org/team/impromptu/packages/swarm/... failed (exit status: 3): "#,
        r#"INFO: Build completed, 1 test FAILED\n"#,
        r#"//org/team/impromptu/packages/swarm:wake_router_test   PASSED in 1.4s\n"#,
        r#"//org/team/impromptu/packages/swarm:rules_test         NO STATUS\n"#,
        r#"//org/team/impromptu/packages/swarm:node_watch_test    FAILED in 10.6s\n"#,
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
        "FAIL: //org/team/impromptu/packages/swarm:node_watch_test (Exit 101)\\n",
        "//org/team/impromptu/packages/swarm:node_watch_test    (cached) FAILED in 6.3s\\n\"",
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
            by_rev: false,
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
        json!("test_packages_swarm_node_watch_test")
    );
    assert_eq!(
        trace_evs[0].payload["failed_targets"],
        json!(["packages/swarm:node_watch_test"])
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
        "incident:canary_rollback:test_packages_swarm_node_watch_test"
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
        "//packages/swarm:role_pool_test FAILED in 34.2s\n//packages/swarm:rules_test FAILED in 5.2s\n",
    );
    let multi_ba = classify_promote_failure(
        "//packages/swarm:rules_test FAILED in 5.2s\n//packages/swarm:role_pool_test FAILED in 34.2s\n",
    );
    assert_eq!(multi_ab, multi_ba);
    assert!(multi_ab.culprit_class.as_deref().unwrap().starts_with("test_multi_2_"));
    assert_eq!(
        multi_ab.failed_targets,
        vec!["packages/swarm:role_pool_test", "packages/swarm:rules_test"]
    );
    let multi_build = classify_promote_failure(
        "//packages/swarm:role_pool_test FAILED TO BUILD\n//packages/swarm:rules_test FAILED TO BUILD\n",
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
        "test dag::unblocks_last ... FAILED\n//packages/swarm:node_watch_test FAILED in 2s\n",
    );
    assert_eq!(both.culprit_class.as_deref(), Some("test_packages_swarm_node_watch_test"));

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
            "stage_dev exited 1: preamble /readyz returned 200 and build failed note\nError: \"tools/verify/doctor.sh --strict failed (exit status: 1)\"",
            Some("gate_doctor"),
        ),
        (
            "stage_dev exited 1: Error: \"tools/verify/pre_push_audit.sh --fast failed\"",
            Some("gate_pre_push_audit"),
        ),
        (
            "stage_dev exited 1: Error: \"clients/web/scripts/build_frontend.sh --check failed\"",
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
        sources: self_sources(TriageModeKind::Manual),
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
        sources: self_sources(TriageModeKind::Manual),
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
            .join("tools/verify/doctor.sh");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn resolve_doctor_python_bin(label: &str) -> Option<String> {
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
        eprintln!("skipping doctor.sh {label} subprocess check: {py_bin} unavailable in sandbox");
        return None;
    }
    Some(py_bin)
}

fn write_doctor_fixture_file(root: &std::path::Path, rel: &str, body: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn write_doctor_fixture_exec(root: &std::path::Path, rel: &str, body: &str) {
    let dst = root.join(rel);
    let tmp_rel = format!("{rel}.tmp");
    let tmp = root.join(&tmp_rel);
    write_doctor_fixture_file(root, &tmp_rel, body);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::rename(&tmp, &dst).unwrap();
}

fn run_doctor_cmd(
    doctor_sh: &std::path::Path,
    ws: &std::path::Path,
    py_bin: &str,
    path_env: &str,
    ui_only: bool,
    strict: bool,
) -> (bool, String) {
    let mut cmd = std::process::Command::new("bash");
    cmd.arg(doctor_sh)
        .arg("--root")
        .arg(ws)
        .arg("--skip-build-fe")
        .arg("--verbose");
    if ui_only {
        cmd.arg("--ui-only");
    }
    if strict {
        cmd.arg("--strict");
    } else {
        cmd.env("STRICT_ARCH", "0");
    }
    cmd.env("PATH", path_env)
        .env("PYTHON3_BIN", py_bin)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("IMP_CHANGED_FILES")
        .env_remove("IMPROMPTU_OWNER_APPROVED_CORE")
        .env_remove("IMPROMPTU_OWNER_APPROVED_IMP")
        .env_remove("IMPROMPTU_UI_INVARIANT_CHANGE")
        .env_remove("IMPROMPTU_UI_INVARIANT_REASON")
        .env_remove("NODE_BIN")
        .env_remove("TSC_BIN");
    let out = cmd.output().expect("run doctor.sh");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

#[test]
fn doctor_ts_predicate_mutation_guard_rejects_captured_updates() {
    let Some(py_bin) = resolve_doctor_python_bin("#14a") else {
        return;
    };
    let doctor_sh = find_doctor_sh_for_probe_guard()
        .expect("could not locate tools/verify/doctor.sh for #14a self-test");

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let path_env = std::env::var("PATH").unwrap_or_default();

    write_doctor_fixture_file(
        &ws,
        "clients/web/tests/common.rs",
        "// IMP_REQUIRE_CDP require_chrome_or_skip Some(77)\n",
    );
    write_doctor_fixture_file(
        &ws,
        "packages/flywheel/skills/flywheel/references/ui-architecture.md",
        "# UI Architecture\n",
    );
    write_doctor_fixture_file(
        &ws,
        "packages/flywheel/skills/flywheel/references/ui-feature-map.md",
        "# Feature Map\nclients/web/theme/ clients/web/core/ clients/web/components/ clients/web/static/ clients/web/skills/ packages/demo/ui/\n",
    );
    write_doctor_fixture_file(
        &ws,
        "packages/demo/ui/tests/demo_cdp.test.ts",
        "let st = 1; const xs = [1, 2].filter((_, i) => !(i % ++st));\n",
    );
    // Clean baseline covering allowed patterns, comments/strings/CSS/regex, and excluded paths.
    write_doctor_fixture_file(
        &ws,
        "clients/web/components/clean.ts",
        r#"
export function okCases(xt: number[], lines: string[], makePred: (n: number) => (v: number) => boolean): number {
  let st = 1, conv = true, ctx = 0;
  let xf = xt;
  while (xf.some((k, i) => i > 0 && k === xf[i - 1])) { ++st; xf = xt.filter((_, i) => !(i % st)); }
  const once = xt.filter(makePred(++st), ++ctx);
  const localFor = xt.filter((x) => {
    let sum = 0;
    for (let k = 0; k < x; k++) sum += k;
    for (let j = 0; j < 2; j++) { j++; }
    if (x > 0) { var hoisted = 0; }
    const box = { n: 0 }, arr = [0];
    box.n++;
    arr[0] += 1;
    let { a, b: renamed } = { a: 0, b: 1 }, [first] = [2];
    a++; renamed += 1; first--;
    return sum + ++hoisted + box.n + arr[0]! + a + renamed + first > 0;
  });
  const paramRebind = xt.filter((x) => ++x > 2 && !++x);
  const nestedMapParam = xt.filter((x) => [x].map((y) => ++y)[0]! > 0);
  const nestedMapLocal = xt.filter((x) => [x].map((y) => { let k = y; return ++k; })[0]! > 0);
  const idempotent = xt.every((x) => x > 0 || ((conv = !1), x === 0));
  const literals = lines.filter((l) =>
    // xt.filter((_, i) => !(i % ++st))
    /* st += 1 */
    l !== '++st' && l !== "var(--imp-fg)" && l !== `--imp-bg` && /^api_key\s*=/.test(l.trim())
  );
  const mapped = xt.map((_, i) => { let c = i; for (let k = 0; k < 4; k++) c += 1; return c + ++st; });
  xt.forEach(() => { st++; });
  return once.length + localFor.length + paramRebind.length + nestedMapParam.length
    + nestedMapLocal.length + (idempotent && conv ? 1 : 0) + literals.length + mapped.length;
}
"#,
    );
    write_doctor_fixture_file(
        &ws,
        "clients/web/components/clean.d.ts",
        "declare const x: number; // [1].filter(() => ++x)\n",
    );
    write_doctor_fixture_file(
        &ws,
        "clients/web/components/clean.test.ts",
        "let st = 1; export const r = [1, 2].filter((_, i) => !(i % ++st));\n",
    );
    write_doctor_fixture_file(
        &ws,
        "clients/web/components/dist/ignored.ts",
        "let st = 1; export const r = [1, 2].filter((_, i) => !(i % ++st));\n",
    );
    write_doctor_fixture_file(
        &ws,
        "not_a_stack/ui/ignored.ts",
        "let st = 1; export const r = [1, 2].filter((_, i) => !(i % ++st));\n",
    );
    #[cfg(unix)]
    {
        let ext = tmp.path().join("ext");
        write_doctor_fixture_file(
            &ext,
            "bad.ts",
            "let st = 1; export const r = [1, 2].filter((_, i) => !(i % ++st));\n",
        );
        write_doctor_fixture_file(
            &ext,
            "stack/plugins/p/ui/bad.ts",
            "let st = 1; export const r = [1, 2].filter((_, i) => !(i % ++st));\n",
        );
        std::os::unix::fs::symlink(ext.join("bad.ts"), ws.join("clients/web/components/sym.ts")).unwrap();
        std::os::unix::fs::symlink(ext.join("stack"), ws.join("sym_stack")).unwrap();
    }

    let (ok, out) = run_doctor_cmd(&doctor_sh, &ws, &py_bin, &path_env, true, true);
    assert!(ok, "clean #14a baseline must pass:\n{out}");

    // Seed every forbidden form across distinct files so each finding is verified independently.
    let bad_cases: &[(&str, &str)] = &[
        (
            "clients/web/components/b_prefix.ts",
            "let st = 1; export const r = [1, 2].filter((_, i) => !(i % ++st));\n",
        ),
        (
            "clients/web/components/b_postfix.ts",
            "let st = 2; export const r = [1, 2].some((x) => x > st--);\n",
        ),
        (
            "clients/web/components/b_compound.ts",
            "let acc = 0; export const r = [1, 2].every((x) => (acc += x) < 10);\n",
        ),
        (
            "clients/web/components/b_opt_generic.ts",
            "let st = 1; const xs: unknown[] | null = []; export const r = xs?.filter<number>((x): x is number => typeof x === 'number' && ++st > 0);\n",
        ),
        (
            "clients/web/components/b_single_param.ts",
            "let n = 0; export const r = [1, 2].find(x => x === ++n);\n",
        ),
        (
            "clients/web/components/b_async_arrow.ts",
            "let n = 0; export const r = [1, 2].findIndex(async (x: number) => (n *= 2) === x);\n",
        ),
        (
            "clients/web/components/b_fn_expr.ts",
            "let n = 0; export const r = [1, 2].sort(function cmp(a: number, b: number): number { n++; return a - b; });\n",
        ),
        (
            "clients/web/components/b_template.ts",
            "let n = 0; export const r = ['a'].findLast((s) => `${++n}` === s);\n",
        ),
        (
            "clients/web/components/b_nested_tpl.ts",
            "let n = 0; export const r = ['a'].filter((s) => `${`${++n}`}` === s);\n",
        ),
        (
            "clients/web/components/b_after_regex.ts",
            "let n = 0; export const r = ['a'].filter((s) => /^a/.test(s) && ++n > 0);\n",
        ),
        (
            "clients/web/components/b_nonnull_div.ts",
            "let st = 1; export const r = [1, 2].filter((x) => x! / ++st > 0);\n",
        ),
        (
            "clients/web/components/b_after_div.ts",
            "let st = 1; export const r = [1, 2].filter((x) => x / ++st / 2 > 0);\n",
        ),
        (
            "clients/web/components/b_inner_param_shadow.ts",
            "export const r = [[{ n: 0 }]].filter((items) => { const box = { n: 0 }; return box.n === 0 && items.map((box) => ++box.n).length > 0; });\n",
        ),
        (
            "clients/web/components/b_member.ts",
            "const state = { n: 0 }; export const r = [1, 2].findLastIndex((x) => ++state.n === x);\n",
        ),
        (
            "clients/web/components/b_index.ts",
            "const counts = [0]; export const r = [1, 2].toSorted((a, b) => { counts[0] += 1; return a - b; });\n",
        ),
        (
            "clients/web/components/b_param_prop.ts",
            "export const r = [{ n: 0 }].filter((item) => ++item.n > 0);\n",
        ),
        (
            "clients/web/components/b_nested.ts",
            "export const r = [[1, 2]].filter((row) => { let st = 1; return row.filter((_, i) => !(i % ++st)).length > 0; });\n",
        ),
        (
            "clients/web/components/b_sibling_block.ts",
            "let st = 1; export const r = [1, 2].filter((_, i) => { { let st = 0; st++; } return !(i % ++st); });\n",
        ),
        (
            "clients/web/components/b_for_shadow.ts",
            "let k = 0; export const r = [1, 2].filter((x) => { for (let k = 0; k < x; k++) k += 1; return ++k > 0; });\n",
        ),
        (
            "clients/web/components/b_comment_gap.ts",
            "let st = 1; export const r = [1, 2]/*c*/.filter/*d*/((_, i) => !(i % ++st));\n",
        ),
        (
            "clients/web/components/b_param_default.ts",
            "let st = 0; export const r = [1, 2].filter((x, i = ++st) => x > i);\n",
        ),
        (
            "packages/demo/ui/b_plugin.tsx",
            "let st = 1; export const r = [1, 2].filter((_, i) => !(i % (st <<= 1)));\n",
        ),
        (
            "clients/mobile/src/b_mobile.ts",
            "let st = 1; export const r = [1, 2].filter((_, i) => !(i % ++st));\n",
        ),
        (
            "acme/plugins/widget/ui/b_stack.ts",
            "let st = 1; export const r = [1, 2].filter((_, i) => !(i % ++st));\n",
        ),
    ];
    for (rel, body) in bad_cases {
        write_doctor_fixture_file(&ws, rel, body);
    }

    for strict in [true, false] {
        let (ok, out) = run_doctor_cmd(&doctor_sh, &ws, &py_bin, &path_env, true, strict);
        assert!(
            !ok && out.contains("[ts-predicate-mutation]"),
            "seeded TS predicate mutations must fail (strict={strict}):\n{out}"
        );
        for (rel, _) in bad_cases {
            assert!(
                out.contains(rel),
                "expected [ts-predicate-mutation] finding for {rel} (strict={strict}):\n{out}"
            );
        }
        for excluded in ["clean.ts", "clean.test.ts", "ignored.ts", "sym.ts", "sym_stack", "demo_cdp.test.ts"] {
            assert!(
                !out.contains(excluded),
                "unexpected finding for excluded/clean {excluded} (strict={strict}):\n{out}"
            );
        }
    }
}

#[test]
fn doctor_cursor_parse_fail_open_guard_rejects_swallowed_parse_errors() {
    let Some(py_bin) = resolve_doctor_python_bin("#14b") else {
        return;
    };
    let doctor_sh = find_doctor_sh_for_probe_guard()
        .expect("could not locate tools/verify/doctor.sh for #14b self-test");
    let src_vdir = doctor_sh.parent().unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let vdir = tmp.path().join("tools/verify");
    let bin = tmp.path().join("bin");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&vdir).unwrap();
    for helper in ["doctor.sh", "_js_minify.py", "_path_guards.py"] {
        std::fs::copy(src_vdir.join(helper), vdir.join(helper)).unwrap();
    }
    for stub in ["README.md", "compile.sh", "test.sh", "mutants.sh"] {
        write_doctor_fixture_file(&vdir, stub, "# stub\n");
    }
    write_doctor_fixture_exec(&bin, "cargo", "#!/usr/bin/env bash\nexit 0\n");
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let staged_doctor = vdir.join("doctor.sh");

    // Minimal full-mode OSS workspace fixture (mirrors tools/verify/doctor_gates_test.py).
    write_doctor_fixture_file(
        &ws,
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"core\", \"imp\", \"state/*\", \"packages/*\"]\n\n\
         [workspace.lints.rust]\nunsafe_op_in_unsafe_fn = \"deny\"\n\n\
         [workspace.lints.clippy]\ntodo = \"deny\"\n\n\
         [workspace.dependencies]\nimpromptu_core = { path = \"core\" }\nserde = \"1.0\"\n",
    );
    write_doctor_fixture_file(
        &ws,
        "core/Cargo.toml",
        "[package]\nname = \"impromptu_core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lints]\nworkspace = true\n",
    );
    write_doctor_fixture_file(&ws, "core/src/lib.rs", "pub fn ok() {}\n");
    write_doctor_fixture_file(
        &ws,
        "core/src/plugin/protocol.rs",
        "pub struct ToolDecl;\npub struct EmitMsg;\n",
    );
    write_doctor_fixture_file(
        &ws,
        "core/README.md",
        "# core\nSee packages/README.md, imp/README.md, src/lib.rs\n",
    );
    write_doctor_fixture_file(
        &ws,
        "imp/Cargo.toml",
        "[package]\nname = \"impromptu\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lints]\nworkspace = true\n",
    );
    write_doctor_fixture_file(&ws, "imp/src/lib.rs", "pub fn run() {}\n");
    write_doctor_fixture_file(
        &ws,
        "imp/README.md",
        "# imp\ncore/README.md packages/README.md imp/src/lib.rs imp/src/lifecycle.rs imp/src/bin/imp.rs\n",
    );
    write_doctor_fixture_file(
        &ws,
        "state/store/Cargo.toml",
        "[package]\nname = \"impromptu_store\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [features]\ndefault = []\n\n[lints]\nworkspace = true\n\n[dependencies]\nserde = { workspace = true }\n",
    );
    write_doctor_fixture_file(&ws, "state/store/src/lib.rs", "pub fn store_ok() {}\n");
    write_doctor_fixture_file(
        &ws,
        "state/store/tests/smoke_test.rs",
        "#[test]\nfn ok() { let cursor = Some(\"bad\"); let _ = cursor.and_then(|c| c.parse::<usize>().ok()).unwrap_or(0); }\n",
    );
    write_doctor_fixture_file(&ws, "state/store/README.md", "# store\n");
    write_doctor_fixture_file(
        &ws,
        "packages/demo/Cargo.toml",
        "[package]\nname = \"impromptu_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lints]\nworkspace = true\n",
    );
    write_doctor_fixture_file(&ws, "packages/demo/src/lib.rs", "pub fn demo_lib() {}\n");
    write_doctor_fixture_file(
        &ws,
        "packages/demo/tests/demo_test.rs",
        "#[test]\nfn demo_ok() {}\n",
    );
    write_doctor_fixture_file(&ws, "packages/demo/README.md", "# demo\n");
    write_doctor_fixture_file(
        &ws,
        "packages/README.md",
        "# plugins\n\nContext Event Func Source emit Plugin core::child\n\
         Shell Fs Turn Cron NetEvents CompactionRuntime LoopBreaker \
         Skills Console Telemetry Tracing Tape\n\n\
         ## 4. Current Plugin Catalog\n\n\
         -   **`demo`** (`packages/demo/`): Fixture demo plugin.\n\
         -   **`store`** (`state/store/`): Fixture store plugin.\n",
    );
    write_doctor_fixture_file(
        &ws,
        "ARCHITECTURE.md",
        "# Architecture\n\n### Crate Inventory & Direct Workspace Dependencies\n\n\
         -   `core/` (`impromptu_core`): Kernel.\n\
         -   `imp/` (`impromptu`): CLI.\n\
         -   `packages/demo/` (`impromptu_demo`): Demo.\n\
         -   `state/store/` (`impromptu_store`): Store.\n",
    );
    write_doctor_fixture_file(&ws, "README.md", "# Fixture\nSee `specs/README.md`.\n");
    write_doctor_fixture_file(
        &ws,
        "AGENTS.md",
        "# AGENTS\nContext Event Func Source emit Plugin Node Edge StoreEvent\n\
         `core/` `imp/` `state/store/` `tools/verify/`\n\
         IMPROMPTU_OWNER_APPROVED_CORE impromptu_core impromptu_store *Plugin\n\
         packages/flywheel/skills/flywheel/SKILL.md tools/verify/doctor.sh tools/verify/pre_push_audit.sh\n",
    );
    write_doctor_fixture_file(
        &ws,
        "packages/flywheel/skills/flywheel/SKILL.md",
        "---\nname: flywheel\ndescription: Fixture skill.\n---\n\
         Context Event Func Source emit Plugin Node Edge StoreEvent\n\
         `core/` `imp/` `state/store/` `tools/verify/`\n",
    );
    write_doctor_fixture_file(
        &ws,
        "packages/flywheel/skills/flywheel/references/ui-architecture.md",
        "# UI Architecture\n",
    );
    write_doctor_fixture_file(
        &ws,
        "packages/flywheel/skills/flywheel/references/ui-feature-map.md",
        "# Feature Map\nclients/web/theme/ clients/web/core/ clients/web/components/ clients/web/static/ clients/web/skills/\n",
    );
    write_doctor_fixture_file(
        &ws,
        "specs/sample.md",
        "---\ntitle: Sample\nstatus: draft\nsummary: Minimal fixture spec.\nupdated: 2026-12-22\n---\n\n# Sample\n",
    );
    write_doctor_fixture_file(
        &ws,
        "specs/README.md",
        "# Specs\n\n## Index\n\n### `draft`\n\n| Spec | Summary | Updated |\n|---|---|---|\n\
         | [`sample.md`](sample.md) | Minimal fixture spec. | 2026-12-22 |\n\n\
         ### `review`\n\n*None.*\n\n### `active`\n\n*None.*\n\n### `landed`\n\n*None.*\n",
    );
    write_doctor_fixture_file(
        &ws,
        "clients/web/tests/common.rs",
        "// IMP_REQUIRE_CDP require_chrome_or_skip Some(77)\n",
    );
    write_doctor_fixture_file(&ws, "tools/verify/README.md", "# Verifiers\n");

    // Clean baseline: fail-closed parsing, bare Option, non-cursor receivers, comments, cfg(test), exclusions.
    write_doctor_fixture_file(
        &ws,
        "packages/demo/src/clean_cursor.rs",
        r#"
pub fn safe_parsers(cursor: Option<&str>, raw: Option<&str>) -> Result<usize, String> {
    let a = cursor.map(|c| c.parse::<usize>()).transpose().map_err(|e| e.to_string())?.unwrap_or(0);
    let b = cursor.map(|c| c.parse::<usize>()).unwrap_or(Ok(0)).map_err(|e| e.to_string())?;
    let c = cursor.and_then(|s| s.parse::<usize>().ok()).ok_or("bad")?;
    let d: Option<usize> = cursor.and_then(|s| s.parse::<usize>().ok());
    let e = match cursor.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => s.parse::<usize>().map_err(|_| "invalid cursor".to_string())?,
        None => 0,
    };
    let f = cursor.unwrap_or("0").parse::<usize>().map_err(|e| e.to_string())?;
    let g = cursor.filter(|s| !s.is_empty()).unwrap_or("0");
    let h = raw.and_then(|s| s.trim().parse::<usize>().ok()).unwrap_or(0);
    let after_cursor = raw.unwrap_or("0").parse::<usize>().unwrap_or(0);
    let _seen = cursor.is_some();
    let i = if cursor.is_some() { "1".parse::<usize>().unwrap_or(0) } else { 0 };
    // cursor.parse::<usize>().unwrap_or(0)
    let _lit = "cursor.and_then(|c| c.parse::<usize>().ok()).unwrap_or(0)";
    Ok(a + b + c + d.unwrap_or(0) + e + f + g.len() + h + after_cursor + i)
}

#[cfg(test)]
mod tests {
    fn t(cursor: &str) -> usize {
        cursor.parse::<usize>().unwrap_or(0)
    }
}
"#,
    );
    write_doctor_fixture_file(
        &ws,
        "acme/plugins/review/src/review_test.rs",
        "fn t(cursor: &str) -> usize { cursor.parse::<usize>().unwrap_or(0) }\n",
    );
    write_doctor_fixture_file(
        &ws,
        "not_a_stack/src/ignored.rs",
        "fn t(cursor: &str) -> usize { cursor.parse::<usize>().unwrap_or(0) }\n",
    );
    #[cfg(unix)]
    {
        let ext = tmp.path().join("ext");
        write_doctor_fixture_file(
            &ext,
            "bad.rs",
            "fn t(cursor: &str) -> usize { cursor.parse::<usize>().unwrap_or(0) }\n",
        );
        write_doctor_fixture_file(
            &ext,
            "stack/plugins/review/src/bad.rs",
            "fn t(cursor: &str) -> usize { cursor.parse::<usize>().unwrap_or(0) }\n",
        );
        std::os::unix::fs::symlink(
            ext.join("bad.rs"),
            ws.join("acme/plugins/review/src/sym.rs"),
        )
        .unwrap();
        std::os::unix::fs::symlink(ext.join("stack"), ws.join("sym_stack")).unwrap();
    }

    let (ok, out) = run_doctor_cmd(&staged_doctor, &ws, &py_bin, &path_env, false, true);
    assert!(ok, "clean #14b full-mode baseline must pass:\n{out}");

    let bad_rs: &[(&str, &str)] = &[
        (
            "packages/demo/src/b_direct.rs",
            "pub fn f(cursor: &str) -> usize { cursor.trim().parse::<usize>().unwrap_or(0) }\n",
        ),
        (
            "packages/demo/src/b_default.rs",
            "pub fn f(page_cursor: &str) -> usize { page_cursor.parse::<usize>().unwrap_or_default() }\n",
        ),
        (
            "packages/demo/src/b_map_inner.rs",
            "pub fn f(cursor: Option<&str>) -> Option<usize> { cursor.map(|c| c.parse::<usize>().unwrap_or(0)) }\n",
        ),
        (
            "packages/demo/src/b_flatten_filter.rs",
            "pub fn f(next_cursor: Option<&str>) -> usize { next_cursor.map(|c| c.parse::<usize>().ok()).flatten().filter(|&n| n > 0).unwrap_or_else(|| 0) }\n",
        ),
        (
            "packages/demo/src/b_result_ok.rs",
            "pub fn f(sync_cursor: Option<&str>) -> usize { sync_cursor.map(str::parse::<usize>).and_then(Result::ok).unwrap_or(0) }\n",
        ),
        (
            "packages/demo/src/b_ok_try.rs",
            "pub fn f(cursor: Option<&str>) -> usize { cursor.and_then(|c| { let n = c.parse::<usize>().ok()?; Some(n) }).unwrap_or(0) }\n",
        ),
        (
            "clients/web/src/b_ui_cursor.rs",
            "pub fn f(before_cursor: Option<&str>) -> usize { before_cursor.and_then(|c| c.parse::<usize>().ok()).unwrap_or(0) }\n",
        ),
        (
            "acme/plugins/review/src/b_stack_page.rs",
            "pub fn f(cursor: Option<&str>) -> usize {\n    cursor\n        .and_then(|c| c.trim().strip_prefix(\"page:\"))\n        .and_then(|n| n.parse::<usize>().ok())\n        .unwrap_or(0)\n}\n",
        ),
    ];
    for (rel, body) in bad_rs {
        write_doctor_fixture_file(&ws, rel, body);
    }

    // --ui-only skips Rust #14b.
    let (ok, out) = run_doctor_cmd(&staged_doctor, &ws, &py_bin, &path_env, true, true);
    assert!(ok, "--ui-only must skip Rust #14b:\n{out}");

    // #14b alone must hard-fail under STRICT_ARCH=0 (independent of #14a).
    let (ok, out) = run_doctor_cmd(&staged_doctor, &ws, &py_bin, &path_env, false, false);
    assert!(
        !ok && out.contains("[cursor-parse-fail-open]") && !out.contains("[ts-predicate-mutation]"),
        "#14b alone must hard-fail under STRICT_ARCH=0:\n{out}"
    );

    // Also confirm #14a runs in full mode alongside #14b, under both --strict and STRICT_ARCH=0.
    write_doctor_fixture_file(
        &ws,
        "clients/web/components/b_full.ts",
        "let st = 1; export const r = [1, 2].filter((_, i) => !(i % ++st));\n",
    );
    for strict in [true, false] {
        let (ok, out) = run_doctor_cmd(&staged_doctor, &ws, &py_bin, &path_env, false, strict);
        assert!(
            !ok && out.contains("[cursor-parse-fail-open]") && out.contains("[ts-predicate-mutation]"),
            "full mode must fail on #14a and #14b (strict={strict}):\n{out}"
        );
        for (rel, _) in bad_rs {
            assert!(
                out.contains(rel),
                "expected [cursor-parse-fail-open] finding for {rel} (strict={strict}):\n{out}"
            );
        }
        assert!(
            out.contains("clients/web/components/b_full.ts"),
            "expected [ts-predicate-mutation] in full mode (strict={strict}):\n{out}"
        );
        for excluded in ["clean_cursor.rs", "smoke_test.rs", "review_test.rs", "ignored.rs", "sym.rs", "sym_stack"] {
            assert!(
                !out.contains(excluded),
                "unexpected finding for excluded/clean {excluded} (strict={strict}):\n{out}"
            );
        }
    }
}

#[test]
fn doctor_probe_route_compat_guard_enforces_parity_and_expand_contract() {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    let Some(py_bin) = resolve_doctor_python_bin("#11r") else {
        return;
    };
    let doctor_sh = find_doctor_sh_for_probe_guard()
        .expect("could not locate tools/verify/doctor.sh for #11r self-test");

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
        "clients/web/tests/common.rs",
        "// IMP_REQUIRE_CDP require_chrome_or_skip Some(77)\n",
    );
    write(
        &ws,
        "packages/flywheel/skills/flywheel/references/ui-architecture.md",
        "# UI Architecture\n",
    );
    write(
        &ws,
        "packages/flywheel/skills/flywheel/references/ui-feature-map.md",
        "# Feature Map\nclients/web/theme/ clients/web/core/ clients/web/components/ clients/web/static/ clients/web/skills/\n",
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
        "packages/flywheel/src/ui_fast.rs",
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
    write(&ws, "clients/web/src/server.rs", server_rs);
    write(&ws, "clients/web/src/api.rs", api_with_both);
    write(&ws, "acme/deploy/src/lib.rs", deploy_old);
    write(&base, "clients/web/src/api.rs", api_with_both);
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
        "M clients/web/src/api.rs\\nM acme/deploy/src/lib.rs\\nA acme/deploy/src/extra.rs\\n",
        false,
    );
    assert!(ok, "phase 1 expand + newly added probe file must pass:\n{out}");

    // 3. Single-change / stacked probe switch + route deletion fails in --strict AND STRICT_ARCH=0
    //    (even when /api/models remains inside #[cfg(test)] and .fallback is mounted).
    write(&ws, "clients/web/src/api.rs", api_catalog_only);
    for strict in [true, false] {
        let (ok, out) = run_doctor(
            strict,
            "M clients/web/src/api.rs\\nM acme/deploy/src/lib.rs\\n",
            false,
        );
        assert!(!ok, "single-change skew must fail (strict={strict}):\n{out}");
        assert!(out.contains("[probe-route-compat]"), "out={out}");
        assert!(out.contains("GET /api/models"), "out={out}");
        assert!(!out.contains("/api/quota/history"), "unprobed route flagged:\n{out}");
    }

    // 3b. Moving /api/models to another clients/web/src/*.rs file while switching the probe passes.
    write(
        &ws,
        "clients/web/src/api_models.rs",
        "fn r() { Router::new().route(\"/api/models\", get(m).post(pm)); }\n",
    );
    let (ok, out) = run_doctor(
        true,
        "M clients/web/src/api.rs\\nA clients/web/src/api_models.rs\\nM acme/deploy/src/lib.rs\\n",
        false,
    );
    assert!(ok, "moving probed route across clients/web/src files must pass:\n{out}");
    fs::remove_file(ws.join("clients/web/src/api_models.rs")).unwrap();

    // 4. Phase 2 (contract: base already moved probe; only clients/web/src/api.rs drops /api/models) passes.
    write(&base, "acme/deploy/src/lib.rs", deploy_new);
    let (ok, out) = run_doctor(true, "M clients/web/src/api.rs\\n", false);
    assert!(ok, "phase 2 contract deletion must pass:\n{out}");

    // 5. Deleted/renamed probe file in the same change as route deletion fails.
    write(
        &base,
        "acme/deploy/src/old_probe.rs",
        "fn p(client: &Client, base: &str) { let _ = client.get(format!(\"{base}/api/models\")); }\n",
    );
    let (ok, out) = run_doctor(
        true,
        "M clients/web/src/api.rs\\nR acme/deploy/src/{old_probe.rs => extra.rs}\\n",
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
        "M clients/web/src/api.rs\\nM acme/deploy/src/lib.rs\\n",
        false,
    );
    assert!(ok, "fixing pre-existing unmounted probe must pass:\n{out}");

    // 7. VCS `file show` failure on a modified probe file fails closed.
    let (ok, out) = run_doctor(
        true,
        "M clients/web/src/api.rs\\nM acme/deploy/src/lib.rs\\n",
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
        "clients/web/src/api.rs",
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
        "M clients/web/src/api.rs\\nM acme/deploy/src/lib.rs\\n",
        false,
    );
    assert!(!ok && out.contains("GET /api/models"), "method flip skew must fail:\n{out}");

    // 9. Static parity: GET /api/restart fails despite `map.get("k")` inside POST closure,
    //    and missing .fallback fails GET /.
    write(&ws, "clients/web/src/api.rs", api_catalog_only);
    write(
        &ws,
        "acme/deploy/src/lib.rs",
        &deploy_new.replace("client.post(&url)", "client.get(&url)"),
    );
    let (ok, out) = run_doctor(true, "", false);
    assert!(!ok && out.contains("GET /api/restart"), "static method mismatch must fail:\n{out}");

    write(&ws, "acme/deploy/src/lib.rs", deploy_new);
    write(&ws, "clients/web/src/server.rs", &server_rs.replace(".fallback(handle_static_asset)", ""));
    let (ok, out) = run_doctor(true, "", false);
    assert!(!ok && out.contains("GET /"), "missing fallback for GET / must fail:\n{out}");
}

#[test]
fn classify_promote_failure_attributes_coordination_axiom_doctor_gates() {
    for gate in [
        "[commit-before-ratchet] plugins/x/src/lib.rs:1: unapproved hook",
        "[typed-edge-writes] plugins/x/src/lib.rs:2: untyped PutEdge",
        "[role-prompt-budget] agent/profiles/lead/AGENT.md: 61 lines exceeds budget",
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

#[tokio::test]
async fn promote_train_deferred_culprit_tail_probes_dedup_until_new_culprit() {
    let mut cfg = FlywheelConfig {
        scope_channels: vec!["imp::flywheel".into()],
        sources: self_sources(TriageModeKind::Manual),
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
    cfg.promotion.binary_promote_cooldown_secs = 0;
    cfg.promotion.max_canary_failures = 1;

    let store = hooked_store(cfg.clone());
    let owner = human_caller();
    let put_approved = |id: &str, rev: u64| {
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec![
                        "task".into(),
                        "status:approved".into(),
                        "channel:imp::flywheel".into(),
                    ],
                    body: json!({
                        "title": format!("Rev {rev}"),
                        "status": "approved",
                        "submitted_cl": rev,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    };

    let host_err =
        "stage_dev exited 1: Error: \"//org/impromptu/acme/core:store_plugins_test FAILED in 1.2s\"";
    let other_err =
        "stage_dev exited 1: Error: \"//org/impromptu/plugins/other:smoke_test FAILED in 0.8s\"";
    let train = PromoteTrain::with_runners(
        store.clone(),
        owner.clone(),
        Arc::new(RwLock::new(cfg.clone())),
        Arc::new(NoopSubmit),
        Arc::new(ScriptedCanaryRunner {
            canary_errors: [
                (401, host_err.to_string()),
                (402, host_err.to_string()),
                (403, host_err.to_string()),
                (404, host_err.to_string()),
                (405, other_err.to_string()),
                // 406 is the forward-fix; 407 is a fresh post-fix regression of the same target.
                (407, host_err.to_string()),
            ]
            .into_iter()
            .collect(),
            by_rev: true,
        }),
    );

    put_approved("t-400", 400);
    put_approved("t-401", 401);
    put_approved("t-402", 402);
    assert!(matches!(
        train.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Bisected {
            promoted_rev: Some(400),
            culprit_cl: 401,
            ..
        }
    ));

    for rev in [403u64, 404, 405] {
        put_approved(&format!("t-{rev}"), rev);
        assert_eq!(
            train.run_promote_once().await.unwrap(),
            PromoteStepOutcome::DeferredBehindCulprit {
                culprit_cl: 401,
                blocked_batch_tip: rev,
            }
        );
    }

    put_approved("t-406", 406);
    assert!(matches!(
        train.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Promoted {
            target_rev: 406,
            ..
        }
    ));

    put_approved("t-407", 407);
    assert!(matches!(
        train.run_promote_once().await.unwrap(),
        PromoteStepOutcome::Failed { .. }
    ));

    let trace_evs: Vec<StoreEvent> = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN)
        .collect();
    assert_eq!(trace_evs.len(), 6, "trace_evs={trace_evs:?}");
    assert_eq!(trace_evs[1].payload["blocked_culprit_cl"], json!(401));
    assert_eq!(trace_evs[2].payload["blocked_culprit_cl"], json!(401));
    assert_eq!(trace_evs[3].payload["blocked_culprit_cl"], json!(401));

    let sub = ShiftLeftSubscriber::new(cfg.clone());
    let store_caller = Caller::store();
    let now = impromptu_store::epoch_now_ms();
    for (idx, ev) in trace_evs[..5].iter().enumerate() {
        let prop = sub
            .process_store_event(&store, &store_caller, ev, now + (idx as i64) * 10)
            .await
            .unwrap();
        assert!(
            prop.is_none(),
            "deferred tail probe / fast-forward idx={idx} must not double-count culprit 401: {prop:?}"
        );
    }

    let mid = query_shift_left_status(&store, &cfg, now + 100).unwrap();
    let host_fp = "incident:canary_rollback:test_acme_core_store_plugins_test";
    let other_fp = "incident:canary_rollback:test_plugins_other_smoke_test";
    let host_entry = mid.entries.iter().find(|e| e.fingerprint == host_fp).unwrap();
    assert_eq!(host_entry.occurrences.len(), 1, "host_entry={host_entry:?}");
    assert_eq!(host_entry.occurrences[0].task_id.as_deref(), Some("t-401"));
    let other_entry = mid.entries.iter().find(|e| e.fingerprint == other_fp).unwrap();
    assert_eq!(other_entry.occurrences.len(), 1, "other_entry={other_entry:?}");

    // Post-fix regression at rev 407 is a distinct second occurrence and proposes at 2x.
    let prop = sub
        .process_store_event(&store, &store_caller, &trace_evs[5], now + 200)
        .await
        .unwrap()
        .expect("distinct post-fix culprit 407 must propose CanaryRollback");
    assert_eq!(prop.fingerprint, host_fp);
    assert_eq!(prop.sample_task_ids, vec!["t-407", "t-401"]);

    // Edge cases: canary_failed -> bisect_culprit on same rev, explicit null/0 culprit_cl
    // falling through to blocked_culprit_cl, legacy `promote-rb:<task>:<u64>` ledger key,
    // colon-containing string revs, and missing/0 numeric revs falling back to seq.
    let edge_store = hooked_store(cfg.clone());
    edge_store
        .node_put(
            &store_caller,
            NodePutReq {
                id: Some(SHIFT_LEFT_STATE_NODE_ID.into()),
                tags: vec!["state".into(), "shift_left_state".into()],
                body: json!({
                    "entries": {
                        "incident:canary_rollback:legacy_gate": {
                            "fingerprint": "incident:canary_rollback:legacy_gate",
                            "defect_class": "canary_rollback_legacy_gate",
                            "source_kind": "canary_rollback",
                            "occurrences": [{
                                "key": "promote-rb:t-501:501",
                                "task_id": "t-501",
                                "actor": "human:owner",
                                "ts_ms": now
                            }],
                            "proposals_emitted": 0
                        }
                    }
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let feed = |seq: u64, payload: Value| {
        make_event(
            seq,
            EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN,
            "human:owner",
            &format!("batch:{seq}"),
            payload,
            now + (seq as i64) * 10,
        )
    };
    let legacy_dup = feed(
        1,
        json!({
            "outcome": "canary_failed",
            "culprit_class": "legacy_gate",
            "culprit_cl": null,
            "blocked_culprit_cl": 501,
            "target_rev": 503,
            "task_id": "t-503"
        }),
    );
    assert!(sub
        .process_store_event(&edge_store, &store_caller, &legacy_dup, legacy_dup.created_at)
        .await
        .unwrap()
        .is_none());

    let same_rev_a = feed(
        2,
        json!({
            "outcome": "canary_failed",
            "culprit_class": "same_rev_gate",
            "culprit_cl": 0,
            "target_rev": 601,
            "task_id": "t-batch-head"
        }),
    );
    let same_rev_b = feed(
        3,
        json!({
            "outcome": "bisect_culprit",
            "culprit_class": "same_rev_gate",
            "culprit_cl": 601,
            "task_id": "t-601"
        }),
    );
    let same_rev_c = feed(
        4,
        json!({
            "outcome": "canary_failed",
            "culprit_class": "same_rev_gate",
            "culprit_cl": null,
            "blocked_culprit_cl": 601,
            "target_rev": 602,
            "task_id": "t-602"
        }),
    );
    for ev in [&same_rev_a, &same_rev_b, &same_rev_c] {
        assert!(sub
            .process_store_event(&edge_store, &store_caller, ev, ev.created_at)
            .await
            .unwrap()
            .is_none());
    }

    let str_a = feed(
        5,
        json!({ "outcome": "rollback", "culprit_class": "str_rev_gate", "rev": "abc:1", "task_id": "t-s1" }),
    );
    let str_b = feed(
        6,
        json!({ "outcome": "rollback", "culprit_class": "str_rev_gate", "rev": "def:1", "task_id": "t-s2" }),
    );
    assert!(sub
        .process_store_event(&edge_store, &store_caller, &str_a, str_a.created_at)
        .await
        .unwrap()
        .is_none());
    assert!(
        sub.process_store_event(&edge_store, &store_caller, &str_b, str_b.created_at)
            .await
            .unwrap()
            .is_some(),
        "colon-containing string revs abc:1 and def:1 must stay distinct"
    );

    let zero_a = feed(
        7,
        json!({ "outcome": "rollback", "culprit_class": "zero_rev_gate", "culprit_cl": 0, "target_rev": 0, "task_id": "t-z1" }),
    );
    let zero_b = feed(
        8,
        json!({ "outcome": "rollback", "culprit_class": "zero_rev_gate", "task_id": "t-z1" }),
    );
    assert!(sub
        .process_store_event(&edge_store, &store_caller, &zero_a, zero_a.created_at)
        .await
        .unwrap()
        .is_none());
    assert!(
        sub.process_store_event(&edge_store, &store_caller, &zero_b, zero_b.created_at)
            .await
            .unwrap()
            .is_some(),
        "missing and zero numeric revs must fall back to distinct seq keys"
    );

    let edge_status = query_shift_left_status(&edge_store, &cfg, now + 200).unwrap();
    let leg = edge_status
        .entries
        .iter()
        .find(|e| e.fingerprint == "incident:canary_rollback:legacy_gate")
        .unwrap();
    assert_eq!(leg.occurrences.len(), 1);
    assert_eq!(leg.occurrences[0].task_id.as_deref(), Some("t-501"));
    let sr = edge_status
        .entries
        .iter()
        .find(|e| e.fingerprint == "incident:canary_rollback:same_rev_gate")
        .unwrap();
    assert_eq!(sr.occurrences.len(), 1);
}

#[test]
fn doctor_review_gate_quorum_compat_guard_enforces_parity_and_fixtures() {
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
        eprintln!("skipping doctor.sh #11s subprocess check: {py_bin} unavailable in sandbox");
        return;
    }
    let doctor_sh = find_doctor_sh_for_probe_guard()
        .expect("could not locate tools/verify/doctor.sh for #11s self-test");
    let src_vdir = doctor_sh.parent().expect("doctor.sh parent dir");

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let vdir = tmp.path().join("tools/verify");
    let bin = tmp.path().join("bin");
    let write = |root: &Path, rel: &str, body: &str| {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    };

    // Stage minimal verifier dir (all 5 required stage files + shared Python helpers) and stub cargo.
    fs::create_dir_all(&vdir).unwrap();
    for fname in ["doctor.sh", "_js_minify.py", "_path_guards.py"] {
        fs::copy(src_vdir.join(fname), vdir.join(fname)).unwrap();
    }
    for stub in ["README.md", "compile.sh", "test.sh", "mutants.sh"] {
        write(&vdir, stub, "# stub\n");
    }
    write(&bin, "cargo.tmp", "#!/usr/bin/env bash\nexit 0\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(vdir.join("doctor.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(bin.join("cargo.tmp"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::rename(bin.join("cargo.tmp"), bin.join("cargo")).unwrap();

    // Minimal full-mode fixture (mirrors tools/verify/doctor_gates_test.py) + downstream `acme/` stack.
    write(
        &ws,
        "Cargo.toml",
        concat!(
            "[workspace]\nresolver = \"2\"\nmembers = [\"core\", \"imp\", \"state/*\", \"packages/*\"]\n\n",
            "[workspace.lints.rust]\nunsafe_op_in_unsafe_fn = \"deny\"\n\n",
            "[workspace.lints.clippy]\ntodo = \"deny\"\n\n",
            "[workspace.dependencies]\n",
            "impromptu_core = { path = \"core\" }\n",
            "impromptu_store = { path = \"state/store\" }\n",
            "serde = \"1.0\"\n",
        ),
    );
    write(
        &ws,
        "core/Cargo.toml",
        "[package]\nname = \"impromptu_core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lints]\nworkspace = true\n",
    );
    write(&ws, "core/src/lib.rs", "pub fn ok() {}\n");
    write(
        &ws,
        "core/src/plugin/protocol.rs",
        "pub struct ToolDecl;\npub struct EmitMsg;\n",
    );
    write(
        &ws,
        "core/README.md",
        "# core\nSee packages/README.md, imp/README.md, src/lib.rs\n",
    );
    write(
        &ws,
        "imp/Cargo.toml",
        "[package]\nname = \"impromptu\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lints]\nworkspace = true\n",
    );
    write(&ws, "imp/src/lib.rs", "pub fn run() {}\n");
    write(
        &ws,
        "imp/README.md",
        "# imp\ncore/README.md packages/README.md imp/src/lib.rs imp/src/lifecycle.rs imp/src/bin/imp.rs\n",
    );
    write(
        &ws,
        "state/store/Cargo.toml",
        "[package]\nname = \"impromptu_store\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\ndefault = []\n\n[lints]\nworkspace = true\n\n[dependencies]\nserde = { workspace = true }\n",
    );
    write(&ws, "state/store/src/lib.rs", "pub fn store_ok() {}\n");
    write(&ws, "state/store/tests/smoke_test.rs", "#[test]\nfn store_smoke() {}\n");
    write(&ws, "state/store/README.md", "# store\n");
    write(
        &ws,
        "packages/swarm/Cargo.toml",
        "[package]\nname = \"impromptu_swarm\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\ndefault = []\nstore = []\n\n[lints]\nworkspace = true\n\n[dependencies]\n",
    );
    write(&ws, "packages/swarm/src/lib.rs", "pub mod review_gate;\n");
    write(&ws, "packages/swarm/tests/smoke_test.rs", "#[test]\nfn swarm_smoke() {}\n");
    write(&ws, "packages/swarm/README.md", "# swarm\n");
    write(
        &ws,
        "packages/tasks/Cargo.toml",
        "[package]\nname = \"impromptu_tasks\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lints]\nworkspace = true\n",
    );
    write(&ws, "packages/tasks/src/lib.rs", "pub mod review;\n");
    write(&ws, "packages/tasks/tests/smoke_test.rs", "#[test]\nfn tasks_smoke() {}\n");
    write(&ws, "packages/tasks/README.md", "# tasks\n");
    write(
        &ws,
        "packages/README.md",
        concat!(
            "# plugins\n\n",
            "Context Event Func Source emit Plugin core::child\n",
            "Shell Fs Turn Cron NetEvents CompactionRuntime LoopBreaker ",
            "Skills Console Telemetry Tracing Tape\n\n",
            "## 4. Current Plugin Catalog\n\n",
            "-   **`store`** (`state/store/`): Fixture store plugin.\n",
            "-   **`swarm`** (`packages/swarm/`): Fixture swarm plugin.\n",
            "-   **`tasks`** (`packages/tasks/`): Fixture tasks plugin.\n",
        ),
    );
    write(
        &ws,
        "ARCHITECTURE.md",
        concat!(
            "# Architecture\n\n",
            "### Crate Inventory & Direct Workspace Dependencies\n\n",
            "-   `core/` (`impromptu_core`): Kernel.\n",
            "-   `imp/` (`impromptu`): CLI.\n",
            "-   `state/store/` (`impromptu_store`): Store.\n",
            "-   `packages/swarm/` (`impromptu_swarm`): Swarm.\n",
            "-   `packages/tasks/` (`impromptu_tasks`): Tasks.\n",
        ),
    );
    write(&ws, "README.md", "# Fixture\nSee `specs/README.md`.\n");
    write(
        &ws,
        "AGENTS.md",
        concat!(
            "# AGENTS\n",
            "Context Event Func Source emit Plugin Node Edge StoreEvent\n",
            "`core/` `imp/` `state/store/` `tools/verify/`\n",
            "IMPROMPTU_OWNER_APPROVED_CORE impromptu_core impromptu_store *Plugin\n",
            "packages/flywheel/skills/flywheel/SKILL.md tools/verify/doctor.sh tools/verify/pre_push_audit.sh\n",
        ),
    );
    write(
        &ws,
        "packages/flywheel/skills/flywheel/SKILL.md",
        "---\nname: flywheel\ndescription: Fixture skill.\n---\nContext Event Func Source emit Plugin Node Edge StoreEvent\n`core/` `imp/` `state/store/` `tools/verify/`\n",
    );
    write(
        &ws,
        "packages/flywheel/skills/flywheel/references/ui-architecture.md",
        "# UI Architecture\n",
    );
    write(
        &ws,
        "packages/flywheel/skills/flywheel/references/ui-feature-map.md",
        "# Feature Map\nclients/web/theme/ clients/web/core/ clients/web/components/ clients/web/static/ clients/web/skills/\n",
    );
    write(
        &ws,
        "specs/sample.md",
        "---\ntitle: Sample\nstatus: draft\nsummary: Minimal fixture spec.\nupdated: 2026-12-22\n---\n\n# Sample\n",
    );
    write(
        &ws,
        "specs/README.md",
        "# Specs\n\n## Index\n\n### `draft`\n\n| Spec | Summary | Updated |\n|---|---|---|\n| [`sample.md`](sample.md) | Minimal fixture spec. | 2026-12-22 |\n\n### `review`\n\n*None.*\n\n### `active`\n\n*None.*\n\n### `landed`\n\n*None.*\n",
    );
    write(
        &ws,
        "clients/web/tests/common.rs",
        "// IMP_REQUIRE_CDP require_chrome_or_skip Some(77)\n",
    );
    write(&ws, "tools/verify/README.md", "# Verifiers\n");
    fs::create_dir_all(ws.join("acme/plugins")).unwrap();

    let set_defaults = |rg: usize, manifest: &str, tasks: usize| {
        write(
            &ws,
            "packages/swarm/src/review_gate.rs",
            &format!("pub const DEFAULT_REQUIRED_APPROVALS: usize = {rg};\n"),
        );
        write(
            &ws,
            "packages/swarm/plugin.toml",
            &format!(
                concat!(
                    "name = \"swarm\"\nscope = \"store\"\n\n",
                    "[[groups]]\nname = \"review_gate\"\nscope = \"store\"\nkind = \"policy\"\n\n",
                    "[groups.config_schema]\ntype = \"object\"\nadditionalProperties = false\n\n",
                    "[groups.config_schema.properties]\n",
                    "default_required_approvals = {{ type = \"integer\", minimum = 0, default = {manifest} }}\n",
                ),
                manifest = manifest
            ),
        );
        write(
            &ws,
            "packages/tasks/src/review.rs",
            &format!("pub const DEFAULT_REQUIRED_APPROVALS: u32 = {tasks};\n"),
        );
    };

    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let staged_doctor = vdir.join("doctor.sh");
    let run_doctor = |strict: bool| -> (bool, String) {
        let mut cmd = Command::new("bash");
        cmd.arg(&staged_doctor)
            .arg("--root")
            .arg(&ws)
            .arg("--skip-build-fe")
            .arg("--verbose");
        if strict {
            cmd.arg("--strict");
        } else {
            cmd.env("STRICT_ARCH", "0");
        }
        cmd.env("PATH", &path_env)
            .env("PYTHON3_BIN", &py_bin)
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

    let bad_oop_snippet = r#"
async fn bad_oop() {
    let _cfg = "[plugins.swarm]\nenabled = true\n";
    let _ = client.call(METHOD_STORE_OPEN).await.unwrap();
    commit("agent:w1", vec![put_op("dep-ignored", &["task", STATUS_DONE], json!({}), "agent:w1")]).await.unwrap();
}
"#;
    // Ignored locations: non-stack dir, symlinked stack dir, and `<stack>/eval/tasks`.
    write(&ws, "not_a_stack/core/tests/ignored_test.rs", bad_oop_snippet);
    write(&ws, "acme/eval/tasks/t1/tests/ignored_test.rs", bad_oop_snippet);
    #[cfg(unix)]
    {
        let ext_stack = tmp.path().join("ext_stack");
        fs::create_dir_all(ext_stack.join("plugins")).unwrap();
        write(&ext_stack, "core/tests/ignored_test.rs", bad_oop_snippet);
        std::os::unix::fs::symlink(&ext_stack, ws.join("sym_stack")).unwrap();
    }

    // 1. Clean baseline with all valid exemptions passes --strict.
    set_defaults(1, "1", 1);
    write(
        &ws,
        "acme/core/tests/valid_test.rs",
        r##"
fn make_gated_store() -> Store {
    let st = in_memory_store();
    st.install_hook_plugin(&Swarm::default()).unwrap();
    st
}

fn approve_task(st: &Store, rev: &Caller, tid: &str) {
    st.edge_put_kind(rev, "agent:rev", &Handle::Node(tid.into()), EDGE_APPROVES).unwrap();
}

async fn oop_valid() {
    let _cfg = r#"[plugins.swarm]
enabled = true
grant_manifest = true
"#;
    let _ = client.call(METHOD_STORE_OPEN).await.unwrap();
    // Explicit 0 at creation and completion.
    commit("agent:w1", vec![put_op("dep-ok", &["task", STATUS_TODO], json!({"required_approvals": 0}), "agent:w1")]).await.unwrap();
    commit("agent:w1", vec![put_op("dep-ok", &["task", STATUS_DONE], json!({"required_approvals": 0, "submitted_cl": 10}), "agent:w1")]).await.unwrap();
    // Negative assertions (including inner .unwrap() and deferred let r = ...; assert!(r.is_err())).
    assert!(commit("agent:w1", vec![put_op("neg-1", &["task", STATUS_DONE], json!({"v": get().unwrap()}), "agent:w1")]).await.is_err());
    let neg_res = commit("agent:w1", vec![put_op("neg-2", &["task", STATUS_DONE], json!({"v": get().unwrap()}), "agent:w1")]).await;
    assert!(neg_res.is_err());
    // Store principal caller and human-caller downgrade to 0.
    commit("store", vec![put_op("store-ok", &["task", STATUS_DONE], json!({}), "agent:w1")]).await.unwrap();
    commit(STORE_PRINCIPAL, vec![put_op("store-ok-2", &["task", STATUS_DONE], json!({}), "agent:w1")]).await.unwrap();
    commit("agent:w1", vec![put_op("hum-ok", &["task", STATUS_TODO], json!({}), "agent:w1")]).await.unwrap();
    commit("human:alice", vec![put_op("hum-ok", &["task", STATUS_DONE], json!({"required_approvals": 0}), "agent:w1")]).await.unwrap();
    // Unhooked sibling store inside an OOP test.
    let plain = in_memory_store();
    plain.node_put(&w1, NodePutReq { id: Some("plain-ok".into()), tags: vec!["task".into(), "status:done".into()], body: json!({}), expected_version: None }).unwrap();
}

async fn oop_disabled_and_zero() {
    let _cfg = "[plugins.swarm]\nenabled = true\n[plugins.review_gate]\ndefault_required_approvals = 0\n";
    let _ = client.call(METHOD_STORE_OPEN).await.unwrap();
    commit("agent:w1", vec![put_op("zero-cfg", &["task", STATUS_DONE], json!({}), "agent:w1")]).await.unwrap();
}

fn inproc_valid() {
    let unhooked = in_memory_store();
    put_node(&unhooked, &w1, "u-ok", &["task", STATUS_DONE], json!({})).unwrap();
    let st = make_gated_store();
    let sc = Caller::store();
    let owner = human("owner");
    put_node(&st, &sc, "sc-ok", &["task", STATUS_DONE], json!({})).unwrap();
    st.backend().commit(&[], &[CommitOp::PutNode { id: Some("be-ok".into()), tags: vec!["task".into(), "status:done".into()], owner: "agent:w1".into(), body: json!({}) }]).unwrap();
    st.node_put(&w1, NodePutReq { id: Some("ft-ok".into()), tags: vec!["task".into(), "status:approved".into()], body: json!({ BODY_FAST_TRACK_APPROVAL: receipt }), expected_version: None }).unwrap();
    st.node_put(&w1, NodePutReq { id: Some("ft-qual-ok".into()), tags: vec!["task".into(), "status:approved".into()], body: json!({ impromptu_swarm::BODY_FAST_TRACK_APPROVAL: receipt }), expected_version: None }).unwrap();
    // Container `dst` of subtask_of is exempt.
    put_node(&st, &w1, "parent-ok", &["task", STATUS_TODO], json!({})).unwrap();
    st.commit_as(&w1, &[], &[CommitOp::PutEdge { src: "child-x".into(), dst: Handle::Node("parent-ok".into()), kind: Some(EDGE_SUBTASK_OF.into()), actor: "agent:w1".into() }]).unwrap();
    st.commit_as(&w1, &[], &[CommitOp::AddTags { id: "parent-ok".into(), tags: vec![STATUS_DONE.into()], actor: "agent:w1".into() }]).unwrap();
    // Approved via local helper.
    put_node(&st, &w1, "helper-ok", &["task", STATUS_TODO], json!({})).unwrap();
    approve_task(&st, &rev, "helper-ok");
    put_node(&st, &w1, "helper-ok", &["task", STATUS_DONE], json!({})).unwrap();
    // Human PatchNode downgrade to 0.
    put_node(&st, &w1, "patch-hum", &["task", STATUS_TODO], json!({})).unwrap();
    st.commit_as(&owner, &[], &[CommitOp::PatchNode { id: "patch-hum".into(), patch: json!({"status": "done", "required_approvals": 0}), actor: "human:owner".into() }]).unwrap();
    // Explicit 0-quorum store.
    let st0 = in_memory_store();
    st0.install_hook_plugin(&ReviewGate::with_required_approvals(0)).unwrap();
    put_node(&st0, &w1, "st0-ok", &["task", STATUS_DONE], json!({})).unwrap();
    // Raw-string literal inside a test must never trigger.
    let _raw = r#"commit("agent:w1", vec![put_op("raw-ok", &["task", STATUS_DONE], json!({}), "agent:w1")]).await.unwrap();"#;
}
"##,
    );
    let (ok, out) = run_doctor(true);
    assert!(ok, "clean baseline must pass --strict:\n{out}");

    // 2. Default-quorum parity drift fails under --strict and STRICT_ARCH=0.
    set_defaults(1, "0", 2);
    for strict in [true, false] {
        let (ok, out) = run_doctor(strict);
        assert!(!ok, "default-quorum drift must fail (strict={strict}):\n{out}");
        assert!(out.contains("[review-gate-quorum-compat]"), "out={out}");
        assert!(out.contains("packages/swarm/plugin.toml"), "out={out}");
        assert!(out.contains("packages/tasks/src/review.rs"), "out={out}");
    }
    set_defaults(1, "1", 1);

    // 3. Stale OOP + in-proc fixtures fail under --strict and STRICT_ARCH=0 (including tricky traps).
    write(
        &ws,
        "acme/core/tests/stale_test.rs",
        r#"
fn make_gated() -> Store {
    let st = in_memory_store();
    st.install_hook_plugin(&Swarm::default()).unwrap();
    st
}

async fn oop_stale() {
    let _cfg = "[plugins.swarm]\nenabled = true\n";
    let _ = client.call(METHOD_STORE_OPEN).await.unwrap();
    // Preceding `if` block with `.unwrap_err()` must not mask `dep-omit`, and `"store"` in json! must not exempt it.
    if flag {
        other().unwrap_err();
    }
    commit("agent:w1", vec![put_op("dep-omit", &["task", STATUS_TODO], json!({}), "agent:w1")]).await.unwrap();
    commit("agent:w1", vec![put_op("dep-omit", &["task", STATUS_DONE], json!({"title": "store", "submitted_cl": 1001}), "agent:w1")]).await.unwrap();
    // Partial fix A: omitted on creation, `0` on completion by non-human (even with `human:alice` owner/json!).
    commit("agent:w1", vec![put_op("dep-strip", &["task", STATUS_TODO], json!({}), "human:alice")]).await.unwrap();
    commit("agent:w1", vec![put_op("dep-strip", &["task", STATUS_DONE], json!({"required_approvals": 0, "note": "human:alice"}), "human:alice")]).await.unwrap();
    // Partial fix B: `0` on creation, omitted on replacement PutNode.
    commit("agent:w1", vec![put_op("dep-replace", &["task", STATUS_TODO], json!({"required_approvals": 0}), "agent:w1")]).await.unwrap();
    commit("agent:w1", vec![put_op("dep-replace", &["task", STATUS_DONE], json!({"submitted_cl": 1002}), "agent:w1")]).await.unwrap();
}

fn inproc_stale() {
    let st = make_gated();
    // Child `src` of subtask_of is NOT a container; rejected self-approval, DeleteEdge, and Changes do not count.
    put_node(&st, &w1, "child-bad", &["task", STATUS_TODO], json!({})).unwrap();
    st.commit_as(&w1, &[], &[CommitOp::PutEdge { src: "child-bad".into(), dst: Handle::Node("p".into()), kind: Some(EDGE_SUBTASK_OF.into()), actor: "agent:w1".into() }]).unwrap();
    let self_app = st.edge_put_kind(&w1, "agent:w1", &Handle::Node("child-bad".into()), EDGE_APPROVES);
    assert!(self_app.is_err());
    st.commit_as(&w1, &[], &[CommitOp::DeleteEdge { src: "agent:r1".into(), dst: Handle::Node("child-bad".into()), kind: Some(EDGE_APPROVES.into()), actor: "agent:w1".into() }]).unwrap();
    task_review(&st, &rev, TaskReviewReq { task_id: "child-bad".into(), verdict: ReviewVerdict::Changes, ..Default::default() }).unwrap();
    st.commit_as(&w1, &[], &[CommitOp::AddTags { id: "child-bad".into(), tags: vec![STATUS_DONE.into()], actor: "agent:w1".into() }]).unwrap();
    // PatchNode omission after backend-seeded task.
    st.backend().commit(&[], &[CommitOp::PutNode { id: Some("patch-bad".into()), tags: vec!["task".into()], owner: "agent:w1".into(), body: json!({"status": "todo"}) }]).unwrap();
    st.commit_as(&w1, &[], &[CommitOp::PatchNode { id: "patch-bad".into(), patch: json!({"status": "done"}), actor: "agent:w1".into() }]).unwrap();
}
"#,
    );
    for strict in [true, false] {
        let (ok, out) = run_doctor(strict);
        assert!(!ok, "stale fixtures must fail (strict={strict}):\n{out}");
        assert!(out.contains("[review-gate-quorum-compat]"), "out={out}");
        for expected in ["dep-omit", "dep-strip", "dep-replace", "child-bad", "patch-bad"] {
            assert!(out.contains(expected), "missing `{expected}` in:\n{out}");
        }
        assert!(!out.contains("dep-ignored"), "ignored path flagged:\n{out}");
    }

    // 4. default_q = 0 permits unreviewed fixtures cleanly.
    set_defaults(0, "0", 0);
    let (ok, out) = run_doctor(true);
    assert!(ok, "default_q = 0 must pass:\n{out}");

    // 5. default_q = 2 flags 1/2 approval while allowing a 2-element approval loop and explicit 1.
    fs::remove_file(ws.join("acme/core/tests/stale_test.rs")).unwrap();
    fs::remove_file(ws.join("acme/core/tests/valid_test.rs")).unwrap();
    set_defaults(2, "2", 2);
    write(
        &ws,
        "acme/core/tests/quorum2_test.rs",
        r#"
fn quorum_two() {
    let st = in_memory_store();
    st.install_hook_plugin(&Swarm::default()).unwrap();
    put_node(&st, &w1, "q2-short", &["task", STATUS_TODO], json!({})).unwrap();
    st.edge_put_kind(&r1, "agent:r1", &Handle::Node("q2-short".into()), EDGE_APPROVES).unwrap();
    put_node(&st, &w1, "q2-short", &["task", STATUS_DONE], json!({})).unwrap();

    put_node(&st, &w1, "q2-loop-ok", &["task", STATUS_TODO], json!({})).unwrap();
    for r in ["agent:r1", "agent:r2"] {
        st.edge_put_kind(&rev, r, &Handle::Node("q2-loop-ok".into()), EDGE_APPROVES).unwrap();
    }
    put_node(&st, &w1, "q2-loop-ok", &["task", STATUS_DONE], json!({})).unwrap();

    put_node(&st, &w1, "q2-exp-ok", &["task", STATUS_TODO], json!({"required_approvals": 1})).unwrap();
    st.edge_put_kind(&r1, "agent:r1", &Handle::Node("q2-exp-ok".into()), EDGE_APPROVES).unwrap();
    put_node(&st, &w1, "q2-exp-ok", &["task", STATUS_DONE], json!({"required_approvals": 1})).unwrap();
}
"#,
    );
    let (ok, out) = run_doctor(false);
    assert!(!ok, "default_q = 2 with 1 approval must fail under STRICT_ARCH=0:\n{out}");
    assert!(out.contains("q2-short"), "out={out}");
    assert!(!out.contains("q2-loop-ok"), "loop approval falsely flagged:\n{out}");
    assert!(!out.contains("q2-exp-ok"), "explicit required_approvals: 1 falsely flagged:\n{out}");
}

fn stage_minimal_doctor_ws(
    tmp_root: &std::path::Path,
    doctor_sh: &std::path::Path,
    extra_plugins: &[&str],
) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let src_vdir = doctor_sh.parent().unwrap();
    let vdir = tmp_root.join("tools/verify");
    let bin = tmp_root.join("bin");
    let ws = tmp_root.join("ws");
    std::fs::create_dir_all(&vdir).unwrap();
    for helper in ["doctor.sh", "_js_minify.py", "_path_guards.py"] {
        std::fs::copy(src_vdir.join(helper), vdir.join(helper)).unwrap();
    }
    for stub in ["README.md", "compile.sh", "test.sh", "mutants.sh"] {
        write_doctor_fixture_file(&vdir, stub, "# stub\n");
    }
    write_doctor_fixture_exec(&bin, "cargo", "#!/usr/bin/env bash\nexit 0\n");
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    write_doctor_fixture_file(
        &ws,
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"core\", \"imp\", \"state/*\", \"packages/*\"]\n\n\
         [workspace.lints.rust]\nunsafe_op_in_unsafe_fn = \"deny\"\n\n\
         [workspace.lints.clippy]\ntodo = \"deny\"\n\n\
         [workspace.dependencies]\nimpromptu_core = { path = \"core\" }\nserde = \"1.0\"\n",
    );
    write_doctor_fixture_file(
        &ws,
        "core/Cargo.toml",
        "[package]\nname = \"impromptu_core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [lints]\nworkspace = true\n",
    );
    write_doctor_fixture_file(&ws, "core/src/lib.rs", "pub fn ok() {}\n");
    write_doctor_fixture_file(
        &ws,
        "core/src/plugin/protocol.rs",
        "pub struct ToolDecl;\npub struct EmitMsg;\n",
    );
    write_doctor_fixture_file(
        &ws,
        "core/README.md",
        "# core\nSee packages/README.md, imp/README.md, src/lib.rs\n",
    );
    write_doctor_fixture_file(
        &ws,
        "imp/Cargo.toml",
        "[package]\nname = \"impromptu\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [lints]\nworkspace = true\n",
    );
    write_doctor_fixture_file(&ws, "imp/src/lib.rs", "pub fn run() {}\n");
    write_doctor_fixture_file(
        &ws,
        "imp/README.md",
        "# imp\ncore/README.md packages/README.md imp/src/lib.rs imp/src/lifecycle.rs imp/src/bin/imp.rs\n",
    );
    write_doctor_fixture_file(
        &ws,
        "state/store/Cargo.toml",
        "[package]\nname = \"impromptu_store\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [features]\ndefault = []\n\n[lints]\nworkspace = true\n\n\
         [dependencies]\nserde = { workspace = true }\n",
    );
    write_doctor_fixture_file(&ws, "state/store/src/lib.rs", "pub fn store_ok() {}\n");
    write_doctor_fixture_file(
        &ws,
        "state/store/tests/smoke_test.rs",
        "#[test]\nfn store_smoke_ok() {}\n",
    );
    write_doctor_fixture_file(&ws, "state/store/README.md", "# store\n");

    let mut all_plugins: Vec<&str> = Vec::new();
    for &p in extra_plugins {
        all_plugins.push(p);
        write_doctor_fixture_file(
            &ws,
            &format!("packages/{p}/Cargo.toml"),
            &format!(
                "[package]\nname = \"impromptu_{p}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                 [lints]\nworkspace = true\n"
            ),
        );
        write_doctor_fixture_file(
            &ws,
            &format!("packages/{p}/src/lib.rs"),
            &format!("pub fn {p}_lib() {{}}\n"),
        );
        write_doctor_fixture_file(
            &ws,
            &format!("packages/{p}/tests/{p}_test.rs"),
            &format!("#[test]\nfn {p}_smoke_ok() {{}}\n"),
        );
        write_doctor_fixture_file(&ws, &format!("packages/{p}/README.md"), &format!("# {p}\n"));
    }
    all_plugins.sort_unstable();
    let catalog: String = all_plugins
        .iter()
        .map(|p| format!("-   **`{p}`** (`packages/{p}/`): Fixture {p} plugin.\n"))
        .collect();
    let arch_rows: String = all_plugins
        .iter()
        .map(|p| format!("-   `packages/{p}/` (`impromptu_{p}`): Fixture {p}.\n"))
        .collect();
    write_doctor_fixture_file(
        &ws,
        "packages/README.md",
        &format!(
            "# plugins\n\nContext Event Func Source emit Plugin core::child\n\
             Shell Fs Turn Cron NetEvents CompactionRuntime LoopBreaker \
             Skills Console Telemetry Tracing Tape\n\n\
             ## 4. Current Plugin Catalog\n\n{catalog}"
        ),
    );
    write_doctor_fixture_file(
        &ws,
        "ARCHITECTURE.md",
        &format!(
            "# Architecture\n\n### Crate Inventory & Direct Workspace Dependencies\n\n\
             -   `core/` (`impromptu_core`): Kernel.\n\
             -   `imp/` (`impromptu`): CLI.\n\
             -   `state/store/` (`impromptu_store`): Fixture store.\n{arch_rows}"
        ),
    );
    write_doctor_fixture_file(&ws, "README.md", "# Fixture\nSee `specs/README.md`.\n");
    write_doctor_fixture_file(
        &ws,
        "AGENTS.md",
        "# AGENTS\nContext Event Func Source emit Plugin Node Edge StoreEvent\n\
         `core/` `imp/` `state/store/` `tools/verify/`\n\
         IMPROMPTU_OWNER_APPROVED_CORE impromptu_core impromptu_store *Plugin\n\
         packages/flywheel/skills/flywheel/SKILL.md tools/verify/doctor.sh tools/verify/pre_push_audit.sh\n",
    );
    write_doctor_fixture_file(
        &ws,
        "packages/flywheel/skills/flywheel/SKILL.md",
        "---\nname: flywheel\ndescription: Fixture skill.\n---\n\
         Context Event Func Source emit Plugin Node Edge StoreEvent\n\
         `core/` `imp/` `state/store/` `tools/verify/`\n",
    );
    write_doctor_fixture_file(
        &ws,
        "packages/flywheel/skills/flywheel/references/ui-architecture.md",
        "# UI Architecture\n",
    );
    write_doctor_fixture_file(
        &ws,
        "packages/flywheel/skills/flywheel/references/ui-feature-map.md",
        "# Feature Map\nclients/web/theme/ clients/web/core/ clients/web/components/ clients/web/static/ clients/web/skills/\n",
    );
    write_doctor_fixture_file(
        &ws,
        "specs/sample.md",
        "---\ntitle: Sample\nstatus: draft\nsummary: Minimal fixture spec.\nupdated: 2026-12-24\n---\n\n# Sample\n",
    );
    write_doctor_fixture_file(
        &ws,
        "specs/README.md",
        "# Specs\n\n## Index\n\n### `draft`\n\n| Spec | Summary | Updated |\n|---|---|---|\n\
         | [`sample.md`](sample.md) | Minimal fixture spec. | 2026-12-24 |\n\n\
         ### `review`\n\n*None.*\n\n### `active`\n\n*None.*\n\n### `landed`\n\n*None.*\n",
    );
    write_doctor_fixture_file(
        &ws,
        "clients/web/tests/common.rs",
        "// IMP_REQUIRE_CDP require_chrome_or_skip Some(77)\n",
    );
    write_doctor_fixture_file(&ws, "tools/verify/README.md", "# Verifiers\n");
    (vdir.join("doctor.sh"), ws, path_env)
}

#[test]
fn doctor_unbounded_image_decode_guard_rejects_unsafe_decoders() {
    let Some(py_bin) = resolve_doctor_python_bin("#15a") else {
        return;
    };
    let doctor_sh = find_doctor_sh_for_probe_guard()
        .expect("could not locate tools/verify/doctor.sh for #15a self-test");
    let tmp = tempfile::tempdir().unwrap();
    let (staged_doctor, ws, path_env) = stage_minimal_doctor_ws(tmp.path(), &doctor_sh, &["demo"]);

    // Clean baseline: format-narrowed JPEG arm, if-guard, JpegDecoder, bounded image_webp,
    // PngDecoder::with_limits, unrelated no_limits, comments/literals, cfg(test), tests, symlinks.
    write_doctor_fixture_file(
        &ws,
        "packages/demo/src/clean_img.rs",
        r#"
use image::codecs::gif::GifDecoder;
use image::codecs::jpeg::JpegDecoder;
use image::codecs::png::PngDecoder;
use image::codecs::webp::WebPDecoder;
use image::metadata::Orientation;
use image::{ImageDecoder, ImageFormat, ImageReader, Limits};

pub fn safe_open(format: ImageFormat, cursor: C, lim: Limits, pre: Orientation) -> Orientation {
    let mut decoder: Box<dyn ImageDecoder> = match format {
        ImageFormat::Png => Box::new(PngDecoder::with_limits(cursor, lim).unwrap()),
        ImageFormat::Jpeg => Box::new(JpegDecoder::new(cursor).unwrap()),
        ImageFormat::Gif => Box::new(GifDecoder::new(cursor).unwrap()),
        ImageFormat::WebP => Box::new(WebPDecoder::new(cursor).unwrap()),
        _ => return Orientation::NoTransforms,
    };
    let o1 = match format {
        ImageFormat::Jpeg => decoder.orientation().unwrap_or(Orientation::NoTransforms),
        ImageFormat::WebP => pre,
        _ => Orientation::NoTransforms,
    };
    if format == ImageFormat::Jpeg {
        let _ = decoder.exif_metadata();
    }
    if matches!(format, ImageFormat::Jpeg) && true {
        let _ = decoder.icc_profile();
    }
    let mut jpg = JpegDecoder::new(cursor).unwrap();
    let _ = jpg.orientation();
    let mut r_jpg = ImageReader::with_format(cursor, ImageFormat::Jpeg).into_decoder().unwrap();
    let _ = r_jpg.orientation();
    // PngDecoder::new(cursor); Limits::no_limits(); WebPDecoder::new(cursor).unwrap().orientation();
    let _lit = "WebPDecoder::new(c).unwrap().exif_metadata()";
    o1
}

#[cfg(test)]
mod tests {
    fn t(c: C) {
        let _ = PngDecoder::new(c);
        let _ = Limits::no_limits();
        let mut d = WebPDecoder::new(c).unwrap();
        let _ = d.orientation();
    }
}
"#,
    );
    write_doctor_fixture_file(
        &ws,
        "packages/demo/src/clean_raw_webp.rs",
        r#"
use image_webp::WebPDecoder;
pub fn bounded(c: C) {
    let mut dec = WebPDecoder::new(c).unwrap();
    dec.set_memory_limit(8 * 1024 * 1024);
    let _ = dec.exif_metadata();
    let _ = dec.icc_profile();
    let _ = dec.xmp_metadata();
}
"#,
    );
    write_doctor_fixture_file(
        &ws,
        "packages/demo/src/clean_unrelated.rs",
        "pub fn q(b: Quota) { let _ = b.no_limits(); }\n",
    );
    write_doctor_fixture_file(
        &ws,
        "packages/demo/tests/img_test.rs",
        "#[test]\nfn img_ok() { let _ = PngDecoder::new(c); }\n",
    );
    write_doctor_fixture_file(
        &ws,
        "acme/plugins/media/src/media_test.rs",
        "fn t(c: C) { let _ = PngDecoder::new(c); }\n",
    );
    #[cfg(unix)]
    {
        let ext = tmp.path().join("ext");
        write_doctor_fixture_file(&ext, "bad.rs", "pub fn f(c: C) { let _ = PngDecoder::new(c); }\n");
        std::os::unix::fs::symlink(ext.join("bad.rs"), ws.join("acme/plugins/media/src/sym.rs"))
            .unwrap();
    }

    let (ok, out) = run_doctor_cmd(&staged_doctor, &ws, &py_bin, &path_env, false, true);
    assert!(ok, "clean #15a full-mode baseline must pass:\n{out}");

    let bad_rs: &[(&str, &str)] = &[
        (
            "packages/demo/src/b_png_new.rs",
            "use image::codecs::png::PngDecoder;\npub fn f(c: C) { let _ = PngDecoder::new(c); }\n",
        ),
        (
            "packages/demo/src/b_limits_no.rs",
            "use image::Limits;\npub fn f() { let _ = Limits::no_limits(); }\n",
        ),
        (
            "packages/demo/src/b_reader_no_limits.rs",
            "use image::ImageReader;\npub fn f(c: C) { let mut r = ImageReader::new(c); r.no_limits(); }\n",
        ),
        (
            "packages/demo/src/b_mem_max.rs",
            "use image_webp::WebPDecoder;\npub fn f(c: C) { let mut d = WebPDecoder::new(c).unwrap(); d.set_memory_limit(usize::MAX); let _ = d.exif_metadata(); }\n",
        ),
        (
            "packages/demo/src/b_mem_cond.rs",
            "use image_webp::WebPDecoder;\npub fn f(c: C, flag: bool) { let mut d = WebPDecoder::new(c).unwrap(); if flag { d.set_memory_limit(1024); } let _ = d.xmp_metadata(); }\n",
        ),
        (
            "packages/demo/src/b_direct_webp.rs",
            "use image::codecs::webp::WebPDecoder;\npub fn f(c: C) { let mut d = WebPDecoder::new(c).unwrap(); let _ = d.icc_profile(); }\n",
        ),
        (
            "packages/demo/src/b_chained_webp.rs",
            "use image::codecs::webp::WebPDecoder;\npub fn f(c: C) { let _ = WebPDecoder::new(c).unwrap().orientation(); }\n",
        ),
        (
            "packages/demo/src/b_ufcs_webp.rs",
            "use image::codecs::webp::WebPDecoder;\npub fn f(d: &mut WebPDecoder<C>) { let _ = WebPDecoder::exif_metadata(d); }\n",
        ),
        (
            "packages/demo/src/b_param_webp.rs",
            "use image::codecs::webp::WebPDecoder;\npub fn f(d: &mut WebPDecoder<C>) { let _ = d.orientation(); }\n",
        ),
        (
            "packages/demo/src/b_match_or_webp.rs",
            "use image::codecs::{jpeg::JpegDecoder, webp::WebPDecoder};\nuse image::{ImageDecoder, ImageFormat};\n\
             pub fn f(format: ImageFormat, c: C) {\n\
                 let mut decoder: Box<dyn ImageDecoder> = match format {\n\
                     ImageFormat::Jpeg => Box::new(JpegDecoder::new(c).unwrap()),\n\
                     ImageFormat::WebP => Box::new(WebPDecoder::new(c).unwrap()),\n\
                     _ => return,\n\
                 };\n\
                 let _ = match format {\n\
                     ImageFormat::Jpeg | ImageFormat::WebP => decoder.orientation(),\n\
                     _ => return,\n\
                 };\n\
             }\n",
        ),
        (
            "packages/demo/src/b_match_wildcard.rs",
            "use image::codecs::{jpeg::JpegDecoder, webp::WebPDecoder};\nuse image::{ImageDecoder, ImageFormat};\n\
             pub fn f(format: ImageFormat, c: C) {\n\
                 let mut decoder: Box<dyn ImageDecoder> = match format {\n\
                     ImageFormat::Jpeg => Box::new(JpegDecoder::new(c).unwrap()),\n\
                     ImageFormat::WebP => Box::new(WebPDecoder::new(c).unwrap()),\n\
                     _ => return,\n\
                 };\n\
                 let _ = match format {\n\
                     ImageFormat::Jpeg => return,\n\
                     _ => decoder.orientation(),\n\
                 };\n\
             }\n",
        ),
        (
            "packages/demo/src/b_wrong_scrut.rs",
            "use image::codecs::{jpeg::JpegDecoder, webp::WebPDecoder};\nuse image::{ImageDecoder, ImageFormat};\n\
             pub fn f(format: ImageFormat, other: ImageFormat, c: C) {\n\
                 let mut decoder: Box<dyn ImageDecoder> = match format {\n\
                     ImageFormat::Jpeg => Box::new(JpegDecoder::new(c).unwrap()),\n\
                     ImageFormat::WebP => Box::new(WebPDecoder::new(c).unwrap()),\n\
                     _ => return,\n\
                 };\n\
                 let _ = match other {\n\
                     ImageFormat::Jpeg => decoder.orientation(),\n\
                     _ => return,\n\
                 };\n\
             }\n",
        ),
        (
            "packages/demo/src/b_mutated_scrut.rs",
            "use image::codecs::{jpeg::JpegDecoder, webp::WebPDecoder};\nuse image::{ImageDecoder, ImageFormat};\n\
             pub fn f(mut format: ImageFormat, c: C) {\n\
                 let mut decoder: Box<dyn ImageDecoder> = match format {\n\
                     ImageFormat::Jpeg => Box::new(JpegDecoder::new(c).unwrap()),\n\
                     ImageFormat::WebP => Box::new(WebPDecoder::new(c).unwrap()),\n\
                     _ => return,\n\
                 };\n\
                 format = ImageFormat::Jpeg;\n\
                 if format == ImageFormat::Jpeg { let _ = decoder.orientation(); }\n\
             }\n",
        ),
        (
            "packages/demo/src/b_into_decoder.rs",
            "use image::ImageReader;\npub fn f(c: C) { let mut d = ImageReader::new(c).with_guessed_format().unwrap().into_decoder().unwrap(); let _ = d.orientation(); }\n",
        ),
        (
            "acme/plugins/media/src/b_stack_webp.rs",
            "use image::codecs::webp::WebPDecoder;\npub fn f(c: C) { let mut d = WebPDecoder::new(c).unwrap(); let _ = d.xmp_metadata(); }\n",
        ),
    ];
    for (rel, body) in bad_rs {
        write_doctor_fixture_file(&ws, rel, body);
    }

    let (ok, out) = run_doctor_cmd(&staged_doctor, &ws, &py_bin, &path_env, true, true);
    assert!(ok, "--ui-only must skip Rust #15a:\n{out}");

    for strict in [true, false] {
        let (ok, out) = run_doctor_cmd(&staged_doctor, &ws, &py_bin, &path_env, false, strict);
        assert!(
            !ok && out.contains("[unbounded-image-decode]"),
            "#15a must fail (strict={strict}):\n{out}"
        );
        for (rel, _) in bad_rs {
            assert!(
                out.contains(rel),
                "expected [unbounded-image-decode] for {rel} (strict={strict}):\n{out}"
            );
        }
        for excluded in [
            "clean_img.rs",
            "clean_raw_webp.rs",
            "clean_unrelated.rs",
            "img_test.rs",
            "media_test.rs",
            "sym.rs",
        ] {
            assert!(
                !out.contains(excluded),
                "unexpected finding for clean/excluded {excluded} (strict={strict}):\n{out}"
            );
        }
    }
}

#[test]
fn doctor_view_safety_parity_guard_rejects_bypasses_and_drift() {
    let Some(py_bin) = resolve_doctor_python_bin("#15b") else {
        return;
    };
    let doctor_sh = find_doctor_sh_for_probe_guard()
        .expect("could not locate tools/verify/doctor.sh for #15b self-test");
    let tmp = tempfile::tempdir().unwrap();
    let (staged_doctor, ws, path_env) =
        stage_minimal_doctor_ws(tmp.path(), &doctor_sh, &["demo", "views"]);

    let py_validator = r#"
PROTO_SEGMENTS = frozenset({"__proto__", "prototype", "constructor"})
DENIED_CAP_PREFIXES = ("shell", "agent.spawn", "bash")
UI_BARE_CAPS = frozenset({"ui.read", "state.read", "shell"})
FORBIDDEN_SANDBOX_CAPS = frozenset({"agent.spawn", "shell", "plugin.action"})
DISALLOWED_CMD_CAPS = frozenset({"ui.layout", "shell"})
SHELL_RESERVED_PAGES = frozenset({"settings", "default"})
PROTECTED_DOMAIN_KINDS = frozenset({"task", "view_class"})
DISALLOWED_PROP_KEYS = frozenset({"innerhtml", "srcdoc"})
"#;
    let clean_validate_rs = r#"
const PROTO_SEGMENTS: &[&str] = &["__proto__", "prototype", "constructor"];
const DENIED_CAP_PREFIXES: &[&str] = &["shell", "agent.spawn", "bash"];
const UI_BARE_CAPS: &[&str] = &["ui.read", "state.read", "shell"];
const FORBIDDEN_SANDBOX_CAPS: &[&str] = &["agent.spawn", "shell", "plugin.action"];
const DISALLOWED_CMD_CAPS: &[&str] = &["ui.layout", "shell"];
const SHELL_RESERVED_PAGES: &[&str] = &["settings", "default"];
pub(crate) const PROTECTED_DOMAIN_KINDS: &[&str] = &["task", "view_class"];
const DISALLOWED_PROP_KEYS: &[&str] = &["innerhtml", "srcdoc"];

pub fn is_proto_segment(s: &str) -> bool { PROTO_SEGMENTS.contains(&s) }
fn is_wildcard(c: &str) -> bool { c.ends_with(":*") }
fn matches_denied(s: &str) -> bool { DENIED_CAP_PREFIXES.contains(&s) }

fn is_valid_cap_scope(scope: &str) -> bool {
    !scope.is_empty()
        && !scope.contains("..")
        && !scope.split(['.', '/', ':']).any(is_proto_segment)
        && scope.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'/' | b'-'))
}
pub fn is_valid_ui_capability(cap: &str) -> bool { is_valid_cap_scope(cap) }
pub fn is_taint_safe_ui_capability(cap: &str) -> bool {
    cap == "ui.read" || (cap.starts_with("state.read:") && !is_wildcard(cap) && is_valid_ui_capability(cap))
}
pub fn is_read_only_view_capability(cap: &str) -> bool {
    !is_wildcard(cap) && is_taint_safe_ui_capability(cap)
}
fn is_denied_surface_capability(cap: &str) -> bool {
    matches_denied(cap)
        || cap == "plugin.action"
        || is_wildcard(cap)
        || cap.strip_prefix("tools.call:").is_some_and(matches_denied)
}
pub fn validate_capability_manifest(
    _m: &M, _p: &str, _tainted: bool, sandboxed: bool, _c: &mut C,
) -> bool { sandboxed }
pub fn freeze_read_only_snapshot(obj: &mut Map) {
    if let Some(cmds) = obj.get_mut("commands").and_then(Value::as_array_mut) {
        cmds.retain(|v| v.get("door").and_then(Value::as_str) == Some("read"));
    }
    if let Some(nodes) = obj.get_mut("nodes").and_then(Value::as_array_mut) {
        let _ = nodes.len();
    }
}
#[cfg(test)]
mod tests {
    fn t(m: &M, c: &mut C, obj: &Value) {
        let _ = validate_capability_manifest(m, "$", false, false, c);
        let _ = obj.get("commands").and_then(Value::as_object);
        let _ = obj.get("door").and_then(Value::as_str).unwrap_or("read");
    }
}
"#;
    let clean_spec_rs = r#"
pub fn validate_ui_document(
    doc: &Value, p: &str, _mode: Mode, tainted: bool, sandboxed: bool, col: &mut C,
) {
    let _ = validate_capability_manifest(doc, p, tainted, sandboxed, col);
    if let Some(cmds_val) = doc.get("commands") {
        let _ = cmds_val.as_array();
    }
    // validate_capability_manifest(doc, p, tainted, false, col);
    let _s = "obj.get(\"commands\").and_then(Value::as_object)";
}
"#;
    let clean_lifecycle_rs = r#"
fn validate_class_payload() {}
fn compute_widened_capabilities(prev_paradigm: Option<P>, next: P) -> Vec<&'static str> {
    let mut out = Vec::new();
    if next == P::Frame && prev_paradigm != Some(P::Frame) {
        out.push("paradigm:imp.frame@1");
    }
    out.push("door:two_way");
    out.push("door:one_way");
    out
}
fn check_promotion(prev: Option<P>, next: P) {
    validate_class_payload();
    let _ = compute_widened_capabilities(prev, next);
}
pub fn class_save(prev: Option<P>, next: P) -> ViewClassBody {
    check_promotion(prev, next);
    ViewClassBody { lkg_version: 1 }
}
pub fn class_fork(prev: Option<P>, next: P) -> ViewClassBody {
    class_save(prev, next)
}
pub fn class_revert(cls: &mut ViewClassBody, next: P) {
    check_promotion(Some(P::View), next);
    cls.lkg_version = 2;
}
pub fn class_restore(cls: &mut ViewClassBody) {
    cls.lifecycle = Active;
}
"#;
    write_doctor_fixture_file(&ws, "clients/web/skills/construct-view/scripts/validate_view.py", py_validator);
    write_doctor_fixture_file(&ws, "packages/views/src/validate.rs", clean_validate_rs);
    write_doctor_fixture_file(&ws, "packages/views/src/validate/spec.rs", clean_spec_rs);
    write_doctor_fixture_file(&ws, "packages/views/src/lifecycle.rs", clean_lifecycle_rs);
    write_doctor_fixture_file(
        &ws,
        "clients/web/src/surface_verify.rs",
        "pub fn is_denied_surface_capability(c: &str) -> bool {\n\
             const DENIED_PREFIXES: &[&str] = &[\"shell\", \"agent.spawn\", \"bash\"];\n\
             DENIED_PREFIXES.contains(&c)\n\
         }\n",
    );
    // Overloaded 4-arg validate_capability_manifest & 2-arg validate_ui_document + empty-seg scope.
    write_doctor_fixture_file(
        &ws,
        "packages/demo/src/clean_overloads.rs",
        r#"
fn validate_capability_manifest(_a: u8, _b: u8, _c: u8, _flag: bool) {}
fn validate_ui_document(_d: u8, _flag: bool) {}
pub fn is_valid_capability_scope(scope: &str) -> bool {
    !scope.is_empty()
        && scope.split([':', '.']).all(|s| !s.is_empty() && !is_proto_segment(s))
        && scope.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':'))
}
pub fn call_ok() {
    validate_capability_manifest(1, 2, 3, false);
    validate_ui_document(1, false);
}
"#,
    );

    let (ok, out) = run_doctor_cmd(&staged_doctor, &ws, &py_bin, &path_env, false, true);
    assert!(ok, "clean #15b full-mode baseline must pass:\n{out}");

    // Seed all #15b defect classes simultaneously and assert each is reported.
    write_doctor_fixture_file(
        &ws,
        "packages/views/src/validate.rs",
        r#"
const PROTO_SEGMENTS: &[&str] = &["__proto__", "prototype", "constructor"];
const DENIED_CAP_PREFIXES: &[&str] = &["shell", "agent.spawn"];
const UI_BARE_CAPS: &[&str] = &["ui.read", "state.read", "shell"];
const FORBIDDEN_SANDBOX_CAPS: &[&str] = &["agent.spawn", "shell", "plugin.action"];
const SHELL_RESERVED_PAGES: &[&str] = &["settings", "default"];
pub(crate) const PROTECTED_DOMAIN_KINDS: &[&str] = &["task", "view_class"];
const DISALLOWED_PROP_KEYS: &[&str] = &["innerhtml", "srcdoc"];

pub fn is_proto_segment(s: &str) -> bool { PROTO_SEGMENTS.contains(&s) }
fn is_valid_cap_scope(scope: &str) -> bool {
    !scope.is_empty()
        && !is_proto_segment(scope)
        && scope.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'/'))
}
pub fn is_valid_ui_capability(cap: &str) -> bool { is_valid_cap_scope(cap) }
pub fn is_taint_safe_ui_capability(cap: &str) -> bool {
    cap == "ui.read" || (cap.starts_with("state.read:") && is_valid_ui_capability(cap))
}
pub fn is_read_only_view_capability(cap: &str) -> bool {
    is_taint_safe_ui_capability(cap) || cap.starts_with("store.read:")
}
fn is_denied_surface_capability(cap: &str) -> bool {
    DENIED_CAP_PREFIXES.contains(&cap)
}
pub fn validate_capability_manifest(
    _m: &M, _p: &str, _tainted: bool, sandboxed: bool, _c: &mut C,
) -> bool { sandboxed }
pub fn freeze_read_only_snapshot(obj: &mut Map) {
    if let Some(cmds) = obj.get_mut("commands").and_then(Value::as_object_mut) {
        cmds.retain(|_, v| v.get("door").and_then(Value::as_str).unwrap_or("read") == "read");
    }
}
"#,
    );
    write_doctor_fixture_file(
        &ws,
        "packages/views/src/validate/spec.rs",
        r#"
pub fn validate_ui_document(doc: &Value, p: &str, _mode: Mode, tainted: bool, col: &mut C) {
    let _ = validate_capability_manifest(doc, p, tainted, false, col,);
    if let Some(cmds_val) = doc.get("commands") {
        let _ = cmds_val.as_object();
    }
    let _ = doc.get("nodes").and_then(Value::as_object);
}
"#,
    );
    write_doctor_fixture_file(
        &ws,
        "packages/views/src/lifecycle.rs",
        r#"
fn validate_class_payload() {}
fn compute_widened_capabilities(prev_paradigm: Option<P>, next: P) -> Vec<&'static str> {
    let mut out = Vec::new();
    if next == P::Frame && prev_paradigm.is_some() {
        out.push("paradigm:imp.frame@1");
    }
    out.push("door:one_way");
    out
}
pub fn class_revert(cls: &mut ViewClassBody) {
    cls.lkg_version = 2;
}
pub fn class_restore(cls: &mut ViewClassBody) {
    cls.lifecycle = Active;
}
"#,
    );
    write_doctor_fixture_file(
        &ws,
        "clients/web/src/surface_verify.rs",
        "pub fn is_denied_surface_capability(c: &str) -> bool {\n\
             const DENIED_PREFIXES: &[&str] = &[\"shell\"];\n\
             DENIED_PREFIXES.contains(&c)\n\
         }\n",
    );
    write_doctor_fixture_file(
        &ws,
        "packages/demo/src/b_partial_scope.rs",
        "pub fn is_valid_item_scope(s: &str) -> bool {\n\
             !s.is_empty() && !s.split('.').any(is_proto_segment)\n\
                 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'/'))\n\
         }\n",
    );
    write_doctor_fixture_file(
        &ws,
        "acme/plugins/ext/src/b_stack_sandbox.rs",
        "fn check_ext(x: u8, sandboxed: bool) -> bool { sandboxed && x > 0 }\n\
         pub fn run() -> bool { check_ext(1, false) }\n",
    );

    let (ok, out) = run_doctor_cmd(&staged_doctor, &ws, &py_bin, &path_env, true, true);
    assert!(ok, "--ui-only must skip Rust #15b:\n{out}");

    for strict in [true, false] {
        let (ok, out) = run_doctor_cmd(&staged_doctor, &ws, &py_bin, &path_env, false, strict);
        assert!(
            !ok && out.contains("[view-safety-parity]"),
            "#15b must fail (strict={strict}):\n{out}"
        );
        for needle in [
            "DENIED_CAP_PREFIXES",
            "DISALLOWED_CMD_CAPS",
            "clients/web/src/surface_verify.rs",
            "is_valid_cap_scope",
            "is_taint_safe_ui_capability",
            "is_read_only_view_capability",
            "is_denied_surface_capability",
            "packages/views/src/validate/spec.rs",
            "validate_capability_manifest",
            "commands",
            "nodes",
            "unwrap_or(\"read\")",
            "door:two_way",
            "prev_paradigm.is_some()",
            "class_revert",
            "b_partial_scope.rs",
            "b_stack_sandbox.rs",
        ] {
            assert!(
                out.contains(needle),
                "expected [view-safety-parity] to report {needle:?} (strict={strict}):\n{out}"
            );
        }
        assert!(!out.contains("clean_overloads.rs"), "unexpected overload hit:\n{out}");
        assert!(!out.contains("class_restore"), "unexpected class_restore hit:\n{out}");
    }
}

#[test]
fn doctor_plugin_host_head_seq_race_guard_rejects_racy_assertions() {
    let Some(py_bin) = resolve_doctor_python_bin("#11t") else {
        return;
    };
    let doctor_sh = find_doctor_sh_for_probe_guard()
        .expect("could not locate tools/verify/doctor.sh for #11t self-test");
    let tmp = tempfile::tempdir().unwrap();
    let (staged_doctor, ws, path_env) = stage_minimal_doctor_ws(tmp.path(), &doctor_sh, &["demo"]);

    // 1. Clean baseline: safe patterns, comments/literals, non-PluginHost spawn_loop,
    //    hot_reload=false unseeded config write, settle/shutdown boundaries,
    //    <stack>/eval/tasks, and symlinks.
    write_doctor_fixture_file(
        &ws,
        "clients/web/src/clean_head_seq_test.rs",
        r#"
fn make_plugin_record(name: &str, path: &str, enabled: bool) -> PluginRecord {
    PluginRecord { name: name.into(), path: path.into(), enabled }
}

async fn start_inspector_ui() -> (TempDir, Store, Ui) {
    Ui::start_seeded("inspector.db", |_, _| {}, |cfg| cfg).await
}

#[tokio::test]
async fn same_tick_sync_and_resampled_after_await() {
    let srv = crate::start_server(cfg).await.unwrap();
    let seq_before = store.head_seq().unwrap();
    store.table_put(&caller, &make_plugin_record("tasks", "/p", false), None, true).unwrap();
    assert_eq!(store.head_seq().unwrap(), seq_before);
    assert_eq!(raw_http(addr, "GET", "/api/tasks", &[], None).await.status, 404);

    // Re-sampled after .await, no intervening .await before assertion (current_thread).
    let seq_after_http = store.head_seq().unwrap();
    store.table_put(&caller, &make_plugin_record("tasks", "/p", true), None, true).unwrap();
    assert_eq!(store.head_seq().unwrap(), seq_after_http);
    assert!(store.head_seq().unwrap() >= seq_before);
    assert!(store.head_seq().unwrap() > 0);
    let alias = seq_before;
    assert_eq!(alias, seq_before);

    // Filtered events_since and non-empty/lower-bound checks are safe.
    let evs = store.events_since(seq_before, None).unwrap();
    assert!(evs.iter().all(|e| e.kind == PLUGIN_STATUS_EVENT_KIND));
    assert_eq!(evs.iter().filter(|e| e.kind != PLUGIN_STATUS_EVENT_KIND).count(), 0);
    assert!(evs.iter().filter(|e| e.kind != "plugin.status").collect::<Vec<_>>().is_empty());
    assert_eq!(evs.iter().filter(|e| e.kind.starts_with("table.")).count(), 0);
    assert!(evs.iter().all(|e| !e.kind.starts_with("table.")));
    assert!(evs.len() >= 0);
    let mut kept = store.events_since(seq_before, None).unwrap();
    kept.retain(|e| e.kind != PLUGIN_STATUS_EVENT_KIND);
    assert!(kept.is_empty());
    let filtered: Vec<_> = store
        .events_since(seq_before, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "table.put")
        .collect();
    assert_eq!(filtered.len(), 0);

    // Unawaited async block does not suspend caller on current_thread.
    let seq_unawaited = store.head_seq().unwrap();
    let _fut = async move { raw_http(addr, "GET", "/api/tasks", &[], None).await };
    assert_eq!(store.head_seq().unwrap(), seq_unawaited);

    // Shutdown clears live host; sampling afterwards is safe.
    srv.shutdown().await;
    let seq_post_stop = store.head_seq().unwrap();
    store.table_put(&caller, &make_plugin_record("tasks", "/p", false), None, true).unwrap();
    tokio::time::sleep(dur).await;
    assert_eq!(store.head_seq().unwrap(), seq_post_stop);
}

#[tokio::test]
async fn non_plugins_table_and_no_live_host() {
    let srv = crate::start_server(cfg).await.unwrap();
    let head = store.head_seq().unwrap();
    store.table_put(&caller, &UiReadMarker { id: "m1".into() }, None, true).unwrap();
    store.commit(&[], &[CommitOp::TablePut {
        table: "misc_cache_notes".into(),
        pk: "k".into(),
        row: json!({}),
        silent: true,
    }]).unwrap();
    raw_http(addr, "GET", "/api/tasks", &[], None).await;
    assert_eq!(store.head_seq().unwrap(), head);
    srv.shutdown().await;

    // Without a live server/PluginHost, silent PluginRecord writes never race.
    let s0 = store.head_seq().unwrap();
    let rec = PluginRecord { name: "views".into(), path: "/v".into(), enabled: false };
    store.table_put(&caller, &rec, None, true).unwrap();
    tokio::task::yield_now().await;
    assert_eq!(store.head_seq().unwrap(), s0);
}

#[tokio::test]
async fn non_plugin_host_spawn_loop_and_hot_reload_false() {
    let train = PromoteTrain::new(store.clone());
    train.clone().spawn_loop(stop.clone());
    let s0 = store.head_seq().unwrap();
    store.table_put(&caller, &make_plugin_record("tasks", "/p", false), None, true).unwrap();
    tokio::task::yield_now().await;
    assert_eq!(store.head_seq().unwrap(), s0);

    let (tmp, store, ui) = start_inspector_ui().await;
    let head_before = store.head_seq().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let updated_cfg = "[plugins.unseeded_probe]\nenabled = true\npaths = []\n";
    std::fs::write(&cfg_path, updated_cfg).unwrap();
    std::fs::write(tmp.path().join("plugin.toml"), "name = \"unseeded_probe\"\n").unwrap();
    ui.req("GET", "/api/inspect", None, 200).await;
    let head_after = store.head_seq().unwrap();
    assert_eq!(head_after, head_before);
    ui.end().await;
}

#[tokio::test]
async fn settled_via_reconcile_status_loop_end_and_cancel() {
    let host = PluginHost::new(store.clone());
    host.clone().spawn_loop(stop.clone());
    store.table_put(&caller, &make_plugin_record("a", "/a", false), None, true).unwrap();
    host.reconcile_once().await;
    let s1 = store.head_seq().unwrap();
    tokio::time::sleep(dur).await;
    assert_eq!(store.head_seq().unwrap(), s1);

    set_plugin_enabled(&store, &caller, "a", Some(true)).unwrap();
    for _ in 0..20 {
        if host.statuses().get("a").is_some_and(|st| st.state == PluginRunState::Stopped) {
            break;
        }
        tokio::time::sleep(dur).await;
    }
    let s2 = store.head_seq().unwrap();
    tokio::time::sleep(dur).await;
    assert_eq!(store.head_seq().unwrap(), s2);

    store.table_put(&caller, &make_plugin_record("b", "/b", false), None, true).unwrap();
    stop.cancel();
    let s3 = store.head_seq().unwrap();
    tokio::time::sleep(dur).await;
    assert_eq!(store.head_seq().unwrap(), s3);

    let (_tmp, store2, ui) = start_inspector_ui().await;
    set_plugin_enabled(&store2, &caller, "a", Some(false)).unwrap();
    ui.end().await;
    let s4 = store2.head_seq().unwrap();
    tokio::time::sleep(dur).await;
    assert_eq!(store2.head_seq().unwrap(), s4);
}

#[tokio::test]
async fn comments_and_literals_ignored() {
    // let srv = crate::start_server(cfg).await.unwrap();
    // let s0 = store.head_seq().unwrap();
    // set_plugin_enabled(&store, &caller, "x", Some(false)).unwrap();
    // tick().await;
    // assert_eq!(store.head_seq().unwrap(), s0);
    let _snippet = "let srv = start_server(cfg).await; let s0 = store.head_seq().unwrap(); \
        set_plugin_enabled(&store, &caller, \"x\", Some(false)); tick().await; \
        assert_eq!(store.head_seq().unwrap(), s0);";
}
"#,
    );

    let bad_snippet = r#"
#[tokio::test]
async fn racy_external() {
    let srv = crate::start_server(cfg).await.unwrap();
    let s0 = store.head_seq().unwrap();
    set_plugin_enabled(&store, &caller, "x", Some(false)).unwrap();
    tick().await;
    assert_eq!(store.head_seq().unwrap(), s0);
    srv.shutdown().await;
}
"#;
    std::fs::create_dir_all(ws.join("acme/plugins")).unwrap();
    write_doctor_fixture_file(&ws, "acme/eval/tasks/t1/tests/ignored_test.rs", bad_snippet);
    #[cfg(unix)]
    {
        let ext = tmp.path().join("outside");
        write_doctor_fixture_file(&ext, "bad_test.rs", bad_snippet);
        std::fs::create_dir_all(ws.join("clients/web/tests")).unwrap();
        std::fs::create_dir_all(ws.join("acme/core/tests")).unwrap();
        std::os::unix::fs::symlink(ext.join("bad_test.rs"), ws.join("clients/web/tests/sym_test.rs"))
            .unwrap();
        std::os::unix::fs::symlink(
            ext.join("bad_test.rs"),
            ws.join("acme/core/tests/sym_test.rs"),
        )
        .unwrap();
    }

    for ui_only in [false, true] {
        let (ok, out) = run_doctor_cmd(&staged_doctor, &ws, &py_bin, &path_env, ui_only, true);
        assert!(ok, "clean #11t fixture must pass (ui_only={ui_only}):\n{out}");
        assert!(
            !out.contains("plugin-host-head-seq-race"),
            "clean #11t fixture must emit no #11t finding/warning (ui_only={ui_only}):\n{out}"
        );
    }

    // 2. Positive (racy) cases (zero legacy baseline): exact pre-fix api_tasks_test.rs shape
    //    (only the post-.await assertion fails, not the same-tick one), sibling fn with
    //    mutation before seq_before, aliases, indirect mutator helper + match arm,
    //    multi_thread without .await, CommitOp::Table*, plugin_bridge mutators,
    //    sync_meta().head_seq, seq + N, debug_assert_eq!, assert!(==),
    //    unfiltered events_since, hot_reload=true config/manifest write, pre-reconcile seq,
    //    inline #[cfg(test)], and downstream <stack> test file.
    write_doctor_fixture_file(
        &ws,
        "clients/web/src/api_tasks_test.rs",
        r#"
fn make_plugin_record(name: &str, path: &str, enabled: bool) -> PluginRecord {
    PluginRecord { name: name.into(), path: path.into(), enabled }
}

fn disable_via_helper(store: &Store, caller: &Caller) {
    let rec = make_plugin_record("tasks", "/p", false);
    store.table_put(caller, &rec, None, true).unwrap();
}

#[tokio::test]
async fn tasks_cache_invalidates_on_config_silent_plugins_and_manifest_edits() {
    let srv = crate::start_server(cfg).await.unwrap();
    let seq_before = store.head_seq().unwrap();
    store
        .table_put(&human_caller(), &make_plugin_record("tasks", &plug_dir_s, false), None, true)
        .unwrap();
    assert_eq!(store.head_seq().unwrap(), seq_before);
    assert_eq!(raw_http(addr, "GET", "/api/tasks", &[], None).await.status, 404);
    store
        .table_put(&human_caller(), &make_plugin_record("tasks", &plug_dir_s, true), None, true)
        .unwrap();
    assert_eq!(store.head_seq().unwrap(), seq_before);
    srv.shutdown().await;
}

#[tokio::test]
async fn sibling_unbaselined_fn() {
    let srv = crate::start_server(cfg).await.unwrap();
    let rec = make_plugin_record("tasks", "/p", false);
    store.table_put(&caller, &rec, None, true).unwrap();
    // Mutation occurred BEFORE seq_before, still unsettled across .await.
    let seq_before = store.head_seq().unwrap();
    raw_http(addr, "GET", "/api/tasks", &[], None).await;
    let seq_after = store.head_seq().unwrap();
    assert_eq!(seq_after, seq_before);
    srv.shutdown().await;
}

#[tokio::test]
async fn b_match_and_indirect_helper() {
    let srv = crate::start_server(cfg).await.unwrap();
    let s0 = store.head_seq().unwrap();
    match flag {
        true => {
            disable_via_helper(&store, &caller);
        }
        false => {}
    }
    raw_http(addr, "GET", "/api/tasks", &[], None).await;
    assert_eq!(store.head_seq().unwrap(), s0);
    srv.shutdown().await;
}
"#,
    );

    write_doctor_fixture_file(
        &ws,
        "clients/web/tests/b_races_test.rs",
        r#"
async fn boot_ui() -> (Store, Ui) {
    Ui::start_seeded("t.db", |_, _| {}, |cfg| cfg).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b_multi_thread_no_await() {
    let srv = crate::start_server(cfg).await.unwrap();
    let s0 = store.head_seq().unwrap();
    let rec = PluginRecord { name: "p".into(), path: "/p".into(), enabled: false };
    store.table_put(&caller, &rec, None, true).unwrap();
    assert_eq!(store.head_seq().unwrap(), s0);
    srv.shutdown().await;
}

#[tokio::test]
async fn b_commit_op_table_put_and_sync_meta() {
    let (store, ui) = boot_ui().await;
    let m0 = store.sync_meta().unwrap();
    store.commit(&[], &[CommitOp::TablePut {
        table: "plugins".into(),
        pk: "p".into(),
        row: json!({}),
        silent: true,
    }]).unwrap();
    ui.req("GET", "/api/tasks", None, 200).await;
    debug_assert_eq!(store.sync_meta().unwrap().head_seq, m0.head_seq);
    ui.end().await;
}

#[tokio::test]
async fn b_commit_op_schema_patch_and_offset() {
    let (store, ui) = boot_ui().await;
    let s0 = store.head_seq().unwrap();
    store.commit(&[], &[CommitOp::TablePatch {
        table: PluginRecord::SCHEMA.name.into(),
        pk: "p".into(),
        patch: json!({"enabled": false}),
    }]).unwrap();
    ui.req("GET", "/api/tasks", None, 200).await;
    assert!(store.head_seq().unwrap() == s0 + 1);
    ui.end().await;
}

#[tokio::test]
async fn b_commit_op_delete_and_events_since() {
    let (store, ui) = boot_ui().await;
    let s0 = store.head_seq().unwrap();
    store.commit(&[], &[CommitOp::TableDelete {
        table: "plugins".to_string(),
        pk: "p".into(),
    }]).unwrap();
    ui.req("GET", "/api/tasks", None, 200).await;
    let evs = store.events_since(s0, None).unwrap();
    assert!(evs.is_empty());
    assert_eq!(evs.len(), 0);
    ui.end().await;
}

#[tokio::test]
async fn b_bridge_mutators_and_pre_reconcile() {
    let host = PluginHost::new(store.clone());
    host.clone().spawn_loop(stop.clone());
    let s0 = store.head_seq().unwrap();
    upsert_plugin_spec(&store, &caller, &spec, false, "config").unwrap();
    host.reconcile_once().await;
    assert_eq!(store.head_seq().unwrap(), s0 + 1);

    let s1 = store.head_seq().unwrap();
    seed_plugins_into_store(&store, &caller, &specs).unwrap();
    tick().await;
    assert_eq!(store.head_seq().unwrap(), s1);

    host.reconcile_once().await;
    let s2 = store.head_seq().unwrap();
    remove_plugin(&store, &caller, "p").unwrap();
    tick().await;
    assert_eq!(store.head_seq().unwrap(), s2 + 1);

    host.reconcile_once().await;
    let s3 = store.head_seq().unwrap();
    prune_retired_builtin_plugins(&store, &caller, &[]).unwrap();
    tick().await;
    assert_eq!(store.head_seq().unwrap(), s3);
    stop.cancel();
}

#[tokio::test]
async fn b_hot_reload_config_write() {
    let mut cfg = ServerConfig::new(&db_path);
    cfg.hot_reload = true;
    let cfg_path = tmp.path().join("config.toml");
    cfg.config_path = Some(cfg_path.clone());
    let srv = crate::start_server(cfg).await.unwrap();
    let s0 = store.head_seq().unwrap();
    std::fs::write(&cfg_path, "[plugins.extra]\nenabled = false\npaths = []\n").unwrap();
    tick().await;
    assert_eq!(store.head_seq().unwrap(), s0);
    srv.shutdown().await;
}

#[tokio::test]
async fn b_hot_reload_manifest_write() {
    let mut cfg = ServerConfig::new(&db_path);
    cfg.hot_reload = true;
    let srv = crate::start_server(cfg).await.unwrap();
    let s0 = store.head_seq().unwrap();
    std::fs::write(tmp.path().join("plugin.toml"), "name = \"extra\"\n").unwrap();
    tick().await;
    assert_eq!(store.head_seq().unwrap(), s0);
    srv.shutdown().await;
}
"#,
    );

    write_doctor_fixture_file(
        &ws,
        "packages/demo/src/b_inline_cfg.rs",
        r#"
pub fn helper() {}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn b_inline_cfg_test_race() {
        let host = PluginHost::new(store.clone());
        host.spawn_loop(stop.clone());
        let s0 = store.head_seq().unwrap();
        set_plugin_enabled(&store, &caller, "demo", Some(false)).unwrap();
        tick().await;
        assert_eq!(store.head_seq().unwrap(), s0 + 1);
    }
}
"#,
    );

    write_doctor_fixture_file(
        &ws,
        "acme/core/tests/b_stack_race_test.rs",
        r#"
#[tokio::test]
async fn b_stack_race() {
    let srv = impromptu_ui::start_server(cfg).await.unwrap();
    let s0 = store.head_seq().unwrap();
    set_plugin_enabled(&store, &caller, "ext", Some(false)).unwrap();
    tick().await;
    assert_eq!(store.head_seq().unwrap(), s0);
    srv.shutdown().await;
}
"#,
    );

    let ui_needles = [
        "[plugin-host-head-seq-race]",
        "tasks_cache_invalidates_on_config_silent_plugins_and_manifest_edits",
        "sibling_unbaselined_fn",
        "b_match_and_indirect_helper",
        "b_multi_thread_no_await",
        "b_commit_op_table_put_and_sync_meta",
        "b_commit_op_schema_patch_and_offset",
        "b_commit_op_delete_and_events_since",
        "b_bridge_mutators_and_pre_reconcile",
        "b_hot_reload_config_write",
        "b_hot_reload_manifest_write",
    ];
    for strict in [true, false] {
        let (ok, out) = run_doctor_cmd(&staged_doctor, &ws, &py_bin, &path_env, true, strict);
        assert!(!ok, "racy #11t UI fixture must fail in --ui-only (strict={strict}):\n{out}");
        for needle in ui_needles {
            assert!(
                out.contains(needle),
                "expected --ui-only (strict={strict}) to report {needle:?}:\n{out}"
            );
        }
        assert_eq!(
            out.matches("tasks_cache_invalidates_on_config_silent_plugins_and_manifest_edits")
                .count(),
            1,
            "expected only the post-.await assertion reported (strict={strict}):\n{out}"
        );
        assert_eq!(
            out.matches("b_bridge_mutators_and_pre_reconcile").count(),
            4,
            "expected all 4 bridge-mutator assertions reported (strict={strict}):\n{out}"
        );
        assert_eq!(
            out.matches("b_commit_op_delete_and_events_since").count(),
            2,
            "expected both unfiltered events_since assertions reported (strict={strict}):\n{out}"
        );
        for absent in ["clean_head_seq_test.rs", "ignored_test.rs", "sym_test.rs"] {
            assert!(!out.contains(absent), "unexpected hit on {absent} (ui_only):\n{out}");
        }

        let (ok, out) = run_doctor_cmd(&staged_doctor, &ws, &py_bin, &path_env, false, strict);
        assert!(!ok, "racy #11t fixture must fail in full mode (strict={strict}):\n{out}");
        for needle in ui_needles {
            assert!(
                out.contains(needle),
                "expected full mode (strict={strict}) to report {needle:?}:\n{out}"
            );
        }
        for needle in ["b_inline_cfg_test_race", "b_stack_race_test.rs", "b_stack_race"] {
            assert!(
                out.contains(needle),
                "expected full mode (strict={strict}) to report {needle:?}:\n{out}"
            );
        }
        for absent in ["clean_head_seq_test.rs", "ignored_test.rs", "sym_test.rs"] {
            assert!(!out.contains(absent), "unexpected hit on {absent} (full):\n{out}");
        }
    }
}

fn seed_shift_left_binding(
    store: &Store,
    caller: &Caller,
    item: impromptu_flywheel::SourceItem,
    now_ms: i64,
) -> impromptu_flywheel::FlywheelBinding {
    use impromptu_flywheel::{commit_binding_cas, FlywheelBinding, FlywheelTriage, TriageMode};
    let b = FlywheelBinding::from_source_item(
        &item,
        FlywheelTriage::evaluate_initial(&TriageMode::Manual, &item, now_ms),
        Some("impromptu"),
        now_ms,
    );
    commit_binding_cas(store, caller, &b, None, None).unwrap();
    b
}

struct LegacyShiftLeftSpec<'a> {
    source_item_id: &'a str,
    fingerprint: &'a str,
    defect_class: &'a str,
    source_kind: &'a str,
    body: &'a str,
    rev_fp: &'a str,
    metadata: Value,
    now_ms: i64,
}

fn make_legacy_shift_left_item(spec: LegacyShiftLeftSpec<'_>) -> impromptu_flywheel::SourceItem {
    let LegacyShiftLeftSpec {
        source_item_id,
        fingerprint,
        defect_class,
        source_kind,
        body,
        rev_fp,
        metadata,
        now_ms,
    } = spec;
    impromptu_flywheel::SourceItem {
        source_name: SHIFT_LEFT_SOURCE_NAME.into(),
        source_item_id: source_item_id.into(),
        dedup_key: format!("shift-left:{fingerprint}"),
        item_kind: impromptu_flywheel::SourceItemKind::Custom("shift_left_ratchet".into()),
        author: SHIFT_LEFT_SOURCE_NAME.into(),
        trusted_author: true,
        title: format!(
            "[shift-left:{defect_class}] Add deterministic verifier guard in tools/verify/doctor.sh / tools/eval/ (2x)"
        ),
        body: body.into(),
        url: None,
        labels: vec![
            "shift-left".into(),
            "verifier-ratchet".into(),
            format!("{AUDIT_KEY_TAG_PREFIX}{fingerprint}"),
            format!("defect-class:{defect_class}"),
        ],
        file_scopes: vec!["tools/verify/doctor.sh".into(), "tools/eval/".into()],
        revision_fingerprint: rev_fp.into(),
        head_sha: None,
        snapshot_id: None,
        priority: 1,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        metadata: {
            let mut m = metadata;
            if let Some(obj) = m.as_object_mut() {
                obj.entry("fingerprint").or_insert_with(|| json!(fingerprint));
                obj.entry("audit_key")
                    .or_insert_with(|| json!(format!("{AUDIT_KEY_TAG_PREFIX}{fingerprint}")));
                obj.entry("defect_class").or_insert_with(|| json!(defect_class));
                obj.entry("source_kind").or_insert_with(|| json!(source_kind));
                obj.entry("count").or_insert_with(|| json!(2));
                obj.entry("threshold").or_insert_with(|| json!(2));
                obj.entry("target_paths")
                    .or_insert_with(|| json!(["tools/verify/doctor.sh", "tools/eval/"]));
            }
            m
        },
    }
}

fn assert_no_raw_shift_left_headers(text: &str, ctx_label: &str) {
    for banned in [
        "Audit key:",
        "Fingerprint:",
        "Signal:",
        "Sample reviews:",
        "Actors:",
        "Required fix:",
    ] {
        assert!(
            !text.contains(banned),
            "{ctx_label} must not contain raw {banned:?}: {text}"
        );
    }
}

#[tokio::test]
async fn shift_left_triage_context_enriches_legacy_bindings_and_preserves_cas_and_dispatch() {
    use impromptu_flywheel::{
        build_triage_conflict_payload, build_triage_list_payload, handle_triage_rpc,
        FlywheelExecutor, ImpromptuExecutor, TriageAction, TriageReq,
    };

    let store = impromptu_store::in_memory_store();
    store.seed_owner("human:owner").unwrap();
    let store_caller = Caller::store();
    let human = human_caller();
    let cfg = self_enabled_config();
    let now = impromptu_store::epoch_now_ms();

    // Two disjoint done tasks + two review nodes in channel:imp::flywheel (one without body.channel).
    for (id, title, scopes) in [
        (
            "task-159",
            "Add top-level `skills/create-plugin/` skill with scaffold templates",
            json!(["docs/**", "tools/verify/**"]),
        ),
        (
            "task-496",
            "Audit and verify `agent` and `packages/acp` runtimes",
            json!(["agent/**", "packages/acp/**", "clients/web/src/agents_rpc.rs"]),
        ),
        (
            "task-480",
            "Support drag-off-bar nav icon removal",
            json!(["packages/workbench/ui/**", "clients/web/dist/**"]),
        ),
        (
            "task-221",
            "Dismiss search bar when tapping Clear",
            json!(["clients/mobile/**", "packages/workbench/**"]),
        ),
    ] {
        store
            .node_put(
                &store_caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:done".into(), "channel:imp::flywheel".into()],
                    body: json!({
                        "title": title,
                        "status": "done",
                        "channel": "imp::flywheel",
                        "file_scopes": scopes,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    store
        .node_put(
            &store_caller,
            NodePutReq {
                id: Some("review-node-1797919435379-2".into()),
                tags: vec![
                    "channel:imp::flywheel".into(),
                    "defect:boundary".into(),
                    "review".into(),
                    "verdict:changes".into(),
                ],
                body: json!({
                    "task_id": "task-159",
                    "verdict": "changes",
                    "defect_class": "boundary",
                    "comment": "[AGENTS.md: 2026-12-17.2 (Dec 17 21:54 PT)] One focused P1 `--with-ui` template-drift fix needed (details in thread node-1797915951825-1): (1) `widget.toml.tmpl:3` emits dotted `kind = \"{{NAME}}.panel\"` violating node-level `is_valid_plugin_ident` and leaked postgres://alice:sup3rsecret@db.example.com/app in sample; also unclosed `backtick",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &store_caller,
            NodePutReq {
                id: Some("node-1798257252269-2".into()),
                tags: vec![
                    "channel:imp::flywheel".into(),
                    "defect:boundary".into(),
                    "review".into(),
                    "verdict:changes".into(),
                ],
                body: json!({
                    "task_id": "task-496",
                    "verdict": "changes",
                    "channel": "imp::flywheel",
                    "defect_class": "boundary",
                    "comment": "Round 1 CHANGES REQUESTED on rev/892427 (756da4d7ad449b); full review in fw-thread-task-496 (node-1798257241643-1). Three P1 defects: (P1-1) bare executable-name binary_path bypasses verify_auth_binary_identity in run_auth_probe with a long explanation padding padding padding padding padding padding padding padding padding; (P1-2) detached peer.stop shutdown tasks race with awaited teardown across runtimes; (P1-3) un-nonced MCP bearer slot leaks resumed literal after crash. Plus non-blocking P2/P3 notes. See fw-thread-task-496 for exact details.",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let legacy_boundary_rev = "shift_left:legacy-boundary-rev-1";
    let legacy_boundary_body = "\
Audit key: `[audit-key:shift-left:defect:boundary]`
Fingerprint: `defect:boundary`
Signal: `review_shift_left` (`2` occurrences, threshold `2`)
Sample tasks: task-159, task-496
Sample reviews: review-node-1797919435379-2, node-1798257252269-2
Actors: agent:reviewer-task-159, agent:reviewer-task-496
Required fix: encode a fast (<1s) deterministic guard in `tools/verify/doctor.sh` (preferred) or add a red/green regression fixture under `tools/eval/`.";
    let boundary_b = seed_shift_left_binding(
        &store,
        &store_caller,
        make_legacy_shift_left_item(LegacyShiftLeftSpec {
            source_item_id: "defect:boundary:epoch-1",
            fingerprint: "defect:boundary",
            defect_class: "boundary",
            source_kind: "review_shift_left",
            body: legacy_boundary_body,
            rev_fp: legacy_boundary_rev,
            metadata: json!({
                "sample_task_ids": ["task-159", "task-496"],
                "sample_review_ids": ["review-node-1797919435379-2", "node-1798257252269-2"],
            }),
            now_ms: now - 60_000,
        }),
        now - 60_000,
    );

    // Seed legacy ledger without `summary` field, with 1 newer occurrence since proposal.
    store
        .node_put(
            &store_caller,
            NodePutReq {
                id: Some(SHIFT_LEFT_STATE_NODE_ID.into()),
                tags: vec!["shift_left_state".into(), "state".into()],
                body: json!({
                    "entries": {
                        "defect:boundary": {
                            "fingerprint": "defect:boundary",
                            "defect_class": "boundary",
                            "source_kind": "review_shift_left",
                            "last_binding_id": boundary_b.binding_id,
                            "last_proposed_at_ms": now - 60_000,
                            "proposals_emitted": 1,
                            "occurrences": [
                                { "key": "k1", "task_id": "task-159", "review_id": "review-node-1797919435379-2", "ts_ms": now - 86_400_000 },
                                { "key": "k2", "task_id": "task-496", "review_id": "node-1798257252269-2", "ts_ms": now - 60_000 },
                                { "key": "k3", "task_id": "task-500", "review_id": "node-1798263049700-2", "ts_ms": now - 10_000 }
                            ]
                        }
                    }
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // Legacy canary rollback (ui_probe_failed) + oversized 5 KB+ stage_dev log rollback.
    let probe_rev = "shift_left:legacy-probe-rev-1";
    let probe_body = "\
Audit key: `[audit-key:shift-left:incident:canary_rollback:ui_probe_failed]`
Fingerprint: `incident:canary_rollback:ui_probe_failed`
Signal: `canary_rollback` (`2` occurrences, threshold `2`)
Sample tasks: task-480, task-221
Actors: human:owner
Detail: ui_promote exited 1: Error: \"live :7700 UI probes failed after overlay swap: timed out after 15s waiting for http://user:pw123@127.0.0.1:7700 UI probes (during GET /api/state)\"
Required fix: encode a fast (<1s) deterministic guard in `tools/verify/doctor.sh`.";
    let probe_b = seed_shift_left_binding(
        &store,
        &store_caller,
        make_legacy_shift_left_item(LegacyShiftLeftSpec {
            source_item_id: "incident:canary_rollback:ui_probe_failed:epoch-1",
            fingerprint: "incident:canary_rollback:ui_probe_failed",
            defect_class: "canary_rollback_ui_probe_failed",
            source_kind: "canary_rollback",
            body: probe_body,
            rev_fp: probe_rev,
            metadata: json!({ "sample_task_ids": ["task-480", "task-221"], "sample_review_ids": [] }),
            now_ms: now - 50_000,
        }),
        now - 50_000,
    );

    let mut huge_log = String::from("stage_dev exited 1: ");
    for i in 0..160 {
        huge_log.push_str(&format!("//pkg/sub:ok_target_{i} PASSED in 0.4s\n"));
    }
    huge_log.push_str("FAIL: //pkg/sub:broken_canary_test (see log)\n");
    huge_log.push_str("Error: \"staging verification failed after 1 target failure\"\n");
    assert!(huge_log.len() > 5_000);
    let stage_body = format!(
        "Audit key: `[audit-key:shift-left:incident:canary_rollback:stage_dev_exit_1]`\n\
         Signal: `canary_rollback` (`2` occurrences, threshold `2`)\n\
         Detail: {huge_log}\
         Required fix: encode a fast (<1s) deterministic guard in `tools/verify/doctor.sh`."
    );
    let stage_b = seed_shift_left_binding(
        &store,
        &store_caller,
        make_legacy_shift_left_item(LegacyShiftLeftSpec {
            source_item_id: "incident:canary_rollback:stage_dev_exit_1:epoch-1",
            fingerprint: "incident:canary_rollback:stage_dev_exit_1",
            defect_class: "canary_rollback_stage_dev_exit_1",
            source_kind: "canary_rollback",
            body: &stage_body,
            rev_fp: "shift_left:legacy-stage-rev-1",
            metadata: json!({ "sample_task_ids": [], "sample_review_ids": [] }),
            now_ms: now - 40_000,
        }),
        now - 40_000,
    );

    let payload = build_triage_list_payload(&store, &cfg, Some("pending"), None).unwrap();
    let items = payload["items"].as_array().unwrap();
    let find_item = |id: &str| items.iter().find(|it| it["binding_id"] == id).unwrap();

    // 1. Legacy boundary binding: enriched, CAS revision unchanged, scrubbed, balanced items.
    let bit = find_item(&boundary_b.binding_id);
    assert_eq!(bit["revision_fingerprint"], legacy_boundary_rev);
    let bctx = &bit["context"];
    let headline = bctx["headline"].as_str().unwrap();
    assert!(!headline.starts_with("[shift-left:"), "headline={headline}");
    assert!(headline.contains("boundary") && headline.contains('2'), "headline={headline}");
    assert!(bctx["summary"].as_str().is_some_and(|s| s.contains("task-159") && s.contains("task-496")));
    let scope_label = bctx["scope_label"].as_str().unwrap();
    assert!(!scope_label.contains("more file"), "scope_label={scope_label}");
    assert!(scope_label.contains("tools/eval/"), "scope_label={scope_label}");
    let caveat = bctx["caveat"].as_str().unwrap();
    assert!(caveat.to_ascii_lowercase().contains("no concrete guard is drafted"), "caveat={caveat}");
    assert!(caveat.to_ascii_lowercase().contains("disjoint"), "caveat={caveat}");
    assert!(caveat.to_ascii_lowercase().contains("unrelated"), "caveat={caveat}");
    assert!(caveat.contains("1 newer occurrence"), "caveat={caveat}");
    assert!(caveat.contains("done"), "caveat={caveat}");
    let rec = bctx["recommendation"].as_str().unwrap();
    assert!(rec.contains("no_code") && rec.contains("already_shipped"), "rec={rec}");
    let downsides = bctx["downsides"].as_str().unwrap();
    assert!(downsides.to_ascii_lowercase().contains("false positive"), "downsides={downsides}");
    assert!(downsides.to_ascii_lowercase().contains("merge"), "downsides={downsides}");
    assert!(bctx["accept_hint"].as_str().unwrap().contains("no_code"));
    assert!(bctx["source_description"].as_str().unwrap().contains("14-day"));
    assert!(bctx["reject_hint"].as_str().unwrap().contains("7-day"));
    if let Some(det) = bctx["detail"].as_str() {
        assert_no_raw_shift_left_headers(det, "boundary detail");
    }
    let preview = bit["body_preview"].as_str().unwrap();
    assert!(preview.chars().count() <= 880, "preview len={}", preview.chars().count());
    assert_no_raw_shift_left_headers(preview, "boundary body_preview");

    let findings = bctx["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 2, "findings={findings:?}");
    let f_json = serde_json::to_string(findings).unwrap();
    for forbidden in [
        "AGENTS.md",
        "sup3rsecret",
        "node-1797915951825-1",
        "node-1798257241643-1",
        "fw-thread-task-496",
        "CHANGES REQUESTED",
    ] {
        assert!(!f_json.contains(forbidden), "leaked {forbidden:?} in {f_json}");
    }
    assert!(f_json.contains("node-level"), "must preserve non-ID node-level word: {f_json}");
    assert!(f_json.contains("widget.toml.tmpl:3"), "f_json={f_json}");
    assert!(f_json.contains("(P1-1)") && f_json.contains("(P1-2)") && f_json.contains("(P1-3)"), "f_json={f_json}");
    for f in findings {
        for key in ["summary", "detail", "location"] {
            if let Some(s) = f.get(key).and_then(Value::as_str) {
                assert_eq!(s.matches('`').count() % 2, 0, "unmatched backtick in {s}");
            }
        }
    }

    // Conflict payload detail path also hydrates legacy binding.
    let conflict = build_triage_conflict_payload(
        &store,
        &cfg,
        &boundary_b.binding_id,
        Some("stale"),
        "mismatch",
    );
    assert_eq!(conflict["item"]["revision_fingerprint"], legacy_boundary_rev);
    assert_eq!(conflict["item"]["context"]["findings"].as_array().unwrap().len(), 2);
    assert!(conflict["item"]["context"]["downsides"].as_str().is_some());

    // 2. Legacy ui_probe_failed canary rollback.
    let pit = find_item(&probe_b.binding_id);
    assert_eq!(pit["revision_fingerprint"], probe_rev);
    let pctx = &pit["context"];
    let p_str = serde_json::to_string(pctx).unwrap();
    assert!(!p_str.contains("pw123"), "leaked URI password: {p_str}");
    assert!(p_str.contains("GET /api/state"), "pctx={p_str}");
    assert_no_raw_shift_left_headers(pctx["detail"].as_str().unwrap_or(""), "probe detail");
    assert!(pctx["caveat"].as_str().unwrap().to_ascii_lowercase().contains("only the latest error"));
    let prec = pctx["recommendation"].as_str().unwrap().to_ascii_lowercase();
    assert!(prec.contains("probe") && prec.contains("latency") && prec.contains("restart"), "prec={prec}");
    assert!(prec.contains("do not add a static"), "prec={prec}");
    assert!(pctx["downsides"].as_str().is_some());

    // 3. Oversized stage_dev log skips PASSED preamble and surfaces failing target + Error.
    let sit = find_item(&stage_b.binding_id);
    let sctx = &sit["context"];
    let sdet = sctx["detail"].as_str().unwrap_or("");
    assert!(sdet.contains("broken_canary_test"), "sdet={sdet}");
    assert!(sdet.contains("staging verification failed"), "sdet={sdet}");
    assert!(!sdet.contains("ok_target_0") && !sdet.contains("PASSED"), "sdet={sdet}");
    assert_no_raw_shift_left_headers(sdet, "stage detail");

    // 4. Accepting legacy binding with original revision_fingerprint succeeds (no 409)
    // and ImpromptuExecutor::dispatch attaches the no_code/already_shipped exit ramp.
    let acc = handle_triage_rpc(
        &store,
        &human,
        false,
        &cfg,
        &TriageReq {
            action: TriageAction::Accept,
            binding_id: Some(boundary_b.binding_id.clone()),
            source_name: None,
            source_item_id: None,
            expected_revision: Some(legacy_boundary_rev.into()),
            executor: Some("impromptu".into()),
            reason: None,
            until_ms: None,
            status_filter: None,
            caller_principal: None,
        },
    )
    .unwrap();
    let accepted_b = acc.binding.unwrap();
    let exec = ImpromptuExecutor::new("impromptu");
    let handle = exec.dispatch(&store, &human, &accepted_b).await.unwrap();
    let tnode = store.node_get(&handle.execution_id).unwrap().unwrap();
    assert_eq!(tnode.body["accepted_revision"], legacy_boundary_rev);
    let desc = tnode.body["description"].as_str().unwrap();
    assert!(!desc.contains("Required fix:"), "legacy Required fix leaked: {desc}");
    assert!(desc.contains("no_code") && desc.contains("already_shipped"), "desc={desc}");
    assert!(desc.contains("widget.toml.tmpl:3"), "desc={desc}");
    let ac_str = serde_json::to_string(&tnode.body["acceptance"]).unwrap();
    assert!(ac_str.contains("no_code") && ac_str.contains("already_shipped"), "ac={ac_str}");
}

#[tokio::test]
async fn shift_left_triage_context_blocks_invalid_private_untrusted_and_caps_snapshot() {
    use impromptu_flywheel::build_triage_list_payload;
    use impromptu_store::CommitOp;

    let store = impromptu_store::in_memory_store();
    let sc = Caller::store();
    let cfg = self_enabled_config();
    let now = impromptu_store::epoch_now_ms();

    let put = |id: &str, tags: Vec<&str>, body: Value| {
        store
            .node_put(
                &sc,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };
    put(
        "rev-ok",
        vec!["review", "channel:imp::flywheel"],
        json!({ "task_id": "task-10", "comment": "SAFE_PUBLIC_EXCERPT in parser" }),
    );
    put(
        "rev-owner-only",
        vec!["review", "channel:imp::flywheel", "visibility:owner_only"],
        json!({ "task_id": "task-11", "comment": "LEAK_OWNER_ONLY" }),
    );
    put(
        "rev-private-body",
        vec!["review", "channel:imp::flywheel"],
        json!({ "task_id": "task-12", "visibility": "private", "comment": "LEAK_VIS_PRIVATE" }),
    );
    put(
        "rev-other-ch",
        vec!["review", "channel:secret-ops"],
        json!({ "task_id": "task-13", "channel": "secret-ops", "comment": "LEAK_OTHER_CHANNEL" }),
    );
    put(
        "rev-dual-ch",
        vec!["review", "channel:imp::flywheel", "channel:dm-alice"],
        json!({ "task_id": "task-14", "comment": "LEAK_DUAL_CHANNEL" }),
    );
    put(
        "rev-no-ch",
        vec!["review"],
        json!({ "task_id": "task-15", "comment": "LEAK_NO_CHANNEL" }),
    );
    put(
        "rev-not-review",
        vec!["note", "channel:imp::flywheel"],
        json!({ "comment": "LEAK_NON_REVIEW" }),
    );
    put(
        "rev-deleted",
        vec!["review", "channel:imp::flywheel"],
        json!({ "comment": "LEAK_DELETED" }),
    );
    store
        .commit_as(
            &sc,
            &[],
            &[CommitOp::DeleteNode {
                actor: sc.principal.clone(),
                id: "rev-deleted".into(),
            }],
        )
        .unwrap();
    put(
        "task-11",
        vec!["task", "channel:secret-ops"],
        json!({ "title": "LEAK_PRIVATE_TASK", "channel": "secret-ops" }),
    );
    put(
        "rev-linked-priv-task",
        vec!["review", "channel:imp::flywheel"],
        json!({ "task_id": "task-11", "comment": "LEAK_LINKED_PRIVATE_TASK" }),
    );

    let b_mixed = seed_shift_left_binding(
        &store,
        &sc,
        make_legacy_shift_left_item(LegacyShiftLeftSpec {
            source_item_id: "defect:safety:epoch-1",
            fingerprint: "defect:safety",
            defect_class: "safety",
            source_kind: "review_defect",
            body: "Audit key: `[audit-key:shift-left:defect:safety]`\nSample reviews: rev-ok, rev-owner-only",
            rev_fp: "rev-mixed",
            metadata: json!({
                "sample_review_ids": [
                    "https://bad.example/id",
                    "bad id with space",
                    "rev-ok",
                    "rev-owner-only",
                    "rev-private-body",
                    "rev-other-ch",
                    "rev-dual-ch",
                    "rev-no-ch",
                    "rev-not-review",
                    "rev-deleted",
                    "rev-missing"
                ],
                "sample_task_ids": ["task-11", "bad\nid"],
            }),
            now_ms: now,
        }),
        now,
    );
    let b_all_bad = seed_shift_left_binding(
        &store,
        &sc,
        make_legacy_shift_left_item(LegacyShiftLeftSpec {
            source_item_id: "defect:other:epoch-1",
            fingerprint: "defect:other",
            defect_class: "other",
            source_kind: "review_defect",
            body: "Audit key: `[audit-key:shift-left:defect:other]`",
            rev_fp: "rev-all-bad",
            metadata: json!({
                "sample_review_ids": ["rev-not-review", "rev-deleted", "rev-linked-priv-task", "rev-missing"],
                "sample_task_ids": ["task-11"],
            }),
            now_ms: now - 1_000,
        }),
        now - 1_000,
    );
    let mut untrusted_item = make_legacy_shift_left_item(LegacyShiftLeftSpec {
        source_item_id: "defect:hygiene:epoch-1",
        fingerprint: "defect:hygiene",
        defect_class: "hygiene",
        source_kind: "review_defect",
        body: "Detail: <script>alert(1)</script> task-10",
        rev_fp: "rev-untrusted",
        metadata: json!({
            "sample_review_ids": ["rev-ok"],
            "sample_task_ids": ["task-10"],
            "sample_findings": [{ "summary": "SPOOFED_FINDING" }],
        }),
        now_ms: now - 2_000,
    });
    untrusted_item.trusted_author = false;
    let b_untrusted = seed_shift_left_binding(&store, &sc, untrusted_item, now - 2_000);

    // Flood with 20 extra shift-left bindings (each referencing 6 distinct reviews + 6 tasks)
    // to prove the single StoreRead::Snapshot never exceeds MAX_SNAPSHOT_READS (64) and still
    // hydrates the top-priority `b_mixed` binding.
    for i in 0..20 {
        let rids: Vec<String> = (0..6).map(|j| format!("flood-rev-{i}-{j}")).collect();
        let tids: Vec<String> = (0..6).map(|j| format!("task-9{i:02}{j}")).collect();
        let sid = format!("defect:flood_{i}:epoch-1");
        let fp = format!("defect:flood_{i}");
        let rev = format!("rev-flood-{i}");
        let mut it = make_legacy_shift_left_item(LegacyShiftLeftSpec {
            source_item_id: &sid,
            fingerprint: &fp,
            defect_class: "correctness",
            source_kind: "review_defect",
            body: "Audit key: `[audit-key:x]`",
            rev_fp: &rev,
            metadata: json!({ "sample_review_ids": rids, "sample_task_ids": tids }),
            now_ms: now - 100_000 - i,
        });
        it.priority = 3;
        seed_shift_left_binding(&store, &sc, it, now - 100_000 - i);
    }

    let payload = build_triage_list_payload(&store, &cfg, Some("pending"), None).unwrap();
    let full = serde_json::to_string(&payload).unwrap();
    assert!(!full.contains("LEAK_"), "private/invalid node leaked: {full}");
    assert!(!full.contains("SPOOFED_FINDING"), "untrusted sample_findings leaked: {full}");

    let items = payload["items"].as_array().unwrap();
    let mixed = items.iter().find(|i| i["binding_id"] == b_mixed.binding_id).unwrap();
    let mixed_findings = serde_json::to_string(&mixed["context"]["findings"]).unwrap();
    assert!(mixed_findings.contains("SAFE_PUBLIC_EXCERPT"), "mixed={mixed_findings}");

    let all_bad = items.iter().find(|i| i["binding_id"] == b_all_bad.binding_id).unwrap();
    assert!(all_bad["context"]["findings"].as_array().is_none_or(Vec::is_empty));
    assert!(
        all_bad["context"]["detail"]
            .as_str()
            .is_some_and(|d| d.to_ascii_lowercase().contains("unavailable") || d.to_ascii_lowercase().contains("could not be loaded")),
        "all_bad={}",
        all_bad["context"]
    );

    let unt = items.iter().find(|i| i["binding_id"] == b_untrusted.binding_id).unwrap();
    let unt_str = serde_json::to_string(&unt["context"]).unwrap();
    assert!(!unt_str.contains("SAFE_PUBLIC_EXCERPT"), "untrusted hydrated store: {unt_str}");
    assert_eq!(unt["context"]["automated"], false);
    assert!(unt["context"].get("related_task_ids").is_none());
}

#[test]
fn shift_left_triage_context_guidance_matrix_covers_all_classes_and_signals() {
    use impromptu_flywheel::{serialize_triage_binding, FlywheelBinding, FlywheelTriage, TriageMode};
    use std::collections::BTreeSet;

    let cfg = self_enabled_config();
    let now = 1_800_000_000_000i64;
    let render = |source_kind: &str, defect_class: &str| -> Value {
        let sid = format!("{source_kind}:{defect_class}:epoch-1");
        let fp = format!("{source_kind}:{defect_class}");
        let item = make_legacy_shift_left_item(LegacyShiftLeftSpec {
            source_item_id: &sid,
            fingerprint: &fp,
            defect_class,
            source_kind,
            body: "Audit key: `[audit-key:x]`",
            rev_fp: "rev-1",
            metadata: json!({}),
            now_ms: now,
        });
        let b = FlywheelBinding::from_source_item(
            &item,
            FlywheelTriage::evaluate_initial(&TriageMode::Manual, &item, now),
            None,
            now,
        );
        serialize_triage_binding(&b, &cfg, now)["context"].clone()
    };

    let defect_classes = [
        "correctness",
        "safety",
        "boundary",
        "missing_test",
        "spec_gap",
        "hygiene",
        "scope",
        "concurrency",
        "doc_drift",
        "performance",
        "oss_purity",
        "other",
    ];
    let broad = ["boundary", "concurrency", "correctness", "safety", "spec_gap", "other"];
    let mechanical = ["oss_purity", "hygiene", "doc_drift", "scope"];
    let mut recs = BTreeSet::new();
    let mut downsides_set = BTreeSet::new();
    for cls in defect_classes {
        let ctx = render("review_shift_left", cls);
        let rec = ctx["recommendation"].as_str().unwrap();
        let down = ctx["downsides"].as_str().unwrap();
        let cav = ctx["caveat"].as_str().unwrap();
        let why = ctx["why_it_matters"].as_str().unwrap();
        assert!(!why.contains("This defect class recurred"), "{cls}: {why}");
        assert!(!rec.contains("Add a fast deterministic guard in tools/verify/doctor.sh or"), "{cls}: {rec}");
        assert!(rec.contains("no_code") && rec.contains("already_shipped"), "{cls}: {rec}");
        assert!(cav.to_ascii_lowercase().contains("no concrete guard is drafted"), "{cls}: {cav}");
        assert!(!down.contains("16,031") && !down.contains("16031"), "{cls}: stale LOC in {down}");
        assert!(down.to_ascii_lowercase().contains("false positive"), "{cls}: {down}");
        assert!(down.to_ascii_lowercase().contains("runtime"), "{cls}: {down}");
        if broad.contains(&cls) {
            assert!(cav.to_ascii_lowercase().contains("broad") && cav.to_ascii_lowercase().contains("unrelated"), "{cls}: {cav}");
        }
        if mechanical.contains(&cls) {
            assert!(rec.to_ascii_lowercase().contains("decidable"), "{cls}: {rec}");
        }
        assert!(recs.insert(rec.to_string()), "duplicate recommendation for {cls}");
        assert!(downsides_set.insert(down.to_string()), "duplicate downsides for {cls}");
    }

    let signals = [
        (ShiftLeftSourceKind::ReviewShiftLeft, "boundary"),
        (ShiftLeftSourceKind::ReviewDefect, "concurrency"),
        (ShiftLeftSourceKind::FastTrackEscape, "fast_track_escape"),
        (ShiftLeftSourceKind::LandingBlocked, "landing_blocked_ratchet"),
        (ShiftLeftSourceKind::HumanFeedbackIncident, "feedback_ui_settings"),
        (ShiftLeftSourceKind::HealthAxiomDrift, "axiom_drift_hook_cap"),
        (ShiftLeftSourceKind::CanaryRollback, "canary_rollback_ui_probe_failed"),
        (ShiftLeftSourceKind::CanaryRollback, "canary_rollback_health_probe_failed"),
        (ShiftLeftSourceKind::CanaryRollback, "canary_rollback_health_probe_503_readyz"),
        (ShiftLeftSourceKind::CanaryRollback, "canary_rollback_test_foo"),
        (ShiftLeftSourceKind::CanaryRollback, "canary_rollback_timeout_bar"),
        (ShiftLeftSourceKind::CanaryRollback, "canary_rollback_build_failed"),
        (ShiftLeftSourceKind::CanaryRollback, "canary_rollback_stage_dev_exit_1"),
        (ShiftLeftSourceKind::CanaryRollback, "canary_rollback_restart_failed"),
        (ShiftLeftSourceKind::CanaryRollback, "canary_rollback_gate_doctor"),
        (ShiftLeftSourceKind::CanaryRollback, "canary_rollback_cli_arg_error"),
        (ShiftLeftSourceKind::CanaryRollback, "canary_rollback_canary_rollback"),
    ];
    for (kind, cls) in signals {
        let ctx = render(kind.as_str(), cls);
        let rec = ctx["recommendation"].as_str().unwrap();
        let down = ctx["downsides"].as_str().unwrap();
        let cav = ctx["caveat"].as_str().unwrap();
        assert!(rec.contains("no_code") && rec.contains("already_shipped"), "{cls}: {rec}");
        assert!(cav.to_ascii_lowercase().contains("no concrete guard is drafted"), "{cls}: {cav}");
        assert!(!down.is_empty() && !down.contains("16,031"), "{cls}: {down}");
        assert!(!ctx["headline"].as_str().unwrap().starts_with("[shift-left:"), "{cls}");
        if cls.contains("probe") {
            let rl = rec.to_ascii_lowercase();
            assert!(rl.contains("probe") && rl.contains("do not add a static"), "{cls}: {rec}");
        }
    }
}

#[tokio::test]
async fn shift_left_emit_hydrates_reviews_and_retains_per_occurrence_incident_summaries() {
    let mut cfg = self_enabled_config();
    cfg.sources = self_sources(TriageModeKind::Auto);
    let store = impromptu_store::in_memory_store();
    let sc = Caller::store();
    let sub = ShiftLeftSubscriber::new(cfg.clone());
    let t0 = 1_800_000_000_000i64;

    // 1. Two canary rollbacks keep BOTH distinct error summaries in ledger + emitted binding.
    let rb1 = make_event(
        1,
        EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN,
        "store",
        "b-1",
        json!({
            "outcome": "rollback",
            "culprit_class": "health_probe_failed",
            "task_id": "task-701",
            "culprit_cl": 701,
            "error": "ui_promote exited 1: Error: \"GET /readyz connection refused on first swap\""
        }),
        t0,
    );
    let rb2 = make_event(
        2,
        EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN,
        "store",
        "b-2",
        json!({
            "outcome": "rollback",
            "culprit_class": "health_probe_failed",
            "task_id": "task-702",
            "culprit_cl": 702,
            "error": "ui_promote exited 1: Error: \"GET /readyz returned 503 on second swap\""
        }),
        t0 + 1_000,
    );
    assert!(sub.process_store_event(&store, &sc, &rb1, t0).await.unwrap().is_none());
    let prop = sub.process_store_event(&store, &sc, &rb2, t0 + 1_000).await.unwrap().unwrap();
    let ledger_node = store.node_get(SHIFT_LEFT_STATE_NODE_ID).unwrap().unwrap();
    let occs = ledger_node.body["entries"]["incident:canary_rollback:health_probe_failed"]["occurrences"]
        .as_array()
        .unwrap();
    assert_eq!(occs.len(), 2);
    assert!(occs[0]["summary"].as_str().unwrap().contains("first swap"));
    assert!(occs[1]["summary"].as_str().unwrap().contains("second swap"));

    let bnode = store.node_get(&prop.binding_id).unwrap().unwrap();
    let ctx = &bnode.body["metadata"]["triage_context"];
    let findings_s = serde_json::to_string(&ctx["findings"]).unwrap();
    assert!(findings_s.contains("first swap") && findings_s.contains("second swap"), "{findings_s}");
    assert!(ctx["downsides"].as_str().is_some());
    let auto_task = store.node_get(prop.task_id.as_deref().unwrap()).unwrap().unwrap();
    let ac_s = serde_json::to_string(&auto_task.body["acceptance"]).unwrap();
    assert!(ac_s.contains("no_code") && ac_s.contains("already_shipped"), "{ac_s}");
    assert!(!auto_task.body["description"].as_str().unwrap().contains("Required fix:"));

    // 2. Emit-time review hydration persists sample_findings and excludes private-channel review.
    store
        .node_put(
            &sc,
            NodePutReq {
                id: Some("rev-emit-1".into()),
                tags: vec!["review".into(), "channel:imp::flywheel".into()],
                body: json!({
                    "task_id": "task-801",
                    "comment": "[AGENTS.md: v1] Missing schema parity check on plugin.toml"
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &sc,
            NodePutReq {
                id: Some("rev-emit-priv".into()),
                tags: vec!["review".into(), "channel:private-team".into()],
                body: json!({ "task_id": "task-802", "comment": "SECRET_EMIT_LEAK" }),
                expected_version: None,
            },
        )
        .unwrap();
    let sl = make_event(
        3,
        EVENT_REVIEW_SHIFT_LEFT,
        "store",
        "defect:doc_drift",
        json!({
            "defect_class": "doc_drift",
            "count": 2,
            "threshold": 2,
            "shift_left": true,
            "task_ids": ["task-801", "task-802"],
            "review_ids": ["rev-emit-1", "rev-emit-priv"],
        }),
        t0 + 2_000,
    );
    let rprop = sub.process_store_event(&store, &sc, &sl, t0 + 2_000).await.unwrap().unwrap();
    let rbnode = store.node_get(&rprop.binding_id).unwrap().unwrap();
    let rb_str = serde_json::to_string(&rbnode.body).unwrap();
    assert!(rb_str.contains("Missing schema parity check on plugin.toml"), "{rb_str}");
    assert!(!rb_str.contains("SECRET_EMIT_LEAK"), "{rb_str}");
    assert!(!rb_str.contains("AGENTS.md"), "{rb_str}");
    // Single-item serialize_triage_binding (without Store) keeps persisted sample_findings.
    let rb: impromptu_flywheel::FlywheelBinding = serde_json::from_value(rbnode.body).unwrap();
    let single = impromptu_flywheel::serialize_triage_binding(&rb, &cfg, t0 + 2_000);
    assert!(
        serde_json::to_string(&single["context"]["findings"])
            .unwrap()
            .contains("Missing schema parity check on plugin.toml")
    );
}

#[tokio::test]
async fn self_auto_triage_shift_left_risk_gate_p3_clamp_and_concurrency_cap() {
    use impromptu_flywheel::config::{FlywheelExecutorConfig, FlywheelSourceConfig};
    use impromptu_flywheel::triage::{
        ExecutionPhase, AUTO_TRIAGE_HOLD_REASON_KEY, AUTO_TRIAGE_POLICY_ACTOR,
        MAX_ACTIVE_AUTO_SELF_TASKS,
    };
    use impromptu_flywheel::{FlywheelPipeline, SyncSourcesReq};

    let mut cfg = self_enabled_config();
    cfg.sources = self_sources(TriageModeKind::Auto);
    cfg.shift_left.min_occurrences = 2;
    let store = hooked_store(cfg.clone());
    let sc = Caller::store();
    let sub = ShiftLeftSubscriber::new(cfg.clone());
    let t0 = 1_800_000_200_000i64;

    // 1. `safety` defect class MUST stay Pending with hold_reason + caveat even under `triage = "auto"`.
    let safety_ev = make_event(
        1,
        EVENT_REVIEW_SHIFT_LEFT,
        "store",
        "defect:safety",
        json!({
            "defect_class": "safety",
            "count": 2,
            "threshold": 2,
            "shift_left": true,
            "task_ids": ["t-safe-1", "t-safe-2"],
            "review_ids": ["rev-safe-1", "rev-safe-2"],
        }),
        t0,
    );
    let sp = sub
        .process_store_event(&store, &sc, &safety_ev, t0)
        .await
        .unwrap()
        .expect("safety shift-left proposal emitted");
    assert!(!sp.auto_accepted, "safety defect must never auto-accept");
    assert!(sp.task_id.is_none(), "safety defect must not auto-dispatch");
    let sbnode = store.node_get(&sp.binding_id).unwrap().unwrap();
    let sb: impromptu_flywheel::FlywheelBinding = serde_json::from_value(sbnode.body).unwrap();
    assert!(matches!(sb.triage_state, TriageState::Pending { .. }));
    assert!(sb
        .metadata
        .get(AUTO_TRIAGE_HOLD_REASON_KEY)
        .and_then(Value::as_str)
        .is_some_and(|r| r.contains("safety")));
    let sser = impromptu_flywheel::serialize_triage_binding(&sb, &cfg, t0);
    assert!(sser["context"]["caveat"]
        .as_str()
        .unwrap_or("")
        .contains("Held for human review:"));

    // 2. External/non-impromptu executor on `self` holds even low-risk shift-left items in Pending.
    let ext_cfg = FlywheelConfig {
        executors: vec![FlywheelExecutorConfig {
            id: "ext_exec".into(),
            kind: Some("external".into()),
            enabled: true,
            ..Default::default()
        }],
        sources: vec![FlywheelSourceConfig {
            id: "self".into(),
            kind: Some("self".into()),
            triage: TriageModeKind::Auto,
            executor: Some("ext_exec".into()),
            ..Default::default()
        }],
        shift_left: ShiftLeftConfig {
            enabled: true,
            min_occurrences: 2,
            ..Default::default()
        },
        ..Default::default()
    };
    let ext_store = hooked_store(ext_cfg.clone());
    let ext_sub = ShiftLeftSubscriber::new(ext_cfg.clone());
    let ext_ev = make_event(
        1,
        EVENT_REVIEW_SHIFT_LEFT,
        "store",
        "defect:hygiene",
        json!({
            "defect_class": "hygiene",
            "count": 2,
            "threshold": 2,
            "shift_left": true,
            "task_ids": ["t-ext-1", "t-ext-2"],
        }),
        t0,
    );
    let ep = ext_sub
        .process_store_event(&ext_store, &sc, &ext_ev, t0)
        .await
        .unwrap()
        .expect("external executor proposal emitted");
    assert!(!ep.auto_accepted, "external executor must not auto-accept");
    assert!(ep.task_id.is_none());
    let eb: impromptu_flywheel::FlywheelBinding =
        serde_json::from_value(ext_store.node_get(&ep.binding_id).unwrap().unwrap().body).unwrap();
    assert!(matches!(eb.triage_state, TriageState::Pending { .. }));
    assert!(eb
        .metadata
        .get(AUTO_TRIAGE_HOLD_REASON_KEY)
        .and_then(Value::as_str)
        .is_some());

    // 3. Emit 4 distinct low-risk shift-left proposals: first 3 dispatch at P3 with evaluate-first
    //    acceptance; 4th sets auto_accepted=true, task_id=None, execution_id=None, phase=Queued.
    assert_eq!(MAX_ACTIVE_AUTO_SELF_TASKS, 3);
    let classes = ["hygiene", "doc_drift", "missing_test", "scope"];
    let mut proposals = Vec::new();
    for (i, cls) in classes.iter().enumerate() {
        let ev = make_event(
            (10 + i) as u64,
            EVENT_REVIEW_SHIFT_LEFT,
            "store",
            &format!("defect:{cls}"),
            json!({
                "defect_class": cls,
                "count": 2,
                "threshold": 2,
                "shift_left": true,
                "task_ids": [format!("t-{cls}-1"), format!("t-{cls}-2")],
            }),
            t0 + ((i + 1) as i64) * 1_000,
        );
        let p = sub
            .process_store_event(&store, &sc, &ev, t0 + ((i + 1) as i64) * 1_000)
            .await
            .unwrap()
            .expect("low-risk shift-left proposal emitted");
        assert!(p.auto_accepted, "class {cls} should auto-accept");
        proposals.push(p);
    }

    for (i, p) in proposals.iter().enumerate() {
        let bnode = store.node_get(&p.binding_id).unwrap().unwrap();
        let b: impromptu_flywheel::FlywheelBinding = serde_json::from_value(bnode.body).unwrap();
        assert!(matches!(
            &b.triage_state,
            TriageState::Accepted { accepted_by, .. } if accepted_by == AUTO_TRIAGE_POLICY_ACTOR
        ));
        assert_eq!(b.priority, 3, "shift-left auto binding {i} must clamp to P3");
        assert_eq!(b.execution_phase, ExecutionPhase::Queued);
        if i < 3 {
            let tid = p.task_id.as_deref().expect("first 3 must auto-dispatch");
            assert_eq!(b.execution_id.as_deref(), Some(tid));
            let tnode = store.node_get(tid).unwrap().expect("auto task exists");
            assert_eq!(tnode.body["priority"], 3, "shift-left auto task must clamp to P3");
            assert!(tnode.tags.contains(&"priority:3".to_string()));
            let ac_s = serde_json::to_string(&tnode.body["acceptance"]).unwrap();
            assert!(ac_s.contains("no_code") && ac_s.contains("already_shipped"), "{ac_s}");
            assert!(!tnode.body["description"].as_str().unwrap().contains("Required fix:"));
        } else {
            assert!(
                p.task_id.is_none() && b.execution_id.is_none(),
                "4th shift-left proposal must stay queued while 3 auto self tasks are active"
            );
        }
    }

    // 4. Close 1st active task as archived/duplicate -> pipeline sync_once frees slot and dispatches 4th!
    let tid0 = proposals[0].task_id.as_deref().unwrap();
    let tn0 = store.node_get(tid0).unwrap().unwrap();
    let mut tb0 = tn0.body.clone();
    tb0["status"] = json!("archived");
    tb0["resolution"] = json!("no_code");
    let mut tt0: Vec<String> = tn0.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
    tt0.push("status:archived".into());
    store
        .node_put(
            &sc,
            NodePutReq {
                id: Some(tid0.to_string()),
                tags: tt0,
                body: tb0,
                expected_version: Some(tn0.version),
            },
        )
        .unwrap();

    let pipe = FlywheelPipeline::new(store.clone(), sc.clone(), Arc::new(RwLock::new(cfg)));
    let sync_rep = pipe
        .sync_once(&SyncSourcesReq { source_name: Some("self".into()) })
        .await
        .unwrap();
    assert_eq!(sync_rep.dispatched, 1, "4th queued shift-left binding must dispatch once slot opens");
    let b3: impromptu_flywheel::FlywheelBinding = serde_json::from_value(
        store.node_get(&proposals[3].binding_id).unwrap().unwrap().body,
    )
    .unwrap();
    let tid3 = b3.execution_id.as_deref().expect("4th binding now has execution_id");
    let tn3 = store.node_get(tid3).unwrap().unwrap();
    assert_eq!(tn3.body["priority"], 3);
}

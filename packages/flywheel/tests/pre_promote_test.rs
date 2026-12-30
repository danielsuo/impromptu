//! Deterministic unit and integration tests for the pre-promote worker/agent state-save
//! protocol (`flywheel.pre_promote` / `flywheel.pre_promote.ack`).

use impromptu_core::{Context, Event, EventQueue, Func, Input, Output};
use impromptu_flywheel::config::MAX_PRE_PROMOTE_DRAIN_GRACE_SECS;
use impromptu_flywheel::promote_train::BoxFuture;
use impromptu_flywheel::stage::is_pid_alive;
use impromptu_flywheel::ui_assets::RepoChangedFile;
use impromptu_flywheel::{
    collect_live_active_agents, drain_pre_promote, BatchTier, DiffRangeResult, FlywheelConfig,
    LandingGate, PrePromoteAckEvent, PrePromoteAckStatus, PrePromoteDrainOutcome,
    PrePromoteDrainRequest, PrePromoteEvent, PromoteCmdError, PromoteRunner, PromoteStepOutcome,
    PromoteTrain, SubmitOutcome, SubmitRunner, WorkspaceCleaner,
    ACTION_PRE_PROMOTE_DRAIN_COMPLETE, EVENT_PRE_PROMOTE, EVENT_PRE_PROMOTE_ACK,
    EVENT_TRACE_PROMOTE_TRAIN, PRE_PROMOTE_ACK_NODE, PRE_PROMOTE_DRAIN_NODE,
    PRE_PROMOTE_SCHEMA_VERSION, TARGET_PRE_PROMOTE_ACK, TARGET_PRE_PROMOTE_DRAIN,
};
use impromptu_store::backend::StoreBackend;
use impromptu_store::hooks::{StoreHooks, EVENT_STORE_COMMIT_BEFORE};
use impromptu_store::watcher::StoreWatchFilter;
use impromptu_store::{
    open_store_path, store_caller, Caller, CommitOp, MemoryBackend, Node, NodePutReq, Store,
};
use impromptu_swarm::{
    install_pre_promote_handler, load_pre_promote_checkpoint,
    load_unconsumed_pre_promote_checkpoint, wire_store_agent_lifecycle, with_swarm_watch_defaults,
    PrePromoteConfig, PrePromoteHandle, PrePromoteHandleOutcome, PrePromoteKey, StoreWiringOpts,
    PRE_PROMOTE_RESUME_PREFIX, PRE_PROMOTE_TARGET_PREFIX,
};
use impromptu_core::agent::{TurnDirective, TurnMutation};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn train_test_cfg() -> FlywheelConfig {
    let mut cfg = FlywheelConfig {
        scope_channels: vec!["imp::flywheel".into()],
        ..Default::default()
    };
    cfg.landing.submit_cmd = Some(vec!["mock-submit".into()]);
    cfg.promotion.dev_url = Some("http://127.0.0.1:7701".into());
    cfg.promotion.main_url = Some("http://127.0.0.1:7700".into());
    cfg.promotion.stage_dev_cmd = Some(vec!["mock-stage-dev".into()]);
    cfg.promotion.promote_main_cmd = Some(vec!["mock-promote-main".into()]);
    cfg.promotion.ui_promote_cmd = Some(vec!["mock-ui-promote".into()]);
    cfg.promotion.docs_verify_cmd = Some(vec!["mock-docs-verify".into()]);
    cfg.promotion.auto_bisect = true;
    cfg.promotion.binary_promote_cooldown_secs = 0;
    cfg.promotion.lead_turn_drain_grace_secs = 0;
    cfg
}

fn memory_store() -> Store {
    Store::from_backend_unhooked(Arc::new(MemoryBackend::new()))
}

fn assert_no_background_sources(ctx: &Context) {
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let mut bg = tokio::task::JoinSet::new();
    ctx.spawn_sources(&q, &stop, &mut bg);
    let empty = bg.is_empty();
    stop.cancel();
    bg.abort_all();
    assert!(empty, "pre-promote listener must stay outside ctx.source");
}

fn store_with_flywheel(config: FlywheelConfig) -> Store {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut hooks_ctx = Context::new();
    hooks_ctx.install(&LandingGate::new(config.clone())).unwrap();
    hooks_ctx.install(&WorkspaceCleaner::new(config)).unwrap();
    let hooks = StoreHooks::new("default", backend.clone(), hooks_ctx).unwrap();
    Store::from_backend_unhooked(backend).with_hooks(hooks)
}

fn put_task(store: &Store, id: &str, status: &str, body: Value) {
    let mut b = body.as_object().cloned().unwrap_or_default();
    b.entry("title").or_insert_with(|| json!(id));
    b.insert("status".into(), json!(status));
    b.insert("channel".into(), json!("imp::flywheel"));
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(id.into()),
                tags: vec![
                    "task".into(),
                    "channel:imp::flywheel".into(),
                    format!("status:{status}"),
                ],
                body: Value::Object(b),
                expected_version: None,
            },
        )
        .unwrap();
}

fn put_actor(store: &Store, id: &str, extra_tags: &[&str], meta: Value) {
    let mut tags = vec!["actor".to_string(), "agent".to_string()];
    tags.extend(extra_tags.iter().map(|t| (*t).to_string()));
    store
        .node_put(
            &Caller::new(id),
            NodePutReq {
                id: Some(id.into()),
                tags,
                body: json!({
                    "name": id.strip_prefix("agent:").unwrap_or(id),
                    "kind": "agent",
                    "meta": meta,
                }),
                expected_version: None,
            },
        )
        .unwrap();
}

fn find_dead_pid() -> u32 {
    // Scan high PIDs well above typical Linux pid_max (4_194_304) and confirm via is_pid_alive.
    for pid in (4_194_300u32..4_195_000u32).rev() {
        if !is_pid_alive(pid) {
            return pid;
        }
    }
    panic!("failed to locate an inactive PID");
}

async fn fire_event(ctx: &Context, kind: &str, payload: Value) -> Vec<Output> {
    let mut matching: Vec<_> =
        ctx.funcs.iter().filter(|f| f.on.iter().any(|k| k == kind)).collect();
    matching.sort_by_key(|f| f.priority);
    let snap = Arc::new(ctx.clone());
    let mut outs = Vec::with_capacity(matching.len());
    for (idx, func) in matching.into_iter().enumerate() {
        let inp = Input {
            name: func.name.clone(),
            event: Event::new(kind, payload.clone()),
            seq: (idx + 1) as u64,
            ctx: Some(Arc::clone(&snap)),
            cancel: CancellationToken::new(),
        };
        outs.push(func.invoke(inp, None).await.expect("hook invocation succeeded"));
    }
    outs
}

fn appended_user_messages(outs: &[Output]) -> Vec<String> {
    let mut msgs = Vec::new();
    for out in outs {
        if let Some(dir) = out.extensions.get::<TurnDirective>() {
            for m in &dir.mutations {
                if let TurnMutation::Patch(patch) = m {
                    for msg in &patch.append_messages {
                        if msg.role == "user" {
                            msgs.push(msg.content.clone());
                        }
                    }
                }
            }
        }
    }
    msgs
}

struct StubPromoteHarness {
    store: Store,
    next_diff: Mutex<DiffRangeResult>,
    docs_calls: Mutex<Vec<u64>>,
    ui_calls: Mutex<Vec<u64>>,
    promote_calls: Mutex<Vec<u64>>,
    acks_seen_at_cutover: Mutex<Vec<Vec<String>>>,
    checkpoints_seen_at_cutover: Mutex<Vec<Vec<String>>>,
}

impl StubPromoteHarness {
    fn new(store: Store) -> Arc<Self> {
        Arc::new(Self {
            store,
            next_diff: Mutex::new(DiffRangeResult::default()),
            docs_calls: Mutex::new(Vec::new()),
            ui_calls: Mutex::new(Vec::new()),
            promote_calls: Mutex::new(Vec::new()),
            acks_seen_at_cutover: Mutex::new(Vec::new()),
            checkpoints_seen_at_cutover: Mutex::new(Vec::new()),
        })
    }

    fn set_diff(&self, rev: u64, paths: &[&str]) {
        let files: Vec<RepoChangedFile> =
            paths.iter().map(|p| RepoChangedFile::new(*p, false)).collect();
        *self.next_diff.lock().unwrap() =
            DiffRangeResult { files: files.clone(), per_rev: BTreeMap::from([(rev, files)]) };
    }
}

impl SubmitRunner for StubPromoteHarness {
    fn run_submit<'a>(
        &'a self,
        _task: &'a Node,
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, SubmitOutcome> {
        Box::pin(async { SubmitOutcome::TempFail { error: "unused".into() } })
    }
}

impl PromoteRunner for StubPromoteHarness {
    fn diff_range<'a>(
        &'a self,
        _from_rev: u64,
        _to_rev: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<DiffRangeResult, String>> {
        Box::pin(async move { Ok(self.next_diff.lock().unwrap().clone()) })
    }

    fn verify_docs<'a>(
        &'a self,
        _from_rev: u64,
        to_rev: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            self.docs_calls.lock().unwrap().push(to_rev);
            Ok(json!({ "tier": "docs_only", "to_rev": to_rev }))
        })
    }

    fn promote_ui<'a>(
        &'a self,
        _from_rev: u64,
        to_rev: u64,
        min_binary_cl: u64,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            self.ui_calls.lock().unwrap().push(to_rev);
            Ok(json!({ "tier": "ui_only", "to_rev": to_rev, "min_binary_cl": min_binary_cl }))
        })
    }

    fn verify_canary_rev<'a>(
        &'a self,
        rev: u64,
        _tier: BatchTier,
        _min_binary_cl: u64,
        _tip_task: &'a Node,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move { Ok(json!({ "canary_ok": rev })) })
    }

    fn promote_main_rev<'a>(
        &'a self,
        rev: u64,
        _tier: BatchTier,
        _min_binary_cl: u64,
        _tip_task: &'a Node,
        _batch_cls: &'a [u64],
        _cfg: &'a FlywheelConfig,
    ) -> BoxFuture<'a, Result<Value, PromoteCmdError>> {
        Box::pin(async move {
            let events = self.store.events_since(0, None).unwrap();
            let mut acked = Vec::new();
            let mut ckpts = Vec::new();
            for ev in events {
                if ev.kind == EVENT_PRE_PROMOTE_ACK {
                    let ack = PrePromoteAckEvent::parse(&ev.payload).unwrap();
                    if ack.target_rev == rev {
                        if let Some(ref nid) = ack.checkpoint_node_id {
                            if self.store.node_get(nid).unwrap().is_some() {
                                ckpts.push(nid.clone());
                            }
                        }
                        acked.push(ack.agent_id);
                    }
                }
            }
            acked.sort();
            ckpts.sort();
            self.acks_seen_at_cutover.lock().unwrap().push(acked);
            self.checkpoints_seen_at_cutover.lock().unwrap().push(ckpts);
            self.promote_calls.lock().unwrap().push(rev);
            Ok(json!({ "promoted": rev }))
        })
    }

    fn rollback_main<'a>(&'a self, _cfg: &'a FlywheelConfig) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

fn make_agent_cfg(store: Store, principal: &str, role: &str) -> PrePromoteConfig {
    PrePromoteConfig {
        store: store.as_hooked_backend(),
        principal: principal.to_string(),
        role: role.to_string(),
        scope_kind: None,
        scope_id: String::new(),
        trace_id: String::new(),
        session_id: None,
        workspace_id: None,
        pending_cl: None,
        dirty_scan_timeout: Duration::from_millis(200),
        listen_store: true,
    }
}

#[test]
fn wire_contract_schema_roundtrip_and_config_validation() {
    assert_eq!(PRE_PROMOTE_SCHEMA_VERSION, impromptu_swarm::PRE_PROMOTE_SCHEMA_VERSION);
    assert_eq!(EVENT_PRE_PROMOTE, impromptu_swarm::EVENT_PRE_PROMOTE);
    assert_eq!(EVENT_PRE_PROMOTE_ACK, impromptu_swarm::EVENT_PRE_PROMOTE_ACK);
    assert_eq!(PRE_PROMOTE_DRAIN_NODE, impromptu_swarm::PRE_PROMOTE_DRAIN_NODE);
    assert_eq!(PRE_PROMOTE_ACK_NODE, impromptu_swarm::PRE_PROMOTE_ACK_NODE);
    assert_eq!(TARGET_PRE_PROMOTE_DRAIN, impromptu_swarm::TARGET_PRE_PROMOTE_DRAIN);
    assert_eq!(TARGET_PRE_PROMOTE_ACK, impromptu_swarm::TARGET_PRE_PROMOTE_ACK);

    assert_eq!(
        serde_json::to_value(schemars::schema_for!(PrePromoteEvent)).unwrap(),
        serde_json::to_value(schemars::schema_for!(impromptu_swarm::PrePromoteEvent)).unwrap(),
    );
    assert_eq!(
        serde_json::to_value(schemars::schema_for!(PrePromoteAckStatus)).unwrap(),
        serde_json::to_value(schemars::schema_for!(impromptu_swarm::PrePromoteAckStatus)).unwrap(),
    );
    assert_eq!(
        serde_json::to_value(schemars::schema_for!(PrePromoteAckEvent)).unwrap(),
        serde_json::to_value(schemars::schema_for!(impromptu_swarm::PrePromoteAckEvent)).unwrap(),
    );

    // Cross-crate round-trip + forward-compatible unknown field tolerance.
    let fw_ev = PrePromoteEvent {
        schema_version: 1,
        batch_id: 4,
        target_rev: 1001,
        deadline_ms: 2_000_000,
        emitted_at_ms: 1_985_000,
        active_agents: vec!["agent:lead".into(), "agent:w1".into()],
    };
    let mut raw_ev = serde_json::to_value(&fw_ev).unwrap();
    raw_ev["future_field"] = json!("ignored");
    let sw_ev = impromptu_swarm::PrePromoteEvent::parse(&raw_ev).unwrap();
    assert_eq!(PrePromoteEvent::parse(&serde_json::to_value(&sw_ev).unwrap()).unwrap(), fw_ev);

    let sw_ack = impromptu_swarm::PrePromoteAckEvent {
        schema_version: 1,
        batch_id: 4,
        target_rev: 1001,
        agent_id: "w1".into(),
        status: impromptu_swarm::PrePromoteAckStatus::CheckpointSaved,
        checkpoint_node_id: Some("state:agent:w1:swarm.pre_promote_checkpoint".into()),
        saved_at_ms: 1_986_000,
    };
    let mut raw_ack = serde_json::to_value(&sw_ack).unwrap();
    raw_ack["future_field"] = json!(true);
    let fw_ack = PrePromoteAckEvent::parse(&raw_ack).unwrap();
    assert_eq!(fw_ack.agent_id, "agent:w1");
    assert_eq!(fw_ack.status, PrePromoteAckStatus::CheckpointSaved);
    assert!(raw_ack.get("principal").is_none(), "must not trigger pubsub principal fanout");

    // Boundary rejections.
    for bad in [
        json!({"schema_version": 2, "batch_id": 1, "target_rev": 1, "deadline_ms": 10, "emitted_at_ms": 1}),
        json!({"schema_version": 1, "batch_id": 0, "target_rev": 1, "deadline_ms": 10, "emitted_at_ms": 1}),
        json!({"schema_version": 1, "batch_id": 1, "target_rev": 0, "deadline_ms": 10, "emitted_at_ms": 1}),
        json!({"schema_version": 1, "batch_id": 1, "target_rev": 1, "deadline_ms": 0, "emitted_at_ms": 1}),
    ] {
        assert!(PrePromoteEvent::parse(&bad).is_err(), "flywheel must reject {bad}");
        assert!(impromptu_swarm::PrePromoteEvent::parse(&bad).is_err(), "swarm must reject {bad}");
    }
    for bad_ack in [
        json!({"batch_id": 1, "target_rev": 1, "agent_id": "agent:w1", "status": "checkpoint_saved", "saved_at_ms": 1}),
        json!({"batch_id": 1, "target_rev": 1, "agent_id": "human:owner", "status": "idle", "saved_at_ms": 1}),
        json!({"batch_id": 1, "target_rev": 1, "agent_id": "store", "status": "idle", "saved_at_ms": 1}),
        json!({"batch_id": 1, "target_rev": 1, "agent_id": "", "status": "idle", "saved_at_ms": 1}),
    ] {
        assert!(PrePromoteAckEvent::parse(&bad_ack).is_err(), "flywheel must reject {bad_ack}");
        assert!(
            impromptu_swarm::PrePromoteAckEvent::parse(&bad_ack).is_err(),
            "swarm must reject {bad_ack}"
        );
    }

    // Default swarm StoreWatcher excludes pre-promote control targets.
    let filter = with_swarm_watch_defaults(StoreWatchFilter::default());
    assert!(filter.exclude_target_prefixes.iter().any(|p| p == PRE_PROMOTE_TARGET_PREFIX));
    assert!(TARGET_PRE_PROMOTE_DRAIN.starts_with(PRE_PROMOTE_TARGET_PREFIX));
    assert!(TARGET_PRE_PROMOTE_ACK.starts_with(PRE_PROMOTE_TARGET_PREFIX));

    // Config validation bounds.
    let mut cfg = FlywheelConfig::default();
    assert_eq!(cfg.promotion.pre_promote_drain_grace_secs, 15);
    cfg.promotion.pre_promote_drain_grace_secs = 0;
    cfg.validate().unwrap();
    cfg.promotion.pre_promote_drain_grace_secs = MAX_PRE_PROMOTE_DRAIN_GRACE_SECS;
    cfg.validate().unwrap();
    cfg.promotion.pre_promote_drain_grace_secs = MAX_PRE_PROMOTE_DRAIN_GRACE_SECS + 1;
    assert!(cfg.validate().unwrap_err().contains("pre_promote_drain_grace_secs"));
}

#[tokio::test]
async fn all_active_agents_save_checkpoint_and_ack_for_immediate_cutover() {
    let mut cfg = train_test_cfg();
    cfg.promotion.pre_promote_drain_grace_secs = 30;
    let store = store_with_flywheel(cfg.clone());
    let ws_dir = tempfile::tempdir().unwrap();
    let ws_path = ws_dir.path().display().to_string();

    put_task(
        &store,
        "task-42",
        "in_progress",
        json!({
            "active_form": "Running parser regression suite",
            "steps": ["[x] Read parser", "[~] Run tests"],
            "workspace_path": ws_path,
            "pending_cl": "9001",
        }),
    );
    put_task(&store, "t-prom", "approved", json!({ "submitted_cl": 101 }));

    let my_pid = std::process::id();
    put_actor(
        &store,
        "agent:lead",
        &[],
        json!({
            "pid": my_pid,
            "active_turn": true,
            "active_thread": "post-77",
            "active_node": "post-78",
            "active_wake_seq": 42,
        }),
    );
    put_actor(
        &store,
        "agent:worker-1",
        &["ephemeral_for:task-42"],
        json!({
            "pid": my_pid,
            "active_turn": true,
        }),
    );

    let mut lead_ctx = Context::new();
    let lead_handle =
        install_pre_promote_handler(&mut lead_ctx, make_agent_cfg(store.clone(), "lead", "lead"))
            .unwrap();
    assert_no_background_sources(&lead_ctx);
    fire_event(&lead_ctx, "app.start", json!({})).await;
    fire_event(&lead_ctx, "turn.start", json!({ "turn_id": "turn-lead-1" })).await;
    fire_event(&lead_ctx, "step.start", json!({ "step": 2 })).await;

    let mut w1_ctx = Context::new();
    let mut w1_cfg = make_agent_cfg(store.clone(), "worker-1", "worker");
    w1_cfg.scope_kind = Some("task".into());
    w1_cfg.scope_id = "task-42".into();
    w1_cfg.workspace_id = Some(ws_path.clone());
    let w1_handle = install_pre_promote_handler(&mut w1_ctx, w1_cfg).unwrap();
    fire_event(&w1_ctx, "app.start", json!({})).await;
    fire_event(&w1_ctx, "turn.start", json!({ "turn_id": "turn-w1-1" })).await;
    fire_event(&w1_ctx, "step.start", json!({ "step": 3 })).await;
    fire_event(
        &w1_ctx,
        "tool.call",
        json!({ "id": "call-1", "name": "run_shell_command", "args": { "command": "cargo test" } }),
    )
    .await;

    let harness = StubPromoteHarness::new(store.clone());
    harness.set_diff(101, &["packages/flywheel/src/lib.rs"]);
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::new(RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );

    let started = Instant::now();
    let outcome = train.run_promote_once().await.unwrap();
    let elapsed = started.elapsed();

    assert!(
        matches!(outcome, PromoteStepOutcome::Promoted { target_rev: 101, tier: BatchTier::Binary, .. }),
        "unexpected outcome: {outcome:?}"
    );
    assert!(elapsed < Duration::from_secs(5), "expected early cutover well under 30s, got {elapsed:?}");

    // Both acks and both durable checkpoints existed strictly before promote_main_rev ran.
    assert_eq!(
        harness.acks_seen_at_cutover.lock().unwrap().as_slice(),
        &[vec!["agent:lead".to_string(), "agent:worker-1".to_string()]]
    );
    assert_eq!(
        harness.checkpoints_seen_at_cutover.lock().unwrap().as_slice(),
        &[vec![
            lead_handle.checkpoint_node_id().to_string(),
            w1_handle.checkpoint_node_id().to_string(),
        ]]
    );

    // Non-destructive: neither agent context was cancelled.
    assert!(!lead_ctx.cancel.is_cancelled());
    assert!(!w1_ctx.cancel.is_cancelled());

    let lead_ckpt = load_unconsumed_pre_promote_checkpoint(&store, "agent:lead").unwrap().unwrap();
    assert_eq!(lead_ckpt.target_rev, 101);
    assert_eq!(lead_ckpt.active_thread.as_deref(), Some("post-77"));
    assert_eq!(lead_ckpt.active_node.as_deref(), Some("post-78"));
    assert_eq!(lead_ckpt.active_wake_seq, Some(42));

    let w1_ckpt = load_unconsumed_pre_promote_checkpoint(&store, "agent:worker-1").unwrap().unwrap();
    assert_eq!(w1_ckpt.target_rev, 101);
    assert_eq!(w1_ckpt.batch_id, lead_ckpt.batch_id);
    assert_eq!(w1_ckpt.active_task_id.as_deref(), Some("task-42"));
    assert_eq!(w1_ckpt.checkpoint.workspace_id.as_deref(), Some(ws_path.as_str()));
    assert!(!w1_ckpt.resume_summary.is_empty());
    assert!(w1_ckpt.resume_summary.contains("task-42"));

    let events = store.events_since(0, None).unwrap();
    let trace = events
        .iter()
        .find(|e| {
            e.kind == EVENT_TRACE_PROMOTE_TRAIN
                && e.payload["action"] == ACTION_PRE_PROMOTE_DRAIN_COMPLETE
        })
        .expect("pre_promote_drain_complete trace emitted");
    assert_eq!(trace.payload["outcome"], "all_acked");
    assert_eq!(trace.payload["acked"], json!(["agent:lead", "agent:worker-1"]));
    assert_eq!(trace.payload["timed_out"], json!([]));

    lead_handle.stop();
    w1_handle.stop();
}

#[tokio::test]
async fn wedged_worker_times_out_safely_and_spoofed_ack_is_ignored() {
    let store = memory_store();
    let my_pid = std::process::id();
    put_actor(&store, "agent:w-fast", &[], json!({ "pid": my_pid, "active_turn": true }));
    put_actor(&store, "agent:w-wedged", &[], json!({ "pid": my_pid, "active_turn": true }));

    let mut fast_ctx = Context::new();
    let fast_handle =
        install_pre_promote_handler(&mut fast_ctx, make_agent_cfg(store.clone(), "w-fast", "worker"))
            .unwrap();
    fire_event(&fast_ctx, "app.start", json!({})).await;
    fire_event(&fast_ctx, "turn.start", json!({ "turn_id": "t1" })).await;

    // Emit a spoofed ack (w-fast pretending to be w-wedged) and a stale-rev ack from w-wedged.
    let st_spoof = store.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let spoof = PrePromoteAckEvent {
            schema_version: 1,
            batch_id: 9,
            target_rev: 200,
            agent_id: "agent:w-wedged".into(),
            status: PrePromoteAckStatus::Idle,
            checkpoint_node_id: None,
            saved_at_ms: st_spoof.now_ms(),
        };
        let _ = st_spoof.commit_as(
            &Caller::new("agent:w-fast"),
            &[],
            &[CommitOp::EmitEvent {
                kind: EVENT_PRE_PROMOTE_ACK.into(),
                actor: "agent:w-fast".into(),
                target: TARGET_PRE_PROMOTE_ACK.into(),
                payload: serde_json::to_value(&spoof).unwrap(),
            }],
        );
        let _ = st_spoof.commit_as(
            &Caller::new("agent:w-wedged"),
            &[],
            &[CommitOp::EmitEvent {
                kind: EVENT_PRE_PROMOTE_ACK.into(),
                actor: "agent:w-wedged".into(),
                target: "node:other".into(),
                payload: serde_json::to_value(&spoof).unwrap(),
            }],
        );
        let wrong_rev = PrePromoteAckEvent { target_rev: 199, ..spoof };
        let _ = st_spoof.commit_as(
            &Caller::new("agent:w-wedged"),
            &[],
            &[CommitOp::EmitEvent {
                kind: EVENT_PRE_PROMOTE_ACK.into(),
                actor: "agent:w-wedged".into(),
                target: TARGET_PRE_PROMOTE_ACK.into(),
                payload: serde_json::to_value(&wrong_rev).unwrap(),
            }],
        );
    });

    let caller = Caller::new("human:owner");
    let report = drain_pre_promote(
        PrePromoteDrainRequest {
            store: &store,
            caller: &caller,
            batch_id: 9,
            target_rev: 200,
            grace: Duration::from_millis(220),
            poll_interval: Duration::from_millis(25),
            stop: None,
        },
        || false,
    )
    .await;
    assert_eq!(report.outcome, PrePromoteDrainOutcome::TimedOut);
    assert_eq!(report.acked, vec!["agent:w-fast"]);
    assert_eq!(report.timed_out, vec!["agent:w-wedged"]);
    assert!(report.waited_ms >= 180, "waited_ms={} should honor grace", report.waited_ms);
    fast_handle.stop();

    // End-to-end PromoteTrain still proceeds to promote_main_rev when a worker is wedged.
    let mut cfg = train_test_cfg();
    cfg.promotion.pre_promote_drain_grace_secs = 1;
    let pstore = store_with_flywheel(cfg.clone());
    put_actor(&pstore, "agent:w-stuck", &[], json!({ "pid": my_pid, "active_turn": true }));
    put_task(&pstore, "t-201", "approved", json!({ "submitted_cl": 201 }));
    let harness = StubPromoteHarness::new(pstore.clone());
    harness.set_diff(201, &["packages/swarm/src/lib.rs"]);
    let train = PromoteTrain::with_runners(
        pstore.clone(),
        Caller::new("human:owner"),
        Arc::new(RwLock::new(cfg)),
        harness.clone(),
        harness.clone(),
    );
    let outcome = train.run_promote_once().await.unwrap();
    assert!(matches!(
        outcome,
        PromoteStepOutcome::Promoted { target_rev: 201, tier: BatchTier::Binary, .. }
    ));
    assert_eq!(harness.promote_calls.lock().unwrap().as_slice(), &[201]);
}

#[tokio::test]
async fn dead_pid_offline_and_mid_drain_exit_do_not_block_and_cancel_works() {
    let store = memory_store();
    let my_pid = std::process::id();
    let dead_pid = find_dead_pid();

    put_actor(&store, "agent:dead", &[], json!({ "pid": dead_pid, "active_turn": true }));
    put_actor(&store, "agent:off", &["offline"], json!({ "pid": my_pid, "active_turn": true }));
    put_actor(&store, "agent:ret", &["retired"], json!({ "pid": my_pid, "active_turn": true }));
    put_actor(&store, "agent:ret-meta", &[], json!({ "pid": my_pid, "active_turn": true, "retired": true }));
    put_actor(&store, "agent:paged", &["paged_out"], json!({ "pid": my_pid, "active_turn": true }));
    put_actor(
        &store,
        "agent:lead-f-1",
        &["fork_of:lead"],
        json!({ "pid": my_pid, "active_turn": true, "fork_of": "lead" }),
    );
    put_actor(&store, "agent:idle", &[], json!({ "pid": my_pid, "active_turn": false }));
    put_actor(&store, "agent:live-crash", &[], json!({ "pid": my_pid, "active_turn": true }));
    put_actor(&store, "agent:live-finish", &[], json!({ "pid": my_pid, "active_turn": true }));

    let active = collect_live_active_agents(&store).unwrap();
    let active_vec: Vec<_> = active.into_iter().collect();
    assert_eq!(active_vec, vec!["agent:live-crash", "agent:live-finish"]);

    let caller = Caller::new("human:owner");

    // Pre-emit pause cancels without emitting flywheel.pre_promote.
    let paused = drain_pre_promote(
        PrePromoteDrainRequest {
            store: &store,
            caller: &caller,
            batch_id: 1,
            target_rev: 10,
            grace: Duration::from_secs(10),
            poll_interval: Duration::from_millis(20),
            stop: None,
        },
        || true,
    )
    .await;
    assert_eq!(paused.outcome, PrePromoteDrainOutcome::Cancelled);
    assert!(!store.events_since(0, None).unwrap().iter().any(|e| e.kind == EVENT_PRE_PROMOTE));

    // Grace == 0 emits once and returns Disabled with zero wait.
    let disabled = drain_pre_promote(
        PrePromoteDrainRequest {
            store: &store,
            caller: &caller,
            batch_id: 2,
            target_rev: 11,
            grace: Duration::ZERO,
            poll_interval: Duration::from_millis(20),
            stop: None,
        },
        || false,
    )
    .await;
    assert_eq!(disabled.outcome, PrePromoteDrainOutcome::Disabled);
    assert_eq!(disabled.waited_ms, 0);

    // Mid-drain stop token cancels promptly.
    let stop = CancellationToken::new();
    let stop_clone = stop.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        stop_clone.cancel();
    });
    let cancelled = drain_pre_promote(
        PrePromoteDrainRequest {
            store: &store,
            caller: &caller,
            batch_id: 3,
            target_rev: 12,
            grace: Duration::from_secs(10),
            poll_interval: Duration::from_millis(500),
            stop: Some(&stop),
        },
        || false,
    )
    .await;
    assert_eq!(cancelled.outcome, PrePromoteDrainOutcome::Cancelled);
    assert!(cancelled.waited_ms < 2_000);

    // Mid-drain crash (dead PID) + idle transition exit early with AllDrained.
    let st_bg = store.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        put_actor(&st_bg, "agent:live-crash", &[], json!({ "pid": dead_pid, "active_turn": true }));
        put_actor(&st_bg, "agent:live-finish", &[], json!({ "pid": my_pid, "active_turn": null }));
    });
    let started = Instant::now();
    let report = drain_pre_promote(
        PrePromoteDrainRequest {
            store: &store,
            caller: &caller,
            batch_id: 4,
            target_rev: 13,
            grace: Duration::from_secs(10),
            poll_interval: Duration::from_millis(25),
            stop: None,
        },
        || false,
    )
    .await;
    assert_eq!(report.outcome, PrePromoteDrainOutcome::AllDrained);
    assert_eq!(report.exited_or_idle, vec!["agent:live-crash", "agent:live-finish"]);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn idle_swarm_proceeds_immediately_with_zero_wait() {
    let store = memory_store();
    put_actor(&store, "agent:lead", &[], json!({ "pid": std::process::id(), "active_turn": null }));

    let mut ctx = Context::new();
    let mut cfg = make_agent_cfg(store.clone(), "lead", "lead");
    cfg.listen_store = false;
    let handle = install_pre_promote_handler(&mut ctx, cfg).unwrap();

    let caller = Caller::new("human:owner");
    let started = Instant::now();
    let report = drain_pre_promote(
        PrePromoteDrainRequest {
            store: &store,
            caller: &caller,
            batch_id: 5,
            target_rev: 300,
            grace: Duration::from_secs(30),
            poll_interval: Duration::from_millis(250),
            stop: None,
        },
        || false,
    )
    .await;
    assert_eq!(report.outcome, PrePromoteDrainOutcome::Idle);
    assert_eq!(report.waited_ms, 0);
    assert!(report.active_agents.is_empty());
    assert!(started.elapsed() < Duration::from_secs(1));

    let events = store.events_since(0, None).unwrap();
    let drain_ev = events.iter().find(|e| e.kind == EVENT_PRE_PROMOTE).unwrap();
    assert_eq!(drain_ev.target, TARGET_PRE_PROMOTE_DRAIN);
    let parsed = impromptu_swarm::PrePromoteEvent::parse(&drain_ev.payload).unwrap();
    assert!(parsed.active_agents.is_empty());

    // Idle agent not in active_agents ignores without writing a checkpoint or ack.
    let out = handle.handle_event(&parsed).await.unwrap();
    assert_eq!(out, PrePromoteHandleOutcome::IgnoredInactive);
    assert!(load_pre_promote_checkpoint(&store, "agent:lead").unwrap().is_none());
    assert!(!store.events_since(0, None).unwrap().iter().any(|e| e.kind == EVENT_PRE_PROMOTE_ACK));

    // Idle agent that WAS listed in active_agents (finished right after snapshot) acks idle.
    let mut listed = parsed;
    listed.batch_id = 6;
    listed.active_agents = vec!["agent:lead".into()];
    let out = handle.handle_event(&listed).await.unwrap();
    assert_eq!(out, PrePromoteHandleOutcome::AckedIdle);
    let ack_ev = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == EVENT_PRE_PROMOTE_ACK)
        .unwrap();
    let ack = PrePromoteAckEvent::parse(&ack_ev.payload).unwrap();
    assert_eq!(ack.status, PrePromoteAckStatus::Idle);
    assert_eq!(ack.agent_id, "agent:lead");
}

#[tokio::test]
async fn ui_only_and_docs_only_promotes_emit_zero_pre_promote_events() {
    let mut cfg = train_test_cfg();
    cfg.promotion.pre_promote_drain_grace_secs = 30;
    let store = store_with_flywheel(cfg.clone());
    // Active unresponsive worker: if DocsOnly/UiOnly ever drained, this would stall 30s.
    put_actor(&store, "agent:worker-1", &[], json!({ "pid": std::process::id(), "active_turn": true }));

    let cfg_lock = Arc::new(RwLock::new(cfg));
    let harness = StubPromoteHarness::new(store.clone());
    let train = PromoteTrain::with_runners(
        store.clone(),
        Caller::new("human:owner"),
        Arc::clone(&cfg_lock),
        harness.clone(),
        harness.clone(),
    );

    // 1. DocsOnly
    put_task(&store, "t-doc", "approved", json!({ "submitted_cl": 101 }));
    harness.set_diff(101, &["README.md"]);
    let started = Instant::now();
    let out = train.run_promote_once().await.unwrap();
    assert!(matches!(out, PromoteStepOutcome::Promoted { target_rev: 101, tier: BatchTier::DocsOnly, .. }));
    assert!(started.elapsed() < Duration::from_secs(2));

    // 2. UiOnly
    put_task(&store, "t-ui", "approved", json!({ "submitted_cl": 102 }));
    harness.set_diff(102, &["clients/web/core/app.ts", "clients/web/core/dist/app.js"]);
    let started = Instant::now();
    let out = train.run_promote_once().await.unwrap();
    assert!(matches!(out, PromoteStepOutcome::Promoted { target_rev: 102, tier: BatchTier::UiOnly, .. }));
    assert!(started.elapsed() < Duration::from_secs(2));

    // 3. Canary-only Binary (promote_main_cmd unset) performs no restart -> zero drain event/wait.
    cfg_lock.write().unwrap().promotion.promote_main_cmd = None;
    put_task(&store, "t-canary-only", "approved", json!({ "submitted_cl": 103 }));
    harness.set_diff(103, &["packages/flywheel/src/lib.rs"]);
    let started = Instant::now();
    let out = train.run_promote_once().await.unwrap();
    assert!(matches!(out, PromoteStepOutcome::Promoted { target_rev: 103, tier: BatchTier::Binary, .. }));
    assert!(started.elapsed() < Duration::from_secs(2));

    let events = store.events_since(0, None).unwrap();
    assert_eq!(events.iter().filter(|e| e.kind == EVENT_PRE_PROMOTE).count(), 0);
    assert_eq!(events.iter().filter(|e| e.kind == EVENT_PRE_PROMOTE_ACK).count(), 0);

    // 4. Binary with promote_main_cmd configured emits exactly one pre-promote event.
    {
        let mut g = cfg_lock.write().unwrap();
        g.promotion.promote_main_cmd = Some(vec!["mock-promote-main".into()]);
        g.promotion.pre_promote_drain_grace_secs = 0;
    }
    put_task(&store, "t-bin", "approved", json!({ "submitted_cl": 104 }));
    harness.set_diff(104, &["packages/flywheel/src/lib.rs"]);
    let out = train.run_promote_once().await.unwrap();
    assert!(matches!(out, PromoteStepOutcome::Promoted { target_rev: 104, tier: BatchTier::Binary, .. }));
    let events = store.events_since(0, None).unwrap();
    assert_eq!(events.iter().filter(|e| e.kind == EVENT_PRE_PROMOTE).count(), 1);
}

#[tokio::test]
async fn checkpoint_idempotency_and_post_restart_resume_over_sqlite() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("store.db");
    let ws_dir = tmp.path().join("ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let ws_path = ws_dir.display().to_string();

    // Verify production wire_store_agent_lifecycle installs PrePromoteHandle without adding a
    // background source when force_keep_alive_watch is false, and forks strip it.
    {
        struct OpenPathHost;
        impl impromptu_swarm::SwarmStoreHost for OpenPathHost {
            fn open_wired_attachment(
                &self,
                req: &impromptu_swarm::WireAttachmentOpenReq<'_>,
            ) -> Result<Arc<dyn impromptu_store::StoreBackend>, String> {
                let impromptu_core::state::StoreTarget::Sqlite(p) = req.target else {
                    unreachable!("expected file target");
                };
                Ok(open_store_path(p)?.as_hooked_backend())
            }
            fn register_wired_context(
                &self,
                _ctx: &mut Context,
                attached: Vec<impromptu_swarm::WiredAttachmentSpec>,
            ) -> Result<(Arc<dyn impromptu_core::state::TurnStoreResolver>, String), String> {
                let first = attached.into_iter().next().expect("primary attachment");
                let alias = first.alias.clone();
                let router = impromptu_store::StoreRouter::new(
                    Store::from_backend_unhooked(first.backend),
                    first.default_caller,
                );
                Ok((Arc::new(router), alias))
            }
        }
        let mut wired_ctx = Context::new();
        let _wired = wire_store_agent_lifecycle(
            &mut wired_ctx,
            StoreWiringOpts {
                store_override: Some(db_path.as_path()),
                store_host: Some(Arc::new(OpenPathHost)),
                principal: Some("worker-99"),
                role: Some("worker"),
                force_keep_alive_watch: false,
                ..StoreWiringOpts::default()
            },
        )
        .unwrap();
        assert!(wired_ctx.extensions.get::<PrePromoteHandle>().is_some());
        assert_no_background_sources(&wired_ctx);
        let forked = wired_ctx.fork();
        assert!(forked.extensions.get::<PrePromoteHandle>().is_none());
        assert!(!forked.funcs.iter().any(|f| f.name.starts_with("swarm.pre_promote.")));
    }

    let open_store = || open_store_path(&db_path).unwrap();
    let store1 = open_store();
    put_task(
        &store1,
        "task-99",
        "in_progress",
        json!({
            "active_form": "Patching checkpoint resume",
            "steps": ["[x] Inspect", "[~] Patch"],
            "workspace_path": ws_path,
        }),
    );
    put_actor(
        &store1,
        "agent:worker-99",
        &["ephemeral_for:task-99"],
        json!({ "pid": std::process::id(), "active_turn": true }),
    );

    let mut ctx1 = Context::new();
    let mut cfg1 = make_agent_cfg(store1.clone(), "worker-99", "worker");
    cfg1.scope_kind = Some("task".into());
    cfg1.scope_id = "task-99".into();
    cfg1.workspace_id = Some(ws_path.clone());
    cfg1.listen_store = false;
    let h1 = install_pre_promote_handler(&mut ctx1, cfg1).unwrap();
    let node_id = h1.checkpoint_node_id().to_string();

    let now = store1.now_ms();
    let ev_500 = impromptu_swarm::PrePromoteEvent {
        schema_version: 1,
        batch_id: 7,
        target_rev: 500,
        deadline_ms: now + 60_000,
        emitted_at_ms: now,
        active_agents: vec!["agent:worker-99".into()],
    };
    let saved = h1.handle_event(&ev_500).await.unwrap();
    assert_eq!(saved, PrePromoteHandleOutcome::CheckpointSaved { node_id: node_id.clone() });
    let ver1 = store1.node_get(&node_id).unwrap().unwrap().version;
    let ack_count = |st: &Store| {
        st.events_since(0, None).unwrap().into_iter().filter(|e| e.kind == EVENT_PRE_PROMOTE_ACK).count()
    };
    assert_eq!(ack_count(&store1), 1);

    // Same-instance first turn.start must NOT inject its own checkpoint.
    let same_outs = fire_event(&ctx1, "turn.start", json!({ "turn_id": "turn-1" })).await;
    assert!(appended_user_messages(&same_outs).is_empty());

    // Duplicate (7, 500) and expired (8, 501) are no-ops.
    assert_eq!(h1.handle_event(&ev_500).await.unwrap(), PrePromoteHandleOutcome::IgnoredDuplicate);
    let expired = impromptu_swarm::PrePromoteEvent {
        batch_id: 8,
        target_rev: 501,
        deadline_ms: now - 1_000,
        ..ev_500.clone()
    };
    assert_eq!(h1.handle_event(&expired).await.unwrap(), PrePromoteHandleOutcome::IgnoredExpired);
    assert_eq!(store1.node_get(&node_id).unwrap().unwrap().version, ver1);
    assert_eq!(ack_count(&store1), 1);

    // Also persist ev_500 on the Store bus before restart so boot_head_seq skips it.
    store1
        .commit_as(
            &Caller::new("human:owner"),
            &[],
            &[CommitOp::EmitEvent {
                kind: EVENT_PRE_PROMOTE.into(),
                actor: "human:owner".into(),
                target: TARGET_PRE_PROMOTE_DRAIN.into(),
                payload: serde_json::to_value(&ev_500).unwrap(),
            }],
        )
        .unwrap();
    fire_event(&ctx1, "app.shutdown", json!({})).await;
    drop(ctx1);
    drop(store1);

    // Restart #1: fresh Store handle reopened from disk + fresh instance.
    let store2 = open_store();
    let mut ctx2 = Context::new();
    let cfg2 = make_agent_cfg(store2.clone(), "worker-99", "worker");
    let h2 = install_pre_promote_handler(&mut ctx2, cfg2).unwrap();
    fire_event(&ctx2, "app.start", json!({})).await;

    // Late duplicate (7, 500) after restart emits zero spurious acks and does not rewrite.
    assert_eq!(h2.handle_event(&ev_500).await.unwrap(), PrePromoteHandleOutcome::IgnoredDuplicate);
    assert_eq!(store2.node_get(&node_id).unwrap().unwrap().version, ver1);
    assert_eq!(ack_count(&store2), 1);

    // First turn.start injects the durable checkpoint resume brief.
    let outs = fire_event(&ctx2, "turn.start", json!({ "turn_id": "turn-2" })).await;
    let injected = appended_user_messages(&outs);
    assert_eq!(injected.len(), 1, "expected exactly 1 resume brief, got {injected:?}");
    let brief = &injected[0];
    assert!(brief.starts_with(PRE_PROMOTE_RESUME_PREFIX), "brief={brief}");
    assert!(brief.contains("task-99"), "brief={brief}");
    assert!(brief.contains(&ws_path), "brief={brief}");
    assert!(brief.contains("500"), "brief={brief}");
    assert!(brief.contains("Patching checkpoint resume"), "brief={brief}");

    // Second turn.start in the same instance does not double-inject.
    let outs2 = fire_event(&ctx2, "turn.start", json!({ "turn_id": "turn-3" })).await;
    assert!(appended_user_messages(&outs2).is_empty());

    // Aborted turn.done keeps checkpoint unconsumed.
    fire_event(&ctx2, "turn.done", json!({ "status": "completed", "force_stop": true })).await;
    fire_event(&ctx2, "turn.done", json!({ "status": "error" })).await;
    assert!(load_unconsumed_pre_promote_checkpoint(&store2, "agent:worker-99").unwrap().is_some());

    // Clean turn.done marks consumed while preserving (7, 500) idempotency key.
    fire_event(&ctx2, "turn.done", json!({ "status": "completed" })).await;
    assert!(load_unconsumed_pre_promote_checkpoint(&store2, "agent:worker-99").unwrap().is_none());
    let consumed = load_pre_promote_checkpoint(&store2, "agent:worker-99").unwrap().unwrap();
    assert!(consumed.is_consumed());
    assert!(consumed.has_acked(PrePromoteKey { batch_id: 7, target_rev: 500 }));
    h2.stop();
    drop(ctx2);
    drop(store2);

    // Restart #2: consumed checkpoint is not injected; (7, 500) stays deduped; bisect (7, 499) saves.
    let store3 = open_store();
    let mut ctx3 = Context::new();
    let mut cfg3 = make_agent_cfg(store3.clone(), "worker-99", "worker");
    cfg3.listen_store = false;
    let h3 = install_pre_promote_handler(&mut ctx3, cfg3).unwrap();
    let outs3 = fire_event(&ctx3, "turn.start", json!({ "turn_id": "turn-4" })).await;
    assert!(appended_user_messages(&outs3).is_empty());
    assert_eq!(h3.handle_event(&ev_500).await.unwrap(), PrePromoteHandleOutcome::IgnoredDuplicate);

    let ev_bisect = impromptu_swarm::PrePromoteEvent { target_rev: 499, ..ev_500 };
    assert_eq!(
        h3.handle_event(&ev_bisect).await.unwrap(),
        PrePromoteHandleOutcome::CheckpointSaved { node_id }
    );
    assert_eq!(ack_count(&store3), 2);
    assert!(load_unconsumed_pre_promote_checkpoint(&store3, "agent:worker-99").unwrap().is_some());

    // Surviving agent finishing its turn cleanly clears its own saved_in_turn checkpoint.
    fire_event(&ctx3, "turn.done", json!({ "status": "completed" })).await;
    assert!(load_unconsumed_pre_promote_checkpoint(&store3, "agent:worker-99").unwrap().is_none());
}

#[tokio::test]
async fn spoofed_drain_event_is_ignored_and_does_not_poison_real_drain() {
    let store = memory_store();
    put_actor(
        &store,
        "agent:worker-1",
        &[],
        json!({ "pid": std::process::id(), "active_turn": true }),
    );

    let mut ctx = Context::new();
    let handle =
        install_pre_promote_handler(&mut ctx, make_agent_cfg(store.clone(), "worker-1", "worker"))
            .unwrap();
    fire_event(&ctx, "app.start", json!({})).await;
    fire_event(&ctx, "turn.start", json!({ "turn_id": "t-1" })).await;

    let now = store.now_ms();
    let spoof_payload = serde_json::to_value(PrePromoteEvent {
        schema_version: 1,
        batch_id: 12,
        target_rev: 700,
        deadline_ms: now + 60_000,
        emitted_at_ms: now,
        active_agents: vec!["agent:worker-1".into()],
    })
    .unwrap();

    // Wrong-target drain from a privileged caller, plus canonical-target drain from an
    // unprivileged agent:* caller (which wakes the listener and must not poison (12, 700)).
    store
        .commit_as(
            &Caller::new("human:owner"),
            &[],
            &[CommitOp::EmitEvent {
                kind: EVENT_PRE_PROMOTE.into(),
                actor: "human:owner".into(),
                target: "node:other".into(),
                payload: spoof_payload.clone(),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &Caller::new("agent:rogue"),
            &[],
            &[CommitOp::EmitEvent {
                kind: EVENT_PRE_PROMOTE.into(),
                actor: "agent:rogue".into(),
                target: TARGET_PRE_PROMOTE_DRAIN.into(),
                payload: spoof_payload,
            }],
        )
        .unwrap();

    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(load_pre_promote_checkpoint(&store, "agent:worker-1").unwrap().is_none());
    assert!(!store.events_since(0, None).unwrap().iter().any(|e| e.kind == EVENT_PRE_PROMOTE_ACK));

    // Real drain for the exact same (12, 700) from human:owner succeeds immediately.
    let human = Caller::new("human:owner");
    let r1 = drain_pre_promote(
        PrePromoteDrainRequest {
            store: &store,
            caller: &human,
            batch_id: 12,
            target_rev: 700,
            grace: Duration::from_secs(10),
            poll_interval: Duration::from_millis(25),
            stop: None,
        },
        || false,
    )
    .await;
    assert_eq!(r1.outcome, PrePromoteDrainOutcome::AllAcked);
    assert_eq!(r1.acked, vec!["agent:worker-1"]);
    assert!(r1.waited_ms < 3_000);
    let ckpt1 = load_unconsumed_pre_promote_checkpoint(&store, "agent:worker-1").unwrap().unwrap();
    assert_eq!((ckpt1.batch_id, ckpt1.target_rev), (12, 700));

    // Real drain from the internal `store` principal is also accepted.
    let st_caller = store_caller();
    let r2 = drain_pre_promote(
        PrePromoteDrainRequest {
            store: &store,
            caller: &st_caller,
            batch_id: 13,
            target_rev: 701,
            grace: Duration::from_secs(10),
            poll_interval: Duration::from_millis(25),
            stop: None,
        },
        || false,
    )
    .await;
    assert_eq!(r2.outcome, PrePromoteDrainOutcome::AllAcked);
    assert_eq!(r2.acked, vec!["agent:worker-1"]);
    assert!(r2.waited_ms < 3_000);

    handle.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clean_turn_done_racing_inflight_save_marks_checkpoint_consumed() {
    // Branch A: clean turn.done lands AFTER snapshot_live() and BEFORE commit_checkpoint_and_ack.
    // Hold the single preflight checkpoint Store read behind a bounded barrier so turn.done always
    // executes before `completed_before_commit` is evaluated, guaranteeing a single-commit consume
    // (`version == 1`) while still emitting the ack.
    {
        use impromptu_store::{
            CommitError, CommitResult, Handle, Precondition, StoreRead, StoreReadResult,
            StoreSubscription, TableSchema,
        };

        struct GateState {
            armed_node_id: Option<String>,
            entered: bool,
            released: bool,
        }

        struct PreflightReadGate {
            state: Mutex<GateState>,
            cv: Condvar,
            entered_notify: tokio::sync::Notify,
        }

        struct GateReleaseGuard(Arc<PreflightReadGate>);

        impl Drop for GateReleaseGuard {
            fn drop(&mut self) {
                self.0.release();
            }
        }

        impl PreflightReadGate {
            fn new() -> Self {
                Self {
                    state: Mutex::new(GateState {
                        armed_node_id: None,
                        entered: false,
                        released: false,
                    }),
                    cv: Condvar::new(),
                    entered_notify: tokio::sync::Notify::new(),
                }
            }

            fn arm_once(self: &Arc<Self>, node_id: &str) -> GateReleaseGuard {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.armed_node_id = Some(node_id.to_string());
                st.entered = false;
                st.released = false;
                GateReleaseGuard(Arc::clone(self))
            }

            fn release(&self) {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.armed_node_id = None;
                st.released = true;
                self.cv.notify_all();
            }

            fn maybe_hold(&self, node_id: &str) {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.armed_node_id.as_deref() != Some(node_id) {
                    return;
                }
                st.armed_node_id = None;
                st.entered = true;
                self.entered_notify.notify_waiters();
                let deadline = Instant::now() + Duration::from_secs(10);
                while !st.released {
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    let (next, res) = self
                        .cv
                        .wait_timeout(st, rem)
                        .unwrap_or_else(|e| e.into_inner());
                    st = next;
                    if res.timed_out() {
                        break;
                    }
                }
            }

            async fn wait_entered(&self, timeout: Duration) {
                tokio::time::timeout(timeout, async {
                    loop {
                        let notified = self.entered_notify.notified();
                        tokio::pin!(notified);
                        notified.as_mut().enable();
                        if self.state.lock().unwrap_or_else(|e| e.into_inner()).entered {
                            return;
                        }
                        notified.await;
                    }
                })
                .await
                .expect("handle_event preflight read entered gate before timeout");
            }
        }

        struct GatedPreflightBackend {
            inner: Arc<MemoryBackend>,
            gate: Arc<PreflightReadGate>,
        }

        impl StoreBackend for GatedPreflightBackend {
            fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(schema)
            }

            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                self.inner.commit(pre, ops)
            }

            fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
                if let StoreRead::Node { ref id } = req {
                    self.gate.maybe_hold(id);
                }
                self.inner.read(req)
            }

            fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(handles)
            }

            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
        }

        let gate = Arc::new(PreflightReadGate::new());
        let backend: Arc<dyn StoreBackend> = Arc::new(GatedPreflightBackend {
            inner: Arc::new(MemoryBackend::new()),
            gate: Arc::clone(&gate),
        });
        let store = Store::from_backend_unhooked(backend);
        put_actor(
            &store,
            "agent:lead",
            &[],
            json!({ "pid": std::process::id(), "active_turn": true }),
        );
        let mut ctx = Context::new();
        let mut cfg = make_agent_cfg(store.clone(), "lead", "lead");
        cfg.listen_store = false;
        let handle = install_pre_promote_handler(&mut ctx, cfg).unwrap();
        fire_event(&ctx, "turn.start", json!({ "turn_id": "t-a" })).await;

        let now = store.now_ms();
        let ev = impromptu_swarm::PrePromoteEvent {
            schema_version: 1,
            batch_id: 20,
            target_rev: 800,
            deadline_ms: now + 60_000,
            emitted_at_ms: now,
            active_agents: vec!["agent:lead".into()],
        };
        let node_id = handle.checkpoint_node_id().to_string();
        let gate_guard = gate.arm_once(&node_id);
        let h_save = handle.clone();
        let save_task = tokio::spawn(async move { h_save.handle_event(&ev).await });

        gate.wait_entered(Duration::from_secs(10)).await;
        fire_event(&ctx, "turn.done", json!({ "status": "completed" })).await;
        drop(gate_guard);

        let out = tokio::time::timeout(Duration::from_secs(10), save_task)
            .await
            .expect("handle_event finished")
            .unwrap()
            .unwrap();
        assert_eq!(out, PrePromoteHandleOutcome::CheckpointSaved { node_id: node_id.clone() });
        assert_eq!(store.node_get(&node_id).unwrap().unwrap().version, 1);
        assert!(load_unconsumed_pre_promote_checkpoint(&store, "agent:lead").unwrap().is_none());
        let rec = load_pre_promote_checkpoint(&store, "agent:lead").unwrap().unwrap();
        assert!(rec.saved_at_ms > 0);
        assert_eq!(rec.consumed_at_ms, Some(rec.saved_at_ms));
        assert!(rec.has_acked(PrePromoteKey { batch_id: 20, target_rev: 800 }));
        assert_eq!(
            store
                .events_since(0, None)
                .unwrap()
                .iter()
                .filter(|e| e.kind == EVENT_PRE_PROMOTE_ACK)
                .count(),
            1
        );
    }

    // Branch B: clean turn.done lands WHILE commit_checkpoint_and_ack is executing (after the
    // record was built with consumed_at_ms: None, before saved_in_turn would be set).
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut hooks_ctx = Context::new();
    {
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        let armed = Arc::clone(&armed);
        hooks_ctx.func(Func::on("gate_pre_promote_ack", [EVENT_STORE_COMMIT_BEFORE], move |inp, _| {
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            let armed = Arc::clone(&armed);
            async move {
                let is_ack = inp.event.payload["ops"].to_string().contains(EVENT_PRE_PROMOTE_ACK);
                if is_ack && armed.swap(false, std::sync::atomic::Ordering::AcqRel) {
                    entered.notify_one();
                    release.notified().await;
                }
                Ok(Output::default())
            }
        }));
    }
    let hooks = StoreHooks::new("default", Arc::clone(&backend), hooks_ctx).unwrap();
    let store = Store::from_backend_unhooked(backend).with_hooks(hooks);
    put_actor(&store, "agent:lead", &[], json!({ "pid": std::process::id(), "active_turn": true }));

    let mut ctx = Context::new();
    let mut cfg = make_agent_cfg(store.clone(), "lead", "lead");
    cfg.listen_store = false;
    let handle = install_pre_promote_handler(&mut ctx, cfg).unwrap();
    fire_event(&ctx, "turn.start", json!({ "turn_id": "t-b" })).await;

    let now = store.now_ms();
    let ev = impromptu_swarm::PrePromoteEvent {
        schema_version: 1,
        batch_id: 21,
        target_rev: 801,
        deadline_ms: now + 60_000,
        emitted_at_ms: now,
        active_agents: vec!["agent:lead".into()],
    };
    let h_save = handle.clone();
    let save_task = tokio::spawn(async move { h_save.handle_event(&ev).await });

    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("handle_event entered commit_checkpoint_and_ack");

    // Clean turn.done runs while saved_in_turn is still None.
    fire_event(&ctx, "turn.done", json!({ "status": "completed" })).await;
    release.notify_one();

    let out = tokio::time::timeout(Duration::from_secs(5), save_task)
        .await
        .expect("handle_event finished")
        .unwrap()
        .unwrap();
    assert_eq!(
        out,
        PrePromoteHandleOutcome::CheckpointSaved {
            node_id: handle.checkpoint_node_id().to_string(),
        }
    );
    assert_eq!(
        store
            .events_since(0, None)
            .unwrap()
            .iter()
            .filter(|e| e.kind == EVENT_PRE_PROMOTE_ACK)
            .count(),
        1
    );
    assert!(load_unconsumed_pre_promote_checkpoint(&store, "agent:lead").unwrap().is_none());
    let rec = load_pre_promote_checkpoint(&store, "agent:lead").unwrap().unwrap();
    assert!(rec.is_consumed());
    assert!(rec.consumed_at_ms.unwrap() >= rec.saved_at_ms);
    assert!(rec.has_acked(PrePromoteKey { batch_id: 21, target_rev: 801 }));

    // A restarted instance must NOT false-resume the already-completed turn.
    let mut ctx2 = Context::new();
    let mut cfg2 = make_agent_cfg(store.clone(), "lead", "lead");
    cfg2.listen_store = false;
    let _h2 = install_pre_promote_handler(&mut ctx2, cfg2).unwrap();
    let outs = fire_event(&ctx2, "turn.start", json!({ "turn_id": "t-next" })).await;
    assert!(appended_user_messages(&outs).is_empty());
}

#[tokio::test]
async fn scoped_principal_sees_pre_promote_drain_and_ack_events() {
    use impromptu_store::{
        connect_in_process_authenticated_for_test, mint_store_auth_token, EventFilter, EventQuery,
        MemoryStoreServerOpener, SharedStoreOpener, StoreEvent, StoreOpenParams, StoreRead,
        StoreReadResult, StoreServerAuth, StoreServerOpener, StoreSessionAuth,
    };
    use std::collections::HashMap;

    // 1. Direct `is_event_visible` + `execute_read` for drain, idle ack, and checkpoint-saved ack
    //    when neither virtual target node (`promote.drain`, `promote.ack`) exists in the Store.
    let store = memory_store();
    put_actor(
        &store,
        "agent:w-idle",
        &[],
        json!({ "pid": std::process::id(), "active_turn": null }),
    );
    let caller = Caller::new("human:owner");
    let report = drain_pre_promote(
        PrePromoteDrainRequest {
            store: &store,
            caller: &caller,
            batch_id: 30,
            target_rev: 900,
            grace: Duration::from_secs(30),
            poll_interval: Duration::from_millis(50),
            stop: None,
        },
        || false,
    )
    .await;
    assert_eq!(report.outcome, PrePromoteDrainOutcome::Idle);
    assert!(store.node_get(PRE_PROMOTE_DRAIN_NODE).unwrap().is_none());
    assert!(store.node_get(PRE_PROMOTE_ACK_NODE).unwrap().is_none());

    let mut idle_ctx = Context::new();
    let mut idle_cfg = make_agent_cfg(store.clone(), "w-idle", "worker");
    idle_cfg.listen_store = false;
    let idle_handle = install_pre_promote_handler(&mut idle_ctx, idle_cfg).unwrap();
    let now = store.now_ms();
    let idle_out = idle_handle
        .handle_event(&impromptu_swarm::PrePromoteEvent {
            schema_version: PRE_PROMOTE_SCHEMA_VERSION,
            batch_id: 31,
            target_rev: 901,
            deadline_ms: now + 60_000,
            emitted_at_ms: now,
            active_agents: vec!["agent:w-idle".into()],
        })
        .await
        .unwrap();
    assert_eq!(idle_out, PrePromoteHandleOutcome::AckedIdle);

    let mut active_ctx = Context::new();
    let mut active_cfg = make_agent_cfg(store.clone(), "w-active", "worker");
    active_cfg.listen_store = false;
    let active_handle = install_pre_promote_handler(&mut active_ctx, active_cfg).unwrap();
    fire_event(&active_ctx, "turn.start", json!({ "turn_id": "t-scoped" })).await;
    let save_out = active_handle
        .handle_event(&impromptu_swarm::PrePromoteEvent {
            schema_version: PRE_PROMOTE_SCHEMA_VERSION,
            batch_id: 32,
            target_rev: 902,
            deadline_ms: now + 60_000,
            emitted_at_ms: now,
            active_agents: vec!["agent:w-active".into()],
        })
        .await
        .unwrap();
    assert!(matches!(save_out, PrePromoteHandleOutcome::CheckpointSaved { .. }));

    let observer_pol =
        StoreSessionAuth::for_principal(StoreServerAuth::unarmed(), "agent:observer")
            .unwrap()
            .read_policy();
    let raw_events = store.events_since(0, None).unwrap();
    let drain_ev = raw_events.iter().find(|e| e.kind == EVENT_PRE_PROMOTE).unwrap();
    assert_eq!(drain_ev.payload.get("visibility"), Some(&json!([])));
    assert!(impromptu_swarm::PrePromoteEvent::parse(&drain_ev.payload).is_ok());
    assert!(observer_pol
        .is_event_visible(store.backend().as_ref(), drain_ev, &mut HashMap::new())
        .unwrap());

    let ack_evs: Vec<_> = raw_events.iter().filter(|e| e.kind == EVENT_PRE_PROMOTE_ACK).collect();
    assert_eq!(ack_evs.len(), 2);
    let mut statuses = Vec::new();
    for ev in &ack_evs {
        assert_eq!(ev.payload.get("visibility"), Some(&json!([])));
        assert!(observer_pol
            .is_event_visible(store.backend().as_ref(), ev, &mut HashMap::new())
            .unwrap());
        statuses.push(PrePromoteAckEvent::parse(&ev.payload).unwrap().status);
    }
    assert_eq!(statuses, vec![PrePromoteAckStatus::Idle, PrePromoteAckStatus::CheckpointSaved]);

    // Metadata-less events targeting `node:promote.drain` still fail closed (no Store allowlist).
    let legacy_drain = StoreEvent {
        seq: 999,
        kind: EVENT_PRE_PROMOTE.into(),
        actor: "human:owner".into(),
        target: TARGET_PRE_PROMOTE_DRAIN.into(),
        payload: json!({
            "schema_version": PRE_PROMOTE_SCHEMA_VERSION,
            "batch_id": 33,
            "target_rev": 903,
            "deadline_ms": now + 60_000,
            "emitted_at_ms": now,
        }),
        created_at: now,
        client_op_id: None,
    };
    assert!(!observer_pol
        .is_event_visible(store.backend().as_ref(), &legacy_drain, &mut HashMap::new())
        .unwrap());

    let queried = match observer_pol
        .execute_read(
            store.backend().as_ref(),
            StoreRead::EventsQuery {
                query: EventQuery {
                    since_seq: 0,
                    any_of: vec![EventFilter {
                        kinds: vec![EVENT_PRE_PROMOTE.into(), EVENT_PRE_PROMOTE_ACK.into()],
                        ..Default::default()
                    }],
                    limit: Some(10),
                    ..Default::default()
                },
            },
        )
        .unwrap()
    {
        StoreReadResult::Events(evs) => evs,
        other => panic!("expected Events, got {other:?}"),
    };
    assert_eq!(
        queried.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
        vec![EVENT_PRE_PROMOTE, EVENT_PRE_PROMOTE_ACK, EVENT_PRE_PROMOTE_ACK]
    );

    // 2. End-to-end authenticated scoped-RPC child receives `flywheel.pre_promote` over watch,
    //    saves its checkpoint, and acks before the drain grace deadline.
    let secret = [0x42u8; 32];
    let scope = "pre-promote-rpc";
    let srv_auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target(":memory:");
    let admin_tok: String = secret.iter().map(|b| format!("{b:02x}")).collect();
    let child_tok = mint_store_auth_token(&secret, Some(scope), "agent:worker-rpc").unwrap();
    let opener: Arc<dyn StoreServerOpener> =
        Arc::new(SharedStoreOpener::new(MemoryStoreServerOpener));
    let (admin_rpc, child_rpc) = tokio::task::spawn_blocking(move || {
        let admin = Store::from_backend(Arc::new(
            connect_in_process_authenticated_for_test(
                Arc::clone(&opener),
                srv_auth.clone(),
                Some(admin_tok),
                StoreOpenParams { target: ":memory:".into(), ..Default::default() },
            )
            .unwrap(),
        ));
        let child = Store::from_backend(Arc::new(
            connect_in_process_authenticated_for_test(
                opener,
                srv_auth,
                Some(child_tok),
                StoreOpenParams { target: ":memory:".into(), ..Default::default() },
            )
            .unwrap(),
        ));
        (admin, child)
    })
    .await
    .unwrap();

    let admin_seed = admin_rpc.clone();
    tokio::task::spawn_blocking(move || {
        put_actor(
            &admin_seed,
            "agent:worker-rpc",
            &[],
            json!({ "pid": std::process::id(), "active_turn": true }),
        );
    })
    .await
    .unwrap();

    let mut rpc_ctx = Context::new();
    let rpc_handle = install_pre_promote_handler(
        &mut rpc_ctx,
        make_agent_cfg(child_rpc.clone(), "worker-rpc", "worker"),
    )
    .unwrap();
    fire_event(&rpc_ctx, "app.start", json!({})).await;
    fire_event(&rpc_ctx, "turn.start", json!({ "turn_id": "t-rpc-1" })).await;

    let rpc_report = drain_pre_promote(
        PrePromoteDrainRequest {
            store: &admin_rpc,
            caller: &caller,
            batch_id: 40,
            target_rev: 950,
            grace: Duration::from_secs(5),
            poll_interval: Duration::from_millis(25),
            stop: None,
        },
        || false,
    )
    .await;
    assert_eq!(rpc_report.outcome, PrePromoteDrainOutcome::AllAcked);
    assert_eq!(rpc_report.acked, vec!["agent:worker-rpc"]);

    let ckpt = tokio::task::spawn_blocking(move || {
        load_unconsumed_pre_promote_checkpoint(&child_rpc, "agent:worker-rpc").unwrap()
    })
    .await
    .unwrap()
    .expect("scoped RPC child saved checkpoint");
    assert_eq!(ckpt.batch_id, 40);
    assert_eq!(ckpt.target_rev, 950);
    rpc_handle.stop();
}

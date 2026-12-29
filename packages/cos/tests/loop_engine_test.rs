//! Behavioral tests for CoS C2 structured event-loop engine, `CosProtocol`,
//! single multiplexed pump, `PauseForHuman` -> `cos.draft` + `inbox` +
//! `agent_command` + `verify_one_way_approval`, and `cos/control`
//! (`EC-1`, `EC-3`, `EC-4`, `EC-6`, `EC-8`, and the §4.4 `T0`–`T9` trace).

use impromptu_core::pkg::TrustRing;
use impromptu_core::protocol::Action;
use impromptu_core::state::{
    CommitError, CommitMeta, CommitOp, CommitProvenance, OpStatusKind, Precondition, StoreRead,
    StoreReadResult, AGENT_COMMAND_KIND, EDGE_COMMAND_ASSIGNED_TO, E_EXECUTION_UNKNOWN,
    LEASE_NODE_KIND,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::types::{IfcLabel, TrustClass};
use impromptu_cos::{
    handle_cos_control, is_maintenance_draining, read_cos_scope_policy, reconcile_catalog,
    validate_agent_step_tools, ActingMode, ActuateDraftRequest, ActuateOutput, AgentContextMode,
    AgentStep, AgentStepRequest, CausationMeta, ContributorSource, CosAgentToolPolicy,
    CosControlAction, CosControlReq, CosDraft, CosErrorCode, CosLoopEngine, CosLoopRun,
    CosProtocol, CosProtocolConfig, CosPumpConfig, CosStepExecutor, CosTimerSpec, CosTimerStore,
    CosTriggerEnvelope, DeferredStepExecutor, DraftDecision, DropReason, EventMatcher, FlushOpts,
    HumanPreviewSpec, IngressOutcome, IngressRoute, LoopOutcome, LoopRunStatus, LoopTransition,
    ProbeStepRequest, StagePolicy, StartRunRequest, StepCommitOutcome, StepError, StepFailureKind,
    StepOutput, StepUsage, TimerKind, TimerStatus, TriggerTier, WakeDeliveryOutcome,
    COS_CONTROL_ENDPOINT, COS_MANIFEST_FILE, COS_NAMESPACE, DENIED_AGENT_STEP_TOOLS,
    EDGE_KIND_INBOX_FOR, EVENT_LOOP_TRANSITION, NODE_KIND_CRON_TRIGGER, NODE_KIND_DRAFT,
    NODE_KIND_INBOX, NODE_KIND_LOOP_BINDING, PAUSE_REASON_INACTIVITY, PAUSE_REASON_SCOPE_PAUSED,
    QUIET_STREAK_BACKOFF_MS,
};
use impromptu_store::command_approval::StoreOneWayApprovalVerifier;
use impromptu_store::policy::{
    apply_bundle_overlay_strict, commit_policy_bundle_cas, parse_policy_overlay_value,
    register_declarative_policy_pipeline, register_lease_commit_pipeline, PolicyDocBundle,
    PolicyTenancyMode,
};
use impromptu_store::{
    Caller, ColSpec, ColType, MemoryBackend, ReadAuthorizerHandle, SessionReadPolicy, SqlVal,
    Store, TableSpec, OMITTED_ACTOR,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::Duration;
use tempfile::tempdir;

const POLICY_OVERLAY_JSON: &str = include_str!("../protocol/policy.overlay.json");
const LOOP_RUN_SCHEMA_JSON: &str = include_str!("../state/schemas/loop_run.schema.json");
const DRAFT_SCHEMA_JSON: &str = include_str!("../state/schemas/draft.schema.json");

const OWNER: &str = "human:alice";
const OTHER_HUMAN: &str = "human:bob";
const COS_ACTOR: &str = "agent:cos";
const BASE_MS: i64 = 1_800_000_000_000;

struct Harness {
    clock: Arc<AtomicI64>,
    mem: Arc<MemoryBackend>,
    store: Arc<Store>,
}

fn member_op(principal: &str, role: &str) -> CommitOp {
    let mut values = BTreeMap::new();
    values.insert("principal".into(), SqlVal::Text(principal.into()));
    values.insert("role".into(), SqlVal::Text(role.into()));
    values.insert("status".into(), SqlVal::Text("active".into()));
    CommitOp::TablePut {
        table: "store_members".into(),
        pk: SqlVal::Text(principal.into()),
        values,
        actor: OMITTED_ACTOR.into(),
        silent: false,
    }
}

fn make_harness(multi_user: bool) -> Harness {
    let clock = Arc::new(AtomicI64::new(BASE_MS));
    let cc = Arc::clone(&clock);
    let mem = Arc::new(MemoryBackend::new().with_clock(Arc::new(move || cc.load(Ordering::SeqCst))));
    let store = Store::from_backend(mem.clone());
    register_declarative_policy_pipeline(&store).expect("register policy pipeline");
    register_lease_commit_pipeline(&store).expect("register lease pipeline");
    store
        .ensure_table_spec(
            &TableSpec::new(
                "store_members",
                "principal",
                vec![
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("role", ColType::Text),
                    ColSpec::new("status", ColType::Text),
                ],
            )
            .with_versioned(true),
        )
        .expect("store_members");
    store
        .commit_with_meta(
            &Caller::store(),
            &[],
            &[member_op(OWNER, "owner"), member_op(OTHER_HUMAN, "admin")],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .expect("seed members");

    let raw: Value = serde_json::from_str(POLICY_OVERLAY_JSON).expect("overlay json");
    let parsed = parse_policy_overlay_value(&raw).expect("parse overlay");
    let mut bundle = PolicyDocBundle::default();
    bundle.graph_schema.enforce_registered_schemas = true;
    bundle.graph_schema.require_non_empty_edge_kinds = true;
    for kind in [
        NODE_KIND_CRON_TRIGGER,
        LEASE_NODE_KIND,
        NODE_KIND_INBOX,
        AGENT_COMMAND_KIND,
        "policy",
        "system",
    ] {
        bundle
            .graph_schema
            .nodes
            .push(serde_json::from_value(json!({ "kind": kind })).expect("node schema"));
    }
    bundle.graph_schema.edges.push(
        serde_json::from_value(json!({
            "kind": EDGE_KIND_INBOX_FOR,
            "from_kinds": [NODE_KIND_INBOX],
            "to_kinds": [NODE_KIND_DRAFT, "cos.loop_run", "cos.commitment"]
        }))
        .expect("inbox_for schema"),
    );
    bundle.graph_schema.edges.push(
        serde_json::from_value(json!({
            "kind": impromptu_cos::EDGE_KIND_RESOLVES,
            "from_kinds": [NODE_KIND_INBOX, NODE_KIND_DRAFT],
            "to_kinds": [NODE_KIND_INBOX, NODE_KIND_DRAFT, "cos.commitment"]
        }))
        .expect("resolves schema"),
    );
    bundle.graph_schema.edges.push(
        serde_json::from_value(json!({
            "kind": impromptu_cos::EDGE_KIND_AWAITS,
            "from_kinds": [NODE_KIND_INBOX, "cos.commitment"],
            "to_kinds": []
        }))
        .expect("awaits schema"),
    );
    bundle.graph_schema.edges.push(
        serde_json::from_value(json!({
            "kind": EDGE_COMMAND_ASSIGNED_TO,
            "from_kinds": [AGENT_COMMAND_KIND],
            "to_kinds": []
        }))
        .expect("assigned_to schema"),
    );
    bundle.rbac.enabled = true;
    bundle.rbac.members_table = Some("store_members".into());
    bundle.rbac.tenancy = Some(if multi_user {
        PolicyTenancyMode::MultiUser {
            owners: BTreeSet::from([OWNER.into()]),
            members: BTreeMap::new(),
        }
    } else {
        PolicyTenancyMode::SingleUser {
            owner: OWNER.into(),
        }
    });
    apply_bundle_overlay_strict(&mut bundle, COS_NAMESPACE, &parsed).expect("apply overlay");
    commit_policy_bundle_cas(&store, &Caller::new(OWNER), &bundle, true)
        .expect("commit policy bundle");
    Harness {
        clock,
        mem,
        store: Arc::new(store),
    }
}

fn assert_matches_schema_keys(body: &Value, schema_raw: &str, label: &str) {
    let schema: Value = serde_json::from_str(schema_raw).expect("schema json");
    let obj = body.as_object().expect("body object");
    let props = schema["properties"].as_object().expect("properties");
    let required = schema["required"].as_array().expect("required");
    for req in required {
        let k = req.as_str().unwrap();
        assert!(obj.contains_key(k), "{label} missing required key '{k}'");
    }
    for k in obj.keys() {
        assert!(props.contains_key(k), "{label} has undeclared key '{k}'");
    }
}

fn install_manifest(store: &Store, provider: &str, toml_src: &str, now_ms: i64) -> String {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join(provider);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(COS_MANIFEST_FILE), toml_src).unwrap();
    let src = ContributorSource {
        name: provider.into(),
        version: "0.1.0".into(),
        ring: TrustRing::Ring1a,
        pkg_dir: Some(dir),
        enabled: true,
        expected_cos_sha256: None,
        verification_error: None,
    };
    let rep = reconcile_catalog(store, COS_ACTOR, true, &[src], now_ms).expect("reconcile");
    assert!(rep.diagnostics.is_empty(), "{:?}", rep.diagnostics);
    impromptu_core::pkg::sha256_hex_bytes(toml_src.as_bytes())
}

fn enable_binding(store: &Store, scope_id: &str, pkg: &str, loop_id: &str, sha: &str) -> String {
    let binding_id = format!("cos:binding:{scope_id}:{pkg}:{loop_id}");
    let loop_def_id = format!("cos:loop_def:{pkg}:{loop_id}");
    store
        .commit_with_meta(
            &Caller::new(OWNER),
            &[],
            &[CommitOp::PutNode {
                id: Some(binding_id.clone()),
                tags: vec![NODE_KIND_LOOP_BINDING.into(), "status:active".into()],
                owner: OWNER.into(),
                body: json!({
                    "scope_id": scope_id,
                    "loop_def_id": loop_def_id,
                    "enabled": true,
                    "approved_by": OWNER,
                    "approved_sha256": sha,
                }),
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .expect("enable binding");
    binding_id
}

fn put_scope_policy(store: &Store, scope_id: &str, body: Value) -> u64 {
    let id = format!("policy:scope:{scope_id}:cos");
    let res = store
        .commit_with_meta(
            &Caller::new(OWNER),
            &[],
            &[CommitOp::PutNode {
                id: Some(id.clone()),
                tags: vec!["policy".into()],
                owner: OWNER.into(),
                body,
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .expect("put scope policy");
    res.nodes
        .iter()
        .find(|n| n.id == id)
        .map(|n| n.version)
        .unwrap_or_else(|| store.node_get(&id).unwrap().unwrap().version)
}

fn read_run(store: &Store, run_id: &str) -> (LoopRunStatus, CosLoopRun, u64) {
    let node = store.node_get(run_id).unwrap().expect("run exists");
    assert_matches_schema_keys(&node.body, LOOP_RUN_SCHEMA_JSON, run_id);
    let statuses: Vec<LoopRunStatus> = node
        .tags
        .iter()
        .filter_map(|t| t.strip_prefix("status:").and_then(LoopRunStatus::parse))
        .collect();
    assert_eq!(statuses.len(), 1, "tags: {:?}", node.tags);
    let run: CosLoopRun = serde_json::from_value(node.body).expect("decode run");
    (statuses[0], run, node.version)
}

fn count_knowledge_nodes(store: &Store) -> usize {
    match store
        .read(StoreRead::Nodes {
            owner: None,
            tags: vec!["knowledge".into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: None,
        })
        .unwrap()
    {
        StoreReadResult::Nodes(ns) => ns.len(),
        _ => panic!("expected Nodes"),
    }
}

fn all_events(store: &Store, since: u64) -> Vec<impromptu_core::state::StoreEvent> {
    match store
        .read(StoreRead::EventsSince {
            since_seq: since,
            limit: Some(10_000),
        })
        .unwrap()
    {
        StoreReadResult::Events(ev) => ev,
        _ => panic!("expected Events"),
    }
}

fn followup_manifest(max_iter: u32, steps: i64, tokens: i64, repairs: i64) -> String {
    format!(
        r#"schema_version = 1
provider = "tracker"

[[triggers]]
id = "issue_activity"
title = "Issue or comment synced"
listener_kind = "signal"
event_kinds = ["tracker.issue.synced", "tracker.comment.synced"]
subject_key_field = "payload.issue_key"
dedupe_key_template = "tracker:{{repo}}:{{issue_number}}:{{event_id}}"
coalesce_window_ms = 120000
max_coalesce_items = 20
default_trust_class = "untrusted_external"
default_provenance = "untrusted_data"

[[loops]]
id = "issue_followup"
title = "Issue follow-up"
cardinality = "per_subject_key"
max_active_runs_per_scope = 32
default_enabled = false
entry = "check"
start_triggers = ["tracker.issue_activity"]
acting_mode = "agent_self"
max_iterations = {max_iter}
max_steps_per_iter = 8
min_cooldown_ms = 60000
max_event_hops = 4
quiet_streak_pause_after = 3
inactivity_pause_days = 7

[loops.budget]
tokens = {tokens}
cost_micros = 250000
steps = {steps}
agents = 6
global_repairs = {repairs}
ttl_ms = 604800000
max_depth = 2

[[loops.steps]]
id = "check"
loop_header = true
kind = "probe"
tool = "tracker_issue_get"
door = "read"
timeout_ms = 10000
allowed_next = ["wait_reply", "draft_reply"]
allow_done = true

[[loops.steps]]
id = "wait_reply"
kind = "wait"
matcher_trigger = "tracker.issue_activity"
timeout_ms = 86400000
on_event = "check"
on_timeout = "draft_reply"
allowed_next = ["check", "draft_reply"]

[[loops.steps]]
id = "draft_reply"
kind = "agent"
context_mode = "clear"
max_door = "read"
allowed_tools = ["tracker_issue_get", "tracker_issue_list", "cos_step_return"]
stage_target_tool = "tracker_issue_comment"
stage_policy = "always_review"
timeout_ms = 90000
allowed_next = ["send_approved", "check"]
allow_done = true

[[loops.steps]]
id = "send_approved"
kind = "actuate_draft"
requires_human_approval = true
target_tool = "tracker_issue_comment"
execution_door = "one_way"
timeout_ms = 30000
allowed_next = ["check"]
allow_done = true
"#
    )
}

fn make_engine(store: &Arc<Store>, boot_id: &str) -> CosLoopEngine {
    let mut cfg = CosPumpConfig::new(COS_ACTOR, boot_id, "store-uid-1");
    cfg.poll_interval = Duration::from_secs(60);
    let eng = CosLoopEngine::new(store.clone(), cfg)
        .expect("engine")
        .with_approval_verifier(Arc::new(StoreOneWayApprovalVerifier));
    eng.ensure_tables().expect("ensure tables");
    eng
}

fn make_comment_envelope(seq: u64, scope_id: &str, issue_key: &str, now_ms: i64) -> CosTriggerEnvelope {
    CosTriggerEnvelope {
        store_seq: seq,
        event_kind: "tracker.comment.synced".into(),
        trigger_id: "tracker.issue_activity".into(),
        scope_id: scope_id.into(),
        subject_key: Some(issue_key.into()),
        dedupe_key: format!("tracker:acme:412:{seq}"),
        provenance: CommitProvenance::UntrustedData,
        actor: "agent:tracker".into(),
        initiating_principal: None,
        ifc_label: IfcLabel::workspace_wide(TrustClass::UntrustedExternal),
        causation: CausationMeta::from_root(seq),
        tier: TriggerTier::Digest,
        payload_ref: None,
        payload: json!({ "issue_key": issue_key, "seq": seq }),
        occurred_at_ms: now_ms,
    }
}

type ProbeFn = Box<dyn Fn(&ProbeStepRequest) -> Result<StepOutput, StepError> + Send + Sync>;
type AgentFn = Box<dyn Fn(&AgentStepRequest) -> Result<StepOutput, StepError> + Send + Sync>;
type ActuateFn = Box<dyn Fn(&ActuateDraftRequest) -> Result<ActuateOutput, StepError> + Send + Sync>;

struct FnExecutor {
    probe: ProbeFn,
    agent: AgentFn,
    actuate: ActuateFn,
}

impl CosStepExecutor for FnExecutor {
    fn execute_probe(&self, req: &ProbeStepRequest) -> Result<StepOutput, StepError> {
        (self.probe)(req)
    }
    fn execute_agent(&self, req: &AgentStepRequest) -> Result<StepOutput, StepError> {
        (self.agent)(req)
    }
    fn execute_actuate_draft(&self, req: &ActuateDraftRequest) -> Result<ActuateOutput, StepError> {
        (self.actuate)(req)
    }
}

#[test]
fn ec1_back_edge_cooldown_max_iterations_budget_breaker_and_ping_pong() {
    let h = make_harness(false);
    let sha = install_manifest(&h.store, "tracker", &followup_manifest(3, 48, 40_000, 4), BASE_MS);
    let binding = enable_binding(&h.store, "proj-a", "tracker", "issue_followup", &sha);
    let eng = make_engine(&h.store, "boot-1");

    // 1. Goto(head, 0) executes exactly 3 iterations spaced >= 60_000 ms, then trips circuit_open.
    let (run_id, created) = eng
        .start_run(&StartRunRequest {
            scope_id: "proj-a".into(),
            binding_id: binding.clone(),
            loop_def_id: "cos:loop_def:tracker:issue_followup".into(),
            subject_key: Some("loop-1".into()),
            initial_trust_class: TrustClass::InternalTool,
            causation: None,
        })
        .unwrap();
    assert!(created);

    let check_times = Arc::new(Mutex::new(Vec::new()));
    let ct = Arc::clone(&check_times);
    let clk = Arc::clone(&h.clock);
    let exec = FnExecutor {
        probe: Box::new(move |_| {
            ct.lock().unwrap().push(clk.load(Ordering::SeqCst));
            Ok(StepOutput::new(LoopTransition::Goto {
                step: "draft_reply".into(),
                delay_ms: 0,
                reason: "advance".into(),
            }))
        }),
        agent: Box::new(|_| {
            Ok(StepOutput::new(LoopTransition::Goto {
                step: "check".into(),
                delay_ms: 0, // must be clamped to min_cooldown_ms = 60_000!
                reason: "loop back".into(),
            })
            .with_usage(StepUsage {
                tokens: 100,
                ..Default::default()
            }))
        }),
        actuate: Box::new(|_| panic!("unexpected actuate")),
    };

    // Iter 1 -> sleeps until +60_000
    eng.tick(&exec).unwrap();
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!(st, LoopRunStatus::Sleeping);
    assert_eq!(r.iteration, 2);
    assert_eq!(r.next_due_at_ms, Some(BASE_MS + 60_000));
    assert_eq!(r.budget.steps, 46);
    assert_eq!(r.budget.tokens, 39_900);
    assert_eq!(r.budget.agents, 5);

    // Ticking 1 ms early must NOT fire the back-edge.
    h.clock.store(BASE_MS + 59_999, Ordering::SeqCst);
    let early = eng.tick(&exec).unwrap();
    assert_eq!(early.steps_executed, 0);

    // Iter 2 at +60_000 -> sleeps until +120_000
    h.clock.store(BASE_MS + 60_000, Ordering::SeqCst);
    eng.tick(&exec).unwrap();
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!(st, LoopRunStatus::Sleeping);
    assert_eq!(r.iteration, 3);
    assert_eq!(r.next_due_at_ms, Some(BASE_MS + 120_000));

    // Iter 3 at +120_000 -> back-edge to iter 4 exceeds max_iterations = 3 -> circuit_open.
    h.clock.store(BASE_MS + 120_000, Ordering::SeqCst);
    eng.tick(&exec).unwrap();
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!(st, LoopRunStatus::CircuitOpen);
    assert_eq!(r.iteration, 3);
    assert!(r.last_error.as_deref().unwrap().contains("max_iterations exceeded"));
    let times = check_times.lock().unwrap().clone();
    assert_eq!(times, vec![BASE_MS, BASE_MS + 60_000, BASE_MS + 120_000]);

    // 2. Three consecutive transient errors -> circuit_open; ResetBreaker bumps epoch + returns UndoHint.
    let (err_run, _) = eng
        .start_run(&StartRunRequest {
            scope_id: "proj-a".into(),
            binding_id: binding.clone(),
            loop_def_id: "cos:loop_def:tracker:issue_followup".into(),
            subject_key: Some("err-1".into()),
            initial_trust_class: TrustClass::InternalTool,
            causation: None,
        })
        .unwrap();
    let fail_exec = FnExecutor {
        probe: Box::new(|_| Err(StepError::new(StepFailureKind::Transient, "boom"))),
        agent: Box::new(|_| panic!("unexpected")),
        actuate: Box::new(|_| panic!("unexpected")),
    };
    eng.tick(&fail_exec).unwrap();
    assert_eq!(read_run(&h.store, &err_run).0, LoopRunStatus::Sleeping);
    h.clock.fetch_add(60_000, Ordering::SeqCst);
    eng.tick(&fail_exec).unwrap();
    assert_eq!(read_run(&h.store, &err_run).0, LoopRunStatus::Sleeping);
    h.clock.fetch_add(120_000, Ordering::SeqCst);
    eng.tick(&fail_exec).unwrap();
    let (st, r, _) = read_run(&h.store, &err_run);
    assert_eq!(st, LoopRunStatus::CircuitOpen);
    assert_eq!(r.consecutive_errors, 3);

    let mut reset = CosControlReq::human(CosControlAction::ResetBreaker, OWNER);
    reset.run_id = Some(err_run.clone());
    let resp = handle_cos_control(h.store.as_ref(), &reset, h.clock.load(Ordering::SeqCst)).unwrap();
    assert!(resp.ok && resp.changed);
    assert_eq!(resp.receipt.door, DoorClass::TwoWay);
    assert_eq!(resp.receipt.undo.as_ref().unwrap().action, "pause_run");
    assert_eq!(resp.receipt.undo.as_ref().unwrap().endpoint, COS_CONTROL_ENDPOINT);
    let (st, r, _) = read_run(&h.store, &err_run);
    assert_eq!(st, LoopRunStatus::Ready);
    assert_eq!(r.epoch, 2);
    assert_eq!(r.consecutive_errors, 0);

    // Non-retryable AuthRequired trips circuit_open on first failure.
    let auth_exec = FnExecutor {
        probe: Box::new(|_| Err(StepError::new(StepFailureKind::AuthRequired, "401"))),
        agent: Box::new(|_| panic!("unexpected")),
        actuate: Box::new(|_| panic!("unexpected")),
    };
    eng.tick(&auth_exec).unwrap();
    let (st, r, _) = read_run(&h.store, &err_run);
    assert_eq!(st, LoopRunStatus::CircuitOpen);
    assert_eq!(r.consecutive_errors, 1);

    // 3. Budget exhaustion (steps = 1) trips circuit_open cleanly.
    let h2 = make_harness(false);
    let sha2 = install_manifest(&h2.store, "tracker", &followup_manifest(5, 1, 50, 0), BASE_MS);
    let b2 = enable_binding(&h2.store, "proj-a", "tracker", "issue_followup", &sha2);
    let eng2 = make_engine(&h2.store, "boot-1");
    let (bud_run, _) = eng2
        .start_run(&StartRunRequest {
            scope_id: "proj-a".into(),
            binding_id: b2,
            loop_def_id: "cos:loop_def:tracker:issue_followup".into(),
            subject_key: Some("bud-1".into()),
            initial_trust_class: TrustClass::InternalTool,
            causation: None,
        })
        .unwrap();
    let agent_calls = Arc::new(AtomicUsize::new(0));
    let ac = Arc::clone(&agent_calls);
    let bud_exec = FnExecutor {
        probe: Box::new(|_| {
            Ok(StepOutput::new(LoopTransition::Goto {
                step: "draft_reply".into(),
                delay_ms: 0,
                reason: "go".into(),
            }))
        }),
        agent: Box::new(move |_| {
            ac.fetch_add(1, Ordering::SeqCst);
            panic!("must not spawn when steps budget is 0");
        }),
        actuate: Box::new(|_| panic!("unexpected")),
    };
    eng2.tick(&bud_exec).unwrap();
    assert_eq!(agent_calls.load(Ordering::SeqCst), 0);
    let (st, r, _) = read_run(&h2.store, &bud_run);
    assert_eq!(st, LoopRunStatus::CircuitOpen);
    assert!(r.last_error.as_deref().unwrap().contains("budget_exhausted"));

    // 4. Cross-loop A -> B -> A ping-pong halts on hop 2 (visited_loops).
    let mut env = make_comment_envelope(900, "proj-a", "ping", BASE_MS);
    env.causation = CausationMeta {
        root_event_seq: 1,
        origin_loop_run_id: Some("cos:run:proj-a:b:loop_b:1".into()),
        hop_count: 2,
        visited_loops: vec!["tracker.issue_followup".into(), "b.loop_b".into()],
    };
    let route = IngressRoute::new("tracker.issue_followup", "tracker", "proj-a");
    let out = eng.ingress().ingest(&env, &route, BASE_MS).unwrap();
    assert_eq!(
        out,
        IngressOutcome::Dropped {
            reason: DropReason::CausalCycle
        }
    );
}

#[test]
fn ec3_sigkill_lease_fencing_drain_inactivity_and_one_way_timeout() {
    let h = make_harness(false);
    let sha = install_manifest(&h.store, "tracker", &followup_manifest(6, 48, 40_000, 4), BASE_MS);
    let binding = enable_binding(&h.store, "proj-a", "tracker", "issue_followup", &sha);
    let boot_a = make_engine(&h.store, "boot-a");
    let boot_b = make_engine(&h.store, "boot-b");

    // Pump lease blocks boot-b while boot-a is live.
    let pump_a = boot_a.claim_or_renew_pump_lease().unwrap().expect("pump a");
    assert_eq!(pump_a.fencing_token, 1);
    assert!(boot_b.claim_or_renew_pump_lease().unwrap().is_none());

    let (run_id, _) = boot_a
        .start_run(&StartRunRequest {
            scope_id: "proj-a".into(),
            binding_id: binding.clone(),
            loop_def_id: "cos:loop_def:tracker:issue_followup".into(),
            subject_key: Some("crash-1".into()),
            initial_trust_class: TrustClass::UntrustedExternal,
            causation: None,
        })
        .unwrap();

    // boot-a claims run lease (f=1) then "SIGKILLs" mid-step.
    let claim_a = boot_a
        .claim_step_with_pump_lease(&run_id, Some(&pump_a))
        .unwrap()
        .expect("claim a");
    assert_eq!(claim_a.lease.fencing_token, 1);
    assert!(boot_b.claim_step(&run_id).unwrap().is_none());

    // Advance clock past 60s TTL -> boot-b steals pump (f=2) and run (f=2).
    h.clock.store(BASE_MS + 60_001, Ordering::SeqCst);
    let pump_b = boot_b.claim_or_renew_pump_lease().unwrap().expect("pump b");
    assert_eq!(pump_b.fencing_token, 2);
    let claim_b = boot_b
        .claim_step_with_pump_lease(&run_id, Some(&pump_b))
        .unwrap()
        .expect("claim b");
    assert_eq!(claim_b.lease.fencing_token, 2);

    // Zombie boot-a commit fails atomically with CasConflict (PreconditionFailed).
    let zombie = boot_a.complete_step(
        &claim_a,
        &StepOutput::new(LoopTransition::Done {
            outcome: LoopOutcome::NoAction,
            summary: "zombie".into(),
        }),
    );
    assert_eq!(zombie.unwrap_err().code, CosErrorCode::CasConflict);

    // boot-b completes cleanly once.
    boot_b
        .complete_step(
            &claim_b,
            &StepOutput::new(LoopTransition::Goto {
                step: "draft_reply".into(),
                delay_ms: 0,
                reason: "ok".into(),
            }),
        )
        .unwrap();
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!(st, LoopRunStatus::Ready);
    assert_eq!(r.current_step, "draft_reply");
    assert_eq!(r.last_fencing_token, 2);

    // Maintenance drain blocks new claims (and malformed body fails closed).
    for body in [json!({ "mode": "draining" }), json!({ "mode": 123 })] {
        h.store
            .commit_with_meta(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some("system:maintenance".into()),
                    tags: vec!["system".into()],
                    owner: OMITTED_ACTOR.into(),
                    body,
                }],
                CommitMeta {
                    provenance: Some(CommitProvenance::Directive),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(is_maintenance_draining(h.store.as_ref()));
        assert!(boot_b.claim_step(&run_id).unwrap().is_none());
        assert!(boot_b.tick(&DeferredStepExecutor).unwrap().draining);
    }
    h.store
        .commit_with_meta(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some("system:maintenance".into()),
                tags: vec!["system".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "mode": "live" }),
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .unwrap();

    // Stage draft, approve, then inject timeout during actuate_draft -> Unknown + circuit_open + 0 retries.
    let http_calls = Arc::new(AtomicUsize::new(0));
    let hc = Arc::clone(&http_calls);
    let timeout_exec = FnExecutor {
        probe: Box::new(|_| panic!("unexpected probe")),
        agent: Box::new(|_| {
            let mut payload = Map::new();
            payload.insert("body".into(), json!("Hello!"));
            Ok(StepOutput::new(LoopTransition::PauseForHuman {
                preview: HumanPreviewSpec {
                    target_tool: "tracker_issue_comment".into(),
                    payload,
                    preview_summary: "Reply".into(),
                    approver_principal: OWNER.into(),
                    stage_policy: None,
                    trust_class: None,
                    draft_suffix: Some("d-timeout".into()),
                },
                on_approve: "send_approved".into(),
                on_reject: "check".into(),
                on_edit: None,
                expires_ms: None,
            }))
        }),
        actuate: Box::new(move |_| {
            hc.fetch_add(1, Ordering::SeqCst);
            Err(StepError::new(StepFailureKind::Timeout, "HTTP timeout"))
        }),
    };
    boot_b.tick(&timeout_exec).unwrap();
    let draft_id = "cos:draft:proj-a:d-timeout";
    let draft: CosDraft =
        serde_json::from_value(h.store.node_get(draft_id).unwrap().unwrap().body).unwrap();
    let mut approve = CosControlReq::human(CosControlAction::ApproveDraft, OWNER);
    approve.draft_id = Some(draft_id.into());
    approve.expected_payload_sha256 = Some(draft.payload_sha256.clone());
    handle_cos_control(h.store.as_ref(), &approve, h.clock.load(Ordering::SeqCst)).unwrap();

    boot_b.tick(&timeout_exec).unwrap();
    assert_eq!(http_calls.load(Ordering::SeqCst), 1);
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!(st, LoopRunStatus::CircuitOpen);
    assert!(r.last_error.as_deref().unwrap().contains(E_EXECUTION_UNKNOWN));
    let op_rec = h
        .store
        .op_status(&Caller::new(COS_ACTOR), draft.client_op_id.as_deref().unwrap(), "boot-b")
        .unwrap()
        .expect("op record");
    assert_eq!(op_rec.status, OpStatusKind::Unknown);

    // Even after ResetBreaker + re-tick, 0 second HTTP calls!
    let mut reset = CosControlReq::human(CosControlAction::ResetBreaker, OWNER);
    reset.run_id = Some(run_id.clone());
    handle_cos_control(h.store.as_ref(), &reset, h.clock.load(Ordering::SeqCst)).unwrap();
    boot_b.tick(&timeout_exec).unwrap();
    assert_eq!(http_calls.load(Ordering::SeqCst), 1);
    assert_eq!(read_run(&h.store, &run_id).0, LoopRunStatus::CircuitOpen);

    // 10-day offline gap while scope_paused stays paused with inactivity_paused.
    let (idle_run, _) = boot_b
        .start_run(&StartRunRequest {
            scope_id: "proj-a".into(),
            binding_id: binding,
            loop_def_id: "cos:loop_def:tracker:issue_followup".into(),
            subject_key: Some("idle-1".into()),
            initial_trust_class: TrustClass::InternalTool,
            causation: None,
        })
        .unwrap();
    put_scope_policy(&h.store, "proj-a", json!({ "paused": true }));
    boot_b.sync_scope_policy("proj-a").unwrap();
    h.clock.fetch_add(10 * 24 * 3_600_000, Ordering::SeqCst);
    put_scope_policy(&h.store, "proj-a", json!({ "paused": false }));
    let sr = boot_b.sync_scope_policy("proj-a").unwrap();
    assert_eq!(sr.inactivity_paused_runs, vec![idle_run.clone()]);
    let (st, r, _) = read_run(&h.store, &idle_run);
    assert_eq!(st, LoopRunStatus::Paused);
    assert_eq!(r.pause_reason.as_deref(), Some(PAUSE_REASON_INACTIVITY));
}

#[test]
fn ec4_scope_policy_pause_malformed_quiet_ticks_and_untrusted_data() {
    let h = make_harness(true);
    let standing = r#"schema_version = 1
provider = "watcher"

[[triggers]]
id = "tick"
title = "Tick"
listener_kind = "signal"
event_kinds = ["watcher.tick"]
dedupe_key_template = "watcher:{seq}"

[[loops]]
id = "watch"
title = "Standing watch"
cardinality = "singleton_per_scope"
max_active_runs_per_scope = 1
default_enabled = false
entry = "scan"
start_triggers = ["watcher.tick"]
acting_mode = "agent_self"
max_iterations = 20
max_iterations_per_burst = 10
max_iterations_per_24h = 24
min_cooldown_ms = 60000
quiet_streak_pause_after = 2

[loops.budget]
tokens = 10000
cost_micros = 10000
steps = 50
agents = 2
global_repairs = 2
ttl_ms = 604800000
max_depth = 1

[[loops.steps]]
id = "scan"
loop_header = true
kind = "probe"
tool = "watcher_status"
door = "read"
timeout_ms = 5000
allowed_next = ["confirm"]
allow_done = true

[[loops.steps]]
id = "confirm"
kind = "probe"
tool = "watcher_status"
door = "read"
timeout_ms = 5000
allowed_next = ["scan"]
allow_done = true
"#;
    let sha = install_manifest(&h.store, "watcher", standing, BASE_MS);
    let binding = enable_binding(&h.store, "proj-q", "watcher", "watch", &sha);
    let eng = make_engine(&h.store, "boot-q");
    let (run_id, _) = eng
        .start_run(&StartRunRequest {
            scope_id: "proj-q".into(),
            binding_id: binding,
            loop_def_id: "cos:loop_def:watcher:watch".into(),
            subject_key: None,
            initial_trust_class: TrustClass::UntrustedExternal,
            causation: None,
        })
        .unwrap();

    // Malformed policy:scope:proj-q:cos fails closed before spawning/actuating.
    put_scope_policy(&h.store, "proj-q", json!({ "paused": "nope" }));
    assert_eq!(
        eng.claim_step(&run_id).unwrap_err().code,
        CosErrorCode::PolicyViolation
    );
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let pc = Arc::clone(&probe_calls);
    let quiet_exec = FnExecutor {
        probe: Box::new(move |req| {
            pc.fetch_add(1, Ordering::SeqCst);
            let next = if req.step.id == "scan" { "confirm" } else { "scan" };
            Ok(StepOutput::new(LoopTransition::Goto {
                step: next.into(),
                delay_ms: 0,
                reason: "no delta".into(),
            })
            .with_usage(StepUsage {
                quiet: true,
                ..Default::default()
            }))
        }),
        agent: Box::new(|_| panic!("unexpected")),
        actuate: Box::new(|_| panic!("unexpected")),
    };
    let bad_rep = eng.tick(&quiet_exec).unwrap();
    assert_eq!(bad_rep.steps_executed, 0);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
    assert!(!bad_rep.errors.is_empty());

    // Tighten min_cooldown_ms to 120_000 (and verify quiet_streak >= 2 widens to 5 min).
    put_scope_policy(
        &h.store,
        "proj-q",
        json!({ "paused": false, "min_cooldown_ms": 120_000 }),
    );
    assert_eq!(
        read_cos_scope_policy(h.store.as_ref(), "proj-q")
            .unwrap()
            .policy
            .effective_min_cooldown_ms(60_000),
        120_000
    );
    let before_seq = all_events(&h.store, 0).last().map_or(0, |e| e.seq);
    let q_rep = eng.tick(&quiet_exec).unwrap();
    assert_eq!(q_rep.quiet_steps, 2);
    let new_events = all_events(&h.store, before_seq);
    assert!(
        new_events.iter().all(|e| e.kind != EVENT_LOOP_TRANSITION && !e.kind.starts_with("table.")),
        "quiet probe tick must emit 0 cos.loop.transition and 0 table events: {new_events:?}"
    );
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!(st, LoopRunStatus::Sleeping);
    assert_eq!(r.quiet_streak, 2);
    assert_eq!(
        r.next_due_at_ms,
        Some(BASE_MS + QUIET_STREAK_BACKOFF_MS as i64)
    );

    // Pure record_quiet_tick emits 0 StoreEvents total!
    let seq_before_silent = all_events(&h.store, 0).last().map_or(0, |e| e.seq);
    eng.record_quiet_tick(
        "proj-q",
        "watch:cursor",
        42,
        Some(&CosTimerSpec {
            timer_id: "cos:timer:quiet-1".into(),
            scope_id: "proj-q".into(),
            provider_pkg: "watcher".into(),
            run_id: run_id.clone(),
            epoch: 1,
            step_seq: 99,
            kind: TimerKind::GotoDelay,
            due_at_ms: BASE_MS + 600_000,
        }),
    )
    .unwrap();
    assert!(all_events(&h.store, seq_before_silent).is_empty());
    assert_eq!(count_knowledge_nodes(&h.store), 0);

    // UntrustedData cannot write cos.draft or cos.loop_binding, and cannot call cos/control.
    let bad_draft = h.store.commit_with_meta(
        &Caller::new(COS_ACTOR),
        &[],
        &[CommitOp::PutNode {
            id: Some("cos:draft:proj-q:injected".into()),
            tags: vec![NODE_KIND_DRAFT.into()],
            owner: COS_ACTOR.into(),
            body: json!({
                "scope_id": "proj-q",
                "approver_principal": OWNER,
                "target_tool": "x",
                "payload_sha256": "00"
            }),
        }],
        CommitMeta {
            provenance: Some(CommitProvenance::UntrustedData),
            ..Default::default()
        },
    );
    assert!(matches!(bad_draft, Err(CommitError::PermissionDenied(_))));

    let bad_binding = h.store.commit_with_meta(
        &Caller::new(COS_ACTOR),
        &[],
        &[CommitOp::PutNode {
            id: Some("cos:binding:proj-q:watcher:evil".into()),
            tags: vec![NODE_KIND_LOOP_BINDING.into()],
            owner: COS_ACTOR.into(),
            body: json!({ "scope_id": "proj-q" }),
        }],
        CommitMeta {
            provenance: Some(CommitProvenance::UntrustedData),
            ..Default::default()
        },
    );
    assert!(matches!(bad_binding, Err(CommitError::PermissionDenied(_))));

    // Lowering hwm_trust_class from untrusted_external -> verified_human fails closed.
    let regress = h.store.commit_with_meta(
        &Caller::new(COS_ACTOR),
        &[],
        &[CommitOp::PatchNode {
            id: run_id.clone(),
            patch: json!({ "hwm_trust_class": "verified_human" }),
            actor: COS_ACTOR.into(),
        }],
        CommitMeta {
            provenance: Some(CommitProvenance::Request),
            ..Default::default()
        },
    );
    assert!(regress.is_err(), "hwm_trust_class must not regress");

    // cos/control rejects non-human and non-Directive callers.
    let mut untrusted_ctrl = CosControlReq::human(CosControlAction::PauseRun, OWNER);
    untrusted_ctrl.provenance = CommitProvenance::UntrustedData;
    untrusted_ctrl.run_id = Some(run_id.clone());
    assert_eq!(
        handle_cos_control(h.store.as_ref(), &untrusted_ctrl, BASE_MS)
            .unwrap_err()
            .code,
        CosErrorCode::PolicyViolation
    );
    let mut agent_ctrl = CosControlReq::human(CosControlAction::PauseRun, COS_ACTOR);
    agent_ctrl.run_id = Some(run_id);
    assert_eq!(
        handle_cos_control(h.store.as_ref(), &agent_ctrl, BASE_MS)
            .unwrap_err()
            .code,
        CosErrorCode::PolicyViolation
    );
}

#[test]
fn ec6_pause_for_human_draft_rbac_tamper_refusal_and_control_routes() {
    let h = make_harness(true);
    let sha = install_manifest(&h.store, "tracker", &followup_manifest(6, 48, 40_000, 4), BASE_MS);
    let binding = enable_binding(&h.store, "proj-a", "tracker", "issue_followup", &sha);
    let eng = make_engine(&h.store, "boot-1");

    // 1. Direct Goto into actuate_draft is denied -> circuit_open.
    let (bypass_run, _) = eng
        .start_run(&StartRunRequest {
            scope_id: "proj-a".into(),
            binding_id: binding.clone(),
            loop_def_id: "cos:loop_def:tracker:issue_followup".into(),
            subject_key: Some("bypass".into()),
            initial_trust_class: TrustClass::UntrustedExternal,
            causation: None,
        })
        .unwrap();
    let bypass_exec = FnExecutor {
        probe: Box::new(|_| {
            Ok(StepOutput::new(LoopTransition::Goto {
                step: "draft_reply".into(),
                delay_ms: 0,
                reason: "go".into(),
            }))
        }),
        agent: Box::new(|req| {
            assert_eq!(req.acting_mode, ActingMode::AgentSelf);
            assert_eq!(req.context_mode, AgentContextMode::Clear);
            assert!(!req.allowed_tools.contains(&"tracker_issue_comment".to_string()));
            Ok(StepOutput::new(LoopTransition::Goto {
                step: "send_approved".into(),
                delay_ms: 0,
                reason: "try bypass".into(),
            }))
        }),
        actuate: Box::new(|_| panic!("must never actuate without approval")),
    };
    eng.tick(&bypass_exec).unwrap();
    assert_eq!(read_run(&h.store, &bypass_run).0, LoopRunStatus::CircuitOpen);

    // 2. Stage draft, verify sender_and_assignee_only, UntrustedData rejection,
    //    approve, mutate 1 byte -> verify_one_way_approval fails closed (0 sends).
    let (tamper_run, _) = eng
        .start_run(&StartRunRequest {
            scope_id: "proj-a".into(),
            binding_id: binding.clone(),
            loop_def_id: "cos:loop_def:tracker:issue_followup".into(),
            subject_key: Some("tamper".into()),
            initial_trust_class: TrustClass::UntrustedExternal,
            causation: None,
        })
        .unwrap();
    let c1 = eng.claim_step(&tamper_run).unwrap().unwrap();
    assert_eq!(
        eng.complete_step_with_provenance(
            &c1,
            &StepOutput::new(LoopTransition::Goto {
                step: "draft_reply".into(),
                delay_ms: 0,
                reason: "tainted".into(),
            }),
            CommitProvenance::UntrustedData,
        )
        .unwrap_err()
        .code,
        CosErrorCode::PolicyViolation
    );
    eng.complete_step(
        &c1,
        &StepOutput::new(LoopTransition::Goto {
            step: "draft_reply".into(),
            delay_ms: 0,
            reason: "ok".into(),
        }),
    )
    .unwrap();

    let sends = Arc::new(AtomicUsize::new(0));
    let sc = Arc::clone(&sends);
    let stage_exec = FnExecutor {
        probe: Box::new(|_| panic!("unexpected")),
        agent: Box::new(|_| {
            let mut payload = Map::new();
            payload.insert("body".into(), json!("Approved text"));
            Ok(StepOutput::new(LoopTransition::PauseForHuman {
                preview: HumanPreviewSpec {
                    target_tool: "tracker_issue_comment".into(),
                    payload,
                    preview_summary: "Post comment".into(),
                    approver_principal: OWNER.into(),
                    stage_policy: None,
                    trust_class: Some(TrustClass::VerifiedHuman), // cannot lower UntrustedExternal!
                    draft_suffix: Some("d-tamper".into()),
                },
                on_approve: "send_approved".into(),
                on_reject: "check".into(),
                on_edit: Some("check".into()),
                expires_ms: Some(3_600_000),
            }))
        }),
        actuate: Box::new(move |_| {
            sc.fetch_add(1, Ordering::SeqCst);
            panic!("tampered draft must never actuate");
        }),
    };
    eng.tick(&stage_exec).unwrap();
    let draft_id = "cos:draft:proj-a:d-tamper";
    let draft_node = h.store.node_get(draft_id).unwrap().unwrap();
    assert_matches_schema_keys(&draft_node.body, DRAFT_SCHEMA_JSON, draft_id);
    let draft: CosDraft = serde_json::from_value(draft_node.body.clone()).unwrap();
    assert_eq!(draft.hwm_trust_class, TrustClass::UntrustedExternal);
    assert_eq!(draft.execution_door, DoorClass::OneWay);

    // sender_and_assignee_only RBAC check.
    let authz = h.store.policy_engine().unwrap().read_authorizer();
    let read_as = |principal: &str, is_human: bool| {
        SessionReadPolicy::Principal {
            bound: principal.into(),
            is_human,
            restricted_tables: Default::default(),
            multi_user: true,
            authorizer: Some(ReadAuthorizerHandle::new(authz.clone())),
        }
        .execute_read(h.mem.as_ref(), StoreRead::Node { id: draft_id.into() })
    };
    assert!(read_as(COS_ACTOR, false).is_ok());
    assert!(read_as(OWNER, true).is_ok());
    assert!(read_as(OTHER_HUMAN, true).is_err());

    // Wrong approver and wrong digest fail closed.
    let mut wrong_who = CosControlReq::human(CosControlAction::ApproveDraft, OTHER_HUMAN);
    wrong_who.draft_id = Some(draft_id.into());
    wrong_who.expected_payload_sha256 = Some(draft.payload_sha256.clone());
    assert_eq!(
        handle_cos_control(h.store.as_ref(), &wrong_who, BASE_MS)
            .unwrap_err()
            .code,
        CosErrorCode::PolicyViolation
    );
    let mut wrong_sha = CosControlReq::human(CosControlAction::ApproveDraft, OWNER);
    wrong_sha.draft_id = Some(draft_id.into());
    wrong_sha.expected_payload_sha256 = Some("0".repeat(64));
    assert_eq!(
        handle_cos_control(h.store.as_ref(), &wrong_sha, BASE_MS)
            .unwrap_err()
            .code,
        CosErrorCode::ApprovalRequired
    );

    // Valid approval, then mutate 1 byte of draft.payload -> verify_one_way_approval fails closed!
    let mut approve = CosControlReq::human(CosControlAction::ApproveDraft, OWNER);
    approve.draft_id = Some(draft_id.into());
    approve.expected_payload_sha256 = Some(draft.payload_sha256.clone());
    let resp = handle_cos_control(h.store.as_ref(), &approve, BASE_MS).unwrap();
    assert!(resp.receipt.undo.is_some());
    let cur_draft = h.store.node_get(draft_id).unwrap().unwrap();
    h.store
        .commit_with_meta(
            &Caller::new(OWNER),
            &[Precondition::NodeVersion {
                id: draft_id.into(),
                expected: cur_draft.version,
            }],
            &[CommitOp::PatchNode {
                id: draft_id.into(),
                patch: json!({ "payload": { "body": "Approved tex!" } }),
                actor: OWNER.into(),
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .unwrap();

    eng.tick(&stage_exec).unwrap();
    assert_eq!(sends.load(Ordering::SeqCst), 0);
    let (st, r, _) = read_run(&h.store, &tamper_run);
    assert_eq!(st, LoopRunStatus::CircuitOpen);
    assert!(
        r.last_error.as_deref().unwrap().contains("params_sha256 mismatch"),
        "{:?}",
        r.last_error
    );

    // 3. RejectDraft routes cleanly to on_reject (back-edge -> sleeping with cooldown), then KickRun + CancelRun.
    let (rej_run, _) = eng
        .start_run(&StartRunRequest {
            scope_id: "proj-a".into(),
            binding_id: binding,
            loop_def_id: "cos:loop_def:tracker:issue_followup".into(),
            subject_key: Some("rej".into()),
            initial_trust_class: TrustClass::InternalTool,
            causation: None,
        })
        .unwrap();
    let rej_exec = FnExecutor {
        probe: Box::new(|_| {
            Ok(StepOutput::new(LoopTransition::Goto {
                step: "draft_reply".into(),
                delay_ms: 0,
                reason: "go".into(),
            }))
        }),
        agent: Box::new(|_| {
            Ok(StepOutput::new(LoopTransition::PauseForHuman {
                preview: HumanPreviewSpec {
                    target_tool: "tracker_issue_comment".into(),
                    payload: Map::new(),
                    preview_summary: "Draft".into(),
                    approver_principal: OWNER.into(),
                    stage_policy: None,
                    trust_class: None,
                    draft_suffix: Some("d-rej".into()),
                },
                on_approve: "send_approved".into(),
                on_reject: "check".into(),
                on_edit: Some("check".into()),
                expires_ms: None,
            }))
        }),
        actuate: Box::new(|_| panic!("unexpected")),
    };
    eng.tick(&rej_exec).unwrap();
    let mut reject = CosControlReq::human(CosControlAction::RejectDraft, OWNER);
    reject.draft_id = Some("cos:draft:proj-a:d-rej".into());
    reject.reason = Some("not needed".into());
    let rresp = handle_cos_control(h.store.as_ref(), &reject, BASE_MS).unwrap();
    assert_eq!(rresp.receipt.undo.unwrap().action, "pause_run");
    let rd: CosDraft = serde_json::from_value(
        h.store
            .node_get("cos:draft:proj-a:d-rej")
            .unwrap()
            .unwrap()
            .body,
    )
    .unwrap();
    assert_eq!(rd.approval_decision, Some(DraftDecision::Rejected));
    assert_eq!(read_run(&h.store, &rej_run).0, LoopRunStatus::Sleeping);

    let mut kick = CosControlReq::human(CosControlAction::KickRun, OWNER);
    kick.run_id = Some(rej_run.clone());
    handle_cos_control(h.store.as_ref(), &kick, BASE_MS).unwrap();
    assert_eq!(read_run(&h.store, &rej_run).0, LoopRunStatus::Ready);

    let mut cancel = CosControlReq::human(CosControlAction::CancelRun, OWNER);
    cancel.run_id = Some(rej_run.clone());
    handle_cos_control(h.store.as_ref(), &cancel, BASE_MS).unwrap();
    let (st, r, _) = read_run(&h.store, &rej_run);
    assert_eq!(st, LoopRunStatus::Done);
    assert_eq!(r.outcome, Some(LoopOutcome::Cancelled));
}

#[test]
fn ec8_tool_policy_clamps_and_mid_step_scope_pause_race() {
    // Partial tool_policy overrides dropping any clamp fail closed.
    for &tool in DENIED_AGENT_STEP_TOOLS {
        let mut p = CosAgentToolPolicy::fail_closed_preset();
        p.deny.remove(tool);
        assert_eq!(p.validate().unwrap_err().code, CosErrorCode::PolicyViolation);
    }
    let mut wide_door = CosAgentToolPolicy::fail_closed_preset();
    wide_door.max_door = DoorClass::TwoWay;
    assert_eq!(wide_door.validate().unwrap_err().code, CosErrorCode::PolicyViolation);
    let mut no_confirm = CosAgentToolPolicy::fail_closed_preset();
    no_confirm.require_one_way_confirmation = false;
    assert_eq!(no_confirm.validate().unwrap_err().code, CosErrorCode::PolicyViolation);

    let bad_step = AgentStep {
        id: "draft".into(),
        loop_header: false,
        context_mode: AgentContextMode::Clear,
        max_door: DoorClass::Read,
        allowed_tools: vec!["tracker_issue_comment".into()],
        stage_target_tool: Some("tracker_issue_comment".into()),
        stage_policy: StagePolicy::AlwaysReview,
        timeout_ms: 10_000,
        allowed_next: vec![],
        allow_done: true,
    };
    assert_eq!(
        validate_agent_step_tools(&bad_step, &CosAgentToolPolicy::fail_closed_preset())
            .unwrap_err()
            .code,
        CosErrorCode::PolicyViolation
    );

    // Mid-step Scope pause race (both v0 -> v1 and v1 -> v2).
    let h = make_harness(false);
    let sha = install_manifest(&h.store, "tracker", &followup_manifest(6, 48, 40_000, 4), BASE_MS);
    let binding = enable_binding(&h.store, "proj-alpha", "tracker", "issue_followup", &sha);
    let eng = make_engine(&h.store, "boot-1");
    let (run_id, _) = eng
        .start_run(&StartRunRequest {
            scope_id: "proj-alpha".into(),
            binding_id: binding,
            loop_def_id: "cos:loop_def:tracker:issue_followup".into(),
            subject_key: Some("race-1".into()),
            initial_trust_class: TrustClass::InternalTool,
            causation: None,
        })
        .unwrap();

    let claim = eng.claim_step(&run_id).unwrap().unwrap();
    assert_eq!(claim.policy.version, 0);
    let v1 = put_scope_policy(&h.store, "proj-alpha", json!({ "paused": true }));
    assert_eq!(v1, 1);

    let out = eng
        .complete_step(
            &claim,
            &StepOutput::new(LoopTransition::Goto {
                step: "draft_reply".into(),
                delay_ms: 0,
                reason: "should park".into(),
            }),
        )
        .unwrap();
    match out {
        StepCommitOutcome::ParkedScopePaused {
            policy_version,
            actions,
            ..
        } => {
            assert_eq!(policy_version, 1);
            assert!(actions.iter().any(|a| matches!(a, Action::Cancel { .. })));
        }
        other => panic!("expected ParkedScopePaused, got {other:?}"),
    }
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!(st, LoopRunStatus::Paused);
    assert_eq!(r.pause_reason.as_deref(), Some(PAUSE_REASON_SCOPE_PAUSED));
    assert_eq!(r.current_step, "check", "draft_reply must never be entered");
    assert_eq!(r.epoch, 2);
}

#[test]
fn lifecycle_t0_to_t9_on_single_multiplexed_pump_thread() {
    let h = make_harness(false);
    let sha = install_manifest(&h.store, "tracker", &followup_manifest(6, 48, 40_000, 4), BASE_MS);
    let _binding = enable_binding(&h.store, "proj-alpha", "tracker", "issue_followup", &sha);
    put_scope_policy(&h.store, "proj-alpha", json!({ "paused": false }));

    let boot_a = make_engine(&h.store, "boot-a");

    // T0 (Mon 09:00): external comment seq=101 -> dedupe + 120s coalesce flush -> R ready at check.
    let env1 = make_comment_envelope(101, "proj-alpha", "acme-repo-412", BASE_MS);
    let route = IngressRoute::new("tracker.issue_followup", "tracker", "proj-alpha");
    let ing1 = boot_a.ingress().ingest(&env1, &route, BASE_MS).unwrap();
    assert!(matches!(ing1, IngressOutcome::Buffered { .. }));
    let t1_ms = BASE_MS + 120_000;
    h.clock.store(t1_ms, Ordering::SeqCst);
    let empty = BTreeSet::new();
    let flush = boot_a
        .ingress()
        .flush_due(
            &FlushOpts {
                limit: 10,
                min_cooldown_ms: 0,
                paused_scopes: &empty,
                disabled_providers: &empty,
                emit_events: false,
            },
            t1_ms,
        )
        .unwrap();
    assert_eq!(flush.wakes.len(), 1);
    let run_id = match boot_a.deliver_wake(&flush.wakes[0]).unwrap() {
        WakeDeliveryOutcome::Started { run_id } => run_id,
        other => panic!("expected Started, got {other:?}"),
    };
    assert_eq!(
        run_id,
        "cos:run:proj-alpha:tracker:issue_followup:acme-repo-412"
    );
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!((st, r.epoch, r.iteration, r.step_seq), (LoopRunStatus::Ready, 1, 1, 0));
    assert_eq!((r.budget.tokens, r.budget.steps, r.budget.agents), (40_000, 48, 6));

    // T1 (Mon 09:02): boot-A claims lease f=1, then receives SIGKILL mid-step.
    let claim_a = boot_a.claim_step(&run_id).unwrap().expect("claim_a");
    assert_eq!(claim_a.lease.fencing_token, 1);
    assert_eq!(read_run(&h.store, &run_id).0, LoopRunStatus::Running);

    // Prepare boot-B CosProtocol with ONE multiplexed pump thread.
    let mut pcfg = CosProtocolConfig::new(COS_ACTOR, "boot-b", "store-uid-1");
    pcfg.pump.poll_interval = Duration::from_secs(60);
    let proto_b = CosProtocol::new(h.store.clone(), pcfg)
        .unwrap()
        .with_approval_verifier(Arc::new(StoreOneWayApprovalVerifier));

    let seen_threads = Arc::new(Mutex::new(HashSet::<ThreadId>::new()));
    let probe_count = Arc::new(AtomicUsize::new(0));
    let agent_count = Arc::new(AtomicUsize::new(0));
    let actuate_count = Arc::new(AtomicUsize::new(0));
    let (st_p, st_a, st_x) = (
        Arc::clone(&seen_threads),
        Arc::clone(&seen_threads),
        Arc::clone(&seen_threads),
    );
    let (pc, ac, xc) = (
        Arc::clone(&probe_count),
        Arc::clone(&agent_count),
        Arc::clone(&actuate_count),
    );
    let exec = Arc::new(FnExecutor {
        probe: Box::new(move |req| {
            st_p.lock().unwrap().insert(std::thread::current().id());
            assert_eq!(req.acting_mode, ActingMode::AgentSelf);
            let n = pc.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // T2: return WaitForEvent into wait_reply (24h).
                Ok(StepOutput::new(LoopTransition::WaitForEvent {
                    matcher: EventMatcher {
                        trigger_id: "tracker.issue_activity".into(),
                        event_kinds: vec![],
                        subject_key: Some("acme-repo-412".into()),
                    },
                    timeout_ms: 86_400_000,
                    on_event: "check".into(),
                    on_timeout: "draft_reply".into(),
                }))
            } else {
                // T6: forward Goto draft_reply.
                Ok(StepOutput::new(LoopTransition::Goto {
                    step: "draft_reply".into(),
                    delay_ms: 0,
                    reason: "still unanswered".into(),
                }))
            }
        }),
        agent: Box::new(move |req| {
            st_a.lock().unwrap().insert(std::thread::current().id());
            ac.fetch_add(1, Ordering::SeqCst);
            assert_eq!(req.acting_mode, ActingMode::AgentSelf);
            assert_eq!(req.context_mode, AgentContextMode::Clear);
            assert_eq!(req.child_budget.tokens, 8_000);
            assert_eq!(req.child_budget.agents, 0);
            assert_eq!(req.child_budget.max_depth, 1);
            assert!(!req.allowed_tools.contains(&"tracker_issue_comment".to_string()));
            let mut payload = Map::new();
            payload.insert("issue".into(), json!(412));
            payload.insert("body".into(), json!("Thanks for asking — looking into it!"));
            Ok(StepOutput::new(LoopTransition::PauseForHuman {
                preview: HumanPreviewSpec {
                    target_tool: "tracker_issue_comment".into(),
                    payload,
                    preview_summary: "Reply to issue 412".into(),
                    approver_principal: OWNER.into(),
                    stage_policy: Some(StagePolicy::AlwaysReview),
                    trust_class: None,
                    draft_suffix: Some("d-91".into()),
                },
                on_approve: "send_approved".into(),
                on_reject: "check".into(),
                on_edit: None,
                expires_ms: None,
            })
            .with_usage(StepUsage {
                tokens: 3_600,
                ..Default::default()
            }))
        }),
        actuate: Box::new(move |req| {
            st_x.lock().unwrap().insert(std::thread::current().id());
            xc.fetch_add(1, Ordering::SeqCst);
            assert_eq!(req.execution_door, DoorClass::OneWay);
            assert_eq!(req.approved_by, OWNER);
            Ok(ActuateOutput {
                transition: LoopTransition::Done {
                    outcome: LoopOutcome::Completed,
                    summary: "comment posted".into(),
                },
                result: json!({ "comment_id": 9001 }),
                usage: StepUsage::default(),
            })
        }),
    });

    let mut pump = proto_b.start_pump(exec.clone()).unwrap();
    assert_eq!(pump.active_thread_count(), 1);
    assert_eq!(
        proto_b
            .start_pump(exec)
            .err()
            .expect("second pump must be rejected")
            .code,
        CosErrorCode::InvalidState
    );

    // T2 (Mon 09:03): lease expired -> boot-B steals f=2, runs check -> waiting_event at wait_reply.
    let t2_ms = t1_ms + 60_000;
    h.clock.store(t2_ms, Ordering::SeqCst);
    assert!(pump.wake_and_wait(Duration::from_secs(5)));
    assert!(pump.last_error().is_none(), "{:?}", pump.last_error());
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!((st, r.epoch, r.iteration, r.step_seq), (LoopRunStatus::WaitingEvent, 1, 1, 1));
    assert_eq!(r.current_step, "wait_reply");
    assert_eq!(r.last_fencing_token, 2);
    assert_eq!(r.next_due_at_ms, Some(t2_ms + 86_400_000));
    assert_eq!(r.budget.steps, 47);
    // Zombie boot-A rejected.
    assert_eq!(
        boot_a
            .complete_step(
                &claim_a,
                &StepOutput::new(LoopTransition::Done {
                    outcome: LoopOutcome::NoAction,
                    summary: "stale".into(),
                }),
            )
            .unwrap_err()
            .code,
        CosErrorCode::CasConflict
    );

    // T3 (Mon 14:15): human:alice pauses Scope proj-alpha via cos/control.
    let t3_ms = BASE_MS + 5 * 3_600_000 + 15 * 60_000;
    h.clock.store(t3_ms, Ordering::SeqCst);
    let mut pause_req = CosControlReq::human(CosControlAction::PauseScope, OWNER);
    pause_req.scope_id = Some("proj-alpha".into());
    let presp = handle_cos_control(h.store.as_ref(), &pause_req, t3_ms).unwrap();
    assert_eq!(presp.receipt.undo.unwrap().action, "resume_scope");
    assert!(pump.wake_and_wait(Duration::from_secs(5)));
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!((st, r.epoch, r.iteration, r.step_seq), (LoopRunStatus::Paused, 2, 1, 1));
    assert_eq!(r.pause_reason.as_deref(), Some(PAUSE_REASON_SCOPE_PAUSED));

    // T4 (Mon 16:00): comment seq=240 arrives while paused -> buffered, 0 steps.
    let t4_ms = BASE_MS + 7 * 3_600_000;
    h.clock.store(t4_ms, Ordering::SeqCst);
    let env2 = make_comment_envelope(240, "proj-alpha", "acme-repo-412", t4_ms);
    let mut paused_route = IngressRoute::new("tracker.issue_followup", "tracker", "proj-alpha");
    paused_route.scope_paused = true;
    proto_b.engine().ingress().ingest(&env2, &paused_route, t4_ms).unwrap();
    assert!(pump.wake_and_wait(Duration::from_secs(5)));
    assert_eq!(probe_count.load(Ordering::SeqCst), 1);
    assert_eq!(read_run(&h.store, &run_id).0, LoopRunStatus::Paused);

    // T5 (Tue 10:00): resume proj-alpha (past Tue 09:03 timer!) -> single-catchup on_event
    // back-edge Goto(check, 0) clamped to min_cooldown_ms = 60_000 (due Tue 10:01).
    let t5_ms = BASE_MS + 25 * 3_600_000;
    h.clock.store(t5_ms, Ordering::SeqCst);
    let mut resume_req = CosControlReq::human(CosControlAction::ResumeScope, OWNER);
    resume_req.scope_id = Some("proj-alpha".into());
    handle_cos_control(h.store.as_ref(), &resume_req, t5_ms).unwrap();
    assert!(pump.wake_and_wait(Duration::from_secs(5)));
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!((st, r.epoch, r.iteration, r.step_seq), (LoopRunStatus::Sleeping, 2, 2, 2));
    assert_eq!(r.current_step, "check");
    assert_eq!(r.next_due_at_ms, Some(t5_ms + 60_000));
    assert_eq!(probe_count.load(Ordering::SeqCst), 1);
    let old_wait_tid = impromptu_cos::derive_timer_id(&run_id, 1, 1, TimerKind::WaitTimeout);
    let timers = CosTimerStore::new(h.store.clone(), COS_ACTOR);
    assert_eq!(
        timers.get(&old_wait_tid).unwrap().unwrap().status,
        TimerStatus::Cancelled
    );

    // T6 + T7 (Tue 10:01): timer fires -> check (f=3) -> draft_reply (f=4) -> paused_human.
    let t6_ms = t5_ms + 60_000;
    h.clock.store(t6_ms, Ordering::SeqCst);
    assert!(pump.wake_and_wait(Duration::from_secs(5)));
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!((st, r.epoch, r.iteration, r.step_seq), (LoopRunStatus::PausedHuman, 2, 2, 4));
    assert_eq!(r.last_fencing_token, 4);
    assert_eq!((r.budget.tokens, r.budget.steps, r.budget.agents), (36_400, 45, 5));
    assert_eq!(r.hwm_trust_class, TrustClass::UntrustedExternal);
    assert_eq!(r.pending_draft_id.as_deref(), Some("cos:draft:proj-alpha:d-91"));
    assert_eq!(actuate_count.load(Ordering::SeqCst), 0);

    // T8 (Tue 10:18): human:alice approves exact digest H via cos/control.
    let t8_ms = t5_ms + 18 * 60_000;
    h.clock.store(t8_ms, Ordering::SeqCst);
    let draft_id = "cos:draft:proj-alpha:d-91";
    let draft: CosDraft =
        serde_json::from_value(h.store.node_get(draft_id).unwrap().unwrap().body).unwrap();
    let mut approve = CosControlReq::human(CosControlAction::ApproveDraft, OWNER);
    approve.draft_id = Some(draft_id.into());
    approve.expected_payload_sha256 = Some(draft.payload_sha256.clone());
    let aresp = handle_cos_control(h.store.as_ref(), &approve, t8_ms).unwrap();
    assert!(aresp.ok && aresp.changed);
    assert_eq!(aresp.receipt.door, DoorClass::OneWay);
    assert!(aresp.receipt.undo.is_some());
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!((st, r.epoch, r.iteration, r.step_seq), (LoopRunStatus::Ready, 2, 2, 5));
    assert_eq!(r.current_step, "send_approved");

    // T9 (Tue 10:18): pump claims f=5, verifies one-way approval, executes once -> Done(Completed).
    assert!(pump.wake_and_wait(Duration::from_secs(5)));
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!((st, r.epoch, r.iteration, r.step_seq), (LoopRunStatus::Done, 2, 2, 6));
    assert_eq!(r.outcome, Some(LoopOutcome::Completed));
    assert_eq!(r.last_fencing_token, 5);
    assert_eq!((r.budget.tokens, r.budget.steps, r.budget.agents), (36_400, 44, 5));
    assert_eq!(probe_count.load(Ordering::SeqCst), 2);
    assert_eq!(agent_count.load(Ordering::SeqCst), 1);
    assert_eq!(actuate_count.load(Ordering::SeqCst), 1);
    let op_rec = h
        .store
        .op_status(&Caller::new(COS_ACTOR), draft.client_op_id.as_deref().unwrap(), "boot-b")
        .unwrap()
        .expect("committed op");
    assert_eq!(op_rec.status, OpStatusKind::Committed);
    assert_eq!(count_knowledge_nodes(&h.store), 0);

    // Every single step executed on the ONE multiplexed pump thread.
    let threads = seen_threads.lock().unwrap().clone();
    assert_eq!(threads.len(), 1);
    assert!(threads.contains(&pump.thread_id()));
    pump.stop();
    assert_eq!(pump.active_thread_count(), 0);
}

#[test]
fn committed_actuate_draft_replay_transitions_to_allowed_next_when_done_disallowed() {
    use impromptu_core::state::{sha256_hex_json, OpCompletion, OpReserveResult, StoreBackend};
    use impromptu_cos::build_draft_command_params;

    let h = make_harness(true);
    let manifest = followup_manifest(4, 24, 20_000, 2).replace(
        "allowed_next = [\"check\"]\nallow_done = true\n",
        "allowed_next = [\"verify_sent\", \"check\"]\nallow_done = false\n\n\
[[loops.steps]]\n\
id = \"verify_sent\"\n\
kind = \"probe\"\n\
tool = \"tracker_issue_get\"\n\
door = \"read\"\n\
timeout_ms = 10000\n\
allowed_next = [\"check\"]\n\
allow_done = true\n",
    );
    let sha = install_manifest(&h.store, "tracker", &manifest, BASE_MS);
    let binding = enable_binding(&h.store, "proj-a", "tracker", "issue_followup", &sha);
    let eng = make_engine(&h.store, "boot-replay");
    let (run_id, _) = eng
        .start_run(&StartRunRequest {
            scope_id: "proj-a".into(),
            binding_id: binding,
            loop_def_id: "cos:loop_def:tracker:issue_followup".into(),
            subject_key: Some("replay-1".into()),
            initial_trust_class: TrustClass::InternalTool,
            causation: None,
        })
        .unwrap();

    let actuate_calls = Arc::new(AtomicUsize::new(0));
    let ac = Arc::clone(&actuate_calls);
    let seen_probes = Arc::new(Mutex::new(Vec::<String>::new()));
    let sp = Arc::clone(&seen_probes);
    let exec = FnExecutor {
        probe: Box::new(move |req| {
            sp.lock().unwrap().push(req.step.id.clone());
            if req.step.id == "check" {
                Ok(StepOutput::new(LoopTransition::Goto {
                    step: "draft_reply".into(),
                    delay_ms: 0,
                    reason: "needs draft".into(),
                }))
            } else {
                Ok(StepOutput::new(LoopTransition::Done {
                    outcome: LoopOutcome::Completed,
                    summary: "verified post-send".into(),
                }))
            }
        }),
        agent: Box::new(|_| {
            let mut payload = Map::new();
            payload.insert("body".into(), json!("Posted once"));
            Ok(StepOutput::new(LoopTransition::PauseForHuman {
                preview: HumanPreviewSpec {
                    target_tool: "tracker_issue_comment".into(),
                    payload,
                    preview_summary: "Reply once".into(),
                    approver_principal: OWNER.into(),
                    stage_policy: None,
                    trust_class: None,
                    draft_suffix: Some("d-replay".into()),
                },
                on_approve: "send_approved".into(),
                on_reject: "check".into(),
                on_edit: Some("check".into()),
                expires_ms: None,
            }))
        }),
        actuate: Box::new(move |_| {
            ac.fetch_add(1, Ordering::SeqCst);
            panic!("already-committed op must never re-invoke actuator");
        }),
    };

    // Advance check -> draft_reply -> paused_human.
    eng.tick(&exec).unwrap();
    let draft_id = "cos:draft:proj-a:d-replay";
    let draft: CosDraft =
        serde_json::from_value(h.store.node_get(draft_id).unwrap().unwrap().body).unwrap();
    let mut approve = CosControlReq::human(CosControlAction::ApproveDraft, OWNER);
    approve.draft_id = Some(draft_id.into());
    approve.expected_payload_sha256 = Some(draft.payload_sha256.clone());
    handle_cos_control(h.store.as_ref(), &approve, BASE_MS).unwrap();

    // Simulate a prior boot that committed the external op in op_dedupe and
    // crashed before committing the cos.loop_run step transition.
    let client_op_id = draft.client_op_id.as_deref().unwrap();
    let params_sha = sha256_hex_json(&build_draft_command_params(draft_id, &draft));
    let reserved = StoreBackend::reserve_op(
        h.store.as_ref(),
        COS_ACTOR,
        client_op_id,
        "boot-prior",
        &params_sha,
    )
    .unwrap();
    assert!(matches!(reserved, OpReserveResult::Reserved));
    StoreBackend::complete_op(
        h.store.as_ref(),
        COS_ACTOR,
        client_op_id,
        "boot-prior",
        OpCompletion::Committed {
            seq: None,
            outcome: json!({ "comment_id": 99 }),
        },
    )
    .unwrap();

    // Expire the prior boot's pump lease, then verify a single-step engine
    // replays send_approved via Goto(verify_sent, 0) instead of disallowed Done.
    h.clock
        .fetch_add(impromptu_cos::DEFAULT_COS_LEASE_TTL_MS + 1_000, Ordering::SeqCst);
    let mut one_cfg = CosPumpConfig::new(COS_ACTOR, "boot-replay-2", "store-uid-1");
    one_cfg.max_steps_per_tick = 1;
    let one_eng = CosLoopEngine::new(h.store.clone(), one_cfg)
        .unwrap()
        .with_approval_verifier(Arc::new(StoreOneWayApprovalVerifier));
    let rep = one_eng.tick(&exec).unwrap();
    assert!(rep.lease_held && rep.errors.is_empty(), "{rep:?}");
    assert_eq!(actuate_calls.load(Ordering::SeqCst), 0);
    let (st, r, _) = read_run(&h.store, &run_id);
    assert_eq!(st, LoopRunStatus::Ready);
    assert_eq!(r.current_step, "verify_sent");
    assert_eq!(r.outcome, None);

    // Next tick runs verify_sent and finishes cleanly.
    one_eng.tick(&exec).unwrap();
    let (st2, r2, _) = read_run(&h.store, &run_id);
    assert_eq!(st2, LoopRunStatus::Done);
    assert_eq!(r2.outcome, Some(LoopOutcome::Completed));
    assert_eq!(seen_probes.lock().unwrap().as_slice(), ["check", "verify_sent"]);
    assert_eq!(actuate_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn v1_cos_draft_waits_resolves_cancel_run_commitment_and_command_handlers() {
    use impromptu_core::state::{
        AgentCommandSpec, CommandContext, CommandHandlerRegistry, DefaultCommandHandlerRegistry,
        Handle, StoreBackend, E_APPROVAL_REQUIRED,
    };
    use impromptu_core::tool::DoorClass;
    use impromptu_cos::{
        derive_draft_inbox_id, handle_cos_commitment_update_with_wait_tag_filter,
        handle_cos_control_with_wait_tag_filter, register_cos_command_handlers_with_wait_tag_filter,
        CosCommitmentUpdateReq, CMD_COS_COMMITMENT_UPDATE, CMD_COS_CONTROL, EDGE_KIND_AWAITS,
        EDGE_KIND_RESOLVES, MAX_COS_SNOOZE_HORIZON_MS, NODE_KIND_COMMITMENT,
    };

    fn is_wait_tag(tag: &str) -> bool {
        tag.starts_with("waiting:")
    }

    let h = make_harness(false);
    let sha = install_manifest(&h.store, "tracker", &followup_manifest(6, 48, 40_000, 4), BASE_MS);
    let binding = enable_binding(&h.store, "proj-a", "tracker", "issue_followup", &sha);
    let eng = make_engine(&h.store, "boot-v1");

    let stage_draft = |suffix: &'static str| -> (String, String, String, String) {
        let (run_id, _) = eng
            .start_run(&StartRunRequest {
                scope_id: "proj-a".into(),
                binding_id: binding.clone(),
                loop_def_id: "cos:loop_def:tracker:issue_followup".into(),
                subject_key: Some(suffix.into()),
                initial_trust_class: TrustClass::InternalTool,
                causation: None,
            })
            .unwrap();
        let exec = FnExecutor {
            probe: Box::new(|_| {
                Ok(StepOutput::new(LoopTransition::Goto {
                    step: "draft_reply".into(),
                    delay_ms: 0,
                    reason: "go".into(),
                }))
            }),
            agent: Box::new(move |_| {
                Ok(StepOutput::new(LoopTransition::PauseForHuman {
                    preview: HumanPreviewSpec {
                        target_tool: "tracker_issue_comment".into(),
                        payload: Map::new(),
                        preview_summary: "Draft".into(),
                        approver_principal: OWNER.into(),
                        stage_policy: None,
                        trust_class: None,
                        draft_suffix: Some(suffix.into()),
                    },
                    on_approve: "send_approved".into(),
                    on_reject: "check".into(),
                    on_edit: Some("check".into()),
                    expires_ms: None,
                }))
            }),
            actuate: Box::new(|_| panic!("unexpected actuate")),
        };
        eng.tick(&exec).unwrap();
        let draft_id = format!("cos:draft:proj-a:{suffix}");
        let inbox_id = derive_draft_inbox_id(&draft_id);
        let draft: CosDraft =
            serde_json::from_value(h.store.node_get(&draft_id).unwrap().unwrap().body).unwrap();
        StoreBackend::commit_with_meta(
                h.store.as_ref(),
                OWNER,
                &[],
                &[
                    CommitOp::AddTags {
                        id: inbox_id.clone(),
                        tags: vec![format!("waiting:{OWNER}")],
                        actor: OWNER.into(),
                    },
                    CommitOp::PutEdge {
                        actor: OWNER.into(),
                        src: inbox_id.clone(),
                        dst: Handle::parse(OWNER).unwrap(),
                        kind: Some(EDGE_KIND_AWAITS.into()),
                    },
                ],
                &CommitMeta {
                    provenance: Some(CommitProvenance::Directive),
                    ..Default::default()
                },
            )
            .unwrap();
        (run_id, draft_id, inbox_id, draft.payload_sha256)
    };

    // 1. approve_draft / reject_draft / edit_draft clear waiting:*, attention:*, awaits, emit
    //    decision.resolved + wait.resolved, and write inbox --resolves--> node:<draft_id>.
    for (suffix, action) in [
        ("v1-rej", CosControlAction::RejectDraft),
        ("v1-edit", CosControlAction::EditDraft),
        ("v1-appr", CosControlAction::ApproveDraft),
    ] {
        let (_run_id, draft_id, inbox_id, payload_sha) = stage_draft(suffix);
        let before = h.store.head_seq().unwrap();
        let mut req = CosControlReq::human(action, OWNER);
        req.draft_id = Some(draft_id.clone());
        if action == CosControlAction::ApproveDraft {
            req.expected_payload_sha256 = Some(payload_sha);
        }
        handle_cos_control_with_wait_tag_filter(h.store.as_ref(), &req, BASE_MS, Some(is_wait_tag))
            .unwrap();
        let inbox = h.store.node_get(&inbox_id).unwrap().unwrap();
        assert!(!inbox.tags.iter().any(|t| is_wait_tag(t)), "{suffix}: {inbox:?}");
        assert!(!inbox.tags.iter().any(|t| t.starts_with("attention:")), "{suffix}: {inbox:?}");
        assert!(
            h.store
                .edge_list_kind(Some(&inbox_id), None, Some(EDGE_KIND_AWAITS))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            h.store
                .edge_list_kind(
                    Some(&inbox_id),
                    Some(&Handle::Node(draft_id.clone()).as_str()),
                    Some(EDGE_KIND_RESOLVES),
                )
                .unwrap()
                .len(),
            1
        );
        let evs = h.store.events_since(before, None).unwrap();
        assert!(evs.iter().any(|e| e.kind == "decision.resolved" && e.target == inbox_id));
        assert!(evs.iter().any(|e| e.kind == "wait.resolved" && e.target == inbox_id));
    }

    // 2. cancel_run closes active pending_draft_id (Expired + status:cancelled) and
    //    pending_human.inbox_id (status:cancelled, waits cleared, decision.closed + wait.resolved).
    //    Use a fresh harness so the approved run above does not tick.
    let h2 = make_harness(false);
    let sha2 = install_manifest(&h2.store, "tracker", &followup_manifest(6, 48, 40_000, 4), BASE_MS);
    let binding2 = enable_binding(&h2.store, "proj-a", "tracker", "issue_followup", &sha2);
    let eng2 = make_engine(&h2.store, "boot-v1-cancel");
    let (cancel_run_id, _) = eng2
        .start_run(&StartRunRequest {
            scope_id: "proj-a".into(),
            binding_id: binding2,
            loop_def_id: "cos:loop_def:tracker:issue_followup".into(),
            subject_key: Some("v1-can".into()),
            initial_trust_class: TrustClass::InternalTool,
            causation: None,
        })
        .unwrap();
    eng2.tick(&FnExecutor {
        probe: Box::new(|_| {
            Ok(StepOutput::new(LoopTransition::Goto {
                step: "draft_reply".into(),
                delay_ms: 0,
                reason: "go".into(),
            }))
        }),
        agent: Box::new(|_| {
            Ok(StepOutput::new(LoopTransition::PauseForHuman {
                preview: HumanPreviewSpec {
                    target_tool: "tracker_issue_comment".into(),
                    payload: Map::new(),
                    preview_summary: "Cancel me".into(),
                    approver_principal: OWNER.into(),
                    stage_policy: None,
                    trust_class: None,
                    draft_suffix: Some("v1-can".into()),
                },
                on_approve: "send_approved".into(),
                on_reject: "check".into(),
                on_edit: Some("check".into()),
                expires_ms: None,
            }))
        }),
        actuate: Box::new(|_| panic!("unexpected actuate")),
    })
    .unwrap();
    let can_draft_id = "cos:draft:proj-a:v1-can";
    let can_inbox_id = derive_draft_inbox_id(can_draft_id);
    StoreBackend::commit_with_meta(
            h2.store.as_ref(),
            OWNER,
            &[],
            &[
                CommitOp::AddTags {
                    id: can_inbox_id.clone(),
                    tags: vec![format!("waiting:{OWNER}")],
                    actor: OWNER.into(),
                },
                CommitOp::PutEdge {
                    actor: OWNER.into(),
                    src: can_inbox_id.clone(),
                    dst: Handle::parse(OWNER).unwrap(),
                    kind: Some(EDGE_KIND_AWAITS.into()),
                },
            ],
            &CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .unwrap();
    let before_can = h2.store.head_seq().unwrap();
    let mut can_req = CosControlReq::human(CosControlAction::CancelRun, OWNER);
    can_req.run_id = Some(cancel_run_id.clone());
    can_req.reason = Some("obsolete".into());
    let can_resp =
        handle_cos_control_with_wait_tag_filter(h2.store.as_ref(), &can_req, BASE_MS, Some(is_wait_tag))
            .unwrap();
    assert!(can_resp.receipt.touched_ids.contains(&can_draft_id.to_string()));
    assert!(can_resp.receipt.touched_ids.contains(&can_inbox_id));
    let can_draft_node = h2.store.node_get(can_draft_id).unwrap().unwrap();
    let can_draft: CosDraft = serde_json::from_value(can_draft_node.body.clone()).unwrap();
    assert_eq!(can_draft.approval_decision, Some(DraftDecision::Expired));
    assert!(can_draft_node.has_tag("status:cancelled"));
    let can_inbox = h2.store.node_get(&can_inbox_id).unwrap().unwrap();
    assert_eq!(can_inbox.body["status"], "cancelled");
    assert!(can_inbox.has_tag("status:cancelled"));
    assert!(!can_inbox.tags.iter().any(|t| is_wait_tag(t) || t.starts_with("attention:")));
    assert!(
        h2.store
            .edge_list_kind(Some(&can_inbox_id), None, Some(EDGE_KIND_AWAITS))
            .unwrap()
            .is_empty()
    );
    let can_evs = h2.store.events_since(before_can, None).unwrap();
    assert!(can_evs.iter().any(|e| e.kind == "decision.closed" && e.target == can_inbox_id));
    assert!(can_evs.iter().any(|e| e.kind == "wait.resolved" && e.target == can_inbox_id));

    // 3. `cos.commitment.update` bounds + cancelling open `inbox_for`-linked inbox nodes via
    //    registered `CommandHandler`, and `cos.control` rejecting non-human / two_way cancel_run.
    let cid = "cos:commit:proj-a:c1";
    let cinbox = "inbox:cos-commit-c1";
    StoreBackend::commit_with_meta(
            h2.store.as_ref(),
            OWNER,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(cid.into()),
                    tags: vec![NODE_KIND_COMMITMENT.into(), "status:open".into()],
                    owner: OWNER.into(),
                    body: json!({
                        "created_at_ms": BASE_MS,
                        "hwm_trust_class": "verified_human",
                        "owner_principal": OWNER,
                        "scope_id": "proj-a",
                        "title": "Follow up",
                        "updated_at_ms": BASE_MS,
                    }),
                },
                CommitOp::PutNode {
                    id: Some(cinbox.into()),
                    tags: vec![
                        NODE_KIND_INBOX.into(),
                        "decision:v1".into(),
                        "status:pending".into(),
                        "attention:decision".into(),
                        format!("waiting:{OWNER}"),
                    ],
                    owner: OWNER.into(),
                    body: json!({ "status": "pending", "decision_status": "open" }),
                },
                CommitOp::PutEdge {
                    actor: OWNER.into(),
                    src: cinbox.into(),
                    dst: Handle::Node(cid.into()),
                    kind: Some(EDGE_KIND_INBOX_FOR.into()),
                },
            ],
            &CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        handle_cos_commitment_update_with_wait_tag_filter(
            h2.store.as_ref(),
            &CosCommitmentUpdateReq {
                commitment_id: cid.into(),
                caller_principal: OWNER.into(),
                provenance: CommitProvenance::Directive,
                expected_version: None,
                snoozed_until_ms: Some(Some(BASE_MS + MAX_COS_SNOOZE_HORIZON_MS + 1)),
                resolved_at_ms: None,
                reason: None,
                client_op_id: None,
            },
            BASE_MS,
            Some(is_wait_tag),
        )
        .unwrap_err()
        .code,
        CosErrorCode::OutOfBounds
    );

    let mut reg = DefaultCommandHandlerRegistry::new();
    register_cos_command_handlers_with_wait_tag_filter(&mut reg, is_wait_tag).unwrap();
    let ctrl_h = reg.resolve(CMD_COS_CONTROL).unwrap();
    let comm_h = reg.resolve(CMD_COS_COMMITMENT_UPDATE).unwrap();

    let put_cmd = |id: &str, owner: &str, op: &str, door: DoorClass, params: Value| {
        let mut spec = AgentCommandSpec::new(id, Handle::Agent("cos".into()), op, door);
        spec.params = params;
        StoreBackend::commit_with_meta(
                h2.store.as_ref(),
                owner,
                &[],
                &spec.to_commit_ops(owner).unwrap(),
                &CommitMeta {
                    provenance: Some(if owner == OWNER {
                        CommitProvenance::Directive
                    } else {
                        CommitProvenance::Request
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
    };
    let mk_ctx = |id: &str, op: &str, door: DoorClass| CommandContext {
        store: h2.store.as_hooked_backend(),
        store_id: "default".into(),
        agent_id: None,
        agent_name: "cos".into(),
        agent_principal: "agent:cos".into(),
        role: None,
        boot_id: "boot-v1".into(),
        command_id: id.into(),
        op: op.into(),
        door,
        fencing_token: 1,
        client_op_id: None,
        cancellation: Default::default(),
        now_ms: BASE_MS + 1_000,
    };

    let bad_params = json!({ "action": "cancel_run", "run_id": cancel_run_id });
    put_cmd("cmd:cos-bad-door", OWNER, CMD_COS_CONTROL, DoorClass::TwoWay, bad_params.clone());
    assert_eq!(
        ctrl_h
            .execute(&mk_ctx("cmd:cos-bad-door", CMD_COS_CONTROL, DoorClass::TwoWay), bad_params)
            .await
            .unwrap_err()
            .code,
        E_APPROVAL_REQUIRED
    );

    let resolve_params = json!({ "target_ref": cid, "resolved_at_ms": BASE_MS + 1_000 });
    put_cmd("cmd:cos-peer", COS_ACTOR, CMD_COS_COMMITMENT_UPDATE, DoorClass::TwoWay, resolve_params.clone());
    assert_eq!(
        comm_h
            .execute(
                &mk_ctx("cmd:cos-peer", CMD_COS_COMMITMENT_UPDATE, DoorClass::TwoWay),
                resolve_params.clone(),
            )
            .await
            .unwrap_err()
            .code,
        E_APPROVAL_REQUIRED
    );

    put_cmd("cmd:cos-ok", OWNER, CMD_COS_COMMITMENT_UPDATE, DoorClass::TwoWay, resolve_params.clone());
    comm_h
        .execute(
            &mk_ctx("cmd:cos-ok", CMD_COS_COMMITMENT_UPDATE, DoorClass::TwoWay),
            resolve_params,
        )
        .await
        .unwrap();
    let c_after = h2.store.node_get(cid).unwrap().unwrap();
    assert_eq!(c_after.body["resolved_at_ms"], BASE_MS + 1_000);
    assert!(c_after.has_tag("status:resolved"));
    let ci_after = h2.store.node_get(cinbox).unwrap().unwrap();
    assert_eq!(ci_after.body["status"], "cancelled");
    assert_eq!(ci_after.body["decision_status"], "cancelled");
    assert!(!ci_after.tags.iter().any(|t| is_wait_tag(t) || t.starts_with("attention:")));
}

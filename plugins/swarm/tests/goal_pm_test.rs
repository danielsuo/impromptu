//! Deterministic unit and integration tests for per-task `pm-task-<id>` shepherds:
//! 1. `AgentTypeId::PM`, `PoolScope::Goal` / `PoolBinding::GoalShepherd` validation, and
//!    `goal_upsert` `owner = "pm:new"` / `"role:pm"` allocation & idempotency.
//! 2. Option B direct thread ownership, wake exclusivity (including `lead` subscription
//!    suppression), explicit `@lead` override, `role:pm` scoping, PM direct replies & cross-goal
//!    escalations, paged-out wakeability, and offline/retired/missing/non-PM fallback to `lead`.
//! 3. Goal-scoped internal wake isolation (worker handoffs, `task.approved`, `task.promoted`,
//!    `task_dispatch.circuit_open`/`failed`, `role_pool.escalated`, `agent.page_in_failed`,
//!    `worker.error`, `SwarmCapacityWatchdog` checkpoint/escalate nudges, `GoalSync` `goal_stale`,
//!    and `goal.pm_receipt` preview vs escalation) alongside the unchanged zero-`pm` fast lane.
//! 4. `ActorBridge` changed-only `[active-pm-tasks]` tail index on `lead` `turn.start` (leaving
//!    `system_prompt` untouched and skipping non-lead actors).
//! 5. `TaskDispatcher` `goal_scopes` lifecycle: zero-`pm` fast lane, on-demand handoff with
//!    distinct `pm-<id>` metadata and `--keep-alive`, worker circuit-open routing to `pm-<id>`,
//!    active closeout-turn grace, idempotent terminal retirement + `goal.pm_receipt`, reopen,
//!    live/dead-PID supervisor restart recovery, bounded crash retry cap escalation, and
//!    paged-out preservation.

use impromptu_core::{CancellationToken, Context, Event, EventQueue, Plugin};
use impromptu_store::{
    format_state_node_id, in_memory_store, Caller, ClockFn, CommitOp, Handle, MemoryBackend,
    NodePutReq, Store, StoreEvent,
};
use impromptu_swarm::actor_bridge::{
    is_paged_out_actor, EVENT_AGENT_PAGE_IN_FAILED, EVENT_AGENT_RETIRED, META_PAGED_OUT,
    META_PAGED_OUT_REASON,
};
use impromptu_tasks::{review_task_in_store as task_review, ReviewVerdict, TaskReviewReq};
use impromptu_tasks::{TaskCreateReq, TaskStatus, TaskUpdateReq};
#[derive(Debug, Clone)]
#[allow(dead_code)]
struct TestTaskOut {
    task: impromptu_store::Node,
    thread_id: Option<String>,
    owner: Option<String>,
    reviewers: Vec<String>,
    origins: Vec<String>,
    origin_message_id: Option<String>,
    origin_thread_id: Option<String>,
    audit_post_id: Option<String>,
}
fn parse_task_err(e: String) -> impromptu_store::CommitError {
    if let Some(rest) = e.strip_prefix("commit vetoed by '") {
        if let Some((plugin, reason)) = rest.split_once("': ") {
            return impromptu_store::CommitError::Vetoed { func: plugin.into(), reason: reason.into() };
        }
    }
    if let Some(m) = e.strip_prefix("PermissionDenied: ") {
        impromptu_store::CommitError::PermissionDenied(m.into())
    } else if let Some(m) = e.strip_prefix("PreconditionFailed: ") {
        impromptu_store::CommitError::PreconditionFailed(m.into())
    } else if let Some(m) = e.strip_prefix("Validation: ") {
        impromptu_store::CommitError::Validation(m.into())
    } else if let Some(m) = e.strip_prefix("NotFound: ") {
        impromptu_store::CommitError::Validation(m.into())
    } else if e.contains("version mismatch") || e.contains("already exists") || e.contains("already owned") || e.contains("cannot claim") {
        impromptu_store::CommitError::PreconditionFailed(e)
    } else if e.contains("not permitted") || e.contains("permission") || e.contains("ChannelPolicy") || e.contains("ReviewGate") {
        impromptu_store::CommitError::PermissionDenied(e)
    } else {
        impromptu_store::CommitError::Validation(e)
    }
}
fn wrap_task_resp(view: impromptu_tasks::TaskView, node: impromptu_store::Node) -> TestTaskOut {
    let thread_id = view.thread_id.or_else(|| Some(node.id.clone()));
    TestTaskOut {
        thread_id,
        owner: view.owner,
        reviewers: view.reviewers,
        origins: node
            .body
            .get("origins")
            .and_then(serde_json::Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        origin_message_id: view.origin_message_id,
        origin_thread_id: view.origin_thread_id,
        audit_post_id: None,
        task: node,
    }
}
fn task_create(
    store: &Store,
    caller: &Caller,
    req: impromptu_tasks::TaskCreateReq,
) -> Result<TestTaskOut, impromptu_store::CommitError> {
    impromptu_tasks::create_task_in_store(store, caller, req)
        .map(|r| wrap_task_resp(r.task, r.node))
        .map_err(parse_task_err)
}
#[allow(dead_code)]
fn task_update(
    store: &Store,
    caller: &Caller,
    req: impromptu_tasks::TaskUpdateReq,
) -> Result<TestTaskOut, impromptu_store::CommitError> {
    impromptu_tasks::update_task_in_store(store, caller, &impromptu_tasks::TasksConfig::default(), req)
        .map(|r| wrap_task_resp(r.task, r.node))
        .map_err(parse_task_err)
}

fn create_goal_linked_task(
    store: &Store,
    caller: &Caller,
    req: TaskCreateReq,
    goal_id: Option<&str>,
    allow_unbound: bool,
) -> TestTaskOut {
    let mut r = req;
    if let Some(gid) = goal_id.filter(|g| *g != "none" && *g != "new") {
        if store.node_get(gid).ok().flatten().is_some_and(|n| n.has_tag("task")) {
            r.parent_id = Some(gid.to_string());
        }
    }
    let out = task_create(store, caller, r).unwrap();
    if goal_id.is_some() || allow_unbound {
        let cur = store.node_get(&out.task.id).unwrap().unwrap();
        let mut body = cur.body.as_object().cloned().unwrap_or_default();
        if let Some(gid) = goal_id {
            body.insert("goal_id".into(), serde_json::json!(gid));
        }
        if allow_unbound {
            body.insert("allow_unbound".into(), serde_json::json!(true));
        }
        store
            .commit_as(
                caller,
                &[],
                &[impromptu_store::CommitOp::PutNode {
                    id: Some(cur.id.clone()),
                    tags: cur.tags.clone(),
                    owner: cur.owner.clone(),
                    body: serde_json::Value::Object(body),
                }],
            )
            .unwrap();
        if let Some(gid) = goal_id.filter(|g| *g != "none" && *g != "new") {
            if store.node_get(gid).ok().flatten().is_some_and(|n| n.has_tag("goal")) {
                let _ = store.edge_put_kind(
                    caller,
                    &cur.id,
                    &impromptu_store::Handle::Node(gid.to_string()),
                    "step_of",
                );
            }
        }
    }
    let n = store.node_get(&out.task.id).unwrap().unwrap(); wrap_task_resp(impromptu_tasks::node_to_task(&n).unwrap(), n)
}

use impromptu_swarm::wake_router::EVENT_WAKE_PREVIEW;
use impromptu_swarm::{
    actor_get, actor_patch_meta, actor_upsert_host_spawn, attach_error_escalation,
    classify_pm_actor_state, configure_swarm_store, format_active_pm_tasks_index,
    goal_declared_pm_owner, goal_timeline, goal_upsert, is_ephemeral_actor, is_fork_actor,
    is_pm_instance_principal, is_retired_actor, list_active_pm_tasks, mark_actor_offline,
    mark_actor_retired_as, pool_principal_for_scope, record_turn_end, record_turn_start,
    reply_in_store, resolve_role_pools, set_working_on, task_pm_actor_id, task_pm_principal,
    ActorBridge, ActorBridgeConfig, ActorUpsertReq, AgentStopArgs, AgentTypeId, AttentionCap,
    CapacityWatchdogConfig, DeployConfig, DispatchLedger, GoalShepherdState, GoalStatus, GoalSync,
    GoalUpsertReq, NudgeKind, PoolBinding, PoolScope, ReplyReq, RoleLifecycle, RolePoolConfig,
    Spawn, SpawnConfig, Swarm, SwarmCapacityWatchdog, TaskDispatchConfig, TaskDispatcher,
    WakeRouter, EDGE_SUBSCRIBES, EVENT_CRON_TICK, EVENT_GOAL_PM_RECEIPT, EVENT_ROLE_ESCALATED,
    EVENT_TASK_CIRCUIT_OPEN, EVENT_TASK_DISPATCH_FAILED, EVENT_TASK_PROMOTED,
    EVENT_TRACE_GOAL_NUDGE, EVENT_WAKE_DELIVER, META_ACTIVE_THREAD, META_GOAL_ID,
    META_MANUALLY_STOPPED, META_ORIGIN_THREAD_ID, PM_TASK_PRINCIPAL_PREFIX,
    STATE_TASK_DISPATCH_STATE, TAG_ROLE_PM,
};
use impromptu_turn::ContextTurnExt;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn open_immediate_store(config_path: Option<&Path>) -> Store {
    let store = in_memory_store();
    configure_swarm_store(&store);
    let mut swarm = Swarm {
        disabled: vec!["actor_liveness".into()],
        attention_cap: AttentionCap { window_ms: 0, ..AttentionCap::default() },
        ..Swarm::default()
    };
    if let Some(cp) = config_path {
        swarm.review_gate = swarm.review_gate.with_config_path(Some(cp.to_path_buf())).unwrap();
    }
    store.install_hook_plugin(&swarm).expect("install Swarm store rules");
    store
}

fn open_clocked_store(start_ms: i64, mut goal_sync: GoalSync) -> (Store, Arc<AtomicI64>) {
    let clock_val = Arc::new(AtomicI64::new(start_ms));
    let c1 = Arc::clone(&clock_val);
    let clock_fn: ClockFn = Arc::new(move || c1.load(Ordering::SeqCst));
    let store = Store::from_backend(Arc::new(MemoryBackend::new().with_clock(Arc::clone(&clock_fn))));
    configure_swarm_store(&store);
    goal_sync = goal_sync.with_clock(clock_fn);
    let swarm = Swarm {
        disabled: vec!["actor_liveness".into()],
        attention_cap: AttentionCap { window_ms: 0, ..AttentionCap::default() },
        goal_sync,
        ..Swarm::default()
    };
    store.install_hook_plugin(&swarm).expect("install clocked Swarm");
    (store, clock_val)
}

fn register_agent(
    store: &Store,
    bare: &str,
    role: &str,
    extra_tags: &[&str],
    spec: Option<Value>,
    meta: Option<Value>,
) {
    let role_tag = format!("role:{role}");
    let mut tags: Vec<String> = extra_tags.iter().map(|t| (*t).to_string()).collect();
    tags.push(role_tag.clone());
    let _ = actor_upsert_host_spawn(
        store,
        &Caller::new(bare),
        ActorUpsertReq {
            id: Some(bare.into()),
            handles: vec![format!("agent:{bare}"), role_tag.clone()],
            tags,
            spec,
            meta,
            ..Default::default()
        },
        &[role_tag],
    );
}

fn register_scoped_pm(store: &Store, bare: &str, goal_id: &str) {
    let bound = format!("ephemeral_for:{goal_id}");
    register_agent(
        store,
        bare,
        "pm",
        &["ephemeral", &bound, "pool:pm"],
        Some(json!({
            "role": "pm",
            "model": "test-pm-model",
            "target": format!("proc://{bare}"),
            "keep_alive": true,
        })),
        Some(json!({
            "parent_agent_id": "lead",
            "ephemeral": true,
            "ephemeral_for": goal_id,
            "pool_role": "pm",
            "pool_binding": "goal_shepherd",
            "goal_id": goal_id,
        })),
    );
}

fn wake_targets_since(store: &Store, since: u64) -> BTreeSet<String> {
    store
        .events_since(since, Some(5000))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_WAKE_DELIVER)
        .map(|e| e.target)
        .collect()
}

fn events_of_kind_since(store: &Store, since: u64, kind: &str) -> Vec<StoreEvent> {
    store
        .events_since(since, Some(5000))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == kind)
        .collect()
}

fn post_human(store: &Store, body: &str, thread_id: Option<&str>, to: Vec<String>) -> String {
    reply_in_store(
        store,
        &Caller::new("human:alice"),
        ReplyReq {
            body: body.into(),
            thread_id: thread_id.map(str::to_string),
            node_id: thread_id.map(str::to_string),
            channel: Some("main".into()),
            to,
            ..Default::default()
        },
    )
    .unwrap()
    .message
    .id
}

fn write_fake_imp(dir: &Path) -> (PathBuf, PathBuf) {
    let log_dir = dir.join("invocations");
    fs::create_dir_all(&log_dir).unwrap();
    let bin = dir.join("fake-imp.sh");
    let script = format!(
        r#"#!/bin/sh
set -eu
LOG_DIR="{log_dir}"
PRINCIPAL=""
RESUME=""
prev=""
expect_val=0
for a in "$@"; do
  if [ "$expect_val" = "1" ]; then
    if [ "$prev" = "--principal" ]; then PRINCIPAL="$a"; fi
    if [ "$prev" = "--resume" ]; then RESUME="$a"; fi
    expect_val=0
    prev=""
    continue
  fi
  case "$a" in
    --principal|--role|--model|--stack|--resume|--store|--stores|--fork|--config|--skills|-p|--prompt)
      prev="$a"; expect_val=1
      ;;
    *)
      prev=""
      ;;
  esac
done
ROUND="${{IMP_ROUND:-1}}"
ATTEMPT="${{IMP_ATTEMPT:-1}}"
if [ -n "${{XDG_STATE_HOME:-}}" ] && [ -n "$PRINCIPAL" ]; then
  TDIR="$XDG_STATE_HOME/impromptu/trajectories/2026-12-20"
  mkdir -p "$TDIR"
  TAPE="${{RESUME:-$TDIR/$PRINCIPAL.jsonl}}"
  printf '{{"round":%s,"attempt":%s,"principal":"%s"}}\n' "$ROUND" "$ATTEMPT" "$PRINCIPAL" >> "$TAPE"
fi
OUT="$LOG_DIR/${{PRINCIPAL}}-r${{ROUND}}-a${{ATTEMPT}}-$$.log"
TMP="$OUT.tmp"
{{
  echo "PID=$$"
  echo "PRINCIPAL=$PRINCIPAL"
  echo "RESUME=$RESUME"
  echo "IMP_POOL_ROLE=${{IMP_POOL_ROLE:-}}"
  echo "IMP_SCOPE_ID=${{IMP_SCOPE_ID:-}}"
  echo "IMP_GOAL_ID=${{IMP_GOAL_ID:-}}"
  echo "IMP_ROUND=$ROUND"
  echo "IMP_ATTEMPT=$ATTEMPT"
  for a in "$@"; do
    printf 'ARG=%s\n' "$a"
  done
}} > "$TMP"
mv "$TMP" "$OUT"
HOLD="$LOG_DIR/hold-${{PRINCIPAL}}"
while [ -f "$HOLD" ]; do
  sleep 0.02
done
RC_FILE="$LOG_DIR/rc-${{PRINCIPAL}}"
if [ -f "$RC_FILE" ]; then
  exit "$(cat "$RC_FILE")"
fi
exit 0
"#,
        log_dir = log_dir.display()
    );
    fs::write(&bin, script).unwrap();
    let mut perms = fs::metadata(&bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&bin, perms).unwrap();
    (bin, log_dir)
}

fn read_logs(log_dir: &Path, principal: &str) -> Vec<String> {
    let prefix = format!("{principal}-r");
    let mut files: Vec<PathBuf> = fs::read_dir(log_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".log"))
        })
        .collect();
    files.sort();
    files.into_iter().map(|p| fs::read_to_string(p).unwrap()).collect()
}

fn log_field(log: &str, key: &str) -> Option<String> {
    let want = format!("{key}=");
    log.lines().find_map(|l| l.strip_prefix(&want).map(str::to_string))
}

async fn wait_for_log_count(log_dir: &Path, principal: &str, want: usize) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let logs = read_logs(log_dir, principal);
        if logs.len() >= want {
            return logs;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!(
        "timed out waiting for {want} logs for '{principal}' (got {})",
        read_logs(log_dir, principal).len()
    );
}

async fn wait_until_stopped(spawn: &Spawn, principal: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if !spawn.handle().is_running(principal) {
            tokio::time::sleep(Duration::from_millis(40)).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for '{principal}' to stop");
}

fn build_supervisor(
    store: Store,
    root: &TempDir,
    self_principal: &str,
    imp_binary: PathBuf,
    config_path: Option<PathBuf>,
) -> (Spawn, ActorBridge, Context) {
    let sc = SpawnConfig {
        self_principal: self_principal.into(),
        is_lead: self_principal == "lead",
        persistent: false,
        default_scheme: "proc".into(),
        imp_binary,
        config_path,
        allow_custom_cmd: false,
        state_dir: Some(root.path().join("spawn_state")),
        ..SpawnConfig::default()
    };
    let spawn = Spawn::new(sc);
    let bridge = ActorBridge::new(ActorBridgeConfig::new(store, spawn.handle()));
    let mut ctx = Context::new();
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();
    (spawn, bridge, ctx)
}

fn load_ledger(store: &Store) -> DispatchLedger {
    let sid = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    let node = store.node_get(&sid).unwrap().expect("dispatch ledger exists");
    serde_json::from_value(node.body).unwrap()
}

fn write_pm_swarm_config(path: &Path, pm_max_failures: u32, worker_max_failures: u32) {
    fs::write(
        path,
        format!(
            r#"
[agents.lead]
[agents.lead.config]
system_prompt = "Lead prompt."
model = "test-lead-model"

[agents.pm]
[agents.pm.config]
system_prompt = "PM prompt."
model = "test-pm-model"

[agents.worker]
[agents.worker.config]
system_prompt = "Worker prompt."
model = "test-worker-model"

[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
max_consecutive_failures = {worker_max_failures}
require_review_approval = true

[deploy.lead]
type = "lead"
lifecycle = "standing"

[deploy.pm]
type = "pm"
lifecycle = "scoped"
scope = "goal"
binding = "goal_shepherd"
max_concurrent = 4
max_consecutive_failures = {pm_max_failures}
read_only = true
workspace_mode = "inherit"

[deploy.worker]
type = "worker"
lifecycle = "scoped"
scope = "task"
binding = "task_claim"
max_concurrent = 4
max_consecutive_failures = {worker_max_failures}
workspace_mode = "inherit"
"#
        ),
    )
    .unwrap();
}

#[test]
fn goal_pm_contract_and_config_validation() {
    assert!(AgentTypeId::BUILTIN.contains(&AgentTypeId::PM));
    assert_eq!(AgentTypeId::pm().as_str(), "pm");
    assert_eq!(task_pm_principal("task-42"), "pm-task-42");
    assert_eq!(task_pm_principal("goal-42"), "pm-task-42");
    assert_eq!(task_pm_principal("GOAL-99"), "pm-task-99");
    assert_eq!(task_pm_principal("goal-auto-task-83"), "pm-task-83");
    assert_eq!(task_pm_principal("goal-task-7"), "pm-task-7");
    assert_eq!(task_pm_principal("goal-alpha"), "pm-task-alpha");
    assert_eq!(task_pm_principal("alpha"), "pm-task-alpha");
    assert_eq!(task_pm_principal("node:task-9"), "pm-task-9");
    assert_eq!(task_pm_actor_id("task-42"), "agent:pm-task-42");
    assert_eq!(task_pm_actor_id("goal-42"), "agent:pm-task-42");

    let long_a = format!("goal-{}", "a".repeat(40));
    let long_b = format!("goal-{}b", "a".repeat(39));
    let hashed_inputs = [
        "",
        "goal",
        "task",
        "goal_42",
        "task_42",
        "goal:42",
        "my-goal-2",
        "goal42",
        "goal-my-goal",
        long_a.as_str(),
        long_b.as_str(),
    ];
    let mut seen_hashed = BTreeSet::new();
    for raw in hashed_inputs {
        let p = task_pm_principal(raw);
        let suffix = p.strip_prefix(PM_TASK_PRINCIPAL_PREFIX).expect("pm-task- prefix");
        assert!(!suffix.is_empty(), "empty suffix for {raw:?}: {p}");
        assert!(p.len() <= 40, "too long for {raw:?}: {p} ({})", p.len());
        assert!(!p.contains("goal"), "minted PM principal must not contain 'goal': {raw:?} -> {p}");
        assert_ne!(p, "pm-task-42", "lossy/underscore input must be hashed: {raw:?} -> {p}");
        assert!(seen_hashed.insert(p.clone()), "hash collision for {raw:?}: {p}");
    }

    for valid in ["pm-task-1", "pm-goal-3", "agent:pm-abc", "@pm-1", " agent:pm-9 "] {
        assert!(is_pm_instance_principal(valid), "expected valid: {valid:?}");
    }
    for invalid in ["", "pm", "agent:pm", "@pm", "pm-", "agent:pm- ", "role:pm", "human:pm-1", "store"] {
        assert!(!is_pm_instance_principal(invalid), "expected invalid: {invalid:?}");
    }

    let ok_pool = RolePoolConfig {
        lifecycle: RoleLifecycle::Scoped,
        scope: PoolScope::Goal,
        binding: PoolBinding::GoalShepherd,
        ..Default::default()
    };
    assert!(ok_pool.validate("pm").is_ok());
    assert!(RolePoolConfig { scope: PoolScope::Task, ..ok_pool.clone() }
        .validate("pm")
        .unwrap_err()
        .contains("scope = 'goal'"));
    assert!(RolePoolConfig { lifecycle: RoleLifecycle::Oneshot, ..ok_pool.clone() }
        .validate("pm")
        .unwrap_err()
        .contains("lifecycle = 'scoped'"));
    assert!(RolePoolConfig { binding: PoolBinding::Role, ..ok_pool }
        .validate("pm")
        .unwrap_err()
        .contains("binding = 'goal_shepherd'"));

    let mut ok_dep = DeployConfig::new(AgentTypeId::pm());
    ok_dep.lifecycle = RoleLifecycle::Scoped;
    ok_dep.scope = PoolScope::Goal;
    ok_dep.binding = PoolBinding::GoalShepherd;
    assert!(ok_dep.validate("pm").is_ok());
    assert!(DeployConfig { scope: PoolScope::Thread, ..ok_dep.clone() }
        .validate("pm")
        .unwrap_err()
        .contains("scope = 'goal'"));
    assert!(DeployConfig { lifecycle: RoleLifecycle::Standing, ..ok_dep.clone() }
        .validate("pm")
        .unwrap_err()
        .contains("lifecycle = 'scoped'"));
    assert!(DeployConfig { binding: PoolBinding::Role, ..ok_dep }
        .validate("pm")
        .unwrap_err()
        .contains("binding = 'goal_shepherd'"));

    let store = open_immediate_store(None);
    let lead = Caller::new("agent:lead");
    register_agent(&store, "lead", "lead", &[], None, None);
    let origin = post_human(&store, "Please build a multi-step feature", None, vec![]);

    let auto = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            title: Some("Auto PM goal".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(origin.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let expected_auto = task_pm_actor_id(&auto.goal.id);
    assert_eq!(auto.goal.id, "task-1");
    assert_eq!(expected_auto, "agent:pm-task-1");
    assert_eq!(auto.owner.as_deref(), Some(expected_auto.as_str()));
    assert_eq!(auto.goal.body["owner"].as_str(), Some(expected_auto.as_str()));
    assert_eq!(auto.origin_thread_id.as_deref(), Some(origin.as_str()));

    let alpha = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-alpha".into()),
            title: Some("Alpha".into()),
            owner: Some("role:pm".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(alpha.owner.as_deref(), Some("agent:pm-task-alpha"));

    // Custom distinct `pm-<id>` is preserved idempotently when `owner = "pm:new"` is passed again.
    let custom = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-alpha".into()),
            owner: Some("agent:pm-custom-9".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(custom.owner.as_deref(), Some("agent:pm-custom-9"));
    let kept = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-alpha".into()),
            owner: Some("pm:new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(kept.owner.as_deref(), Some("agent:pm-custom-9"));

    // Clearing owner and bare `pm` compatibility.
    let cleared = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq { id: Some("goal-alpha".into()), owner: Some(String::new()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(cleared.owner, None);
    let bare_pm = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-bare".into()),
            title: Some("Bare PM".into()),
            owner: Some("pm".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(bare_pm.owner.as_deref(), Some("agent:pm"));
    assert_eq!(goal_declared_pm_owner(&bare_pm.goal), None);

    let unowned = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-fast".into()),
            title: Some("Fast lane".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(unowned.owner, None);
    assert_eq!(goal_declared_pm_owner(&unowned.goal), None);
}

#[test]
fn option_b_thread_ownership_wake_exclusivity_and_fallback() {
    let store = open_immediate_store(None);
    let lead = Caller::new("agent:lead");
    register_agent(&store, "lead", "lead", &[], None, None);
    register_scoped_pm(&store, "pm-task-1", "goal-1");
    register_scoped_pm(&store, "pm-task-2", "goal-2");
    register_agent(&store, "pm-board", "program_manager", &[], None, None);

    // Root-channel human messages and unowned threads route to `lead`.
    let s0 = store.head_seq().unwrap();
    let m_root = post_human(&store, "Kick off goal 1", None, vec![]);
    assert_eq!(wake_targets_since(&store, s0), BTreeSet::from(["agent:lead".into()]));

    let s1 = store.head_seq().unwrap();
    let m_other = post_human(&store, "Unrelated root ask", None, vec![]);
    let _ = post_human(&store, "Follow-up on unrelated ask", Some(&m_other), vec![]);
    assert_eq!(wake_targets_since(&store, s1), BTreeSet::from(["agent:lead".into()]));

    // Explicitly subscribe `lead` to `m_root` to verify subscription suppression once handed off.
    store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::PutEdge {
                src: "agent:lead".into(),
                dst: Handle::Node(m_root.clone()),
                kind: Some(EDGE_SUBSCRIBES.into()),
                actor: lead.principal.clone(),
            }],
        )
        .unwrap();

    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-1".into()),
            title: Some("Shepherded goal 1".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(m_root.clone()),
            ..Default::default()
        },
    )
    .unwrap();

    // Unmentioned human follow-up wakes strictly `pm-task-1` (never `lead` or `pm-task-2`).
    let s2 = store.head_seq().unwrap();
    post_human(&store, "How is progress going?", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, s2), BTreeSet::from(["agent:pm-task-1".into()]));

    // Explicit `@lead` mention on a shepherded thread still wakes `lead`.
    let s3 = store.head_seq().unwrap();
    post_human(&store, "Hey @lead can you reprioritize this?", Some(&m_root), vec![]);
    assert!(wake_targets_since(&store, s3).contains("agent:lead"));

    // `to: ["role:pm"]` on a shepherded thread resolves strictly to its owning `pm-task-1`.
    let s4 = store.head_seq().unwrap();
    post_human(&store, "Ping shepherd", Some(&m_root), vec!["role:pm".into()]);
    assert_eq!(wake_targets_since(&store, s4), BTreeSet::from(["agent:pm-task-1".into()]));

    // Broad `role:pm` on an unowned root does not fan out to scoped PM shepherds.
    let s5 = store.head_seq().unwrap();
    post_human(&store, "General @role:pm question", None, vec!["role:pm".into()]);
    let broad = wake_targets_since(&store, s5);
    assert!(!broad.contains("agent:pm-task-1") && !broad.contains("agent:pm-task-2"), "{broad:?}");
    assert!(broad.contains("agent:lead"), "unowned human post must not drop: {broad:?}");

    // Direct in-thread reply by `pm-task-1` preserves exact principal and keeps `lead` quiet.
    let s6 = store.head_seq().unwrap();
    let pm_reply = reply_in_store(
        &store,
        &Caller::new("agent:pm-task-1"),
        ReplyReq {
            body: "Slice 1 is in review; I will update once it lands.".into(),
            thread_id: Some(m_root.clone()),
            node_id: Some(m_root.clone()),
            channel: Some("main".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pm_reply.message.owner, "agent:pm-task-1");
    assert_eq!(pm_reply.event.actor, "agent:pm-task-1");
    assert!(!wake_targets_since(&store, s6).contains("agent:lead"));

    // Explicit cross-goal escalation authored by `pm-task-1` reaches `lead`.
    let s7 = store.head_seq().unwrap();
    let esc = reply_in_store(
        &store,
        &Caller::new("agent:pm-task-1"),
        ReplyReq {
            body: "[escalate] Needs cross-goal re-routing with another stream.".into(),
            thread_id: Some(m_root.clone()),
            node_id: Some(m_root.clone()),
            channel: Some("main".into()),
            to: vec!["role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(esc.message.body["to"], json!(["role:lead"]));
    assert_eq!(wake_targets_since(&store, s7), BTreeSet::from(["agent:lead".into()]));

    // Paged-out `pm-task-1` (with valid respawn spec) stays wakeable and owns the thread.
    actor_patch_meta(
        &store,
        &Caller::new("pm-task-1"),
        "pm-task-1",
        [
            (META_PAGED_OUT.into(), Some(json!(true))),
            (META_PAGED_OUT_REASON.into(), Some(json!("idle_page_out"))),
        ],
        None,
    )
    .unwrap();
    mark_actor_offline(&store, "pm-task-1");
    assert_eq!(
        classify_pm_actor_state(store.node_get("agent:pm-task-1").unwrap().as_ref()),
        GoalShepherdState::PagedOut
    );
    let s8 = store.head_seq().unwrap();
    post_human(&store, "Wake up paged-out shepherd", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, s8), BTreeSet::from(["agent:pm-task-1".into()]));

    // Offline (non-paged-out) `pm-task-1` falls back safely to `lead`.
    actor_patch_meta(
        &store,
        &Caller::new("pm-task-1"),
        "pm-task-1",
        [(META_PAGED_OUT.into(), None), (META_PAGED_OUT_REASON.into(), None)],
        None,
    )
    .unwrap();
    assert_eq!(
        classify_pm_actor_state(store.node_get("agent:pm-task-1").unwrap().as_ref()),
        GoalShepherdState::Offline
    );
    let s9 = store.head_seq().unwrap();
    post_human(&store, "Follow-up while PM offline", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, s9), BTreeSet::from(["agent:lead".into()]));

    // Retired `pm-task-1` falls back safely to `lead`.
    mark_actor_retired_as(&store, Some(&Caller::new("pm-task-1")), "pm-task-1", Some("failed"))
        .unwrap();
    assert_eq!(
        classify_pm_actor_state(store.node_get("agent:pm-task-1").unwrap().as_ref()),
        GoalShepherdState::Retired
    );
    let s10 = store.head_seq().unwrap();
    post_human(&store, "Follow-up while PM retired", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, s10), BTreeSet::from(["agent:lead".into()]));

    // Missing `pm-<id>` falls back safely to `lead`.
    let m_missing = post_human(&store, "Goal with missing PM", None, vec![]);
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-missing".into()),
            title: Some("Missing PM".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(m_missing.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        classify_pm_actor_state(store.node_get("agent:pm-task-missing").unwrap().as_ref()),
        GoalShepherdState::Missing
    );
    let s11 = store.head_seq().unwrap();
    post_human(&store, "Follow-up before PM spawns", Some(&m_missing), vec![]);
    assert_eq!(wake_targets_since(&store, s11), BTreeSet::from(["agent:lead".into()]));

    // Standing non-PM `agent:pm-board` (`role:program_manager`) is not hijacked as a `role:pm` shepherd.
    let m_board = post_human(&store, "Board goal", None, vec![]);
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-board".into()),
            title: Some("Board".into()),
            owner: Some("agent:pm-board".into()),
            origin_message_id: Some(m_board.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let s12 = store.head_seq().unwrap();
    post_human(&store, "Follow-up on board goal", Some(&m_board), vec![]);
    assert_eq!(wake_targets_since(&store, s12), BTreeSet::from(["agent:lead".into()]));
}

#[tokio::test]
async fn goal_scoped_internal_wakes_and_stall_isolation_vs_fast_lane() {
    let start_ms = 1_000_000;
    let mut goal_sync = GoalSync::default();
    goal_sync.stale_after_ms = 60_000;
    goal_sync.nudge_cooldown_ms = 60_000;
    goal_sync.max_nudges_per_sweep = 5;
    let (store, clock) = open_clocked_store(start_ms, goal_sync);
    let lead = Caller::new("agent:lead");
    let worker = Caller::new("agent:worker-1");
    let reviewer = Caller::new("agent:reviewer-1");
    let dispatcher_caller = Caller::new("agent:dispatcher");
    register_agent(&store, "lead", "lead", &[], None, None);
    register_scoped_pm(&store, "pm-task-1", "goal-1");
    register_agent(&store, "worker-1", "worker", &[], None, None);
    register_agent(&store, "reviewer-1", "reviewer", &[], None, None);

    let m_origin = post_human(&store, "Multi-step ask", None, vec![]);
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-1".into()),
            title: Some("Goal 1".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(m_origin),
            ..Default::default()
        },
    )
    .unwrap();
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-missing".into()),
            title: Some("Goal with missing shepherd".into()),
            owner: Some("agent:pm-missing".into()),
            ..Default::default()
        },
    )
    .unwrap();

    create_goal_linked_task(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-g1".into()),
            title: "Step 1".into(),
            status: Some(TaskStatus::InProgress),
            owner: Some("worker-1".into()),
            reviewers: vec!["reviewer-1".into()],
            required_approvals: Some(1),
            ..Default::default()
        },
        Some("goal-1"),
        false,
    );
    create_goal_linked_task(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-fast".into()),
            title: "One-shot fast lane".into(),
            status: Some(TaskStatus::InProgress),
            owner: Some("worker-1".into()),
            reviewers: vec!["reviewer-1".into()],
            required_approvals: Some(1),
            ..Default::default()
        },
        Some("none"), true,
    );

    // 1. Worker handoff on `task-g1` redirects `role:lead` -> `agent:pm-task-1`.
    let s = store.head_seq().unwrap();
    let handoff = reply_in_store(
        &store,
        &worker,
        ReplyReq {
            body: "Ready for review".into(),
            node_id: Some("task-g1".into()),
            to: vec!["role:reviewer".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(handoff.message.body["to"], json!(["role:reviewer", "agent:pm-task-1"]));
    assert_eq!(
        wake_targets_since(&store, s),
        BTreeSet::from(["agent:pm-task-1".into(), "agent:reviewer-1".into()])
    );
    assert!(!store
        .events_since(s, Some(500))
        .unwrap()
        .iter()
        .any(|e| matches!(e.target.as_str(), "role:lead" | "agent:lead" | "lead")));

    // Un-shepherded fast-lane handoff still wakes `lead`.
    let s = store.head_seq().unwrap();
    reply_in_store(
        &store,
        &worker,
        ReplyReq {
            body: "Fast-lane ready".into(),
            node_id: Some("task-fast".into()),
            to: vec!["role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));

    // 2. `task.approved` routes to `pm-task-1` for `task-g1`, and to `lead` for `task-fast`.
    task_update(
        &store,
        &worker,
        TaskUpdateReq {
            task_id: "task-g1".into(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let s = store.head_seq().unwrap();
    task_review(
        &store,
        &reviewer,
        TaskReviewReq {
            task_id: "task-g1".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("lgtm".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    let approved_wakes = wake_targets_since(&store, s);
    assert!(approved_wakes.contains("agent:pm-task-1"), "{approved_wakes:?}");
    assert!(!approved_wakes.contains("agent:lead"), "{approved_wakes:?}");

    task_update(
        &store,
        &worker,
        TaskUpdateReq {
            task_id: "task-fast".into(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let s = store.head_seq().unwrap();
    task_review(
        &store,
        &reviewer,
        TaskReviewReq {
            task_id: "task-fast".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("lgtm".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    let fast_approved = wake_targets_since(&store, s);
    assert!(fast_approved.contains("agent:lead"), "{fast_approved:?}");
    assert!(!fast_approved.contains("agent:pm-task-1"), "{fast_approved:?}");

    // 3. `task.promoted`, `circuit_open`, `failed`, `role_pool.escalated`, `page_in_failed`.
    let s = store.head_seq().unwrap();
    store
        .emit_event(
            &lead,
            EVENT_TASK_PROMOTED,
            "node:task-g1",
            Some(json!({"task_id": "task-g1", "text": "promoted"})),
        )
        .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-1".into()]));

    for kind in [EVENT_TASK_CIRCUIT_OPEN, EVENT_TASK_DISPATCH_FAILED, EVENT_ROLE_ESCALATED] {
        let s = store.head_seq().unwrap();
        store
            .emit_event(
                &dispatcher_caller,
                kind,
                "role:lead",
                Some(json!({"task_id": "task-g1", "principal": "worker-1", "text": kind})),
            )
            .unwrap();
        assert_eq!(
            wake_targets_since(&store, s),
            BTreeSet::from(["agent:pm-task-1".into()]),
            "kind={kind}"
        );
    }

    // Global circuit breaker still reaches `lead`.
    let s = store.head_seq().unwrap();
    store
        .emit_event(
            &dispatcher_caller,
            EVENT_TASK_CIRCUIT_OPEN,
            "role:lead",
            Some(json!({"task_id": "task-g1", "global_circuit_open": true, "text": "global"})),
        )
        .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));

    // Failures of `pm-task-1` itself escalate to `lead`, never back to `pm-task-1`.
    let s = store.head_seq().unwrap();
    store
        .emit_event(
            &dispatcher_caller,
            EVENT_ROLE_ESCALATED,
            "role:lead",
            Some(json!({"goal_id": "goal-1", "principal": "pm-task-1", "text": "pm parked"})),
        )
        .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));

    // 3b. `wait.opened` / `wait.resolved` (`set_waiting_on`) honor goal-shepherd routing:
    // `role:pm` and non-human `role:lead` route to `pm-task-1`, human `role:lead` still reaches
    // `lead`, and a resolved wait originally opened by `lead` routes to `pm-task-1`.
    let human = Caller::new("human:alice");
    let s = store.head_seq().unwrap();
    impromptu_swarm::set_waiting_on(
        &store,
        &worker,
        impromptu_swarm::SetWaitingOnReq {
            node_id: "task-g1".into(),
            add: vec!["role:pm".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-1".into()]));
    impromptu_swarm::set_waiting_on(
        &store,
        &worker,
        impromptu_swarm::SetWaitingOnReq {
            node_id: "task-g1".into(),
            remove: vec!["role:pm".into()],
            ..Default::default()
        },
    )
    .unwrap();

    let s = store.head_seq().unwrap();
    impromptu_swarm::set_waiting_on(
        &store,
        &worker,
        impromptu_swarm::SetWaitingOnReq {
            node_id: "goal-1".into(),
            add: vec!["role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-1".into()]));
    impromptu_swarm::set_waiting_on(
        &store,
        &worker,
        impromptu_swarm::SetWaitingOnReq {
            node_id: "goal-1".into(),
            remove: vec!["role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();

    let s = store.head_seq().unwrap();
    impromptu_swarm::set_waiting_on(
        &store,
        &human,
        impromptu_swarm::SetWaitingOnReq {
            node_id: "goal-1".into(),
            add: vec!["role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));
    impromptu_swarm::set_waiting_on(
        &store,
        &human,
        impromptu_swarm::SetWaitingOnReq {
            node_id: "goal-1".into(),
            remove: vec!["role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();

    impromptu_swarm::set_waiting_on(
        &store,
        &lead,
        impromptu_swarm::SetWaitingOnReq {
            node_id: "goal-1".into(),
            add: vec!["human:alice".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let s = store.head_seq().unwrap();
    impromptu_swarm::set_waiting_on(
        &store,
        &human,
        impromptu_swarm::SetWaitingOnReq {
            node_id: "goal-1".into(),
            remove: vec!["human:alice".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-1".into()]));

    let s = store.head_seq().unwrap();
    store
        .emit_event(
            &lead,
            EVENT_AGENT_PAGE_IN_FAILED,
            "role:lead",
            Some(json!({"actor_id": "agent:worker-1", "node_id": "task-g1", "text": "fail"})),
        )
        .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-1".into()]));

    let s = store.head_seq().unwrap();
    store
        .emit_event(
            &lead,
            EVENT_AGENT_PAGE_IN_FAILED,
            "role:lead",
            Some(json!({"actor_id": "agent:pm-task-1", "node_id": "goal-1", "text": "pm fail"})),
        )
        .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));

    // 4. `worker.error` via `ErrorRelay::notify_fatal_exit` preserves `working_on` hint for routing.
    let mut w_ctx = Context::new();
    let w_relay =
        attach_error_escalation(&mut w_ctx, Some(&store), Some("worker-1"), Some("worker"), Some("lead"))
            .unwrap();
    set_working_on(&store, &worker, Some("task-g1")).unwrap();
    let s = store.head_seq().unwrap();
    w_relay.notify_fatal_exit("boom on goal step");
    let errs = events_of_kind_since(&store, s, "worker.error");
    assert_eq!(errs.len(), 1);
    assert_eq!(errs[0].target, "agent:pm-task-1");
    assert_eq!(errs[0].payload["goal_id"], json!("goal-1"));
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-1".into()]));

    set_working_on(&store, &worker, Some("task-fast")).unwrap();
    let s = store.head_seq().unwrap();
    w_relay.notify_fatal_exit("boom on fast lane");
    let errs = events_of_kind_since(&store, s, "worker.error");
    assert_eq!(errs.len(), 1);
    assert_eq!(errs[0].target, "lead");
    assert!(!wake_targets_since(&store, s).contains("agent:pm-task-1"));

    let mut pm_ctx = Context::new();
    let pm_relay =
        attach_error_escalation(&mut pm_ctx, Some(&store), Some("pm-task-1"), Some("pm"), Some("lead"))
            .unwrap();
    set_working_on(&store, &Caller::new("agent:pm-task-1"), Some("goal-1")).unwrap();
    let s = store.head_seq().unwrap();
    pm_relay.notify_fatal_exit("pm crashed");
    let errs = events_of_kind_since(&store, s, "worker.error");
    assert_eq!(errs.len(), 1);
    assert_eq!(errs[0].target, "lead");
    assert!(!wake_targets_since(&store, s).contains("agent:pm-task-1"));

    // 5. `SwarmCapacityWatchdog` checkpoint & escalate stall nudges.
    create_goal_linked_task(
        &store,
        &worker,
        TaskCreateReq {
            id: Some("task-g1-stall".into()),
            title: "Stalled goal step".into(),
            status: Some(TaskStatus::InProgress),
            owner: Some("worker-1".into()),
            ..Default::default()
        },
        Some("goal-1"),
        false,
    );
    create_goal_linked_task(
        &store,
        &worker,
        TaskCreateReq {
            id: Some("task-fast-stall".into()),
            title: "Stalled fast step".into(),
            status: Some(TaskStatus::InProgress),
            owner: Some("worker-1".into()),
            ..Default::default()
        },
        Some("none"), false,
    );
    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        stall_checkpoint_secs: 100,
        stall_escalate_secs: 300,
        nudge_cooldown_secs: 60,
        escalation_target: "role:lead".into(),
        ..CapacityWatchdogConfig::default()
    });
    let cp = wd.sweep(&store, &lead, start_ms + 150_000).unwrap();
    let g_cp = cp.nudges.iter().find(|n| n.node_id == "task-g1-stall").unwrap();
    let f_cp = cp.nudges.iter().find(|n| n.node_id == "task-fast-stall").unwrap();
    assert_eq!((g_cp.kind, g_cp.target.as_str()), (NudgeKind::Checkpoint, "agent:pm-task-1"));
    assert_eq!((f_cp.kind, f_cp.target.as_str()), (NudgeKind::Checkpoint, "agent:worker-1"));

    let es = wd.sweep(&store, &lead, start_ms + 350_000).unwrap();
    let g_es = es.nudges.iter().find(|n| n.node_id == "task-g1-stall").unwrap();
    let f_es = es.nudges.iter().find(|n| n.node_id == "task-fast-stall").unwrap();
    assert_eq!((g_es.kind, g_es.target.as_str()), (NudgeKind::Escalate, "agent:pm-task-1"));
    assert_eq!((f_es.kind, f_es.target.as_str()), (NudgeKind::Escalate, "role:lead"));

    // 6. `GoalSync` `goal_stale` routes to `pm-task-1` and falls back to `lead` for missing PM.
    clock.store(start_ms + 120_000, Ordering::SeqCst);
    let s = store.head_seq().unwrap();
    store.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({}))).await.unwrap();
    let nudges = events_of_kind_since(&store, s, EVENT_TRACE_GOAL_NUDGE);
    assert_eq!(nudges.len(), 2, "expected 2 stale goal nudges: {nudges:?}");
    let wakes = events_of_kind_since(&store, s, EVENT_WAKE_DELIVER);
    let g1_wakes: BTreeSet<&str> = wakes
        .iter()
        .filter(|e| e.payload["node_id"] == "goal-1")
        .map(|e| e.target.as_str())
        .collect();
    let gm_wakes: BTreeSet<&str> = wakes
        .iter()
        .filter(|e| e.payload["node_id"] == "goal-missing")
        .map(|e| e.target.as_str())
        .collect();
    assert_eq!(g1_wakes, BTreeSet::from(["agent:pm-task-1"]), "wakes={wakes:?}");
    assert_eq!(gm_wakes, BTreeSet::from(["agent:lead"]), "wakes={wakes:?}");

    // 7. `goal.pm_receipt`: preview-only on normal completion, waking on `escalation: true`.
    let s = store.head_seq().unwrap();
    store
        .emit_event(
            &lead,
            EVENT_GOAL_PM_RECEIPT,
            "node:goal-1",
            Some(json!({
                "goal_id": "goal-1",
                "pm_id": "agent:pm-task-1",
                "recipient": "role:lead",
                "escalation": false,
                "text": "[pm-receipt] goal-1 closed",
            })),
        )
        .unwrap();
    assert!(wake_targets_since(&store, s).is_empty());
    let previews = events_of_kind_since(&store, s, EVENT_WAKE_PREVIEW);
    assert_eq!(previews.len(), 1);
    assert_eq!(previews[0].target, WakeRouter::preview_target("agent:lead"));

    let s = store.head_seq().unwrap();
    store
        .emit_event(
            &Caller::new("agent:pm-task-1"),
            EVENT_GOAL_PM_RECEIPT,
            "node:goal-1",
            Some(json!({
                "goal_id": "goal-1",
                "pm_id": "agent:pm-task-1",
                "recipient": "role:lead",
                "escalation": true,
                "text": "[pm-receipt] needs cross-goal re-route",
            })),
        )
        .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));
}

#[tokio::test]
async fn actor_bridge_appends_compact_changed_only_active_pm_tasks_index() {
    let root = TempDir::new().unwrap();
    let (fake_imp, _) = write_fake_imp(root.path());
    let store = open_immediate_store(None);
    let lead = Caller::new("agent:lead");
    register_agent(&store, "lead", "lead", &[], None, None);
    register_agent(&store, "worker-1", "worker", &[], None, None);
    register_agent(&store, "pm-board", "program_manager", &[], None, None);

    let (_spawn, _bridge, mut ctx) =
        build_supervisor(store.clone(), &root, "lead", fake_imp.clone(), None);
    ctx.update_turn_state(|s| s.system_prompt = "FROZEN".into());
    let q = EventQueue::default();
    let stop = CancellationToken::new();

    // Turn 1: no PM-owned goals -> nothing appended.
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 1})), 1, &q, &stop)
        .await
        .unwrap();
    assert!(ctx.turn_state().messages.is_empty());
    assert_eq!(ctx.turn_state().system_prompt, "FROZEN");

    let m_root = post_human(&store, "Start indexed goal", None, vec![]);
    register_scoped_pm(&store, "pm-task-1", "goal-1");
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-1".into()),
            title: Some("Indexed feature".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(m_root.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    create_goal_linked_task(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-idx-1".into()),
            title: "Only step".into(),
            ..Default::default()
        },
        Some("goal-1"),
        false,
    );
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-board".into()),
            title: Some("Non-PM standing owner".into()),
            owner: Some("agent:pm-board".into()),
            ..Default::default()
        },
    )
    .unwrap();

    let entries = list_active_pm_tasks(&store, 10).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].goal_id, "goal-1");
    assert_eq!(entries[0].pm_state, GoalShepherdState::Active);
    assert_eq!(entries[0].step_count, 1);

    // Turn 2: appends compact index at tail without mutating `system_prompt`.
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 2})), 2, &q, &stop)
        .await
        .unwrap();
    assert_eq!(ctx.turn_state().system_prompt, "FROZEN");
    assert_eq!(ctx.turn_state().messages.len(), 1);
    let idx1 = &ctx.turn_state().messages[0].content;
    assert!(idx1.starts_with("[active-pm-tasks]"), "{idx1}");
    assert!(!idx1.contains("[active-pm-goals]"), "{idx1}");
    assert!(idx1.contains("existing task's shepherd"), "{idx1}");
    assert!(idx1.contains("goal-1 (active, 1 step)"), "{idx1}");
    assert!(idx1.contains("owner=@pm-task-1 [active]"), "{idx1}");
    assert!(idx1.contains(&format!("thread={m_root}")), "{idx1}");
    assert!(!idx1.contains("goal-board"), "{idx1}");

    // Turn 3: unchanged -> deduplicated.
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 3})), 3, &q, &stop)
        .await
        .unwrap();
    assert_eq!(ctx.turn_state().messages.len(), 1);

    // Non-lead actor never receives `[active-pm-tasks]`.
    let (_ws, _wb, mut w_ctx) = build_supervisor(store.clone(), &root, "worker-1", fake_imp, None);
    w_ctx
        .dispatch_turn_event(Event::new("turn.start", json!({"turn": 1})), 1, &q, &stop)
        .await
        .unwrap();
    assert!(w_ctx.turn_state().messages.is_empty());

    // Turn 4: shepherd goes offline -> updated index appended.
    mark_actor_offline(&store, "pm-task-1");
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 4})), 4, &q, &stop)
        .await
        .unwrap();
    assert_eq!(ctx.turn_state().messages.len(), 2);
    assert!(ctx.turn_state().messages[1].content.contains("owner=@pm-task-1 [offline]"));

    // Turn 5 & 6: goal closes -> single closure note, then silent.
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-1".into()),
            status: Some(GoalStatus::Shipped),
            ..Default::default()
        },
    )
    .unwrap();
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 5})), 5, &q, &stop)
        .await
        .unwrap();
    assert_eq!(ctx.turn_state().messages.len(), 3);
    assert!(ctx.turn_state().messages[2]
        .content
        .contains("[active-pm-tasks] All previously listed PM-shepherded tasks have closed."));
    ctx.dispatch_turn_event(Event::new("turn.start", json!({"turn": 6})), 6, &q, &stop)
        .await
        .unwrap();
    assert_eq!(ctx.turn_state().messages.len(), 3);
}

#[tokio::test]
async fn task_dispatcher_goal_pm_lifecycle_fast_lane_escalation_and_retirement() {
    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    write_pm_swarm_config(&cfg_path, 2, 1);

    let store = open_immediate_store(Some(&cfg_path));
    let lead = Caller::new("agent:lead");
    register_agent(&store, "lead", "lead", &[], None, None);
    let (spawn, _bridge, _ctx) =
        build_supervisor(store.clone(), &root, "lead", fake_imp, Some(cfg_path.clone()));
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // 1. Zero-`pm` fast lane: simple one-shot task spawns only its worker, zero `pm-*`.
    fs::write(log_dir.join("hold-worker-task-fast"), "1").unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-fast".into()),
                tags: vec!["task".into(), "status:todo".into()],
                body: json!({"title": "Fast task", "status": "todo", "priority": 1, "channel": "main", "created_ms": 100}),
                expected_version: None,
            },
        )
        .unwrap();
    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.dispatched.len(), 1);
    assert_eq!(r1.dispatched[0].worker_id, "worker-task-fast");
    assert!(r1.role_dispatched.is_empty(), "fast lane must not spawn a PM: {:?}", r1.role_dispatched);
    assert!(load_ledger(&store).goal_scopes.is_empty());

    // 2. On-demand handoff / escalation to a dedicated `pm-task-10` shepherd.
    let m_root = post_human(&store, "Expand this into a multi-step goal", None, vec![]);
    fs::write(log_dir.join("hold-pm-task-10"), "1").unwrap();
    let g = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-10".into()),
            title: Some("Escalated goal".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(m_root.clone()),
            add_steps: vec!["task-fast".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g.owner.as_deref(), Some("agent:pm-task-10"));

    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(r2.role_dispatched.len(), 1);
    assert_eq!(r2.role_dispatched[0].principal, "pm-task-10");
    assert_eq!(r2.role_dispatched[0].binding, PoolBinding::GoalShepherd);
    assert_eq!(r2.role_dispatched[0].scope_kind, PoolScope::Goal);

    let logs = wait_for_log_count(&log_dir, "pm-task-10", 1).await;
    assert_eq!(log_field(&logs[0], "PRINCIPAL").as_deref(), Some("pm-task-10"));
    assert_eq!(log_field(&logs[0], "IMP_GOAL_ID").as_deref(), Some("goal-10"));
    assert_eq!(log_field(&logs[0], "IMP_POOL_ROLE").as_deref(), Some("pm"));
    assert!(logs[0].lines().any(|l| l == "ARG=--keep-alive"), "expected --keep-alive:\n{}", logs[0]);

    let pm = actor_get(&store, "pm-task-10").unwrap().expect("pm actor registered");
    assert!(pm.tags.iter().any(|t| t == TAG_ROLE_PM), "{:?}", pm.tags);
    assert!(pm.tags.iter().any(|t| t == "pool:pm"), "{:?}", pm.tags);
    assert!(is_ephemeral_actor(&pm));
    assert!(!is_fork_actor(&pm));
    assert_eq!(pm.meta["parent_agent_id"], json!("lead"));
    assert_eq!(pm.meta[META_GOAL_ID], json!("goal-10"));
    assert_eq!(pm.meta[META_ORIGIN_THREAD_ID], json!(m_root));
    assert_eq!(pm.meta[META_ACTIVE_THREAD], json!(m_root));
    assert_eq!(pm.working_on.as_deref(), Some("goal-10"));
    let pm_prompt = pm.spec["prompt"].as_str().unwrap_or("");
    assert!(
        pm_prompt.starts_with("Shepherd task `goal-10` as `pm-task-10` round 1:"),
        "unexpected PM prompt: {pm_prompt}"
    );
    assert!(!pm_prompt.contains("Shepherd goal"), "{pm_prompt}");

    // Subsequent sweep does not double-spawn `pm-task-10`.
    let r3 = dispatcher.run_once().await.unwrap();
    assert!(r3.role_dispatched.is_empty());
    assert_eq!(read_logs(&log_dir, "pm-task-10").len(), 1);

    // 3. Worker failure/circuit-open on the attached step routes strictly to `agent:pm-task-10`.
    fs::write(log_dir.join("rc-worker-task-fast"), "3").unwrap();
    let _ = fs::remove_file(log_dir.join("hold-worker-task-fast"));
    wait_until_stopped(&spawn, "worker-task-fast").await;
    let before_fail = store.head_seq().unwrap();
    let r_fail = dispatcher.run_once().await.unwrap();
    assert!(r_fail.circuit_opened.iter().any(|id| id == "task-fast"), "{r_fail:?}");
    let circuits = events_of_kind_since(&store, before_fail, EVENT_TASK_CIRCUIT_OPEN);
    assert_eq!(circuits.len(), 1, "{circuits:?}");
    assert_eq!(circuits[0].target, "agent:pm-task-10");
    assert!(!wake_targets_since(&store, before_fail).contains("agent:lead"));

    // 4. Terminal goal waits for an active closeout turn before retiring `pm-task-10`.
    record_turn_start(&store, "pm-task-10", &json!({"thread_id": m_root}), None).unwrap();
    goal_upsert(
        &store,
        &Caller::new("agent:pm-task-10"),
        GoalUpsertReq {
            id: Some("goal-10".into()),
            status: Some(GoalStatus::Shipped),
            ..Default::default()
        },
    )
    .unwrap();
    let before_grace = store.head_seq().unwrap();
    dispatcher.run_once().await.unwrap();
    assert!(spawn.handle().is_running("pm-task-10"), "must wait for active closeout turn");
    assert!(!is_retired_actor(&actor_get(&store, "pm-task-10").unwrap().unwrap()));
    assert!(events_of_kind_since(&store, before_grace, EVENT_GOAL_PM_RECEIPT).is_empty());

    // 5. Once closeout turn ends, `pm-task-10` stops, retires, and emits one preview-only receipt.
    record_turn_end(&store, "pm-task-10", None).unwrap();
    let before_retire = store.head_seq().unwrap();
    let r_retire = dispatcher.run_once().await.unwrap();
    wait_until_stopped(&spawn, "pm-task-10").await;
    // Run a second sweep to confirm idempotency (and ensure no duplicate receipt or respawn).
    let r_idem = dispatcher.run_once().await.unwrap();
    assert!(r_idem.role_dispatched.is_empty());

    let slot_done = &load_ledger(&store).goal_scopes["goal-10"].role_slots["pm#1"];
    assert!(slot_done.retired && !slot_done.active && !slot_done.parked, "{slot_done:?}");
    assert!(
        r_retire.retired_principals.iter().any(|p| p == "pm-task-10")
            || r_retire.reaped_workers.iter().any(|p| p == "pm-task-10")
            || r_idem.retired_principals.iter().any(|p| p == "pm-task-10")
            || r_idem.reaped_workers.iter().any(|p| p == "pm-task-10"),
        "expected pm-task-10 retired/reaped: r_retire={r_retire:?} r_idem={r_idem:?}"
    );
    match actor_get(&store, "pm-task-10").unwrap() {
        Some(pm_done) => {
            assert!(is_retired_actor(&pm_done));
            assert_eq!(pm_done.working_on, None);
            assert_ne!(pm_done.meta.get(META_MANUALLY_STOPPED), Some(&json!(true)));
        }
        None => {
            assert!(events_of_kind_since(&store, before_retire, EVENT_AGENT_RETIRED)
                .iter()
                .any(|e| e.target == "agent:pm-task-10"));
        }
    }
    let receipts = events_of_kind_since(&store, before_retire, EVENT_GOAL_PM_RECEIPT);
    assert_eq!(receipts.len(), 1, "{receipts:?}");
    assert_eq!(receipts[0].target, "node:goal-10");
    assert_eq!(receipts[0].payload["pm_id"], json!("agent:pm-task-10"));
    assert_eq!(receipts[0].payload["status"], json!("shipped"));
    assert!(goal_timeline(&store, "goal-10", 0, None)
        .unwrap()
        .iter()
        .any(|e| e.kind == EVENT_GOAL_PM_RECEIPT));
    assert!(events_of_kind_since(&store, before_retire, EVENT_WAKE_PREVIEW)
        .iter()
        .any(|e| e.target == WakeRouter::preview_target("agent:lead")));
    assert!(!wake_targets_since(&store, before_retire).contains("agent:lead"));

    // 6. Reopening the goal cleanly re-dispatches `pm-task-10`; archiving retires it again.
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-10".into()),
            status: Some(GoalStatus::Active),
            ..Default::default()
        },
    )
    .unwrap();
    let r_reopen = dispatcher.run_once().await.unwrap();
    assert_eq!(r_reopen.role_dispatched.len(), 1);
    assert_eq!(r_reopen.role_dispatched[0].principal, "pm-task-10");
    wait_for_log_count(&log_dir, "pm-task-10", 2).await;
    assert!(!is_retired_actor(&actor_get(&store, "pm-task-10").unwrap().unwrap()));

    let before_arch = store.head_seq().unwrap();
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-10".into()),
            status: Some(GoalStatus::Archived),
            ..Default::default()
        },
    )
    .unwrap();
    let r_arch = dispatcher.run_once().await.unwrap();
    wait_until_stopped(&spawn, "pm-task-10").await;
    let arch_receipts = events_of_kind_since(&store, before_arch, EVENT_GOAL_PM_RECEIPT);
    assert_eq!(arch_receipts.len(), 1, "{arch_receipts:?}");
    assert_eq!(arch_receipts[0].payload["status"], json!("archived"));
    assert!(load_ledger(&store).goal_scopes["goal-10"].role_slots["pm#1"].retired);
    assert!(
        r_arch.retired_principals.iter().any(|p| p == "pm-task-10")
            || r_arch.reaped_workers.iter().any(|p| p == "pm-task-10")
    );
    assert!(actor_get(&store, "pm-task-10").unwrap().is_none_or(|a| is_retired_actor(&a)));
    let _ = fs::remove_file(log_dir.join("hold-pm-task-10"));
}

#[tokio::test]
async fn task_dispatcher_goal_pm_crash_restart_recovery_and_paged_out_preservation() {
    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    write_pm_swarm_config(&cfg_path, 2, 2);

    let store = open_immediate_store(Some(&cfg_path));
    let lead = Caller::new("agent:lead");
    register_agent(&store, "lead", "lead", &[], None, None);
    let m_root = post_human(&store, "Resilient goal", None, vec![]);
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-20".into()),
            title: Some("Resilient".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(m_root.clone()),
            ..Default::default()
        },
    )
    .unwrap();

    fs::write(log_dir.join("hold-pm-task-20"), "1").unwrap();
    let (spawn1, _b1, _c1) =
        build_supervisor(store.clone(), &root, "lead", fake_imp.clone(), Some(cfg_path.clone()));
    let d1 = TaskDispatcher::new(
        store.clone(),
        spawn1.handle(),
        TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap(),
    )
    .unwrap();
    d1.run_once().await.unwrap();
    wait_for_log_count(&log_dir, "pm-task-20", 1).await;

    // 1. Supervisor restart while PID is still live does NOT double-spawn `pm-task-20`.
    let (spawn_live, _bl, _cl) =
        build_supervisor(store.clone(), &root, "lead", fake_imp.clone(), Some(cfg_path.clone()));
    let d_live = TaskDispatcher::new(
        store.clone(),
        spawn_live.handle(),
        TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap(),
    )
    .unwrap();
    let r_live = d_live.run_once().await.unwrap();
    assert!(r_live.role_dispatched.is_empty(), "live PID must not double-spawn: {r_live:?}");
    assert_eq!(read_logs(&log_dir, "pm-task-20").len(), 1);

    // 2. Supervisor restart after dead PID recovers the exact same `pm-task-20` with `--resume`.
    let _ = fs::remove_file(log_dir.join("hold-pm-task-20"));
    wait_until_stopped(&spawn1, "pm-task-20").await;
    fs::write(log_dir.join("hold-pm-task-20"), "1").unwrap();
    let (spawn2, _b2, _c2) =
        build_supervisor(store.clone(), &root, "lead", fake_imp, Some(cfg_path.clone()));
    let d2 = TaskDispatcher::new(
        store.clone(),
        spawn2.handle(),
        TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap(),
    )
    .unwrap();
    let r_rec = d2.run_once().await.unwrap();
    assert_eq!(r_rec.role_dispatched.len(), 1);
    assert_eq!(r_rec.role_dispatched[0].principal, "pm-task-20");
    assert!(r_rec.role_dispatched[0].resumed, "expected tape resume: {r_rec:?}");
    let logs2 = wait_for_log_count(&log_dir, "pm-task-20", 2).await;
    assert!(
        logs2.iter().any(|l| log_field(l, "RESUME").is_some_and(|r| r.ends_with("pm-task-20.jsonl"))),
        "expected --resume tape in logs: {logs2:?}"
    );
    let slot = &load_ledger(&store).goal_scopes["goal-20"].role_slots["pm#1"];
    assert_eq!(slot.consecutive_failures, 0);

    // 3. First crash: `Spawn` does not auto-respawn; `TaskDispatcher` recovers with fresh attempt.
    fs::write(log_dir.join("rc-pm-task-20"), "7").unwrap();
    let _ = fs::remove_file(log_dir.join("hold-pm-task-20"));
    wait_until_stopped(&spawn2, "pm-task-20").await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(!spawn2.handle().is_running("pm-task-20"), "Spawn must not bypass TaskDispatcher");
    assert_eq!(read_logs(&log_dir, "pm-task-20").len(), 2);

    fs::write(log_dir.join("hold-pm-task-20"), "1").unwrap();
    let r_retry = d2.run_once().await.unwrap();
    assert_eq!(r_retry.role_dispatched.len(), 1);
    assert_eq!(r_retry.role_dispatched[0].principal, "pm-task-20");
    assert!(!r_retry.role_dispatched[0].resumed);
    wait_for_log_count(&log_dir, "pm-task-20", 3).await;
    assert!(!is_retired_actor(&actor_get(&store, "pm-task-20").unwrap().unwrap()));
    assert_eq!(load_ledger(&store).goal_scopes["goal-20"].role_slots["pm#1"].consecutive_failures, 1);

    // 4. Second crash hits retry cap (2/2): parks, retires, escalates to `role:lead`, falls back.
    let _ = fs::remove_file(log_dir.join("hold-pm-task-20"));
    wait_until_stopped(&spawn2, "pm-task-20").await;
    let before_cap = store.head_seq().unwrap();
    let r_cap = d2.run_once().await.unwrap();
    assert!(r_cap.role_dispatched.is_empty());
    assert!(load_ledger(&store).goal_scopes["goal-20"].role_slots["pm#1"].parked);
    assert!(is_retired_actor(&actor_get(&store, "pm-task-20").unwrap().unwrap()));
    let escs = events_of_kind_since(&store, before_cap, EVENT_ROLE_ESCALATED);
    assert_eq!(escs.len(), 1, "{escs:?}");
    assert_eq!(escs[0].target, "role:lead");
    assert_eq!(escs[0].payload["principal"], json!("pm-task-20"));
    assert!(
        escs[0].payload["text"].as_str().is_some_and(|t| t.contains("for task `goal-20`")),
        "{:?}",
        escs[0].payload
    );
    assert!(d2.run_once().await.unwrap().role_dispatched.is_empty());

    let before_fb = store.head_seq().unwrap();
    post_human(&store, "Anyone there after PM hit retry cap?", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, before_fb), BTreeSet::from(["agent:lead".into()]));

    // 5. Paged-out shepherd is neither eagerly respawned nor retired until its goal closes.
    fs::write(log_dir.join("hold-pm-task-21"), "1").unwrap();
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-21".into()),
            title: Some("Paged goal".into()),
            owner: Some("pm:new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    d2.run_once().await.unwrap();
    wait_for_log_count(&log_dir, "pm-task-21", 1).await;

    actor_patch_meta(
        &store,
        &Caller::new("pm-task-21"),
        "pm-task-21",
        [
            (META_PAGED_OUT.into(), Some(json!(true))),
            (META_PAGED_OUT_REASON.into(), Some(json!("idle_page_out"))),
        ],
        None,
    )
    .unwrap();
    spawn2
        .handle()
        .tool_stop(AgentStopArgs {
            principal: "pm-task-21".into(),
            delete: Some(false),
            reason: Some("idle_page_out".into()),
        })
        .await
        .unwrap();
    wait_until_stopped(&spawn2, "pm-task-21").await;
    mark_actor_offline(&store, "pm-task-21");

    let r_paged = d2.run_once().await.unwrap();
    assert!(r_paged.role_dispatched.is_empty(), "must not eagerly respawn paged-out PM");
    assert_eq!(
        classify_pm_actor_state(store.node_get("agent:pm-task-21").unwrap().as_ref()),
        GoalShepherdState::PagedOut
    );
    assert!(!load_ledger(&store).goal_scopes["goal-21"].role_slots["pm#1"].parked);

    let before_close = store.head_seq().unwrap();
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-21".into()),
            status: Some(GoalStatus::Archived),
            ..Default::default()
        },
    )
    .unwrap();
    let r_close = d2.run_once().await.unwrap();
    let slot21 = &load_ledger(&store).goal_scopes["goal-21"].role_slots["pm#1"];
    assert!(slot21.retired && !slot21.active && !slot21.parked, "{slot21:?}");
    assert!(
        r_close.retired_principals.iter().any(|p| p == "pm-task-21")
            || r_close.reaped_workers.iter().any(|p| p == "pm-task-21")
    );
    match actor_get(&store, "pm-task-21").unwrap() {
        Some(pm21) => {
            assert!(is_retired_actor(&pm21));
            assert!(!is_paged_out_actor(&pm21));
        }
        None => {
            assert!(events_of_kind_since(&store, before_close, EVENT_AGENT_RETIRED)
                .iter()
                .any(|e| e.target == "agent:pm-task-21"));
        }
    }
    assert_eq!(events_of_kind_since(&store, before_close, EVENT_GOAL_PM_RECEIPT).len(), 1);
    let _ = fs::remove_file(log_dir.join("hold-pm-task-21"));
}

#[test]
fn pm_task_allocation_avoids_collisions_and_supports_migrated_containers() {
    let store = open_immediate_store(None);
    let lead = Caller::new("agent:lead");
    register_agent(&store, "lead", "lead", &[], None, None);

    // Pool principal derivation always emits `pm-task-<id>` for GoalShepherd pools.
    let mut cfg = TaskDispatchConfig::default();
    cfg.pools.insert(
        "pm".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            scope: PoolScope::Goal,
            binding: PoolBinding::GoalShepherd,
            ..Default::default()
        },
    );
    let pools = resolve_role_pools(&cfg);
    assert_eq!(pool_principal_for_scope(&pools["pm"], "goal-42", 1, 1, 1, 1), "pm-task-42");
    assert_eq!(pool_principal_for_scope(&pools["pm"], "task-42", 1, 1, 2, 2), "pm-task-42");

    // Auto-ID `goal_upsert(owner="pm:new")` allocates from `tasks:seq` past existing `task-4`,
    // advances subsequent `task_create`, and leaves non-PM `goal_upsert` on `goal-<N>`.
    task_create(
        &store,
        &lead,
        TaskCreateReq { id: Some("task-4".into()), title: "Existing task 4".into(), ..Default::default() },
    )
    .unwrap();
    let auto_pm = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            title: Some("Shepherded arc".into()),
            owner: Some("pm:new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(auto_pm.goal.id, "task-5");
    assert_eq!(auto_pm.owner.as_deref(), Some("agent:pm-task-5"));
    let next_task = task_create(
        &store,
        &lead,
        TaskCreateReq { title: "Next leaf".into(), ..Default::default() },
    )
    .unwrap();
    assert_eq!(next_task.task.id, "task-6");
    let plain_goal = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq { title: Some("Plain legacy goal".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(plain_goal.goal.id, "goal-1");
    assert_eq!(plain_goal.owner, None);

    // Explicit `task-42` vs `goal-42` and standing non-PM `agent:pm-task-board` disambiguate
    // deterministically with a 6-hex suffix without hijacking the existing owner/actor.
    let t42 = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("task-42".into()),
            title: Some("Task 42".into()),
            owner: Some("pm:new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(t42.owner.as_deref(), Some("agent:pm-task-42"));
    let g42 = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-42".into()),
            title: Some("Legacy 42".into()),
            owner: Some("pm:new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let g42_owner = g42.owner.expect("allocated owner");
    assert!(g42_owner.starts_with("agent:pm-task-42-"), "{g42_owner}");
    assert_eq!(g42_owner.len(), "agent:pm-task-42-".len() + 6, "{g42_owner}");
    assert!(!g42_owner.contains("goal"), "{g42_owner}");

    register_agent(&store, "pm-task-board", "program_manager", &[], None, None);
    let board = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-board".into()),
            title: Some("Board arc".into()),
            owner: Some("pm:new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let board_owner = board.owner.expect("allocated owner");
    assert!(board_owner.starts_with("agent:pm-task-board-"), "{board_owner}");
    assert!(!board_owner.contains("goal"), "{board_owner}");

    // Migrated `goal_upsert_via_tasks` allocates `agent:pm-task-<id>` and preserves existing
    // `agent:pm-*` owners idempotently instead of dropping/clearing `owner`.
    let mig = open_immediate_store(None);
    register_agent(&mig, "lead", "lead", &[], None, None);
    mig.node_put(
        &lead,
        NodePutReq {
            id: Some("tasks:migration_v1".into()),
            tags: vec!["meta".into()],
            body: json!({ "version": 1 }),
            expected_version: None,
        },
    )
    .unwrap();
    let mig_new = goal_upsert(
        &mig,
        &lead,
        GoalUpsertReq {
            title: Some("Migrated container".into()),
            owner: Some("pm:new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(mig_new.goal.id, "task-1");
    assert_eq!(mig_new.owner.as_deref(), Some("agent:pm-task-1"));
    assert_eq!(mig_new.goal.body["owner"].as_str(), Some("agent:pm-task-1"));

    let mig_unowned = goal_upsert(
        &mig,
        &lead,
        GoalUpsertReq {
            id: Some("goal-9".into()),
            title: Some("Migrated legacy id".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(mig_unowned.owner, None);
    let mig_assigned = goal_upsert(
        &mig,
        &lead,
        GoalUpsertReq {
            id: Some("goal-9".into()),
            owner: Some("role:pm".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(mig_assigned.owner.as_deref(), Some("agent:pm-task-9"));

    goal_upsert(
        &mig,
        &lead,
        GoalUpsertReq {
            id: Some("goal-3".into()),
            title: Some("Legacy in-flight".into()),
            owner: Some("agent:pm-goal-3".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let mig_kept = goal_upsert(
        &mig,
        &lead,
        GoalUpsertReq {
            id: Some("goal-3".into()),
            owner: Some("pm:new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(mig_kept.owner.as_deref(), Some("agent:pm-goal-3"));
}

#[tokio::test]
async fn legacy_persisted_pm_goal_principal_routes_resumes_and_retires_intact() {
    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    write_pm_swarm_config(&cfg_path, 2, 2);

    let store = open_immediate_store(Some(&cfg_path));
    let lead = Caller::new("agent:lead");
    register_agent(&store, "lead", "lead", &[], None, None);
    let m_root = post_human(&store, "Legacy in-flight work", None, vec![]);

    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-3".into()),
            title: Some("In-flight legacy shepherd".into()),
            owner: Some("agent:pm-goal-3".into()),
            origin_message_id: Some(m_root.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    // Re-passing `owner = "pm:new"` must preserve the stored `agent:pm-goal-3` owner.
    let kept = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("goal-3".into()),
            owner: Some("pm:new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(kept.owner.as_deref(), Some("agent:pm-goal-3"));

    fs::write(log_dir.join("hold-pm-goal-3"), "1").unwrap();
    let (spawn1, _b1, _c1) =
        build_supervisor(store.clone(), &root, "lead", fake_imp.clone(), Some(cfg_path.clone()));
    let d1 = TaskDispatcher::new(
        store.clone(),
        spawn1.handle(),
        TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap(),
    )
    .unwrap();
    let r1 = d1.run_once().await.unwrap();
    assert_eq!(r1.role_dispatched.len(), 1);
    assert_eq!(r1.role_dispatched[0].principal, "pm-goal-3");
    wait_for_log_count(&log_dir, "pm-goal-3", 1).await;
    assert!(actor_get(&store, "pm-task-3").unwrap().is_none());

    // Thread routing and `[active-pm-tasks]` index honor the exact stored principal.
    let before_msg = store.head_seq().unwrap();
    post_human(&store, "Status update?", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, before_msg), BTreeSet::from(["agent:pm-goal-3".into()]));
    let rendered = format_active_pm_tasks_index(&list_active_pm_tasks(&store, 10).unwrap());
    assert!(rendered.starts_with("[active-pm-tasks]"), "{rendered}");
    assert!(rendered.contains("owner=@pm-goal-3 [active]"), "{rendered}");

    // Supervisor restart resumes the exact `pm-goal-3` principal and tape.
    let _ = fs::remove_file(log_dir.join("hold-pm-goal-3"));
    wait_until_stopped(&spawn1, "pm-goal-3").await;
    fs::write(log_dir.join("hold-pm-goal-3"), "1").unwrap();
    let (spawn2, _b2, _c2) =
        build_supervisor(store.clone(), &root, "lead", fake_imp, Some(cfg_path.clone()));
    let d2 = TaskDispatcher::new(
        store.clone(),
        spawn2.handle(),
        TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap(),
    )
    .unwrap();
    let r_rec = d2.run_once().await.unwrap();
    assert_eq!(r_rec.role_dispatched.len(), 1);
    assert_eq!(r_rec.role_dispatched[0].principal, "pm-goal-3");
    assert!(r_rec.role_dispatched[0].resumed, "{r_rec:?}");
    let logs = wait_for_log_count(&log_dir, "pm-goal-3", 2).await;
    assert!(
        logs.iter().any(|l| log_field(l, "RESUME").is_some_and(|r| r.ends_with("pm-goal-3.jsonl"))),
        "{logs:?}"
    );
    assert!(actor_get(&store, "pm-task-3").unwrap().is_none());

    // Closing `goal-3` retires `pm-goal-3` cleanly with its exact `pm_id` on the receipt.
    let before_close = store.head_seq().unwrap();
    goal_upsert(
        &store,
        &Caller::new("agent:pm-goal-3"),
        GoalUpsertReq {
            id: Some("goal-3".into()),
            status: Some(GoalStatus::Shipped),
            ..Default::default()
        },
    )
    .unwrap();
    let r_close = d2.run_once().await.unwrap();
    wait_until_stopped(&spawn2, "pm-goal-3").await;
    let r_idem = d2.run_once().await.unwrap();
    assert!(r_idem.role_dispatched.is_empty());
    assert!(load_ledger(&store).goal_scopes["goal-3"].role_slots["pm#1"].retired);
    assert!(
        r_close.retired_principals.iter().any(|p| p == "pm-goal-3")
            || r_close.reaped_workers.iter().any(|p| p == "pm-goal-3")
            || r_idem.retired_principals.iter().any(|p| p == "pm-goal-3")
            || r_idem.reaped_workers.iter().any(|p| p == "pm-goal-3")
    );
    let receipts = events_of_kind_since(&store, before_close, EVENT_GOAL_PM_RECEIPT);
    assert_eq!(receipts.len(), 1, "{receipts:?}");
    assert_eq!(receipts[0].payload["pm_id"], json!("agent:pm-goal-3"));
    let _ = fs::remove_file(log_dir.join("hold-pm-goal-3"));
}

fn subscribe_hybrid(store: &Store, bare: &str, target_id: &str) {
    let cid = format!("agent:{bare}");
    let caller = Caller::new(&cid);
    actor_patch_meta(store, &caller, bare, [("wake_mode".into(), Some(json!("hybrid")))], None)
        .unwrap();
    store
        .commit_as(
            &caller,
            &[],
            &[CommitOp::PutEdge {
                src: cid,
                dst: Handle::Node(target_id.to_string()),
                kind: Some(EDGE_SUBSCRIBES.into()),
                actor: caller.principal.clone(),
            }],
        )
        .unwrap();
}

#[test]
fn pm_peel_off_and_single_default_pm_thread_routing() {
    use impromptu_swarm::goal_pm::{
        resolve_active_pm_for_node_sync, FIELD_PM_ASSIGNED_MS, PM_PEEL_OFF_MARKER,
    };
    use impromptu_swarm::{goal_steps, origin_message_ids};

    let (store, clock) = open_clocked_store(1_000_000, GoalSync::default());
    let lead = Caller::new("agent:lead");
    let worker = Caller::new("agent:worker-1");
    let pm1 = Caller::new("agent:pm-task-1");
    let pm2 = Caller::new("agent:pm-task-2");
    let human = Caller::new("human:alice");
    let dispatcher_caller = Caller::new("agent:dispatcher");

    register_agent(&store, "lead", "lead", &[], None, None);
    register_agent(&store, "worker-1", "worker", &[], None, None);
    register_scoped_pm(&store, "pm-task-1", "task-1");
    register_scoped_pm(&store, "pm-task-2", "task-2");

    // 1. Original thread owned by `pm-task-1`; in-scope reply absorbed solely by `pm-task-1`.
    let m_root = post_human(&store, "Build feature X", None, vec![]);
    let g1 = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("task-1".into()),
            title: Some("Feature X".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(m_root.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g1.owner.as_deref(), Some("agent:pm-task-1"));
    assert_eq!(g1.goal.body[FIELD_PM_ASSIGNED_MS], json!(1_000_000));

    // Attach a step linked to `m_root` so `m_root` counts as a task-linked thread for preview gating.
    create_goal_linked_task(
        &store,
        &pm1,
        TaskCreateReq {
            id: Some("task-x1".into()),
            title: "Feature X slice 1".into(),
            status: Some(TaskStatus::InProgress),
            owner: Some("worker-1".into()),
            origin_message_id: Some(m_root.clone()),
            ..Default::default()
        },
        Some("task-1"), false,
    );

    clock.store(1_001_000, Ordering::SeqCst);
    let s = store.head_seq().unwrap();
    let m_in_scope = post_human(&store, "Keep X button compact", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-1".into()]));

    // Updating `task-1` with `add_origins` preserves its original `pm_assigned_ms` claim.
    clock.store(1_002_000, Ordering::SeqCst);
    let g1_upd = goal_upsert(
        &store,
        &pm1,
        GoalUpsertReq {
            id: Some("task-1".into()),
            add_origins: vec![m_in_scope.clone()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g1_upd.goal.body[FIELD_PM_ASSIGNED_MS], json!(1_000_000));
    assert_eq!(origin_message_ids(&store, "task-1").unwrap(), vec![m_root.clone(), m_in_scope]);

    // 2. Mixed human reply -> `pm-task-1` peels Y off to `role:lead`, waking `lead` reliably even
    //    when `lead` opted out of the thread and when sent via prose `@role:lead` on a task thread.
    clock.store(1_003_000, Ordering::SeqCst);
    let s = store.head_seq().unwrap();
    let m_mixed = post_human(&store, "Do X here, and also fix unrelated Y", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-1".into()]));

    actor_patch_meta(
        &store,
        &lead,
        "lead",
        [("opt_out".into(), Some(json!([m_root.clone(), m_mixed.clone()])))],
        None,
    )
    .unwrap();

    let s = store.head_seq().unwrap();
    let peel = reply_in_store(
        &store,
        &pm1,
        ReplyReq {
            body: format!(
                "{PM_PEEL_OFF_MARKER} Keeping X here; routing unrelated Y separately (origin_message_id={m_mixed})."
            ),
            thread_id: Some(m_root.clone()),
            node_id: Some(m_mixed.clone()),
            channel: Some("main".into()),
            to: vec!["role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(peel.message.body["to"], json!(["role:lead"]));
    assert_eq!(peel.message.body["node_id"], json!(m_mixed));
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));
    assert!(events_of_kind_since(&store, s, EVENT_WAKE_PREVIEW).is_empty());

    // Prose `@role:lead` from a PM (even without `[peel-off]`) is never downgraded to preview.
    let s = store.head_seq().unwrap();
    reply_in_store(
        &store,
        &pm1,
        ReplyReq {
            body: "@role:lead please spin off the unrelated Y ask.".into(),
            thread_id: Some(m_root.clone()),
            node_id: Some(m_mixed.clone()),
            channel: Some("main".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));
    assert!(events_of_kind_since(&store, s, EVENT_WAKE_PREVIEW).is_empty());

    // Clear `lead` opt-out and verify hybrid subscriptions cannot cause dual-PM wake storms.
    actor_patch_meta(&store, &lead, "lead", [("opt_out".into(), None)], None).unwrap();
    subscribe_hybrid(&store, "lead", &m_root);
    subscribe_hybrid(&store, "pm-task-1", &m_root);
    subscribe_hybrid(&store, "pm-task-2", &m_root);

    // Worker `role:lead` on `task-1`'s step still redirects strictly to `pm-task-1`.
    let s = store.head_seq().unwrap();
    let step_handoff = reply_in_store(
        &store,
        &worker,
        ReplyReq {
            body: format!("{PM_PEEL_OFF_MARKER} slice update"),
            thread_id: Some(m_root.clone()),
            node_id: Some("task-x1".into()),
            to: vec!["role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(step_handoff.message.body["to"], json!(["agent:pm-task-1"]));
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-1".into()]));

    // 2b. `lead` spawns an isolated one-shot task (unbound and auto-goal) with exact provenance;
    //     neither attaches to `task-1` and worker handoffs wake `lead` even inside `m_root`.
    for (tid, gid, allow_unbound) in [
        ("task-oneshot-unbound", Some("none".to_string()), true),
        ("task-oneshot-auto", None, false),
    ] {
        let created = task_create(
            &store,
            &lead,
            TaskCreateReq {
                id: Some(tid.into()),
                title: format!("Standalone {tid}"),
                status: Some(TaskStatus::InProgress),
                owner: Some("worker-1".into()),
                goal_id: gid,
                allow_unbound: Some(allow_unbound),
                origin_message_id: Some(m_mixed.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(created.origin_message_id.as_deref(), Some(m_mixed.as_str()));
        assert_eq!(created.origin_thread_id.as_deref(), Some(m_root.as_str()));
        assert_eq!(origin_message_ids(&store, tid).unwrap(), vec![m_mixed.clone()]);
        assert!(!goal_steps(&store, "task-1").unwrap().contains(&tid.to_string()));
        assert_eq!(resolve_active_pm_for_node_sync(&store, tid, true).unwrap(), None);

        let s = store.head_seq().unwrap();
        let ho = reply_in_store(
            &store,
            &worker,
            ReplyReq {
                body: "One-shot ready".into(),
                thread_id: Some(m_root.clone()),
                node_id: Some(tid.into()),
                to: vec!["role:lead".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(ho.message.body["to"], json!(["role:lead"]));
        assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));
    }

    // 3. `lead` spawns a fresh `pm-task-2` from `m_mixed` (newer timestamp + later update).
    clock.store(1_010_000, Ordering::SeqCst);
    let g2 = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("task-2".into()),
            title: Some("Unrelated Y".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(m_mixed.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g2.owner.as_deref(), Some("agent:pm-task-2"));
    assert_eq!(g2.origin_message_id.as_deref(), Some(m_mixed.as_str()));
    assert_eq!(g2.origin_thread_id.as_deref(), Some(m_root.as_str()));
    assert_eq!(origin_message_ids(&store, "task-2").unwrap(), vec![m_mixed.clone()]);

    // Unmentioned follow-up on `m_root` and nested reply under `m_mixed` wake strictly `pm-task-1`.
    clock.store(1_011_000, Ordering::SeqCst);
    let s = store.head_seq().unwrap();
    post_human(&store, "Any update?", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-1".into()]));

    let s = store.head_seq().unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("m-nested-under-mixed".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({
                    "body": "Follow-up nested under the mixed reply",
                    "channel": "main",
                    "reply_to": m_mixed,
                    "thread_id": m_root,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-1".into()]));
    assert_eq!(
        resolve_active_pm_for_node_sync(&store, &m_mixed, true).unwrap().map(|s| s.pm_id),
        Some("agent:pm-task-1".into())
    );

    // Explicit `@pm-task-2`, `to: ["agent:pm-task-2"]`, and `@lead` route strictly to the named actor.
    let s = store.head_seq().unwrap();
    post_human(&store, "Hey @pm-task-2 how is Y?", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-2".into()]));

    let s = store.head_seq().unwrap();
    post_human(&store, "Direct ping for Y", Some(&m_root), vec!["agent:pm-task-2".into()]);
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-2".into()]));

    let s = store.head_seq().unwrap();
    post_human(&store, "Hey @lead please re-route", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));

    // Spun-off `pm-task-2` completion note wakes neither `pm-task-1` nor `lead`.
    let s = store.head_seq().unwrap();
    reply_in_store(
        &store,
        &pm2,
        ReplyReq {
            body: "Y slice 1 landed cleanly.".into(),
            thread_id: Some(m_root.clone()),
            node_id: Some(m_root.clone()),
            channel: Some("main".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(wake_targets_since(&store, s).is_empty());

    // Spun-off `pm-task-2` peel-off to `role:lead` and its own failure reach `lead`, not `pm-task-1`.
    let s = store.head_seq().unwrap();
    let pm2_peel = reply_in_store(
        &store,
        &pm2,
        ReplyReq {
            body: format!("{PM_PEEL_OFF_MARKER} Unrelated Z asked inside Y."),
            thread_id: Some(m_root.clone()),
            node_id: Some(m_root.clone()),
            channel: Some("main".into()),
            to: vec!["role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pm2_peel.message.body["to"], json!(["role:lead"]));
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));

    let s = store.head_seq().unwrap();
    store
        .emit_event(
            &dispatcher_caller,
            EVENT_AGENT_PAGE_IN_FAILED,
            "role:lead",
            Some(json!({"actor_id": "agent:pm-task-2", "node_id": m_root, "text": "pm2 fail"})),
        )
        .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));

    // Routine `goal.pm_receipt` from `pm-task-2` stays preview-only (never wakes `lead`).
    let s = store.head_seq().unwrap();
    store
        .emit_event(
            &lead,
            EVENT_GOAL_PM_RECEIPT,
            "node:task-2",
            Some(json!({"goal_id": "task-2", "pm_id": "agent:pm-task-2", "status": "shipped"})),
        )
        .unwrap();
    assert!(wake_targets_since(&store, s).is_empty());
    assert_eq!(events_of_kind_since(&store, s, EVENT_WAKE_PREVIEW).len(), 1);

    // 4. While `task-1` is still open and `pm-task-1` goes offline, fall back to `lead` (no hijack).
    mark_actor_offline(&store, "pm-task-1");
    let s = store.head_seq().unwrap();
    post_human(&store, "Reply while primary PM offline", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));

    // Bring `pm-task-1` back online, then close `task-1` -> clean handoff to `pm-task-2`.
    register_scoped_pm(&store, "pm-task-1", "task-1");
    subscribe_hybrid(&store, "pm-task-1", &m_root);
    clock.store(1_020_000, Ordering::SeqCst);
    goal_upsert(
        &store,
        &pm1,
        GoalUpsertReq {
            id: Some("task-1".into()),
            status: Some(GoalStatus::Shipped),
            ..Default::default()
        },
    )
    .unwrap();
    let s = store.head_seq().unwrap();
    post_human(&store, "Follow-up after X shipped", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-2".into()]));

    // Reopening `task-1` later refreshes `pm_assigned_ms` so it does not steal ownership back.
    clock.store(1_025_000, Ordering::SeqCst);
    let g1_reopen = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("task-1".into()),
            status: Some(GoalStatus::Active),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g1_reopen.goal.body[FIELD_PM_ASSIGNED_MS], json!(1_025_000));
    let s = store.head_seq().unwrap();
    post_human(&store, "Still owned by Y after X reopen", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-2".into()]));

    // Once all PM-owned tasks finish, unmentioned replies fall back cleanly to `lead`.
    for id in ["task-2", "task-1"] {
        goal_upsert(
            &store,
            &lead,
            GoalUpsertReq {
                id: Some(id.into()),
                status: Some(GoalStatus::Archived),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let s = store.head_seq().unwrap();
    post_human(&store, "New ask after both PMs finished", Some(&m_root), vec![]);
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));
}

#[test]
fn single_default_pm_precedence_dedicated_root_and_terminal_statuses() {
    use impromptu_swarm::goal_pm::{resolve_active_pm_for_node_sync, FIELD_PM_ASSIGNED_MS};

    let (store, clock) = open_clocked_store(500_000, GoalSync::default());
    let lead = Caller::new("agent:lead");
    let human = Caller::new("human:alice");
    register_agent(&store, "lead", "lead", &[], None, None);
    register_agent(&store, "pm-board", "program_manager", &[], None, None);
    for id in ["task-old", "task-10", "task-11", "task-ded", "task-9", "task-12", "task-20", "task-30"] {
        register_scoped_pm(&store, &format!("pm-{id}"), id);
    }

    // Thread where `pm-board` (non-PM standing) and an older unowned goal precede `task-10`,
    // which originates from mid-thread `m_r1` (not `m_root`).
    let m_root = post_human(&store, "General thread", None, vec![]);
    let m_r1 = post_human(&store, "Start stream A", Some(&m_root), vec![]);
    let m_r2 = post_human(&store, "Also stream B", Some(&m_root), vec![]);
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("task-board".into()),
            title: Some("Standing board".into()),
            owner: Some("agent:pm-board".into()),
            origin_message_id: Some(m_root.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("task-old".into()),
            title: Some("Initially unowned".into()),
            origin_message_id: Some(m_root.clone()),
            ..Default::default()
        },
    )
    .unwrap();

    clock.store(600_000, Ordering::SeqCst);
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("task-10".into()),
            title: Some("Stream A".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(m_r1),
            ..Default::default()
        },
    )
    .unwrap();

    // Later `task-11` peeled from `m_r2`, plus late escalation of older `task-old`.
    clock.store(700_000, Ordering::SeqCst);
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("task-11".into()),
            title: Some("Stream B".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(m_r2.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    clock.store(800_000, Ordering::SeqCst);
    let escalated = goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("task-old".into()),
            owner: Some("pm:new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(escalated.goal.body[FIELD_PM_ASSIGNED_MS], json!(800_000));

    // Nested reply under `m_r2` still resolves to `pm-task-10` (no `derived_from` shortcut hijack).
    let s = store.head_seq().unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("m-r2-child".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({"body": "Ping", "channel": "main", "reply_to": m_r2, "thread_id": m_root}),
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-10".into()]));

    // Dedicated root thread for a spun-off PM linked via `add_origins` back to `m_r2`:
    // owns its own root thread, never steals or inherits `m_root` after `m_root`'s PMs finish.
    let m_spin = post_human(&store, "Dedicated thread for C", None, vec![]);
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("task-ded".into()),
            title: Some("Stream C".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(m_spin.clone()),
            add_origins: vec![m_r2.clone()],
            ..Default::default()
        },
    )
    .unwrap();
    let s = store.head_seq().unwrap();
    post_human(&store, "Update on C", Some(&m_spin), vec![]);
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:pm-task-ded".into()]));

    for id in ["task-10", "task-11", "task-old"] {
        goal_upsert(
            &store,
            &lead,
            GoalUpsertReq {
                id: Some(id.into()),
                status: Some(GoalStatus::Shipped),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let s = store.head_seq().unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("m-r2-after-close".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({"body": "After close", "channel": "main", "reply_to": m_r2, "thread_id": m_root}),
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(wake_targets_since(&store, s), BTreeSet::from(["agent:lead".into()]));

    // Same-ms tie-breakers: root anchor beats reply anchor (`task-30` over `task-20`), and natural
    // ID orders `task-9` before `task-12`.
    clock.store(900_000, Ordering::SeqCst);
    let m_tie1 = post_human(&store, "Tie 1", None, vec![]);
    let m_tie1_r = post_human(&store, "Tie 1 reply", Some(&m_tie1), vec![]);
    for (id, orig) in [("task-20", &m_tie1_r), ("task-30", &m_tie1)] {
        goal_upsert(
            &store,
            &lead,
            GoalUpsertReq {
                id: Some(id.into()),
                title: Some(id.into()),
                owner: Some("pm:new".into()),
                origin_message_id: Some(orig.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    }
    assert_eq!(
        resolve_active_pm_for_node_sync(&store, &m_tie1, true).unwrap().map(|s| s.pm_id),
        Some("agent:pm-task-30".into())
    );

    let m_tie2 = post_human(&store, "Tie 2", None, vec![]);
    for id in ["task-12", "task-9"] {
        goal_upsert(
            &store,
            &lead,
            GoalUpsertReq {
                id: Some(id.into()),
                title: Some(id.into()),
                owner: Some("pm:new".into()),
                origin_message_id: Some(m_tie2.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    }
    assert_eq!(
        resolve_active_pm_for_node_sync(&store, &m_tie2, true).unwrap().map(|s| s.pm_id),
        Some("agent:pm-task-9".into())
    );

    // Raw `status:done` / `status:cancelled` nodes also release default ownership cleanly.
    let raw = in_memory_store();
    configure_swarm_store(&raw);
    register_scoped_pm(&raw, "pm-task-40", "task-40");
    register_scoped_pm(&raw, "pm-task-41", "task-41");
    for (id, status, created_ms) in [
        ("task-40", "active", 100),
        ("task-41", "active", 200),
    ] {
        raw.node_put(
            &lead,
            NodePutReq {
                id: Some(id.into()),
                tags: vec!["goal".into(), format!("status:{status}")],
                body: json!({
                    "title": id,
                    "status": status,
                    "owner": format!("agent:pm-{id}"),
                    "origin_thread_id": "m-raw",
                    "created_ms": created_ms,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    }
    assert_eq!(
        resolve_active_pm_for_node_sync(&raw, "m-raw", true).unwrap().map(|s| s.pm_id),
        Some("agent:pm-task-40".into())
    );
    for terminal in ["done", "cancelled"] {
        raw.node_put(
            &lead,
            NodePutReq {
                id: Some("task-40".into()),
                tags: vec!["goal".into(), format!("status:{terminal}")],
                body: json!({
                    "title": "task-40",
                    "status": terminal,
                    "owner": "agent:pm-task-40",
                    "origin_thread_id": "m-raw",
                    "created_ms": 100,
                }),
                expected_version: None,
            },
        )
        .unwrap();
        assert_eq!(
            resolve_active_pm_for_node_sync(&raw, "m-raw", true).unwrap().map(|s| s.pm_id),
            Some("agent:pm-task-41".into()),
            "terminal={terminal}"
        );
    }
}

#[tokio::test]
async fn task_dispatcher_briefs_primary_and_spun_off_pm_scope_gate() {
    use impromptu_swarm::goal_pm::PM_PEEL_OFF_MARKER;

    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    write_pm_swarm_config(&cfg_path, 2, 1);

    let store = open_immediate_store(Some(&cfg_path));
    let lead = Caller::new("agent:lead");
    register_agent(&store, "lead", "lead", &[], None, None);
    let (spawn, _bridge, _ctx) =
        build_supervisor(store.clone(), &root, "lead", fake_imp, Some(cfg_path.clone()));
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    let m_root = post_human(&store, "Primary task", None, vec![]);
    let m_reply = post_human(&store, "Also unrelated task", Some(&m_root), vec![]);

    fs::write(log_dir.join("hold-pm-task-50"), "1").unwrap();
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("task-50".into()),
            title: Some("Primary".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(m_root.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.role_dispatched.len(), 1);
    assert_eq!(r1.role_dispatched[0].principal, "pm-task-50");
    let logs1 = wait_for_log_count(&log_dir, "pm-task-50", 1).await;
    assert!(logs1[0].contains(PM_PEEL_OFF_MARKER), "{}", logs1[0]);
    assert!(logs1[0].contains("Thread ownership (single default PM)"), "{}", logs1[0]);
    assert!(logs1[0].contains("fold into this task or run separately?"), "{}", logs1[0]);
    assert!(logs1[0].contains("pm-task-<new>"), "{}", logs1[0]);

    fs::write(log_dir.join("hold-pm-task-51"), "1").unwrap();
    goal_upsert(
        &store,
        &lead,
        GoalUpsertReq {
            id: Some("task-51".into()),
            title: Some("Spun off".into()),
            owner: Some("pm:new".into()),
            origin_message_id: Some(m_reply),
            ..Default::default()
        },
    )
    .unwrap();
    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(r2.role_dispatched.len(), 1);
    assert_eq!(r2.role_dispatched[0].principal, "pm-task-51");
    let logs2 = wait_for_log_count(&log_dir, "pm-task-51", 1).await;
    assert!(logs2[0].contains(PM_PEEL_OFF_MARKER), "{}", logs2[0]);
    assert!(
        logs2[0].contains("Thread ownership (non-default / spun-off): `@pm-task-50`"),
        "{}",
        logs2[0]
    );
    assert!(logs2[0].contains("@pm-task-51"), "{}", logs2[0]);

    let _ = fs::remove_file(log_dir.join("hold-pm-task-50"));
    let _ = fs::remove_file(log_dir.join("hold-pm-task-51"));
    wait_until_stopped(&spawn, "pm-task-50").await;
    wait_until_stopped(&spawn, "pm-task-51").await;
}

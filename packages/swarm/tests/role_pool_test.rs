//! Integration & unit tests for the generic `[swarm.pools.<role>]` role-pool primitive:
//! 1. Full multi-round `worker` + `reviewer` lifecycle (`todo -> R1 work -> in_review -> R1 review
//!    (changes) -> R2 work (SAME tape `--resume`) -> in_review -> R2 review (SAME tape `--resume`,
//!    approve) -> approved -> both EphemeralRetired -> done`) with zero standing `agent:reviewer`.
//! 2. Parallel reviews bounded by `max_concurrent`, multi-seat `required_approvals = 2`,
//!    self-review prohibition, explicit live standing reviewer pin, and `enabled = false`.
//! 3. Custom `prover` role (custom `skills`/`stack`/`plugins`/`config`) and arbitrary external
//!    `command = [...]` `oneshot` role (`allow_custom_cmd = false`) with zero code changes.
//! 4. Crash / verdict-less exit fallback to fresh `-a2` tape (no `--resume`), retry-cap escalation,
//!    and terminal (`cancelled`/`blocked`) retirement.
//! 5. `TaskDispatcher` restart mid-review preserving a live PID (no double-spawn) and recovering a
//!    dead PID.
//! 6. `read_role_pools_snapshot` + `set_role_pool_model` (TOML comment/formatting preservation,
//!    symlink intact, case-insensitive `[roles.<Role>]`, JSON fallback, protected/read-only
//!    rejection, and live hot-reload on next spawn).
//! 7. Legacy `[swarm.task_dispatch]` backward compatibility, `skip_serializing_if` rollback safety,
//!    and `max_forks` / `supports_fork` schema alignment.

mod support;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use async_trait::async_trait;
use impromptu_core::pkg::runtime::{parse_config_str, ConfigFormat};
use impromptu_core::{Context, Event, Plugin};

fn load_test_config(path: &std::path::Path) -> Result<serde_json::Value, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    parse_config_str(Some(ConfigFormat::from_path(path).as_str()), &raw)
}
use impromptu_store::{
    format_state_node_id, in_memory_store, Caller, CommitOp, Handle, NodePutReq, Store,
};
use impromptu_tasks::{review_task_in_store as task_review, ReviewVerdict, TaskReviewReq};
use impromptu_swarm::{
    actor_get, actor_upsert_host_spawn, agent_list, build_pool_child_spec,
    classify_actor_lifecycle, discover_principal_tape, read_role_pools_snapshot,
    resolve_resume_target, resolve_role_pools, set_role_pool_model, status_of, ActorBridge,
    ActorBridgeConfig, ActorLifecycle, ActorUpsertReq, AgentStopArgs, ChildSpec, DispatchLedger,
    PoolBinding, PoolScope, PoolSpawnRequest, RemoteHandle, RemoteTransport, RoleLifecycle,
    RolePoolConfig,
    RolePoolConfigError, RoleSlotState, RunOutcome, Spawn, SpawnConfig, SpawnWorkspace, Swarm,
    TaskDispatchConfig, TaskDispatchRecord, TaskDispatcher, WorkspaceMode,
    DEFAULT_MAX_ORPHAN_REVIEW_REWAKES, DEFAULT_ORPHAN_REVIEW_GRACE_MS, EDGE_APPROVES,
    EDGE_REQUESTS_CHANGES, EDGE_REVIEW_BY, EVENT_REVIEW_CHANGES_REQUESTED, EVENT_ROLE_COMPLETED,
    EVENT_ROLE_ESCALATED, EVENT_TASK_APPROVED, STATE_TASK_DISPATCH_PAUSE,
    STATE_TASK_DISPATCH_STATE, TAG_CIRCUIT_OPEN, TAG_OFFLINE, TAG_RETIRED,
};
use impromptu_workspace::{Workspace, WorkspaceConfig};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn open_store_with_swarm(config_path: Option<&Path>) -> Store {
    let store = in_memory_store();
    let mut swarm = Swarm::default();
    if let Some(cp) = config_path {
        swarm.review_gate = swarm.review_gate.with_config_path(Some(cp.to_path_buf())).unwrap();
    }
    store.install_hook_plugin(&swarm).expect("install Swarm store rules");
    store
}

fn put_task(
    store: &Store,
    id: &str,
    status: &str,
    priority: i64,
    tags: &[&str],
    body_extra: Value,
) {
    let mut node_tags = vec!["task".to_string(), format!("status:{status}")];
    for t in tags {
        node_tags.push((*t).to_string());
    }
    let mut body = json!({
        "title": format!("Task {id}"),
        "description": format!("Execute {id}"),
        "status": status,
        "priority": priority,
        "channel": "main",
        "created_ms": 1_000 + priority,
    });
    if let (Some(dst), Some(src)) = (body.as_object_mut(), body_extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq { id: Some(id.into()), tags: node_tags, body, expected_version: None },
        )
        .unwrap();
}

fn set_task_status(store: &Store, actor: &str, id: &str, new_status: &str) {
    let cur = store.node_get(id).unwrap().expect("task exists");
    let mut tags: Vec<String> =
        cur.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
    tags.push(format!("status:{new_status}"));
    let mut body = cur.body;
    body["status"] = json!(new_status);
    store
        .node_put(
            &Caller::new(actor),
            NodePutReq {
                id: Some(id.into()),
                tags,
                body,
                expected_version: Some(cur.version),
            },
        )
        .unwrap();
}

fn task_status(store: &Store, id: &str) -> String {
    let n = store.node_get(id).unwrap().expect("task exists");
    status_of(&n.tags, &n.body).unwrap_or_default()
}

fn write_executable(path: &Path, script: &str) {
    fs::write(path, script).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

/// Writes a fake `imp` binary that records one invocation file per launch (argv, cwd, selected
/// `IMP_*` env vars), creates/appends a `.jsonl` tape under
/// `$XDG_STATE_HOME/impromptu/trajectories/2026-12-20/<principal>.jsonl`, optionally waits for a
/// hold file to disappear, and exits with an optional exit-code file value.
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
CONFIG=""
CFG_COUNT=0
SKILLS_COUNT=0
prev=""
expect_val=0
for a in "$@"; do
  if [ "$expect_val" = "1" ]; then
    if [ "$prev" = "--principal" ]; then PRINCIPAL="$a"; fi
    if [ "$prev" = "--resume" ]; then RESUME="$a"; fi
    if [ "$prev" = "--config" ]; then CONFIG="$a"; fi
    expect_val=0
    prev=""
    continue
  fi
  case "$a" in
    --system|--system=*|--tools|--tools=*)
      echo "error: unexpected argument '$a' found" >&2
      exit 2
      ;;
    --config)
      CFG_COUNT=$((CFG_COUNT + 1))
      if [ "$CFG_COUNT" -gt 1 ]; then echo "error: --config cannot be used multiple times" >&2; exit 2; fi
      prev="$a"; expect_val=1
      ;;
    --config=*)
      CFG_COUNT=$((CFG_COUNT + 1))
      if [ "$CFG_COUNT" -gt 1 ]; then echo "error: --config cannot be used multiple times" >&2; exit 2; fi
      CONFIG="${{a#--config=}}"
      ;;
    --skills)
      SKILLS_COUNT=$((SKILLS_COUNT + 1))
      if [ "$SKILLS_COUNT" -gt 1 ]; then echo "error: --skills cannot be used multiple times" >&2; exit 2; fi
      prev="$a"; expect_val=1
      ;;
    --skills=*)
      SKILLS_COUNT=$((SKILLS_COUNT + 1))
      if [ "$SKILLS_COUNT" -gt 1 ]; then echo "error: --skills cannot be used multiple times" >&2; exit 2; fi
      ;;
    --principal|--role|--model|--stack|--resume|--state|--states|--store|--stores|--fork|-p|--prompt)
      prev="$a"; expect_val=1
      ;;
    *)
      prev=""
      ;;
  esac
done
ROUND="${{IMP_ROUND:-1}}"
OUT="$LOG_DIR/${{PRINCIPAL}}-r${{ROUND}}-$$.log"
CFG_COPY=""
if [ -n "$CONFIG" ] && [ -f "$CONFIG" ]; then
  CFG_COPY="$LOG_DIR/${{PRINCIPAL}}-r${{ROUND}}-$$.config.toml"
  cp "$CONFIG" "$CFG_COPY"
fi
{{
  echo "PID=$$"
  echo "CWD=$(pwd)"
  echo "PRINCIPAL=$PRINCIPAL"
  echo "RESUME=$RESUME"
  echo "CONFIG=$CONFIG"
  echo "CONFIG_COPY=$CFG_COPY"
  echo "IMP_POOL_ROLE=${{IMP_POOL_ROLE:-}}"
  echo "IMP_SCOPE_ID=${{IMP_SCOPE_ID:-}}"
  echo "IMP_ROUND=${{IMP_ROUND:-}}"
  echo "IMP_ATTEMPT=${{IMP_ATTEMPT:-}}"
  echo "IMP_POOL_TRACE_ID=${{IMP_POOL_TRACE_ID:-}}"
  echo "IMP_SESSION_ID=${{IMP_SESSION_ID:-}}"
  echo "IMP_ROLE_PLUGINS=${{IMP_ROLE_PLUGINS:-}}"
  for a in "$@"; do
    printf 'ARG=%s\n' "$a"
  done
}} > "${{OUT}}.tmp"
mv -f "${{OUT}}.tmp" "$OUT"
if [ -n "${{XDG_STATE_HOME:-}}" ] && [ -n "$PRINCIPAL" ]; then
  TDIR="$XDG_STATE_HOME/impromptu/trajectories/2026-12-20"
  mkdir -p "$TDIR"
  if [ -f "$LOG_DIR/pid-tape-${{PRINCIPAL}}" ]; then
    TAPE="${{RESUME:-$TDIR/imp-$$-1.jsonl}}"
  else
    TAPE="${{RESUME:-$TDIR/$PRINCIPAL.jsonl}}"
  fi
  printf '{{"round":%s,"principal":"%s"}}\n' "$ROUND" "$PRINCIPAL" >> "$TAPE"
  if [ -f "$LOG_DIR/nested-cli-${{PRINCIPAL}}" ]; then
    sleep 0.02
    printf '{{"nested":true,"round":%s}}\n' "$ROUND" > "$TDIR/imp-99999${{ROUND}}-1.jsonl"
    sleep 0.02
    : > "$TDIR/imp-88888${{ROUND}}-1.jsonl"
  fi
fi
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
    write_executable(&bin, &script);
    (bin, log_dir)
}

fn read_invocation_logs(log_dir: &Path, prefix: &str) -> Vec<String> {
    let mut files: Vec<PathBuf> = fs::read_dir(log_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix) && n.ends_with(".log"))
        })
        .collect();
    files.sort();
    files.into_iter().map(|p| fs::read_to_string(p).unwrap()).collect()
}

fn log_field(log: &str, key: &str) -> Option<String> {
    let want = format!("{key}=");
    log.lines().find_map(|l| l.strip_prefix(&want).map(str::to_string))
}

fn log_args(log: &str) -> Vec<String> {
    log.lines().filter_map(|l| l.strip_prefix("ARG=").map(str::to_string)).collect()
}

async fn wait_until_stopped(spawn: &Spawn, principal: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if !spawn.handle().is_running(principal) {
            // Give async finalize_exit a brief tick to finish recording last_exit/Store tags.
            tokio::time::sleep(Duration::from_millis(30)).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for '{principal}' to stop");
}

struct RecordingRemote {
    spawned: Mutex<Vec<ChildSpec>>,
}

impl RecordingRemote {
    fn new() -> Arc<Self> {
        Arc::new(Self { spawned: Mutex::new(Vec::new()) })
    }

    fn take(&self) -> Vec<ChildSpec> {
        std::mem::take(&mut *self.spawned.lock().unwrap())
    }
}

#[async_trait]
impl RemoteTransport for RecordingRemote {
    fn schemes(&self) -> &[&str] {
        &["mock"]
    }

    async fn spawn(&self, _parent: &str, spec: &ChildSpec) -> Result<RemoteHandle, String> {
        self.spawned.lock().unwrap().push(spec.clone());
        Ok(RemoteHandle { endpoint: format!("mock://{}", spec.principal), metadata: json!({}) })
    }

    async fn send(
        &self,
        _principal: &str,
        _handle: &RemoteHandle,
        _event: Event,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn stop(
        &self,
        _principal: &str,
        _handle: &RemoteHandle,
        _grace: Duration,
    ) -> Result<(), String> {
        Ok(())
    }
}

fn build_proc_supervisor(
    store: Store,
    root: &TempDir,
    imp_binary: PathBuf,
    config_path: Option<PathBuf>,
    with_workspace: bool,
) -> (Spawn, ActorBridge, Context) {
    let sc = SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: "proc".into(),
        imp_binary,
        config_path,
        allow_custom_cmd: false,
        state_dir: Some(root.path().join("spawn_state")),
        ..SpawnConfig::default()
    };
    let spawn = Spawn::new(sc);
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store), spawn.handle()).with_store_host(support::test_swarm_store_host()));
    let mut ctx = Context::new();
    if with_workspace {
        Workspace::new(WorkspaceConfig {
            root_dir: root.path().join("workspaces"),
            ..WorkspaceConfig::default()
        })
        .register(&mut ctx)
        .unwrap();
    }
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();
    (spawn, bridge, ctx)
}

fn build_mock_supervisor(
    store: Store,
    root: &TempDir,
    config_path: Option<PathBuf>,
) -> (Spawn, ActorBridge, Arc<RecordingRemote>, Context) {
    let remote = RecordingRemote::new();
    let sc = SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: "mock".into(),
        config_path,
        allow_custom_cmd: false,
        state_dir: Some(root.path().join("spawn_state")),
        remotes: vec![Arc::clone(&remote) as Arc<dyn RemoteTransport>],
        ..SpawnConfig::default()
    };
    let spawn = Spawn::new(sc);
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store), spawn.handle()).with_store_host(support::test_swarm_store_host()));
    let mut ctx = Context::new();
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();
    (spawn, bridge, remote, ctx)
}

async fn stop_mock(spawn: &Spawn, principal: &str) {
    spawn
        .handle()
        .tool_stop(AgentStopArgs {
            principal: principal.into(),
            delete: Some(false),
            reason: Some("done".into()),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn full_multi_round_worker_and_reviewer_resume_same_tape_and_retire() {
    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(
        &cfg_path,
        format!(
            r#"
[roles.worker]
system_prompt = "STATIC_WORKER_PROMPT"
model = "model-worker-v1"

[roles.reviewer]
system_prompt = "STATIC_REVIEWER_PROMPT"
model = "model-reviewer-v1"

[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
require_review_approval = true

[swarm.pools.lead]
lifecycle = "standing"

[swarm.pools.worker]
lifecycle = "scoped"
scope = "task"
binding = "task_claim"
max_concurrent = 4
system_prompt = "STATIC_WORKER_PROMPT"
workspace_mode = "isolated"

[swarm.pools.worker.workspace]
backend = "tempdir"
source_cwd = "{src}"

[swarm.pools.reviewer]
lifecycle = "scoped"
scope = "task"
binding = "task_review"
max_concurrent = 4
system_prompt = "STATIC_REVIEWER_PROMPT"
workspace_mode = "inherit"
"#,
            src = src_dir.display()
        ),
    )
    .unwrap();

    let store = open_store_with_swarm(Some(&cfg_path));
    // Confirm zero standing `agent:reviewer` exists anywhere in the Store.
    assert!(actor_get(&store, "reviewer").unwrap().is_none());

    let (spawn, _bridge, _ctx) =
        build_proc_supervisor(store.clone(), &root, fake_imp, Some(cfg_path.clone()), true);
    let mut cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    cfg.auto_promote_approved = false;
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone()).unwrap();

    // 1. todo -> R1 worker spawns as `worker-t1` (fresh tape, no `--resume`).
    put_task(&store, "t1", "todo", 1, &["core"], json!({}));
    let s1 = dispatcher.run_once().await.unwrap();
    assert_eq!(s1.dispatched.len(), 1);
    let w_id = s1.dispatched[0].worker_id.clone();
    assert_eq!(w_id, "worker-t1");
    wait_until_stopped(&spawn, &w_id).await;

    let w_r1_logs = read_invocation_logs(&log_dir, "worker-t1-r1-");
    assert_eq!(w_r1_logs.len(), 1);
    assert_eq!(log_field(&w_r1_logs[0], "RESUME").as_deref(), Some(""));
    let w_r1_cwd = log_field(&w_r1_logs[0], "CWD").unwrap();
    let w_tape = root
        .path()
        .join("spawn_state/worker-t1/impromptu/trajectories/2026-12-20/worker-t1.jsonl");
    assert!(w_tape.is_file(), "expected R1 worker tape at {}", w_tape.display());

    // 2. Worker moves task to `in_review` -> sweep reconciles R1 worker (HandedOff, resumable)
    //    and spawns R1 reviewer `reviewer-t1` inheriting the exact task workspace cwd.
    set_task_status(&store, &w_id, "t1", "in_review");
    let s2 = dispatcher.run_once().await.unwrap();
    assert_eq!(s2.role_dispatched.len(), 1);
    let r_entry = &s2.role_dispatched[0];
    assert_eq!(r_entry.role, "reviewer");
    assert_eq!(r_entry.principal, "reviewer-t1");
    assert_eq!(r_entry.round, 1);
    assert!(!r_entry.resumed);
    let r_id = r_entry.principal.clone();
    wait_until_stopped(&spawn, &r_id).await;

    let r_r1_logs = read_invocation_logs(&log_dir, "reviewer-t1-r1-");
    assert_eq!(r_r1_logs.len(), 1);
    assert_eq!(log_field(&r_r1_logs[0], "RESUME").as_deref(), Some(""));
    assert_eq!(
        fs::canonicalize(log_field(&r_r1_logs[0], "CWD").unwrap()).unwrap(),
        fs::canonicalize(&w_r1_cwd).unwrap(),
        "reviewer must inherit task workspace cwd"
    );
    let r_tape = root
        .path()
        .join("spawn_state/reviewer-t1/impromptu/trajectories/2026-12-20/reviewer-t1.jsonl");
    assert!(r_tape.is_file(), "expected R1 reviewer tape at {}", r_tape.display());

    // 3. R1 reviewer requests changes via real `task_review` -> task returns to `in_progress`.
    task_review(
        &store,
        &Caller::new(&r_id),
        TaskReviewReq {
            task_id: "t1".into(),
            verdict: ReviewVerdict::Changes,
            comment: Some("Please handle empty input".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(task_status(&store, "t1"), "in_progress");

    // 4. Sweep resumes SAME `worker-t1` on the EXACT same R1 `.jsonl` tape!
    let s3 = dispatcher.run_once().await.unwrap();
    assert_eq!(s3.dispatched.len(), 1, "expected R2 worker resume, report={s3:?}");
    assert_eq!(s3.dispatched[0].worker_id, "worker-t1");
    assert!(s3.failed.is_empty(), "clean R1->R2 handoff must not count as failure");
    wait_until_stopped(&spawn, &w_id).await;

    let w_r2_logs = read_invocation_logs(&log_dir, "worker-t1-r2-");
    assert_eq!(w_r2_logs.len(), 1);
    assert_eq!(
        log_field(&w_r2_logs[0], "RESUME").as_deref(),
        Some(w_tape.to_string_lossy().as_ref()),
        "R2 worker must pass --resume <exact R1 worker tape>"
    );
    assert_eq!(
        fs::read_to_string(&w_tape).unwrap().lines().count(),
        2,
        "R2 worker must append to the exact same tape file"
    );

    // 5. Worker returns task to `in_review` -> sweep resumes SAME `reviewer-t1` on exact R1 tape!
    set_task_status(&store, &w_id, "t1", "in_review");
    let s4 = dispatcher.run_once().await.unwrap();
    assert_eq!(s4.role_dispatched.len(), 1, "expected R2 reviewer resume, report={s4:?}");
    assert_eq!(s4.role_dispatched[0].principal, "reviewer-t1");
    assert_eq!(s4.role_dispatched[0].round, 2);
    assert!(s4.role_dispatched[0].resumed);
    wait_until_stopped(&spawn, &r_id).await;

    let r_r2_logs = read_invocation_logs(&log_dir, "reviewer-t1-r2-");
    assert_eq!(r_r2_logs.len(), 1);
    assert_eq!(
        log_field(&r_r2_logs[0], "RESUME").as_deref(),
        Some(r_tape.to_string_lossy().as_ref()),
        "R2 reviewer must pass --resume <exact R1 reviewer tape>"
    );
    assert_eq!(fs::read_to_string(&r_tape).unwrap().lines().count(), 2);

    // Byte-identical static `system_prompt` materialized in the single `--config` overlay across
    // R1 and R2 (never emitted as invalid `--system`, no task ID or round leaked).
    let sys_of = |log: &str, role: &str| -> String {
        let args = log_args(log);
        assert!(!args.iter().any(|a| a == "--system" || a == "--tools"), "args={args:?}");
        assert_eq!(args.iter().filter(|a| *a == "--config").count(), 1, "args={args:?}");
        let cfg_copy = log_field(log, "CONFIG_COPY").expect("overlay config snapshot");
        let parsed: Value = load_test_config(Path::new(&cfg_copy)).unwrap();
        parsed["roles"][role]["system_prompt"].as_str().expect("role system_prompt").to_string()
    };
    assert_eq!(sys_of(&w_r1_logs[0], "worker"), "STATIC_WORKER_PROMPT");
    assert_eq!(sys_of(&w_r2_logs[0], "worker"), sys_of(&w_r1_logs[0], "worker"));
    assert_eq!(sys_of(&r_r1_logs[0], "reviewer"), "STATIC_REVIEWER_PROMPT");
    assert_eq!(sys_of(&r_r2_logs[0], "reviewer"), sys_of(&r_r1_logs[0], "reviewer"));

    // 6. R2 reviewer approves -> `approved` -> both worker & reviewer are `EphemeralRetired`.
    task_review(
        &store,
        &Caller::new(&r_id),
        TaskReviewReq {
            task_id: "t1".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("LGTM".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(task_status(&store, "t1"), "approved");

    // Verify `approved` retirement while canary gate holds `t1` at `status:approved`.
    let s5 = dispatcher.run_once().await.unwrap();
    assert!(s5.role_dispatched.is_empty());
    assert_eq!(task_status(&store, "t1"), "approved");
    let now_ms = 9_999_999_999_000;
    for pid in [&w_id, &r_id] {
        let actor = actor_get(&store, pid).unwrap().expect("retained retired actor at approved");
        assert!(actor.tags.iter().any(|t| t == TAG_OFFLINE), "{pid} missing offline tag");
        assert!(actor.tags.iter().any(|t| t == TAG_RETIRED), "{pid} missing retired tag");
        assert_eq!(classify_actor_lifecycle(&actor, 120, now_ms), ActorLifecycle::EphemeralRetired);
    }

    // Check run receipts (4 total: w R1, r R1, w R2, r R2) with trace_id + session_id + outcomes.
    let ledger = dispatcher.load_ledger().unwrap();
    let rec = &ledger.tasks["t1"];
    assert_eq!(rec.runs.len(), 4, "runs={:?}", rec.runs);
    assert!(rec.runs.iter().all(|r| !r.trace_id.is_empty() && r.session_id.is_some()));
    assert_eq!(rec.runs[0].outcome, RunOutcome::HandedOff);
    assert!(!rec.runs[0].resumed);
    assert_eq!(rec.runs[1].outcome, RunOutcome::ChangesRequested);
    assert!(!rec.runs[1].resumed);
    assert_eq!(rec.runs[2].outcome, RunOutcome::HandedOff);
    assert!(rec.runs[2].resumed);
    assert_eq!(rec.runs[3].outcome, RunOutcome::Approved);
    assert!(rec.runs[3].resumed);
    assert!(rec.role_slots.values().all(|s| s.retired && !s.active && !s.resumable));

    // 7. Complete `approved -> done` with `auto_promote_approved = true`; no standing
    //    `agent:reviewer` ever existed.
    cfg.auto_promote_approved = true;
    let promote_dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let s6 = promote_dispatcher.run_once().await.unwrap();
    assert_eq!(s6.promoted, vec!["t1"]);
    assert_eq!(task_status(&store, "t1"), "done");
    assert!(actor_get(&store, "reviewer").unwrap().is_none());
    let still_active: Vec<_> = agent_list(&store, None, None)
        .unwrap()
        .into_iter()
        .filter(|a| classify_actor_lifecycle(a, 120, now_ms) == ActorLifecycle::EphemeralActive)
        .collect();
    assert!(still_active.is_empty(), "leaked active ephemeral actors: {still_active:?}");

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn parallel_reviews_multi_seat_self_review_and_pinned_standing_reviewer() {
    let root = TempDir::new().unwrap();
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "mock"

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 2
model = "w-model"

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 2
model = "r-model"
"#,
    )
    .unwrap();

    let store = open_store_with_swarm(Some(&cfg_path));
    let (spawn, _bridge, remote, _ctx) =
        build_mock_supervisor(store.clone(), &root, Some(cfg_path.clone()));
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // 3 tasks hit `in_review` simultaneously with `max_concurrent = 2`.
    put_task(&store, "p1", "in_review", 1, &[], json!({}));
    put_task(&store, "p2", "in_review", 2, &[], json!({}));
    put_task(&store, "p3", "in_review", 3, &[], json!({}));

    let r1 = dispatcher.run_once().await.unwrap();
    let spawned_ids: Vec<&str> = r1.role_dispatched.iter().map(|d| d.principal.as_str()).collect();
    assert_eq!(spawned_ids, vec!["reviewer-p1", "reviewer-p2"]);
    assert_eq!(r1.role_deferred_cap, vec!["reviewer:p3"]);
    assert!(actor_get(&store, "reviewer").unwrap().is_none());

    // Finish p1 with approval -> p3 spawns on next sweep.
    task_review(
        &store,
        &Caller::new("reviewer-p1"),
        TaskReviewReq {
            task_id: "p1".into(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    stop_mock(&spawn, "reviewer-p1").await;

    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(
        r2.role_dispatched.iter().map(|d| d.principal.as_str()).collect::<Vec<_>>(),
        vec!["reviewer-p3"]
    );
    for (tid, rid) in [("p2", "reviewer-p2"), ("p3", "reviewer-p3")] {
        task_review(
            &store,
            &Caller::new(rid),
            TaskReviewReq {
                task_id: tid.into(),
                verdict: ReviewVerdict::Approve,
                comment: None,
                store: None,
                defect_class: None,
            },
        )
        .unwrap();
        stop_mock(&spawn, rid).await;
    }
    let _ = remote.take();

    // Multi-seat `required_approvals = 2` spawns `reviewer-ms-1` and `reviewer-ms-2`.
    put_task(&store, "ms", "in_review", 1, &[], json!({ "required_approvals": 2 }));
    let r3 = dispatcher.run_once().await.unwrap();
    assert_eq!(
        r3.role_dispatched.iter().map(|d| d.principal.as_str()).collect::<Vec<_>>(),
        vec!["reviewer-ms-1", "reviewer-ms-2"]
    );
    // 1st approval leaves task `in_review` and must NOT re-spawn seat 1.
    task_review(
        &store,
        &Caller::new("reviewer-ms-1"),
        TaskReviewReq {
            task_id: "ms".into(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    stop_mock(&spawn, "reviewer-ms-1").await;
    assert_eq!(task_status(&store, "ms"), "in_review");
    let r4 = dispatcher.run_once().await.unwrap();
    assert!(r4.role_dispatched.is_empty());
    // 2nd approval reaches quorum -> `approved`.
    task_review(
        &store,
        &Caller::new("reviewer-ms-2"),
        TaskReviewReq {
            task_id: "ms".into(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    stop_mock(&spawn, "reviewer-ms-2").await;
    assert_eq!(task_status(&store, "ms"), "approved");

    // Self-review prohibition: if `dispatched_worker` collides with `reviewer-sr`, disambiguate to
    // `reviewer-sr-a2`, and `ReviewGate` ignores/blocks self-approval by `dispatched_worker`.
    put_task(
        &store,
        "sr",
        "in_review",
        1,
        &[],
        json!({ "dispatched_worker": "reviewer-sr", "required_approvals": 1 }),
    );
    let r5 = dispatcher.run_once().await.unwrap();
    assert_eq!(
        r5.role_dispatched.iter().map(|d| d.principal.as_str()).collect::<Vec<_>>(),
        vec!["reviewer-sr-a2"]
    );
    // Self-approval attempt by `reviewer-sr` must not advance `sr` to `approved`.
    let _ = task_review(
        &store,
        &Caller::new("reviewer-sr"),
        TaskReviewReq {
            task_id: "sr".into(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            store: None,
            defect_class: None,
        },
    );
    assert_eq!(task_status(&store, "sr"), "in_review");
    stop_mock(&spawn, "reviewer-sr-a2").await;
    set_task_status(&store, "lead", "sr", "cancelled");

    // Explicit live standing reviewer pin suppresses ephemeral reviewer spawn (1/1), and spawns
    // only the remaining 1 seat when `required_approvals = 2`.
    actor_upsert_host_spawn(
        &store,
        &Caller::new("custom-reviewer"),
        ActorUpsertReq {
            id: Some("custom-reviewer".into()),
            tags: vec!["standing".into()],
            handles: vec!["role:reviewer".into()],
            ..Default::default()
        },
        &["role:reviewer".into()],
    )
    .unwrap();
    put_task(&store, "pin1", "in_review", 1, &[], json!({ "required_approvals": 1 }));
    put_task(&store, "pin2", "in_review", 2, &[], json!({ "required_approvals": 2 }));
    for tid in ["pin1", "pin2"] {
        store
            .commit_as(
                &Caller::new("lead"),
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: tid.into(),
                    dst: Handle::parse("agent:custom-reviewer").unwrap(),
                    kind: Some(EDGE_REVIEW_BY.into()),
                }],
            )
            .unwrap();
    }
    let r6 = dispatcher.run_once().await.unwrap();
    assert_eq!(
        r6.role_dispatched.iter().map(|d| d.scope_id.as_str()).collect::<Vec<_>>(),
        vec!["pin2"],
        "pin1 satisfied by live standing reviewer; pin2 needs 1 ephemeral seat"
    );

    // `enabled = false` is a no-op.
    let disabled_cfg = TaskDispatchConfig { enabled: false, ..TaskDispatchConfig::default() };
    let disabled_disp = TaskDispatcher::new(store.clone(), spawn.handle(), disabled_cfg).unwrap();
    put_task(&store, "noop", "in_review", 1, &[], json!({}));
    let r7 = disabled_disp.run_once().await.unwrap();
    assert!(r7.dispatched.is_empty() && r7.role_dispatched.is_empty());

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn custom_prover_and_arbitrary_external_oneshot_command_work_with_zero_code_changes() {
    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let prover_cfg = root.path().join("prover.toml");
    fs::write(
        &prover_cfg,
        r#"
custom_marker = "kept"

[plugins]
disabled = ["proof-check", "other"]

[roles.Prover.skills]
paths = ["old-skill"]
enforce_allowed_tools = true
"#,
    )
    .unwrap();

    let ext_log_dir = root.path().join("ext_logs");
    fs::create_dir_all(&ext_log_dir).unwrap();
    let ext_bin = root.path().join("external-auditor.sh");
    write_executable(
        &ext_bin,
        &format!(
            r#"#!/bin/sh
set -eu
OUT="{ext_dir}/run-${{IMP_ROUND:-0}}-$$.log"
{{
  echo "ROLE=${{IMP_POOL_ROLE:-}}"
  echo "SCOPE_KIND=${{IMP_SCOPE_KIND:-}}"
  echo "SCOPE_ID=${{IMP_SCOPE_ID:-}}"
  echo "TRACE=${{IMP_POOL_TRACE_ID:-}}"
  echo "RESUME=${{IMP_RESUME_SESSION:-}}"
  echo "CUSTOM_KEY=${{CUSTOM_KEY:-}}"
  echo "HAS_PROMPT=$([ -n "${{IMP_PROMPT:-}}" ] && echo yes || echo no)"
  for a in "$@"; do printf 'ARG=%s\n' "$a"; done
}} > "${{OUT}}.tmp"
mv -f "${{OUT}}.tmp" "$OUT"
"#,
            ext_dir = ext_log_dir.display()
        ),
    );

    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        format!(
            r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"

[roles.restricted.tool_policy]
allow = ["read_file"]

[swarm.pools.prover]
lifecycle = "scoped"
scope = "task"
binding = "role"
on_status = "in_review"
max_concurrent = 1
model = "prover-model"
system_prompt = "STATIC_PROVER_PROMPT"
skills = ["lean4", "coq"]
tools = ["read_file", "node_get"]
stack = ["formal", "base"]
plugins = ["proof-check"]
config = "{prover_cfg}"

[swarm.pools.auditor]
lifecycle = "oneshot"
scope = "thread"
binding = "role"
max_concurrent = 1
command = ["{ext_bin}", "--flag"]
args = ["--extra"]
env = {{ CUSTOM_KEY = "ok" }}
"#,
            prover_cfg = prover_cfg.display(),
            ext_bin = ext_bin.display(),
        ),
    )
    .unwrap();

    let store = open_store_with_swarm(Some(&cfg_path));
    // Note: `allow_custom_cmd = false` on SpawnConfig!
    let (spawn, _bridge, _ctx) =
        build_proc_supervisor(store.clone(), &root, fake_imp, Some(cfg_path.clone()), false);

    // Direct untrusted `spawn()` with custom `cmd` must STILL be rejected.
    let untrusted = spawn
        .handle()
        .spawn(ChildSpec {
            target: "proc://rogue".into(),
            principal: "rogue".into(),
            cmd: Some(vec!["/bin/sh".into(), "-c".into(), "true".into()]),
            ..Default::default()
        })
        .await;
    assert!(untrusted.is_err(), "untrusted custom cmd must remain blocked");

    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // Hold prover-k1 so we can prove `max_concurrent = 1` defers k2.
    // Route k1 via `pool:prover` tag (unprivileged `agent:lead` safe under ProtectedWrites) and
    // k2 via `body.role = "prover"`.
    let hold_k1 = log_dir.join("hold-prover-k1");
    fs::write(&hold_k1, "1").unwrap();
    put_task(&store, "k1", "in_review", 1, &["pool:prover"], json!({}));
    put_task(&store, "k2", "in_review", 2, &[], json!({ "role": "prover" }));

    // Create a thread node and emit a `role:auditor` wake event.
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("post-99".into()),
                tags: vec!["post".into()],
                body: json!({ "title": "Audit request", "text": "Check invariants" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .emit_event(
            &Caller::new("lead"),
            "wake",
            "role:auditor",
            Some(json!({ "thread_id": "post-99" })),
        )
        .unwrap();

    let s1 = dispatcher.run_once().await.unwrap();
    let dispatched: Vec<(&str, &str)> =
        s1.role_dispatched.iter().map(|d| (d.role.as_str(), d.principal.as_str())).collect();
    assert!(dispatched.contains(&("prover", "prover-k1")), "dispatched={dispatched:?}");
    assert!(dispatched.contains(&("auditor", "auditor-post-99-r1")), "dispatched={dispatched:?}");
    assert_eq!(s1.role_deferred_cap, vec!["prover:k2"]);

    wait_until_stopped(&spawn, "auditor-post-99-r1").await;
    let ext_r1 = read_invocation_logs(&ext_log_dir, "run-1-");
    assert_eq!(ext_r1.len(), 1);
    assert_eq!(log_args(&ext_r1[0]), vec!["--flag", "--extra"], "no imp flags injected");
    assert_eq!(log_field(&ext_r1[0], "ROLE").as_deref(), Some("auditor"));
    assert_eq!(log_field(&ext_r1[0], "SCOPE_KIND").as_deref(), Some("thread"));
    assert_eq!(log_field(&ext_r1[0], "SCOPE_ID").as_deref(), Some("post-99"));
    assert_eq!(log_field(&ext_r1[0], "CUSTOM_KEY").as_deref(), Some("ok"));
    assert_eq!(log_field(&ext_r1[0], "HAS_PROMPT").as_deref(), Some("yes"));
    assert!(!log_field(&ext_r1[0], "TRACE").unwrap().is_empty());

    // Release prover-k1, check its argv (single `--config <overlay>`, `--stack formal,base`,
    // zero `--system`/`--tools`/`--skills` flags) and the materialized `0600` overlay TOML.
    fs::remove_file(&hold_k1).unwrap();
    wait_until_stopped(&spawn, "prover-k1").await;
    let p_logs = read_invocation_logs(&log_dir, "prover-k1-r1-");
    assert_eq!(p_logs.len(), 1);
    let p_args = log_args(&p_logs[0]);
    let cfg_positions: Vec<usize> =
        p_args.iter().enumerate().filter(|(_, a)| *a == "--config").map(|(i, _)| i).collect();
    assert_eq!(cfg_positions.len(), 1, "must not duplicate --config: {p_args:?}");
    assert!(
        !p_args.iter().any(|a| matches!(a.as_str(), "--system" | "--tools" | "--skills")),
        "must not emit invalid/duplicate CLI flags: {p_args:?}"
    );
    let overlay_path = PathBuf::from(&p_args[cfg_positions[0] + 1]);
    assert_ne!(overlay_path, prover_cfg, "overlay must not overwrite base prover.toml");
    assert_eq!(fs::metadata(&overlay_path).unwrap().permissions().mode() & 0o777, 0o600);
    let overlay_val: Value = load_test_config(&overlay_path).unwrap();
    assert_eq!(overlay_val["custom_marker"].as_str(), Some("kept"));
    assert!(overlay_val["roles"]["prover"].is_null(), "must patch existing [roles.Prover] CI");
    assert_eq!(overlay_val["roles"]["Prover"]["system_prompt"].as_str(), Some("STATIC_PROVER_PROMPT"));
    assert_eq!(overlay_val["roles"]["Prover"]["skills"]["paths"], json!(["lean4", "coq"]));
    assert_eq!(
        overlay_val["roles"]["Prover"]["skills"]["enforce_allowed_tools"].as_bool(),
        Some(true)
    );
    assert_eq!(overlay_val["plugins"]["proof-check"]["enabled"].as_bool(), Some(true));
    assert_eq!(overlay_val["plugins"]["disabled"], json!(["other"]));
    let loaded_tp =
        impromptu_services::load_role_tool_policy_from_path(Some(&overlay_path), Some("prover"))
            .unwrap()
            .expect("role tool_policy loaded");
    assert_eq!(loaded_tp.allow, vec!["read_file", "node_get"]);
    let stack_pos = p_args.iter().position(|a| a == "--stack").expect("--stack");
    assert_eq!(p_args[stack_pos + 1], "formal,base");
    assert_eq!(log_field(&p_logs[0], "IMP_ROLE_PLUGINS").as_deref(), Some(""));

    // Untrusted `spawn()` cannot enable plugins via `meta.plugins` and cannot widen an existing
    // `[roles.<role>.tool_policy].allow` list (disjoint tools clamp to `deny = ["*"]`).
    spawn
        .handle()
        .spawn(ChildSpec {
            target: "proc://clamped-1".into(),
            principal: "clamped-1".into(),
            role: Some("restricted".into()),
            tools: Some(vec!["read_file".into(), "run_shell_command".into()]),
            meta: json!({ "plugins": ["evil"] }),
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    wait_until_stopped(&spawn, "clamped-1").await;
    let c1_log = &read_invocation_logs(&log_dir, "clamped-1-r1-")[0];
    let c1_cfg = PathBuf::from(log_field(c1_log, "CONFIG").unwrap());
    let c1_val: Value = load_test_config(&c1_cfg).unwrap();
    assert!(c1_val["plugins"]["evil"].is_null(), "untrusted meta.plugins must be ignored");
    assert_eq!(c1_val["roles"]["restricted"]["tool_policy"]["allow"], json!(["read_file"]));

    spawn
        .handle()
        .spawn(ChildSpec {
            target: "proc://clamped-2".into(),
            principal: "clamped-2".into(),
            role: Some("restricted".into()),
            tools: Some(vec!["run_shell_command".into()]),
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    wait_until_stopped(&spawn, "clamped-2").await;
    let c2_log = &read_invocation_logs(&log_dir, "clamped-2-r1-")[0];
    let c2_cfg = PathBuf::from(log_field(c2_log, "CONFIG").unwrap());
    let c2_val: Value = load_test_config(&c2_cfg).unwrap();
    assert_eq!(c2_val["roles"]["restricted"]["tool_policy"]["allow"], json!(["read_file"]));
    assert_eq!(c2_val["roles"]["restricted"]["tool_policy"]["deny"], json!(["*"]));

    // Emit a 2nd wake on `post-99`: `oneshot` auditor must spawn a FRESH `-r2` (never resumed),
    // while `prover-k2` now runs and `auditor-post-99-r1` is `EphemeralRetired`.
    store
        .emit_event(
            &Caller::new("lead"),
            "wake",
            "role:auditor",
            Some(json!({ "thread_id": "post-99" })),
        )
        .unwrap();
    let s2 = dispatcher.run_once().await.unwrap();
    let dispatched2: Vec<(&str, &str, bool)> = s2
        .role_dispatched
        .iter()
        .map(|d| (d.role.as_str(), d.principal.as_str(), d.resumed))
        .collect();
    assert!(dispatched2.contains(&("prover", "prover-k2", false)), "{dispatched2:?}");
    assert!(dispatched2.contains(&("auditor", "auditor-post-99-r2", false)), "{dispatched2:?}");

    wait_until_stopped(&spawn, "prover-k2").await;
    wait_until_stopped(&spawn, "auditor-post-99-r2").await;
    let _ = dispatcher.run_once().await.unwrap();

    let ext_r2 = read_invocation_logs(&ext_log_dir, "run-2-");
    assert_eq!(ext_r2.len(), 1);
    assert_eq!(log_field(&ext_r2[0], "RESUME").as_deref(), Some(""));

    let now_ms = 9_999_999_999_000;
    let aud_actor = actor_get(&store, "auditor-post-99-r2").unwrap().unwrap();
    assert_eq!(classify_actor_lifecycle(&aud_actor, 120, now_ms), ActorLifecycle::EphemeralRetired);
    let ledger = dispatcher.load_ledger().unwrap();
    assert_eq!(ledger.thread_scopes["post-99"].runs.len(), 2);
    assert!(ledger.thread_scopes["post-99"].runs.iter().all(|r| !r.trace_id.is_empty()));
    assert_eq!(ledger.latest_runs["auditor"].outcome, RunOutcome::Completed);
    assert_eq!(ledger.latest_runs["prover"].outcome, RunOutcome::Completed);
    let completed_thread_events: Vec<_> = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_ROLE_COMPLETED && e.target == "node:post-99")
        .collect();
    assert_eq!(completed_thread_events.len(), 2, "thread-scoped runs must emit EVENT_ROLE_COMPLETED");

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn crash_and_verdictless_exit_spawn_fresh_a2_tape_and_escalate_at_cap() {
    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
max_consecutive_failures = 2
escalation_target = "role:lead"

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 2
workspace_mode = "none"

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 2
max_consecutive_failures = 2
"#,
    )
    .unwrap();

    let store = open_store_with_swarm(Some(&cfg_path));
    let (spawn, _bridge, _ctx) =
        build_proc_supervisor(store.clone(), &root, fake_imp, Some(cfg_path.clone()), false);
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // 1. Verdict-less reviewer exit -> fresh `reviewer-rv-a2` (NO `--resume` despite R1 tape!)
    put_task(&store, "rv", "in_review", 1, &["scope:ui"], json!({}));
    let s1 = dispatcher.run_once().await.unwrap();
    assert_eq!(s1.role_dispatched[0].principal, "reviewer-rv");
    wait_until_stopped(&spawn, "reviewer-rv").await;

    // Make attempt 2 exit non-zero (still no verdict).
    fs::write(log_dir.join("rc-reviewer-rv-a2"), "7").unwrap();
    let s2 = dispatcher.run_once().await.unwrap();
    assert_eq!(s2.role_failed, vec!["reviewer:rv"]);
    assert!(s2.role_escalated.is_empty());
    assert_eq!(s2.role_dispatched.len(), 1);
    assert_eq!(s2.role_dispatched[0].principal, "reviewer-rv-a2");
    assert!(!s2.role_dispatched[0].resumed);
    wait_until_stopped(&spawn, "reviewer-rv-a2").await;

    let a2_logs = read_invocation_logs(&log_dir, "reviewer-rv-a2-r2-");
    assert_eq!(a2_logs.len(), 1);
    assert_eq!(log_field(&a2_logs[0], "RESUME").as_deref(), Some(""));

    // Failure #2 hits retry cap -> parked + `EVENT_ROLE_ESCALATED` to `role:lead`, no `-a3`.
    let s3 = dispatcher.run_once().await.unwrap();
    assert_eq!(s3.role_failed, vec!["reviewer:rv"]);
    assert_eq!(s3.role_escalated, vec!["reviewer:rv"]);
    assert!(s3.role_dispatched.is_empty());
    let evs = store.events_since(0, Some(500)).unwrap();
    assert!(evs.iter().any(|e| e.kind == EVENT_ROLE_ESCALATED && e.target == "role:lead"));

    // 2. Worker exits non-zero mid-`in_progress` with an intact readable R1 tape -> resume-first
    //    re-dispatches `worker-wk` with `--resume <tape>` while still charging a failure strike.
    fs::write(log_dir.join("rc-worker-wk"), "1").unwrap();
    put_task(&store, "wk", "todo", 1, &["scope:core"], json!({}));
    let w1 = dispatcher.run_once().await.unwrap();
    assert_eq!(w1.dispatched.len(), 1, "report={w1:?}");
    assert_eq!(w1.dispatched[0].worker_id, "worker-wk");
    wait_until_stopped(&spawn, "worker-wk").await;
    let wk_tape = wait_for_tape(root.path(), "worker-wk").await;

    let w2 = dispatcher.run_once().await.unwrap();
    assert_eq!(w2.failed, vec!["wk"]);
    assert_eq!(w2.dispatched.len(), 1);
    assert_eq!(w2.dispatched[0].worker_id, "worker-wk");
    assert!(w2.dispatched[0].resumed, "expected resume-first retry: {w2:?}");
    assert_eq!(dispatcher.load_ledger().unwrap().tasks["wk"].consecutive_failures, 1);
    wait_until_stopped(&spawn, "worker-wk").await;
    let wk_r2_logs = read_invocation_logs(&log_dir, "worker-wk-r2-");
    assert_eq!(wk_r2_logs.len(), 1);
    assert_eq!(
        log_field(&wk_r2_logs[0], "RESUME").as_deref(),
        Some(wk_tape.to_string_lossy().as_ref())
    );

    // 3. Cancelling `wk` retires its slot cleanly.
    set_task_status(&store, "lead", "wk", "cancelled");
    let _ = dispatcher.run_once().await.unwrap();
    let ledger = dispatcher.load_ledger().unwrap();
    assert!(ledger.tasks["wk"].role_slots.values().all(|s| s.retired && !s.resumable));

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn dispatcher_restart_mid_review_respects_live_pid_and_recovers_dead_pid() {
    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 2
"#,
    )
    .unwrap();

    let store = open_store_with_swarm(Some(&cfg_path));
    let hold = log_dir.join("hold-reviewer-live");
    fs::write(&hold, "1").unwrap();

    let (spawn1, _bridge1, _ctx1) = build_proc_supervisor(
        store.clone(),
        &root,
        fake_imp.clone(),
        Some(cfg_path.clone()),
        false,
    );
    let cfg1 = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let disp1 = TaskDispatcher::new(store.clone(), spawn1.handle(), cfg1).unwrap();
    put_task(&store, "live", "in_review", 1, &[], json!({}));
    let s1 = disp1.run_once().await.unwrap();
    assert_eq!(s1.role_dispatched.len(), 1);
    let pid = disp1.load_ledger().unwrap().tasks["live"].role_slots["reviewer#1"]
        .pid
        .expect("proc reviewer records pid");
    assert!(impromptu_swarm::is_live_non_zombie_pid(pid));

    // Simulate a fresh supervisor (`spawn2` has no in-memory entry for `reviewer-live`).
    let (spawn2, _bridge2, _ctx2) =
        build_proc_supervisor(store.clone(), &root, fake_imp, Some(cfg_path.clone()), false);
    let cfg2 = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let disp2 = TaskDispatcher::new(store.clone(), spawn2.handle(), cfg2).unwrap();

    // While `pid` is still alive, `disp2` must NOT double-spawn!
    let s2 = disp2.run_once().await.unwrap();
    assert!(s2.role_dispatched.is_empty(), "must not double-spawn live PID: {s2:?}");
    assert!(s2.role_failed.is_empty());

    // Terminate the held reviewer via `spawn1` and confirm `disp2` recovers with `-a2`.
    let _ = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid as i32),
        nix::sys::signal::Signal::SIGTERM,
    );
    wait_until_stopped(&spawn1, "reviewer-live").await;
    let _ = fs::remove_file(&hold);

    let s3 = disp2.run_once().await.unwrap();
    assert_eq!(s3.role_dispatched.len(), 1, "expected replacement after dead PID: {s3:?}");
    assert_eq!(s3.role_dispatched[0].principal, "reviewer-live-a2");
    wait_until_stopped(&spawn2, "reviewer-live-a2").await;

    spawn1.handle().shutdown_all().await;
    spawn2.handle().shutdown_all().await;
}

#[cfg(target_os = "linux")]
async fn wait_until_pid_dead(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if !impromptu_swarm::is_live_non_zombie_pid(pid) {
            let _ = nix::sys::wait::waitpid(
                nix::unistd::Pid::from_raw(pid as i32),
                Some(nix::sys::wait::WaitPidFlag::WNOHANG),
            );
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for pid {pid} to exit");
}

#[cfg(target_os = "linux")]
async fn wait_for_tape(root: &Path, principal: &str) -> PathBuf {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some((_, p)) =
            discover_principal_tape(Some(&root.join("spawn_state")), principal, "proc", None)
        {
            if fs::metadata(&p).is_ok_and(|m| m.len() > 0) {
                return p;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for non-empty tape for '{principal}'");
}

#[cfg(target_os = "linux")]
struct PidReapGuard(Vec<u32>);

#[cfg(target_os = "linux")]
impl Drop for PidReapGuard {
    fn drop(&mut self) {
        for &pid in &self.0 {
            if impromptu_swarm::is_live_non_zombie_pid(pid) {
                let _ = nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(pid as i32),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
            let _ = nix::sys::wait::waitpid(
                nix::unistd::Pid::from_raw(pid as i32),
                Some(nix::sys::wait::WaitPidFlag::WNOHANG),
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SocketReleaseOutcome {
    Rebound,
    PortReusedByOtherInode,
}

#[cfg(target_os = "linux")]
fn assert_fd_has_cloexec(fd: std::os::fd::BorrowedFd<'_>, label: &str) -> Result<(), String> {
    use nix::fcntl::{fcntl, FcntlArg, FdFlag};

    let flags =
        fcntl(fd, FcntlArg::F_GETFD).map_err(|e| format!("{label}: F_GETFD failed: {e}"))?;
    if !FdFlag::from_bits_truncate(flags).contains(FdFlag::FD_CLOEXEC) {
        return Err(format!("{label}: missing FD_CLOEXEC (fd flags={flags:#x})"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn parse_socket_inode(fd_target: &Path) -> Option<u64> {
    fd_target.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.parse::<u64>().ok()
}

#[cfg(target_os = "linux")]
fn is_tcp_inode_open_in_proc_net(inode: u64) -> Result<bool, String> {
    use std::io::{BufRead, BufReader};

    let file =
        fs::File::open("/proc/self/net/tcp").map_err(|e| format!("read /proc/self/net/tcp: {e}"))?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    // Skip header line.
    if reader.read_line(&mut line).map_err(|e| format!("read /proc/self/net/tcp: {e}"))? == 0 {
        return Ok(false);
    }
    loop {
        line.clear();
        let n =
            reader.read_line(&mut line).map_err(|e| format!("read /proc/self/net/tcp: {e}"))?;
        if n == 0 {
            return Ok(false);
        }
        if line.split_whitespace().nth(9).and_then(|col| col.parse::<u64>().ok()) == Some(inode) {
            return Ok(true);
        }
    }
}

#[cfg(target_os = "linux")]
fn read_proc_stat_fields(pid: u32) -> Option<(char, u32, u32)> {
    let raw = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = raw.rfind(')')?;
    let mut fields = raw.get(rparen + 1..)?.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let ppid = fields.next()?.parse::<u32>().ok()?;
    let pgrp = fields.next()?.parse::<u32>().ok()?;
    Some((state, ppid, pgrp))
}

#[cfg(target_os = "linux")]
fn collect_process_tree_pids(root_pid: u32) -> Vec<u32> {
    use std::collections::{BTreeMap, BTreeSet, VecDeque};

    if root_pid == 0 {
        return Vec::new();
    }
    let self_pid = std::process::id();
    let self_pgrp = read_proc_stat_fields(self_pid).map(|(_, _, pgrp)| pgrp);
    let mut by_ppid: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut same_pgrp: Vec<u32> = Vec::new();
    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            if pid == self_pid {
                continue;
            }
            if let Some((state, ppid, pgrp)) = read_proc_stat_fields(pid) {
                if matches!(state, 'Z' | 'X' | 'x') {
                    continue;
                }
                by_ppid.entry(ppid).or_default().push(pid);
                if pgrp == root_pid && self_pgrp != Some(root_pid) {
                    same_pgrp.push(pid);
                }
            }
        }
    }

    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    visited.insert(root_pid);
    queue.push_back(root_pid);
    for pid in same_pgrp {
        if visited.insert(pid) {
            queue.push_back(pid);
        }
    }
    while let Some(pid) = queue.pop_front() {
        if let Some(children) = by_ppid.get(&pid) {
            for &cpid in children {
                if visited.insert(cpid) {
                    queue.push_back(cpid);
                }
            }
        }
        if let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) {
            for task in tasks.flatten() {
                if let Ok(raw) = fs::read_to_string(task.path().join("children")) {
                    for tok in raw.split_whitespace() {
                        if let Ok(cpid) = tok.parse::<u32>() {
                            if cpid != self_pid && visited.insert(cpid) {
                                queue.push_back(cpid);
                            }
                        }
                    }
                }
            }
        }
    }
    visited.into_iter().collect()
}

#[cfg(target_os = "linux")]
fn assert_process_trees_do_not_hold_fds(
    roots: &[(&str, u32, bool)],
    forbidden_targets: &[(&str, &Path)],
) -> Result<(), String> {
    for &(label, root_pid, require_root_alive) in roots {
        for pid in collect_process_tree_pids(root_pid) {
            let fd_dir = format!("/proc/{pid}/fd");
            let entries = match fs::read_dir(&fd_dir) {
                Ok(entries) => entries,
                Err(e)
                    if (pid != root_pid || !require_root_alive)
                        && matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                        ) =>
                {
                    continue;
                }
                Err(e) => {
                    return Err(format!(
                        "{label} (root_pid={root_pid}, pid={pid}): failed to read {fd_dir}: {e}"
                    ));
                }
            };
            for entry in entries.flatten() {
                let Ok(link) = fs::read_link(entry.path()) else {
                    continue;
                };
                for &(target_label, forbidden) in forbidden_targets {
                    if link == forbidden {
                        let fd_name = entry.file_name().to_string_lossy().into_owned();
                        return Err(format!(
                            "{label} (root_pid={root_pid}, offending_pid={pid}, fd={fd_name}) \
                             leaked parent {target_label} fd {}",
                            forbidden.display()
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn find_readable_fd_holders(target: &Path) -> Vec<String> {
    let self_pid = std::process::id();
    let mut holders = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return holders;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if fs::read_link(fd.path()).ok().as_deref() == Some(target) {
                let role = if pid == self_pid {
                    "self".to_string()
                } else {
                    fs::read_to_string(format!("/proc/{pid}/comm"))
                        .ok()
                        .map(|c| c.trim().to_string())
                        .filter(|c| !c.is_empty())
                        .unwrap_or_else(|| "unknown".to_string())
                };
                holders.push(format!("pid={pid}({role})/fd={}", fd.file_name().to_string_lossy()));
            }
        }
    }
    holders
}

#[cfg(target_os = "linux")]
async fn verify_tcp_listener_released(
    listen_addr: std::net::SocketAddr,
    listen_fd_target: &Path,
    listen_inode: u64,
    roots: &[(&str, u32, bool)],
    timeout: Duration,
) -> Result<SocketReleaseOutcome, String> {
    let deadline = Instant::now() + timeout;
    let forbidden = [("TcpListener", listen_fd_target)];
    // Track whether we already yielded once after hitting `deadline` so a single slow `/proc` read
    // or OS preemption cannot starve a ready concurrent release task before one final recheck.
    let mut post_deadline_yielded = false;
    loop {
        assert_process_trees_do_not_hold_fds(roots, &forbidden)?;
        match std::net::TcpListener::bind(listen_addr) {
            Ok(_rebound) => {
                if !is_tcp_inode_open_in_proc_net(listen_inode)? {
                    return Ok(SocketReleaseOutcome::Rebound);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                if !is_tcp_inode_open_in_proc_net(listen_inode)? {
                    assert_process_trees_do_not_hold_fds(roots, &forbidden)?;
                    return Ok(SocketReleaseOutcome::PortReusedByOtherInode);
                }
                assert_process_trees_do_not_hold_fds(roots, &forbidden)?;
            }
            Err(e) => {
                return Err(format!(
                    "unexpected error rebinding TCP listener {listen_addr} (inode {listen_inode}): {e}"
                ));
            }
        }
        if Instant::now() >= deadline {
            if !post_deadline_yielded {
                post_deadline_yielded = true;
                tokio::task::yield_now().await;
                continue;
            }
            let holders = find_readable_fd_holders(listen_fd_target);
            return Err(format!(
                "parent TCP listening socket {listen_addr} ({}, inode={listen_inode}) remained \
                 open in /proc/self/net/tcp after {timeout:?}; holders={holders:?}",
                listen_fd_target.display()
            ));
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[cfg(target_os = "linux")]
async fn verify_abstract_unix_listener_released(
    unix_addr: &std::os::unix::net::SocketAddr,
    unix_fd_target: &Path,
    roots: &[(&str, u32, bool)],
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let forbidden = [("UnixListener", unix_fd_target)];
    let mut post_deadline_yielded = false;
    loop {
        assert_process_trees_do_not_hold_fds(roots, &forbidden)?;
        match std::os::unix::net::UnixListener::bind_addr(unix_addr) {
            Ok(_rebound) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                assert_process_trees_do_not_hold_fds(roots, &forbidden)?;
            }
            Err(e) => {
                return Err(format!(
                    "unexpected error rebinding abstract UnixListener ({}): {e}",
                    unix_fd_target.display()
                ));
            }
        }
        if Instant::now() >= deadline {
            if !post_deadline_yielded {
                post_deadline_yielded = true;
                tokio::task::yield_now().await;
                continue;
            }
            let holders = find_readable_fd_holders(unix_fd_target);
            return Err(format!(
                "parent abstract UnixListener ({}) remained bound after {timeout:?}; holders={holders:?}",
                unix_fd_target.display()
            ));
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn graceful_restart_preserves_scoped_workers_and_reviewer_and_readopts_cleanly() {
    use std::os::fd::AsFd;
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::{SocketAddr as UnixSocketAddr, UnixListener};

    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
max_concurrent_tasks = 4

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 4
workspace_mode = "none"

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 2
"#,
    )
    .unwrap();

    // Simulate the `:7700` UI listening socket opened BEFORE spawning pool children, paired with
    // a unique private-namespace abstract UnixListener so ephemeral TCP port reuse cannot mask or
    // flake fd-inheritance detection.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    assert_fd_has_cloexec(listener.as_fd(), "parent TcpListener").unwrap();
    let listen_addr = listener.local_addr().unwrap();
    let listen_fd_target = fs::read_link(format!("/proc/self/fd/{}", listener.as_raw_fd())).unwrap();
    let listen_inode = parse_socket_inode(&listen_fd_target)
        .unwrap_or_else(|| panic!("expected socket:[<inode>], got {}", listen_fd_target.display()));
    assert!(
        is_tcp_inode_open_in_proc_net(listen_inode).unwrap(),
        "TcpListener inode {listen_inode} must appear in /proc/self/net/tcp before drop"
    );

    let unix_listen_addr = UnixSocketAddr::from_abstract_name(format!(
        "imp-role-pool-restart-{}-{listen_inode}",
        std::process::id()
    ))
    .unwrap();
    let unix_listener = UnixListener::bind_addr(&unix_listen_addr).unwrap();
    assert_fd_has_cloexec(unix_listener.as_fd(), "parent abstract UnixListener").unwrap();
    let unix_fd_target =
        fs::read_link(format!("/proc/self/fd/{}", unix_listener.as_raw_fd())).unwrap();

    let store = open_store_with_swarm(Some(&cfg_path));
    for name in ["worker-w1", "worker-w2", "reviewer-rev1", "standing-helper", "worker-w3"] {
        fs::write(log_dir.join(format!("hold-{name}")), "1").unwrap();
    }

    let (spawn1, _bridge1, _ctx1) = build_proc_supervisor(
        store.clone(),
        &root,
        fake_imp.clone(),
        Some(cfg_path.clone()),
        false,
    );
    let cfg1 = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let disp1 = TaskDispatcher::new(store.clone(), spawn1.handle(), cfg1).unwrap();

    // Spawn 1 non-detached standing proc:// child + 2 scoped workers + 1 scoped reviewer.
    let helper_res = spawn1
        .handle()
        .spawn(ChildSpec {
            target: "proc://standing-helper".into(),
            principal: "standing-helper".into(),
            role: Some("helper".into()),
            prompt: Some("stand by".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let helper_pid = helper_res["pid"].as_u64().expect("helper pid") as u32;

    put_task(&store, "w1", "todo", 1, &[], json!({"file_scopes": ["src/w1.rs"]}));
    put_task(&store, "w2", "todo", 1, &[], json!({"file_scopes": ["src/w2.rs"]}));
    put_task(&store, "rev1", "in_review", 1, &[], json!({"file_scopes": ["src/rev1.rs"]}));
    let s1 = disp1.run_once().await.unwrap();
    assert_eq!(s1.dispatched.len(), 2, "s1={s1:?}");
    assert_eq!(s1.role_dispatched.len(), 1, "s1={s1:?}");

    let ledger1 = disp1.load_ledger().unwrap();
    let w1_pid = ledger1.tasks["w1"].role_slots["worker#1"].pid.expect("w1 pid");
    let w2_pid = ledger1.tasks["w2"].role_slots["worker#1"].pid.expect("w2 pid");
    let r1_pid = ledger1.tasks["rev1"].role_slots["reviewer#1"].pid.expect("r1 pid");
    let _guard = PidReapGuard(vec![helper_pid, w1_pid, w2_pid, r1_pid]);

    let _helper_tape = wait_for_tape(root.path(), "standing-helper").await;
    let w1_tape = wait_for_tape(root.path(), "worker-w1").await;
    let _w2_tape = wait_for_tape(root.path(), "worker-w2").await;
    let r1_tape = wait_for_tape(root.path(), "reviewer-rev1").await;

    // Verify detached pool env contract + CLOEXEC across all children and live descendants.
    for (name, pid) in [("worker-w1", w1_pid), ("worker-w2", w2_pid), ("reviewer-rev1", r1_pid)] {
        let env = fs::read(format!("/proc/{pid}/environ")).unwrap();
        assert!(
            impromptu_swarm::environ_is_detached_pool_child(&env),
            "{name} (pid {pid}) must carry detached pool env"
        );
        assert_eq!(impromptu_swarm::environ_value(&env, "IMP_DIE_WITH_PARENT"), Some("0"));
    }
    let pre_restart_roots = [
        ("standing-helper", helper_pid, true),
        ("worker-w1", w1_pid, true),
        ("worker-w2", w2_pid, true),
        ("reviewer-rev1", r1_pid, true),
    ];
    assert_process_trees_do_not_hold_fds(
        &pre_restart_roots,
        &[("TcpListener", &listen_fd_target), ("UnixListener", &unix_fd_target)],
    )
    .unwrap();

    // Simulate graceful promote/restart shutdown of old lead (`app.shutdown`).
    spawn1.handle().shutdown_for_restart().await;
    drop(disp1);
    drop(spawn1);
    assert!(
        !impromptu_swarm::is_live_non_zombie_pid(helper_pid),
        "non-detached standing proc:// child (pid {helper_pid}) must be stopped on restart"
    );
    drop(listener);
    drop(unix_listener);

    // Original TCP listening socket inode and private abstract UnixListener are released while all
    // 3 detached pool children stay alive (immune to unrelated ephemeral-port reuse or a momentary
    // sibling `fork()`-before-`execve()` window, yet strictly fail-closed on any leaked fd).
    let post_restart_roots = [
        ("standing-helper", helper_pid, false),
        ("worker-w1", w1_pid, true),
        ("worker-w2", w2_pid, true),
        ("reviewer-rev1", r1_pid, true),
    ];
    verify_tcp_listener_released(
        listen_addr,
        &listen_fd_target,
        listen_inode,
        &post_restart_roots,
        Duration::from_secs(2),
    )
    .await
    .expect("detached pool children must not hold parent TCP listening socket open");
    verify_abstract_unix_listener_released(
        &unix_listen_addr,
        &unix_fd_target,
        &post_restart_roots,
        Duration::from_secs(2),
    )
    .await
    .expect("detached pool children must not hold parent abstract Unix listening socket open");
    for (name, pid) in [("worker-w1", w1_pid), ("worker-w2", w2_pid), ("reviewer-rev1", r1_pid)] {
        assert!(
            impromptu_swarm::is_live_non_zombie_pid(pid),
            "{name} (pid {pid}) must survive graceful restart shutdown"
        );
        let actor = actor_get(&store, name).unwrap().expect("actor node exists");
        assert!(
            !actor.tags.iter().any(|t| t == TAG_OFFLINE),
            "{name} must not be marked offline when detached for restart: {:?}",
            actor.tags
        );
    }

    // Seed two stale ephemeral sentinel actors (sorting before and after `reviewer-*`/`worker-*`)
    // whose `meta.pid` collides with live `w1_pid` under a stale `trace_id` (PID-recycling case).
    for sentinel in ["a-stale-recycled", "z-stale-recycled"] {
        actor_upsert_host_spawn(
            &store,
            &Caller::new(sentinel),
            ActorUpsertReq {
                id: Some(sentinel.into()),
                tags: vec!["actor".into(), "ephemeral".into()],
                meta: Some(json!({
                    "parent_agent_id": "lead",
                    "ephemeral": true,
                    "pid": w1_pid,
                    "trace_id": "stale-recycled-trace",
                })),
                ..Default::default()
            },
            &["actor".to_string()],
        )
        .unwrap();
    }

    // Boot fresh persistent supervisor + ActorBridge (`persistent: true`,
    // `poll_control_events: true`) so `reconcile_persisted_children_on_boot` actually runs, just
    // like production `lead`.
    let spawn2 = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        default_scheme: "proc".into(),
        imp_binary: fake_imp,
        config_path: Some(cfg_path.clone()),
        allow_custom_cmd: false,
        state_dir: Some(root.path().join("spawn_state")),
        ..SpawnConfig::default()
    });
    let mut ab_cfg2 = ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn2.handle()).with_store_host(support::test_swarm_store_host());
    ab_cfg2.poll_control_events = true;
    let bridge2 = ActorBridge::new(ab_cfg2);
    let mut ctx2 = Context::new();
    spawn2.register(&mut ctx2).unwrap();
    bridge2.register(&mut ctx2).unwrap();
    let stop_ctx2 = Arc::new(tokio::sync::Notify::new());
    let stop_ctx2_src = Arc::clone(&stop_ctx2);
    ctx2.source(move |sink, _| {
        let notify = Arc::clone(&stop_ctx2_src);
        async move {
            notify.notified().await;
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    let ctx2_task = tokio::spawn(async move { ctx2.run().await });

    // Wait until boot reconciliation retires BOTH recycled-PID sentinels, proving the full boot
    // sweep completed and rejected mismatched `IMP_POOL_TRACE_ID`.
    let boot_dl = Instant::now() + Duration::from_secs(10);
    loop {
        let both_retired = ["a-stale-recycled", "z-stale-recycled"].iter().all(|id| {
            actor_get(&store, id).unwrap().is_some_and(|a| {
                a.tags.iter().any(|t| t == TAG_OFFLINE) && a.tags.iter().any(|t| t == TAG_RETIRED)
            })
        });
        if both_retired {
            break;
        }
        assert!(Instant::now() < boot_dl, "timed out waiting for ActorBridge boot reconcile");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for name in ["worker-w1", "worker-w2", "reviewer-rev1"] {
        let actor = actor_get(&store, name).unwrap().expect("actor node exists");
        assert!(
            !actor.tags.iter().any(|t| t == TAG_OFFLINE || t == TAG_RETIRED),
            "ActorBridge boot reconcile must NOT retire live detached pool child {name}: {:?}",
            actor.tags
        );
    }

    let cfg2 = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let disp2 = TaskDispatcher::new(store.clone(), spawn2.handle(), cfg2).unwrap();

    let s2 = disp2.run_once().await.unwrap();
    assert!(s2.dispatched.is_empty(), "must not double-spawn live workers: {s2:?}");
    assert!(s2.role_dispatched.is_empty(), "must not double-spawn live reviewer: {s2:?}");
    assert!(s2.failed.is_empty() && s2.role_failed.is_empty(), "unexpected failure: {s2:?}");
    let ledger2 = disp2.load_ledger().unwrap();
    assert_eq!(ledger2.tasks["w1"].dispatch_attempts, 1);
    assert_eq!(ledger2.tasks["w2"].dispatch_attempts, 1);

    // PID-reuse guard: wrong trace id must refuse to signal adopted live worker `w2`.
    assert!(!impromptu_swarm::terminate_pool_child_pid(
        w2_pid,
        "wrong-trace-id",
        Duration::from_millis(200),
    ));
    assert!(impromptu_swarm::is_live_non_zombie_pid(w2_pid));

    // `w1` finishes turn -> `in_review`; `rev1` approves; `w2` is cancelled while still running.
    set_task_status(&store, "worker-w1", "w1", "in_review");
    task_review(
        &store,
        &Caller::new("reviewer-rev1"),
        TaskReviewReq {
            task_id: "rev1".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("LGTM".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    set_task_status(&store, "lead", "w2", "cancelled");
    let _ = fs::remove_file(log_dir.join("hold-worker-w1"));
    let _ = fs::remove_file(log_dir.join("hold-reviewer-rev1"));
    wait_until_pid_dead(w1_pid).await;
    wait_until_pid_dead(r1_pid).await;

    let s3 = disp2.run_once().await.unwrap();
    assert!(s3.failed.is_empty() && s3.role_failed.is_empty(), "s3={s3:?}");
    assert!(
        !impromptu_swarm::is_live_non_zombie_pid(w2_pid),
        "cancelling task w2 must terminate adopted live PID {w2_pid}"
    );
    let ledger3 = disp2.load_ledger().unwrap();
    let w1_slot = &ledger3.tasks["w1"].role_slots["worker#1"];
    assert_eq!(ledger3.tasks["w1"].dispatch_attempts, 1);
    assert_eq!(w1_slot.last_outcome, Some(RunOutcome::HandedOff));
    assert!(w1_slot.resumable);
    assert_eq!(w1_slot.tape_path.as_deref(), Some(w1_tape.to_string_lossy().as_ref()));
    let r1_slot = &ledger3.tasks["rev1"].role_slots["reviewer#1"];
    assert_eq!(r1_slot.last_outcome, Some(RunOutcome::Approved));
    assert_eq!(r1_slot.tape_path.as_deref(), Some(r1_tape.to_string_lossy().as_ref()));
    assert!(r1_slot.retired);
    assert!(
        s3.retired_principals.iter().any(|p| p == "reviewer-rev1")
            || s3.reaped_workers.iter().any(|p| p == "reviewer-rev1"),
        "expected reviewer-rev1 retired/reaped in s3={s3:?}"
    );
    match actor_get(&store, "reviewer-rev1").unwrap() {
        Some(actor) => assert_eq!(
            classify_actor_lifecycle(&actor, 120, impromptu_swarm::now_epoch_ms()),
            ActorLifecycle::EphemeralRetired
        ),
        // Without a canary gate, `approved` promotes straight to `done` and reaps the actor node.
        None => assert_eq!(task_status(&store, "rev1"), "done"),
    }
    assert_eq!(
        classify_actor_lifecycle(
            &actor_get(&store, "worker-w1").unwrap().unwrap(),
            120,
            impromptu_swarm::now_epoch_ms(),
        ),
        ActorLifecycle::EphemeralRetired
    );

    // Explicit full `shutdown_all` STILL reaps detached `proc://` pool children cleanly.
    put_task(&store, "w3", "todo", 1, &[], json!({"file_scopes": ["src/w3.rs"]}));
    let s4 = disp2.run_once().await.unwrap();
    assert_eq!(s4.dispatched.len(), 1, "s4={s4:?}");
    let w3_pid = disp2.load_ledger().unwrap().tasks["w3"].role_slots["worker#1"]
        .pid
        .expect("w3 pid");
    let _guard3 = PidReapGuard(vec![w3_pid]);
    let _ = wait_for_tape(root.path(), "worker-w3").await;
    // Explicit full `shutdown_all` STILL reaps detached `proc://` pool children cleanly.
    // First stop `ctx2` cleanly (fires `app.shutdown` -> `shutdown_for_restart`, keeping `w3` alive).
    stop_ctx2.notify_one();
    tokio::time::timeout(Duration::from_secs(5), ctx2_task)
        .await
        .expect("ctx2 shutdown timed out")
        .expect("ctx2 task panicked")
        .expect("ctx2.run returned error");
    assert!(
        impromptu_swarm::is_live_non_zombie_pid(w3_pid),
        "ctx2 app.shutdown must keep detached pool child w3 alive"
    );
    spawn2.handle().shutdown_all().await;
    assert!(
        !impromptu_swarm::is_live_non_zombie_pid(w3_pid),
        "explicit shutdown_all must terminate detached pool child w3 (pid {w3_pid})"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn socket_release_helpers_handle_port_reuse_transient_holder_and_fail_closed_on_leaks() {
    use nix::fcntl::{fcntl, FcntlArg, FdFlag};
    use std::io::{BufRead, BufReader};
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::{SocketAddr as UnixSocketAddr, UnixListener};
    use std::process::{Command, Stdio};

    // 1. Missing FD_CLOEXEC fails deterministically.
    let cloexec_sock = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    assert_fd_has_cloexec(cloexec_sock.as_fd(), "fresh TcpListener").unwrap();
    let stripped = cloexec_sock.try_clone().unwrap();
    fcntl(stripped.as_fd(), FcntlArg::F_SETFD(FdFlag::empty())).unwrap();
    let cloexec_err = assert_fd_has_cloexec(stripped.as_fd(), "stripped TcpListener")
        .expect_err("clearing FD_CLOEXEC must fail closed");
    assert!(cloexec_err.contains("FD_CLOEXEC"), "err={cloexec_err}");
    drop(stripped);
    drop(cloexec_sock);

    // 2. Unrelated ephemeral-port reuse after drop(listener) has a different inode and passes.
    let reused_orig = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let reused_addr = reused_orig.local_addr().unwrap();
    let reused_target =
        fs::read_link(format!("/proc/self/fd/{}", reused_orig.as_raw_fd())).unwrap();
    let reused_inode = parse_socket_inode(&reused_target).unwrap();
    drop(reused_orig);
    let unrelated_holder = {
        let dl = Instant::now() + Duration::from_secs(1);
        loop {
            match std::net::TcpListener::bind(reused_addr) {
                Ok(holder) => break Some(holder),
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    if !is_tcp_inode_open_in_proc_net(reused_inode).unwrap() {
                        break None;
                    }
                    assert!(Instant::now() < dl, "reused_inode {reused_inode} did not close");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(e) => panic!("unexpected error simulating ephemeral-port reuse: {e}"),
            }
        }
    };
    let outcome = verify_tcp_listener_released(
        reused_addr,
        &reused_target,
        reused_inode,
        &[],
        Duration::from_millis(500),
    )
    .await
    .expect("unrelated ephemeral-port reuse with different inode must not fail");
    if unrelated_holder.is_some() {
        assert_eq!(outcome, SocketReleaseOutcome::PortReusedByOtherInode);
    }
    drop(unrelated_holder);

    // 3. Transient concurrent holder (modeling sibling fork()-before-execve()) releases within
    //    the bounded poll window without flaking.
    let transient_tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let transient_addr = transient_tcp.local_addr().unwrap();
    let transient_target =
        fs::read_link(format!("/proc/self/fd/{}", transient_tcp.as_raw_fd())).unwrap();
    let transient_inode = parse_socket_inode(&transient_target).unwrap();
    let transient_tcp_clone = transient_tcp.try_clone().unwrap();
    assert_fd_has_cloexec(transient_tcp_clone.as_fd(), "cloned transient TcpListener").unwrap();
    let transient_unix_addr = UnixSocketAddr::from_abstract_name(format!(
        "imp-role-pool-transient-{}-{transient_inode}",
        std::process::id()
    ))
    .unwrap();
    let transient_unix = UnixListener::bind_addr(&transient_unix_addr).unwrap();
    let transient_unix_target =
        fs::read_link(format!("/proc/self/fd/{}", transient_unix.as_raw_fd())).unwrap();
    let transient_unix_clone = transient_unix.try_clone().unwrap();
    assert_fd_has_cloexec(transient_unix_clone.as_fd(), "cloned transient UnixListener").unwrap();
    drop(transient_tcp);
    drop(transient_unix);
    assert!(
        is_tcp_inode_open_in_proc_net(transient_inode).unwrap(),
        "cloned fd must keep TCP inode open until dropped"
    );
    assert_eq!(
        UnixListener::bind_addr(&transient_unix_addr).unwrap_err().kind(),
        std::io::ErrorKind::AddrInUse,
        "cloned fd must keep abstract UnixListener bound until dropped"
    );
    // Drop the transient clones on a dedicated OS thread so the release cannot be starved by
    // synchronous `/proc` reads or task scheduling on the polling runtime.
    let release_thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        drop(transient_tcp_clone);
        drop(transient_unix_clone);
    });
    verify_tcp_listener_released(
        transient_addr,
        &transient_target,
        transient_inode,
        &[],
        Duration::from_secs(10),
    )
    .await
    .expect("transient fork-before-exec holder must release within bounded poll");
    assert!(
        !is_tcp_inode_open_in_proc_net(transient_inode).unwrap(),
        "transient TCP inode must be closed after verify_tcp_listener_released returns Ok"
    );
    verify_abstract_unix_listener_released(
        &transient_unix_addr,
        &transient_unix_target,
        &[],
        Duration::from_secs(10),
    )
    .await
    .expect("transient abstract UnixListener holder must release within bounded poll");
    release_thread.join().unwrap();

    // 4. Zero-timeout poll yields once before failing closed, so an already-ready release task on
    //    the same single-threaded runtime is not starved before the final recheck, while a real
    //    holder still fails fast without looping.
    //    NOTE: Use an abstract UnixListener (synchronously unbound on close(2) without a sibling
    //    process fork-before-exec racing `/proc/self/net/tcp` against `Duration::ZERO`), and also
    //    check fail-closed `Duration::ZERO` on a live TCP holder.
    let ct_rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let starved_unix_addr = UnixSocketAddr::from_abstract_name(format!(
        "imp-role-pool-zero-timeout-{}-{transient_inode}",
        std::process::id()
    ))
    .unwrap();
    let starved_unix = UnixListener::bind_addr(&starved_unix_addr).unwrap();
    let starved_unix_target =
        fs::read_link(format!("/proc/self/fd/{}", starved_unix.as_raw_fd())).unwrap();
    let starved_unix_clone = starved_unix.try_clone().unwrap();
    drop(starved_unix);
    let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let dropped_flag = std::sync::Arc::clone(&dropped);
    // Run on a dedicated thread hosting a `current_thread` runtime; `ready_drop` cannot run until
    // `verify_abstract_unix_listener_released` yields once before failing on `Duration::ZERO`.
    let zero_timeout_ok = std::thread::spawn(move || {
        ct_rt.block_on(async {
            let ready_drop = tokio::spawn(async move {
                drop(starved_unix_clone);
                dropped_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            });
            let res = verify_abstract_unix_listener_released(
                &starved_unix_addr,
                &starved_unix_target,
                &[],
                Duration::ZERO,
            )
            .await;
            let ran_before_return = dropped.load(std::sync::atomic::Ordering::SeqCst);
            ready_drop.await.unwrap();
            (res, ran_before_return)
        })
    })
    .join()
    .unwrap();
    assert!(
        zero_timeout_ok.1,
        "zero-timeout poll on current_thread must yield at least once before returning"
    );
    // Under parallel sibling tests in the same binary, a concurrent `Command::spawn` fork()-before-
    // execve() in another test thread can momentarily hold an FD_CLOEXEC copy of `starved_unix`
    // across `Duration::ZERO`; assert `self` is never still holding the fd if that race happens.
    if let Err(err) = zero_timeout_ok.0 {
        assert!(
            !err.contains(&format!("pid={}(self)/fd=", std::process::id())),
            "zero-timeout poll must yield once so self drops the ready clone before failing: {err}"
        );
    }

    let zero_timeout_tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let zero_timeout_addr = zero_timeout_tcp.local_addr().unwrap();
    let zero_timeout_target =
        fs::read_link(format!("/proc/self/fd/{}", zero_timeout_tcp.as_raw_fd())).unwrap();
    let zero_timeout_inode = parse_socket_inode(&zero_timeout_target).unwrap();
    let zero_timeout_err = verify_tcp_listener_released(
        zero_timeout_addr,
        &zero_timeout_target,
        zero_timeout_inode,
        &[],
        Duration::ZERO,
    )
    .await
    .expect_err("zero-timeout poll must fail closed in bounded checks on a live holder");
    assert!(
        zero_timeout_err.contains(&format!("pid={}(self)/fd=", std::process::id())),
        "err={zero_timeout_err}"
    );
    drop(zero_timeout_tcp);

    // 5. Real grandchild leak fails loudly (even when the direct child already closed the fd) and
    //    is never swallowed by ephemeral-port-reuse tolerance.
    let leaked = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let leaked_addr = leaked.local_addr().unwrap();
    let leaked_target = fs::read_link(format!("/proc/self/fd/{}", leaked.as_raw_fd())).unwrap();
    let leaked_inode = parse_socket_inode(&leaked_target).unwrap();
    let inherited_fd: OwnedFd = leaked.try_clone().unwrap().into();
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("sleep 30 & gp=$!; exec 2>/dev/null; echo \"$gp\"; wait")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(inherited_fd))
        .spawn()
        .unwrap();
    let child_pid = child.id();
    let mut stdout_line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut stdout_line).unwrap();
    let grandchild_pid: u32 = stdout_line.trim().parse().expect("grandchild pid");
    let _reap = PidReapGuard(vec![grandchild_pid, child_pid]);
    drop(leaked);

    // Direct child closed fd 2, so only the grandchild still holds `leaked_target`.
    let tree_err = verify_tcp_listener_released(
        leaked_addr,
        &leaked_target,
        leaked_inode,
        &[("leaking-child", child_pid, true)],
        Duration::from_millis(200),
    )
    .await
    .expect_err("grandchild holding parent TcpListener inode must fail closed");
    assert!(
        tree_err.contains(&format!("offending_pid={grandchild_pid}"))
            && tree_err.contains(&leaked_target.display().to_string()),
        "err={tree_err}"
    );

    // Even without a process-tree root, the original inode still open in `/proc/self/net/tcp`
    // fails closed and reports the inode + holder PID instead of blaming unrelated port reuse.
    let inode_err = verify_tcp_listener_released(
        leaked_addr,
        &leaked_target,
        leaked_inode,
        &[],
        Duration::from_millis(60),
    )
    .await
    .expect_err("persistent original inode in /proc/self/net/tcp must fail closed");
    assert!(
        inode_err.contains(&format!("inode={leaked_inode}"))
            && inode_err.contains(&format!("pid={grandchild_pid}")),
        "err={inode_err}"
    );

    drop(_reap);
    let _ = child.wait();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn clean_sigterm_on_scoped_worker_resumes_tape_once_without_infinite_loop() {
    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 2
workspace_mode = "none"
"#,
    )
    .unwrap();

    let store = open_store_with_swarm(Some(&cfg_path));
    fs::write(log_dir.join("hold-worker-sig1"), "1").unwrap();
    let (spawn, _bridge, _ctx) =
        build_proc_supervisor(store.clone(), &root, fake_imp, Some(cfg_path.clone()), false);
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let disp = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    put_task(&store, "sig1", "todo", 1, &[], json!({"file_scopes": ["src/sig1.rs"]}));
    let s1 = disp.run_once().await.unwrap();
    assert_eq!(s1.dispatched.len(), 1);
    let pid1 = disp.load_ledger().unwrap().tasks["sig1"].role_slots["worker#1"]
        .pid
        .expect("sig1 pid1");
    let tape1 = wait_for_tape(root.path(), "worker-sig1").await;

    // First clean SIGTERM with a non-empty tape: resume same principal + same tape!
    let _ = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid1 as i32),
        nix::sys::signal::Signal::SIGTERM,
    );
    wait_until_stopped(&spawn, "worker-sig1").await;

    let s2 = disp.run_once().await.unwrap();
    assert!(s2.failed.is_empty(), "clean SIGTERM must not count as failure: {s2:?}");
    assert_eq!(s2.dispatched.len(), 1, "expected resumed worker-sig1: {s2:?}");
    assert_eq!(s2.dispatched[0].worker_id, "worker-sig1");
    let ledger2 = disp.load_ledger().unwrap();
    let slot2 = &ledger2.tasks["sig1"].role_slots["worker#1"];
    assert_eq!(slot2.attempt, 1);
    assert_eq!(slot2.round, 2);
    let pid2 = slot2.pid.expect("sig1 pid2");

    // Wait for round-2 invocation log and confirm `--resume <tape1>` + continuation prompt.
    let deadline = Instant::now() + Duration::from_secs(10);
    let logs = loop {
        let l = read_invocation_logs(&log_dir, "worker-sig1");
        if l.len() >= 2 {
            break l;
        }
        assert!(Instant::now() < deadline, "timed out waiting for round-2 log");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(
        log_field(&logs[1], "RESUME").as_deref(),
        Some(tape1.to_string_lossy().as_ref()),
        "round 2 must pass --resume with prior tape: {}",
        logs[1]
    );
    assert!(
        logs[1].contains("interrupted"),
        "round 2 prompt should describe interrupted continuation, not review changes: {}",
        logs[1]
    );

    // Second consecutive SIGTERM without a supervisor restart must NOT loop-resume forever.
    let _ = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid2 as i32),
        nix::sys::signal::Signal::SIGTERM,
    );
    wait_until_stopped(&spawn, "worker-sig1").await;
    let _ = fs::remove_file(log_dir.join("hold-worker-sig1"));

    let s3 = disp.run_once().await.unwrap();
    assert_eq!(s3.failed.len(), 1, "second consecutive SIGTERM must record failure: {s3:?}");

    // Intentional parent/operator `agent_stop(delete: false)` (SIGTERM with `stopped_by_parent`)
    // must NOT trigger `clean_sigterm` auto-resume.
    fs::write(log_dir.join("hold-worker-sig2"), "1").unwrap();
    put_task(&store, "sig2", "todo", 1, &[], json!({"file_scopes": ["src/sig2.rs"]}));
    let s4 = disp.run_once().await.unwrap();
    assert!(s4.dispatched.iter().any(|d| d.worker_id == "worker-sig2"), "s4={s4:?}");
    let _ = wait_for_tape(root.path(), "worker-sig2").await;
    spawn
        .handle()
        .tool_stop(AgentStopArgs {
            principal: "worker-sig2".into(),
            delete: Some(false),
            reason: Some("operator_stop".into()),
        })
        .await
        .unwrap();
    let _ = fs::remove_file(log_dir.join("hold-worker-sig2"));
    let s5 = disp.run_once().await.unwrap();
    assert!(
        s5.failed.iter().any(|id| id == "sig2"),
        "parent-stopped worker must not auto-resume as clean_sigterm: {s5:?}"
    );
    assert!(
        !s5.dispatched.iter().any(|d| d.worker_id == "worker-sig2"),
        "parent-stopped worker must not resume same principal: {s5:?}"
    );
    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn snapshot_and_set_role_pool_model_preserve_comments_symlinks_and_hot_reload() {
    let root = TempDir::new().unwrap();
    let real_cfg = root.path().join("dotfiles/live_swarm.toml");
    fs::create_dir_all(real_cfg.parent().unwrap()).unwrap();
    fs::write(
        &real_cfg,
        r#"# Top-level operator comment — MUST survive!
[roles.Reviewer] # mixed-case role key
model = "rev-old" # inline reviewer comment
skills = ["review"]

[roles.worker]
model = "wrk-old"

[swarm.task_dispatch]
enabled = true
worker_target_scheme = "mock"
default_worker_model = "wrk-old"

[swarm.pools.lead]
lifecycle = "standing"
max_forks = 3
supports_fork = true

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 4
model = "wrk-old"
workspace_mode = "none"

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 3
model = "rev-old"
stack = ["base"]

[swarm.pools.auditor]
lifecycle = "oneshot"
scope = "thread"
command = ["/usr/bin/env", "auditor"]
"#,
    )
    .unwrap();
    let link_cfg = root.path().join("live_swarm.toml");
    std::os::unix::fs::symlink(&real_cfg, &link_cfg).unwrap();

    let store = open_store_with_swarm(Some(&link_cfg));
    let (spawn, _bridge, remote, _ctx) =
        build_mock_supervisor(store.clone(), &root, Some(link_cfg.clone()));
    let cfg = TaskDispatchConfig::from_config_path(Some(&link_cfg)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // Snapshot is deterministically BTreeMap-ordered and excludes standing `lead`.
    let snap = read_role_pools_snapshot(&store, Some(&link_cfg), &[], Some("lead"), 120, 1_000)
        .unwrap();
    assert!(snap.enabled);
    assert!(snap.config_writable);
    let keys: Vec<&str> = snap.pools.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["auditor", "reviewer", "worker"]);
    assert_eq!(snap.pools["reviewer"].effective_model.as_deref(), Some("rev-old"));
    assert_eq!(snap.pools["reviewer"].max_concurrent, 3);
    assert_eq!(snap.pools["reviewer"].skills, vec!["review"]);
    assert_eq!(snap.pools["reviewer"].stack, vec!["base"]);
    assert!(snap.pools["reviewer"].model_editable);
    assert!(snap.pools["reviewer"].model_readonly_reason.is_none());
    assert!(snap.pools["auditor"].command.as_deref().unwrap().contains("auditor"));
    assert!(snap.pools["auditor"].effective_model.is_none());
    assert!(!snap.pools["auditor"].model_editable);
    assert!(snap.pools["auditor"].model_readonly_reason.as_deref().is_some_and(|r| !r.is_empty()));

    // Protected path rejected & reports `config_writable = false` with explicit reason.
    let protected = vec![real_cfg.clone()];
    let prot_snap =
        read_role_pools_snapshot(&store, Some(&link_cfg), &protected, Some("lead"), 120, 1_000)
            .unwrap();
    assert!(!prot_snap.config_writable);
    assert!(prot_snap.config_writable_reason.as_deref().is_some_and(|r| r.contains("protected")));
    assert!(!prot_snap.pools["reviewer"].model_editable);
    assert!(matches!(
        set_role_pool_model(&link_cfg, &protected, "reviewer", "rev-new"),
        Err(RolePoolConfigError::ReadOnly(_))
    ));

    // Error cases: empty model, unknown role, standing role, external-command-only, missing file.
    assert!(matches!(
        set_role_pool_model(&link_cfg, &[], "reviewer", "   "),
        Err(RolePoolConfigError::Invalid(_))
    ));
    assert!(matches!(
        set_role_pool_model(&link_cfg, &[], "nonexistent", "m"),
        Err(RolePoolConfigError::UnknownRole(_))
    ));
    assert!(matches!(
        set_role_pool_model(&link_cfg, &[], "lead", "m"),
        Err(RolePoolConfigError::Standing(_))
    ));
    assert!(matches!(
        set_role_pool_model(&link_cfg, &[], "auditor", "m"),
        Err(RolePoolConfigError::ExternalCommandOnly(_))
    ));
    assert!(matches!(
        set_role_pool_model(&root.path().join("missing.toml"), &[], "reviewer", "m"),
        Err(RolePoolConfigError::NotFound(_))
    ));

    // Patch `reviewer` through symlink: preserves comments, symlink, and mixed-case `[roles.Reviewer]`.
    let upd_r = set_role_pool_model(&link_cfg, &[], "REVIEWER", "rev-new").unwrap();
    assert_eq!(upd_r.role, "reviewer");
    assert_eq!(upd_r.model, "rev-new");
    assert!(upd_r.updated_role_model && upd_r.updated_pool_model);
    assert!(fs::symlink_metadata(&link_cfg).unwrap().file_type().is_symlink());
    let text = fs::read_to_string(&real_cfg).unwrap();
    assert!(text.contains("# Top-level operator comment — MUST survive!"));
    assert!(text.contains("[roles.Reviewer] # mixed-case role key"));
    assert!(!text.contains("[roles.reviewer]"), "must patch existing mixed-case table in place");
    assert!(text.contains("rev-new"));

    // Patch `worker`: also updates legacy `default_worker_model`.
    let upd_w = set_role_pool_model(&link_cfg, &[], "worker", "wrk-new").unwrap();
    assert!(upd_w.updated_legacy_default);

    // Live hot-reload on the EXISTING `TaskDispatcher` (no restart!).
    put_task(&store, "hr-w", "todo", 1, &["scope:core"], json!({}));
    put_task(&store, "hr-r", "in_review", 1, &["scope:ui"], json!({}));
    let rep = dispatcher.run_once().await.unwrap();
    assert_eq!(rep.dispatched.len(), 1, "report={rep:?}");
    assert_eq!(rep.role_dispatched.len(), 1);
    let spawned = remote.take();
    let models: BTreeMap<String, Option<String>> =
        spawned.into_iter().map(|s| (s.role.unwrap_or_default(), s.model)).collect();
    assert_eq!(models.get("worker").and_then(|m| m.as_deref()), Some("wrk-new"));
    assert_eq!(models.get("reviewer").and_then(|m| m.as_deref()), Some("rev-new"));

    // Snapshot reflects active_count, latest_run + trace_id, and external pause override.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let pause_id = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_PAUSE).unwrap();
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(pause_id),
                tags: vec!["state".into()],
                body: json!({ "paused": true, "reason": "maintenance window", "updated_at_ms": now_ms }),
                expected_version: None,
            },
        )
        .unwrap();
    let snap2 =
        read_role_pools_snapshot(&store, Some(&link_cfg), &[], Some("lead"), 120, now_ms).unwrap();
    assert_eq!(snap2.pools["reviewer"].active_count, 1);
    assert!(snap2.pools["reviewer"].trace_id.is_some());
    assert!(snap2.pools["reviewer"].latest_run.is_some());
    assert!(snap2.paused && snap2.pools["reviewer"].paused);
    assert_eq!(snap2.pause_reason.as_deref(), Some("maintenance window"));

    // JSON fallback + disabled config rejection.
    let json_cfg = root.path().join("swarm.json");
    fs::write(
        &json_cfg,
        serde_json::to_string_pretty(&json!({
            "roles": { "Reviewer": { "model": "j-old" } },
            "swarm": {
                "task_dispatch": { "enabled": true },
                "pools": { "reviewer": { "lifecycle": "scoped", "binding": "task_review", "model": "j-old" } }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let upd_j = set_role_pool_model(&json_cfg, &[], "reviewer", "j-new").unwrap();
    assert!(upd_j.updated_role_model && upd_j.updated_pool_model);
    let j_val: Value = serde_json::from_str(&fs::read_to_string(&json_cfg).unwrap()).unwrap();
    assert_eq!(j_val["roles"]["Reviewer"]["model"], "j-new");
    assert_eq!(j_val["swarm"]["pools"]["reviewer"]["model"], "j-new");

    let dis_cfg = root.path().join("disabled.toml");
    fs::write(&dis_cfg, "[swarm.task_dispatch]\nenabled = false\n").unwrap();
    assert!(matches!(
        set_role_pool_model(&dis_cfg, &[], "worker", "m"),
        Err(RolePoolConfigError::Disabled)
    ));

    // Read-only file & read-only parent directory fail closed with `ReadOnly` (skip if root).
    if !nix::unistd::geteuid().is_root() {
        let ro_file = root.path().join("ro.toml");
        fs::copy(&real_cfg, &ro_file).unwrap();
        fs::set_permissions(&ro_file, fs::Permissions::from_mode(0o444)).unwrap();
        assert!(matches!(
            set_role_pool_model(&ro_file, &[], "reviewer", "x"),
            Err(RolePoolConfigError::ReadOnly(_))
        ));
        fs::set_permissions(&ro_file, fs::Permissions::from_mode(0o644)).unwrap();

        let ro_dir = root.path().join("ro_dir");
        fs::create_dir_all(&ro_dir).unwrap();
        let in_ro_dir = ro_dir.join("cfg.toml");
        fs::copy(&real_cfg, &in_ro_dir).unwrap();
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let res = set_role_pool_model(&in_ro_dir, &[], "reviewer", "x");
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(res, Err(RolePoolConfigError::ReadOnly(_))), "got {res:?}");
    }

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn role_pool_stop_resume_and_delete_gate_dispatch_and_preserve_config() {
    use impromptu_store::human_caller;
    use impromptu_swarm::{
        delete_role_pool, delete_role_pool_in_store, set_role_pool_stopped, RolePoolStopReq,
    };

    let root = TempDir::new().unwrap();
    let real_cfg = root.path().join("dotfiles/live_swarm.toml");
    fs::create_dir_all(real_cfg.parent().unwrap()).unwrap();
    fs::write(
        &real_cfg,
        r#"# Keep operator header comment!
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "mock"
default_worker_role = "worker"
default_worker_model = "wrk-m"

[agents.reviewer.config]
model = "rev-m"

[agents.worker.config]
model = "wrk-m"

[deploy.lead]
type = "lead"
principal = "lead"
lifecycle = "standing"

[deploy.reviewer]
type = "reviewer"
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 3
workspace_mode = "none"

[deploy.worker]
type = "worker"
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 4
workspace_mode = "none"
"#,
    )
    .unwrap();
    let link_cfg = root.path().join("live_swarm.toml");
    std::os::unix::fs::symlink(&real_cfg, &link_cfg).unwrap();

    let store = open_store_with_swarm(Some(&link_cfg));
    let (spawn, _bridge, remote, _ctx) =
        build_mock_supervisor(store.clone(), &root, Some(link_cfg.clone()));
    let cfg = TaskDispatchConfig::from_config_path(Some(&link_cfg)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let owner = human_caller();

    // Stop reviewer pool (idempotent, zero TOML mutation, works while worker still dispatches).
    let before_toml = fs::read_to_string(&real_cfg).unwrap();
    let s1 = set_role_pool_stopped(
        &store,
        &owner,
        RolePoolStopReq {
            config_path: Some(&link_cfg),
            role: "REVIEWER",
            stopped: true,
            reason: Some("hold reviews"),
            now_ms: 1_000,
        },
    )
    .unwrap();
    assert!(s1.stopped && !s1.already_in_state);
    let s2 = set_role_pool_stopped(
        &store,
        &owner,
        RolePoolStopReq {
            config_path: Some(&link_cfg),
            role: "reviewer",
            stopped: true,
            reason: Some("ignored dup"),
            now_ms: 1_100,
        },
    )
    .unwrap();
    assert!(s2.stopped && s2.already_in_state);
    assert_eq!(s2.reason.as_deref(), Some("hold reviews"));
    assert_eq!(fs::read_to_string(&real_cfg).unwrap(), before_toml);

    // Standing and unknown pools fail closed.
    assert!(matches!(
        set_role_pool_stopped(
            &store,
            &owner,
            RolePoolStopReq { config_path: Some(&link_cfg), role: "lead", stopped: true, reason: None, now_ms: 1_200 },
        ),
        Err(RolePoolConfigError::Standing(_))
    ));
    assert!(matches!(
        delete_role_pool(&link_cfg, &[], "lead"),
        Err(RolePoolConfigError::Standing(_))
    ));
    assert!(matches!(
        delete_role_pool(&link_cfg, std::slice::from_ref(&real_cfg), "reviewer"),
        Err(RolePoolConfigError::ReadOnly(_))
    ));

    let snap_stopped =
        read_role_pools_snapshot(&store, Some(&link_cfg), &[], Some("lead"), 120, 1_300).unwrap();
    assert!(snap_stopped.pools["reviewer"].stopped && snap_stopped.pools["reviewer"].paused);
    assert_eq!(snap_stopped.pools["reviewer"].pause_reason.as_deref(), Some("hold reviews"));
    assert!(!snap_stopped.pools["worker"].stopped && !snap_stopped.pools["worker"].paused);

    put_task(&store, "t-w1", "todo", 1, &["scope:core"], json!({}));
    put_task(&store, "t-r1", "in_review", 1, &["scope:ui"], json!({}));
    let rep1 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep1.dispatched.len(), 1, "worker should still dispatch: {rep1:?}");
    assert_eq!(rep1.role_dispatched.len(), 0, "stopped reviewer must not dispatch: {rep1:?}");
    let _ = remote.take();

    // Resume reviewer pool (idempotent) -> dispatches queued review on next sweep.
    let r1 = set_role_pool_stopped(
        &store,
        &owner,
        RolePoolStopReq { config_path: Some(&link_cfg), role: "reviewer", stopped: false, reason: None, now_ms: 2_000 },
    )
    .unwrap();
    assert!(!r1.stopped && !r1.already_in_state);
    let r2 = set_role_pool_stopped(
        &store,
        &owner,
        RolePoolStopReq { config_path: Some(&link_cfg), role: "reviewer", stopped: false, reason: None, now_ms: 2_100 },
    )
    .unwrap();
    assert!(!r2.stopped && r2.already_in_state);
    let rep2 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep2.role_dispatched.len(), 1, "resumed reviewer should dispatch: {rep2:?}");
    let _ = remote.take();

    // Delete sole task_claim `worker` while `reviewer` remains: suppresses ghost synthesized default,
    // preserves symlink, comments, `[agents.worker.config]`, and `[deploy.reviewer]`, and blocks new worker spawns.
    let del_w = delete_role_pool_in_store(&store, &link_cfg, &[], "worker").unwrap();
    assert!(del_w.removed_deploy && !del_w.disabled_dispatch && del_w.suppressed_legacy_default);
    assert!(fs::symlink_metadata(&link_cfg).unwrap().file_type().is_symlink());
    let after_w = fs::read_to_string(&real_cfg).unwrap();
    assert!(after_w.contains("# Keep operator header comment!"));
    assert!(after_w.contains("[agents.worker.config]"));
    assert!(after_w.contains("[deploy.reviewer]"));
    assert!(!after_w.contains("[deploy.worker]"));
    let snap_after_w =
        read_role_pools_snapshot(&store, Some(&link_cfg), &[], Some("lead"), 120, 3_000).unwrap();
    assert_eq!(snap_after_w.pools.keys().cloned().collect::<Vec<_>>(), vec!["reviewer"]);
    assert!(matches!(
        delete_role_pool_in_store(&store, &link_cfg, &[], "worker"),
        Err(RolePoolConfigError::UnknownRole(_))
    ));

    put_task(&store, "t-w2", "todo", 1, &["scope:packages/net"], json!({}));
    put_task(&store, "t-r2", "in_review", 1, &["scope:docs"], json!({}));
    let rep3 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep3.dispatched.len(), 0, "deleted worker must not dispatch: {rep3:?}");
    assert_eq!(rep3.role_dispatched.len(), 1, "sibling reviewer must keep dispatching: {rep3:?}");
    let _ = remote.take();

    // Deleting the last remaining pool disables `[swarm.task_dispatch].enabled` and stops live spawns.
    let del_r = delete_role_pool_in_store(&store, &link_cfg, &[], "reviewer").unwrap();
    assert!(del_r.removed_deploy && del_r.disabled_dispatch);
    let snap_after_r =
        read_role_pools_snapshot(&store, Some(&link_cfg), &[], Some("lead"), 120, 4_000).unwrap();
    assert!(!snap_after_r.enabled && snap_after_r.pools.is_empty());
    put_task(&store, "t-r3", "in_review", 1, &["scope:packages/fs"], json!({}));
    let rep4 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep4.role_dispatched.len(), 0, "deleted reviewer must not dispatch: {rep4:?}");

    // JSON config deletion removes legacy `swarm.pools.reviewer` without touching `worker` or `roles`.
    let json_cfg = root.path().join("swarm.json");
    fs::write(
        &json_cfg,
        serde_json::to_string_pretty(&json!({
            "roles": { "reviewer": { "model": "r" } },
            "swarm": {
                "task_dispatch": { "enabled": true, "worker_target_scheme": "mock" },
                "pools": {
                    "worker": { "lifecycle": "scoped", "binding": "task_claim", "workspace_mode": "none" },
                    "reviewer": { "lifecycle": "scoped", "binding": "task_review", "workspace_mode": "none" }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let del_j = delete_role_pool(&json_cfg, &[], "reviewer").unwrap();
    assert!(del_j.removed_pool && !del_j.disabled_dispatch);
    let jv: Value = serde_json::from_str(&fs::read_to_string(&json_cfg).unwrap()).unwrap();
    assert!(jv["swarm"]["pools"].get("reviewer").is_none());
    assert!(jv["swarm"]["pools"].get("worker").is_some());
    assert_eq!(jv["roles"]["reviewer"]["model"], "r");

    spawn.handle().shutdown_all().await;
}

#[test]
fn backward_compat_rollback_serde_schema_and_inproc_tape_discovery() {
    // 1. Omitting `[swarm.pools]` synthesizes legacy `worker` `TaskClaim` pool.
    let legacy = TaskDispatchConfig {
        enabled: true,
        default_worker_role: "worker".into(),
        default_worker_model: Some("legacy-m".into()),
        max_concurrent_tasks: 5,
        dev_workspace: Some(SpawnWorkspace { backend: Some("jj".into()), ..Default::default() }),
        ..Default::default()
    };
    let resolved = resolve_role_pools(&legacy);
    assert_eq!(resolved.len(), 1);
    let w = &resolved["worker"];
    assert_eq!(w.lifecycle, RoleLifecycle::Scoped);
    assert_eq!(w.binding, PoolBinding::TaskClaim);
    assert_eq!(w.max_concurrent, 5);
    assert_eq!(w.effective_model(&legacy).as_deref(), Some("legacy-m"));
    assert_eq!(w.workspace_mode, WorkspaceMode::Isolated);
    assert_eq!(
        impromptu_swarm::pool_principal_for_scope(w, "task-42", 1, 1, 1, 1),
        "w-task-42-a1"
    );

    // 2. Default `TaskDispatchConfig`, `TaskDispatchRecord`, and `DispatchLedger` omit new empty
    //    fields for `.prev` rollback safety under `deny_unknown_fields`.
    let td_json = serde_json::to_value(TaskDispatchConfig::default()).unwrap();
    assert!(td_json.get("pools").is_none());
    let rec_json = serde_json::to_value(TaskDispatchRecord::default()).unwrap();
    assert!(rec_json.get("role_slots").is_none());
    assert!(rec_json.get("runs").is_none());
    let led_json = serde_json::to_value(DispatchLedger::default()).unwrap();
    assert!(led_json.get("thread_scopes").is_none());
    assert!(led_json.get("latest_runs").is_none());
    assert!(led_json.get("pending_role_wakes").is_none());
    assert!(led_json.get("role_event_cursor").is_none());

    // 3. `RolePoolConfig` schema alignment (`max_forks`, `supports_fork`, `deny_unknown_fields`).
    let standing: RolePoolConfig = serde_json::from_value(json!({
        "lifecycle": "standing",
        "max_forks": 4,
        "supports_fork": true,
    }))
    .unwrap();
    standing.validate("lead").unwrap();
    assert_eq!(standing.max_forks, 4);
    assert!(standing.supports_fork);
    let default_ser = serde_json::to_value(RolePoolConfig::default()).unwrap();
    assert!(default_ser.get("supports_fork").is_none());
    assert!(default_ser.get("max_forks").is_none());
    assert!(serde_json::from_value::<RolePoolConfig>(json!({ "bogus_key": 1 })).is_err());

    let bad_standing = RolePoolConfig {
        lifecycle: RoleLifecycle::Standing,
        binding: PoolBinding::TaskReview,
        ..Default::default()
    };
    assert!(bad_standing.validate("reviewer").is_err());
    let bad_zero = RolePoolConfig { max_concurrent: Some(0), ..Default::default() };
    assert!(bad_zero.validate("worker").is_err());

    // 4. Static system prompt stays byte-identical across two distinct scopes.
    let mut cfg = TaskDispatchConfig::default();
    cfg.pools.insert(
        "reviewer".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            binding: PoolBinding::TaskReview,
            system_prompt: Some("EXACT_STATIC_PREFIX".into()),
            ..Default::default()
        },
    );
    let pools = resolve_role_pools(&cfg);
    let rp = &pools["reviewer"];
    let make_spec = |tid: &str| {
        build_pool_child_spec(PoolSpawnRequest {
            pool: rp,
            scope_kind: PoolScope::Task,
            scope_id: tid,
            principal: &format!("reviewer-{tid}"),
            seat: 1,
            round: 1,
            attempt: 1,
            trace_id: "tr-1",
            session_id: &format!("reviewer-{tid}"),
            resume_target: None,
            model: Some("m"),
            prompt: format!("Review {tid}"),
            cwd: None,
            workspace: None,
            reused_workspace_id: None,
            pending_cl: None,
            file_scopes: &[],
            channel: None,
            extra_tags: &[],
        })
        .unwrap()
    };
    let sp_a = make_spec("task-a");
    let sp_b = make_spec("task-b");
    assert_eq!(sp_a.system_prompt, sp_b.system_prompt);
    assert_eq!(sp_a.system_prompt.as_deref(), Some("EXACT_STATIC_PREFIX"));
    assert_ne!(sp_a.prompt, sp_b.prompt);

    // 5. `inproc` tape discovery finds `<state_dir>/trajectories/<day>/<principal>.jsonl`.
    let tmp = TempDir::new().unwrap();
    let agents_dir = tmp.path().join("agents");
    let traj_dir = tmp.path().join("trajectories/2026-12-20");
    fs::create_dir_all(&agents_dir).unwrap();
    fs::create_dir_all(&traj_dir).unwrap();
    let tape = traj_dir.join("reviewer-t9.jsonl");
    fs::write(&tape, "{}\n").unwrap();
    let found =
        discover_principal_tape(Some(&agents_dir), "reviewer-t9", "inproc", None).unwrap();
    assert_eq!(found.0, "reviewer-t9");
    assert_eq!(found.1, tape);

    // 6. Table-form `[roles.<role>.skills]` (`{ paths = [...] }`) works for both explicit pools
    //    and legacy synthesized pools (carrying `skills`/`stack`/`config`), and rejects bad `paths`.
    let legacy_cfg_path = tmp.path().join("legacy_table_skills.toml");
    fs::write(
        &legacy_cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true

[roles.Worker]
stack = ["base", "rust"]
config = "/tmp/worker-override.toml"

[roles.Worker.skills]
paths = ["/skills/a", "/skills/b"]
enforce_allowed_tools = true
"#,
    )
    .unwrap();
    let loaded_legacy = TaskDispatchConfig::from_config_path(Some(&legacy_cfg_path)).unwrap();
    let lw = &loaded_legacy.resolved_pools()["worker"];
    assert_eq!(lw.skills, vec!["/skills/a", "/skills/b"]);
    assert_eq!(lw.stack, vec!["base", "rust"]);
    assert_eq!(lw.config.as_deref(), Some(Path::new("/tmp/worker-override.toml")));
    assert!(serde_json::to_value(&loaded_legacy).unwrap().get("role_worker_skills").is_none());
    assert!(
        serde_json::to_value(&loaded_legacy).unwrap().get("default_required_approvals").is_none()
    );

    let bad_skills_path = tmp.path().join("bad_table_skills.toml");
    fs::write(
        &bad_skills_path,
        r#"
[swarm.task_dispatch]
enabled = true
[roles.worker.skills]
paths = "not-an-array"
[swarm.pools.worker]
binding = "task_claim"
"#,
    )
    .unwrap();
    assert!(TaskDispatchConfig::from_config_path(Some(&bad_skills_path)).is_err());

    // 7. `RolePoolConfig.tools` deserializes and omits when empty (`post-129222`).
    let empty_pool_json = serde_json::to_value(RolePoolConfig::default()).unwrap();
    assert!(empty_pool_json.get("tools").is_none());
    let with_tools: RolePoolConfig =
        serde_json::from_value(json!({ "tools": ["read_file", "edit_file"] })).unwrap();
    assert_eq!(with_tools.tools, vec!["read_file", "edit_file"]);
}

#[tokio::test]
async fn proc_tape_discovery_ignores_empty_and_nested_child_cli_tapes() {
    // Unit: 0-byte tapes are skipped, `*-<pid>-*` beats newer child-PID tapes, `== principal`
    // beats arbitrary newer tapes when PID is absent, and fallback picks newest non-empty `.jsonl`.
    let tmp = TempDir::new().unwrap();
    let state_dir = tmp.path().join("state");
    let tdir = state_dir.join("worker-u1/impromptu/trajectories/2026-12-20");
    fs::create_dir_all(&tdir).unwrap();

    let empty_only = tdir.join("imp-100-1.jsonl");
    fs::write(&empty_only, "").unwrap();
    assert_eq!(discover_principal_tape(Some(&state_dir), "worker-u1", "proc", Some(100)), None);
    let empty_slot = RoleSlotState {
        lifecycle: RoleLifecycle::Scoped,
        principal: "worker-u1".into(),
        resumable: true,
        tape_path: Some(empty_only.to_string_lossy().into_owned()),
        ..Default::default()
    };
    assert_eq!(resolve_resume_target(&empty_slot, Some(&state_dir), "proc", false), None);

    let real_pid_tape = tdir.join("imp-1428205-1.jsonl");
    fs::write(&real_pid_tape, "{\"turn\":1}\n").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let child_nonempty = tdir.join("imp-1972136-1.jsonl");
    fs::write(&child_nonempty, "{\"subcmd\":true}\n").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let child_empty = tdir.join("imp-1972135-1.jsonl");
    fs::write(&child_empty, "").unwrap();

    // With spawned PID, picks the real PID tape even though child tapes have newer mtimes.
    let picked =
        discover_principal_tape(Some(&state_dir), "worker-u1", "proc", Some(1428205)).unwrap();
    assert_eq!(picked.1, real_pid_tape);
    // Partial PID substring must not match (`142820` != `1428205`).
    let fallback =
        discover_principal_tape(Some(&state_dir), "worker-u1", "proc", Some(142820)).unwrap();
    assert_eq!(fallback.1, child_nonempty, "must skip newer 0-byte tape");

    // End-to-end R1 -> R2 -> R3: `fake-imp` writes `imp-$$-1.jsonl` plus newer non-empty and
    // 0-byte nested-CLI sibling tapes on EVERY round; R2 and R3 must both resume R1's exact tape.
    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 2
model = "rev-m"
"#,
    )
    .unwrap();
    let store = open_store_with_swarm(Some(&cfg_path));
    let (spawn, _bridge, _ctx) =
        build_proc_supervisor(store.clone(), &root, fake_imp, Some(cfg_path.clone()), false);
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    fs::write(log_dir.join("pid-tape-reviewer-tp1"), "1").unwrap();
    fs::write(log_dir.join("nested-cli-reviewer-tp1"), "1").unwrap();
    put_task(&store, "tp1", "in_review", 1, &[], json!({}));

    let s1 = dispatcher.run_once().await.unwrap();
    assert_eq!(s1.role_dispatched[0].principal, "reviewer-tp1");
    wait_until_stopped(&spawn, "reviewer-tp1").await;
    let r1_log = &read_invocation_logs(&log_dir, "reviewer-tp1-r1-")[0];
    let r1_pid = log_field(r1_log, "PID").unwrap();
    let expected_tape = spawn
        .handle()
        .config()
        .state_dir
        .unwrap()
        .join(format!("reviewer-tp1/impromptu/trajectories/2026-12-20/imp-{r1_pid}-1.jsonl"));
    assert!(expected_tape.is_file());

    for round in [2u32, 3u32] {
        task_review(
            &store,
            &Caller::new("reviewer-tp1"),
            TaskReviewReq {
                task_id: "tp1".into(),
                verdict: ReviewVerdict::Changes,
                comment: Some(format!("fix before r{round}")),
                store: None,
                defect_class: None,
            },
        )
        .unwrap();
        let _ = dispatcher.run_once().await.unwrap();
        set_task_status(&store, "lead", "tp1", "in_review");
        let sr = dispatcher.run_once().await.unwrap();
        assert_eq!(sr.role_dispatched.len(), 1, "round {round}: {sr:?}");
        assert_eq!(sr.role_dispatched[0].round, round);
        assert!(sr.role_dispatched[0].resumed);
        wait_until_stopped(&spawn, "reviewer-tp1").await;
        let r_log = &read_invocation_logs(&log_dir, &format!("reviewer-tp1-r{round}-"))[0];
        assert_eq!(
            log_field(r_log, "RESUME").as_deref(),
            Some(expected_tape.to_string_lossy().as_ref()),
            "round {round} must resume exact R1 PID tape, not nested CLI sibling"
        );
    }
    assert_eq!(fs::read_to_string(&expected_tape).unwrap().lines().count(), 3);
    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn superseded_reviewer_verdict_edges_retracted_under_protected_writes() {
    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[plugins.review_gate]
default_required_approvals = 2

[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
max_consecutive_failures = 3

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 4
model = "rev-m"
"#,
    )
    .unwrap();
    let store = open_store_with_swarm(Some(&cfg_path));
    let (spawn, _bridge, _ctx) =
        build_proc_supervisor(store.clone(), &root, fake_imp, Some(cfg_path.clone()), false);
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    assert_eq!(cfg.default_required_approvals, 2);
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // 1. R1 `changes` -> R2 crash (no verdict) -> R3 `-a2` `approve` -> `approved` (no deadlock).
    put_task(&store, "rot1", "in_review", 1, &[], json!({ "required_approvals": 1 }));
    let s1 = dispatcher.run_once().await.unwrap();
    assert_eq!(s1.role_dispatched[0].principal, "reviewer-rot1");
    wait_until_stopped(&spawn, "reviewer-rot1").await;

    task_review(
        &store,
        &Caller::new("reviewer-rot1"),
        TaskReviewReq {
            task_id: "rot1".into(),
            verdict: ReviewVerdict::Changes,
            comment: Some("R1 changes".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    // Prove ProtectedWrites rejects non-human third-party deletion of `requests_changes`.
    let bad_del = store.commit_as(
        &Caller::new("lead"),
        &[],
        &[CommitOp::DeleteEdge {
            actor: "agent:lead".into(),
            src: "agent:reviewer-rot1".into(),
            dst: Handle::parse("node:rot1").unwrap(),
            kind: Some(EDGE_REQUESTS_CHANGES.into()),
        }],
    );
    assert!(bad_del.is_err(), "ProtectedWrites must block lead from deleting reviewer verdict");

    let _ = dispatcher.run_once().await.unwrap();
    // Return to `in_review`, make R2 `reviewer-rot1` crash with exit 1 and no verdict.
    fs::write(log_dir.join("rc-reviewer-rot1"), "1").unwrap();
    set_task_status(&store, "lead", "rot1", "in_review");
    let s2 = dispatcher.run_once().await.unwrap();
    assert_eq!(s2.role_dispatched[0].principal, "reviewer-rot1");
    assert_eq!(s2.role_dispatched[0].round, 2);
    wait_until_stopped(&spawn, "reviewer-rot1").await;
    fs::remove_file(log_dir.join("rc-reviewer-rot1")).unwrap();

    // R3 rotates to fresh `reviewer-rot1-a2` and retracts `reviewer-rot1`'s `requests_changes`.
    let s3 = dispatcher.run_once().await.unwrap();
    assert_eq!(s3.role_dispatched.len(), 1, "s3={s3:?}");
    assert_eq!(s3.role_dispatched[0].principal, "reviewer-rot1-a2");
    assert!(!s3.role_dispatched[0].resumed);
    assert!(
        store
            .edge_list_kind(
                Some("agent:reviewer-rot1"),
                Some("node:rot1"),
                Some(EDGE_REQUESTS_CHANGES),
            )
            .unwrap()
            .is_empty(),
        "superseded reviewer's requests_changes edge must be retracted"
    );
    wait_until_stopped(&spawn, "reviewer-rot1-a2").await;

    task_review(
        &store,
        &Caller::new("reviewer-rot1-a2"),
        TaskReviewReq {
            task_id: "rot1".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("R3 LGTM".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(task_status(&store, "rot1"), "approved", "must not deadlock on old changes edge");

    // 2. `[plugins.review_gate].default_required_approvals = 2` (omitted on task body) spawns 2
    //    seats; retracting seat 1's `approves` edge re-runs seat 1; reopening an `approved` task
    //    rotates its retired reviewer and retracts the old `approves` edge (no double-count).
    let _ = dispatcher.run_once().await.unwrap();
    set_task_status(&store, "lead", "rot1", "in_progress");
    let _ = dispatcher.run_once().await.unwrap();
    set_task_status(&store, "lead", "rot1", "in_review");
    let s_reopen = dispatcher.run_once().await.unwrap();
    assert_eq!(s_reopen.role_dispatched.len(), 1, "s_reopen={s_reopen:?}");
    assert_eq!(s_reopen.role_dispatched[0].principal, "reviewer-rot1-a3");
    assert!(
        store
            .edge_list_kind(Some("agent:reviewer-rot1-a2"), Some("node:rot1"), Some(EDGE_APPROVES))
            .unwrap()
            .is_empty(),
        "reopened rotation must retract prior approves edge"
    );
    wait_until_stopped(&spawn, "reviewer-rot1-a3").await;
    set_task_status(&store, "lead", "rot1", "cancelled");

    put_task(&store, "def2", "in_review", 1, &[], json!({}));
    let sd1 = dispatcher.run_once().await.unwrap();
    let mut seats: Vec<&str> = sd1.role_dispatched.iter().map(|d| d.principal.as_str()).collect();
    seats.sort();
    assert_eq!(seats, vec!["reviewer-def2-1", "reviewer-def2-2"]);
    wait_until_stopped(&spawn, "reviewer-def2-1").await;
    wait_until_stopped(&spawn, "reviewer-def2-2").await;
    task_review(
        &store,
        &Caller::new("reviewer-def2-1"),
        TaskReviewReq {
            task_id: "def2".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("seat 1 ok".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    let _ = dispatcher.run_once().await.unwrap();
    // Retract seat 1's `approves` edge -> seat 1 must re-run (resumed).
    store
        .commit_as(
            &Caller::new("agent:reviewer-def2-1"),
            &[],
            &[CommitOp::DeleteEdge {
                actor: "agent:reviewer-def2-1".into(),
                src: "agent:reviewer-def2-1".into(),
                dst: Handle::parse("node:def2").unwrap(),
                kind: Some(EDGE_APPROVES.into()),
            }],
        )
        .unwrap();
    let sd2 = dispatcher.run_once().await.unwrap();
    assert!(
        sd2.role_dispatched
            .iter()
            .any(|d| d.principal == "reviewer-def2-1" && d.round == 2 && d.resumed),
        "retracted approves edge must re-run seat 1: {sd2:?}"
    );
    wait_until_stopped(&spawn, "reviewer-def2-1").await;

    // 3. `oneshot` 2-seat review pool: seat 1 approves, seat 2 requests changes, task re-enters
    //    `in_review` -> seat 1 rotates `r1 -> r2` and retracts `r1`'s `approves` edge so seat 1
    //    cannot satisfy 2/2 alone.
    let os_root = TempDir::new().unwrap();
    let (os_imp, _) = write_fake_imp(os_root.path());
    let os_cfg_path = os_root.path().join("swarm.toml");
    fs::write(
        &os_cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"

[swarm.pools.reviewer]
lifecycle = "oneshot"
binding = "task_review"
max_concurrent = 4
model = "rev-m"
"#,
    )
    .unwrap();
    let os_store = open_store_with_swarm(Some(&os_cfg_path));
    let (os_spawn, _b2, _c2) =
        build_proc_supervisor(os_store.clone(), &os_root, os_imp, Some(os_cfg_path.clone()), false);
    let os_cfg = TaskDispatchConfig::from_config_path(Some(&os_cfg_path)).unwrap();
    let os_disp = TaskDispatcher::new(os_store.clone(), os_spawn.handle(), os_cfg).unwrap();
    put_task(&os_store, "os1", "in_review", 1, &[], json!({ "required_approvals": 2 }));
    let o1 = os_disp.run_once().await.unwrap();
    assert_eq!(o1.role_dispatched.len(), 2);
    wait_until_stopped(&os_spawn, "reviewer-os1-1-r1").await;
    wait_until_stopped(&os_spawn, "reviewer-os1-2-r1").await;
    task_review(
        &os_store,
        &Caller::new("reviewer-os1-1-r1"),
        TaskReviewReq {
            task_id: "os1".into(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    task_review(
        &os_store,
        &Caller::new("reviewer-os1-2-r1"),
        TaskReviewReq {
            task_id: "os1".into(),
            verdict: ReviewVerdict::Changes,
            comment: Some("fix".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    let _ = os_disp.run_once().await.unwrap();
    set_task_status(&os_store, "lead", "os1", "in_review");
    let o2 = os_disp.run_once().await.unwrap();
    let mut o2_ids: Vec<&str> = o2.role_dispatched.iter().map(|d| d.principal.as_str()).collect();
    o2_ids.sort();
    assert_eq!(o2_ids, vec!["reviewer-os1-1-r2", "reviewer-os1-2-r2"]);
    wait_until_stopped(&os_spawn, "reviewer-os1-1-r2").await;
    wait_until_stopped(&os_spawn, "reviewer-os1-2-r2").await;
    task_review(
        &os_store,
        &Caller::new("reviewer-os1-1-r2"),
        TaskReviewReq {
            task_id: "os1".into(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(
        task_status(&os_store, "os1"),
        "in_review",
        "rotated seat 1 must not satisfy 2/2 with orphaned r1 approves edge"
    );
    task_review(
        &os_store,
        &Caller::new("reviewer-os1-2-r2"),
        TaskReviewReq {
            task_id: "os1".into(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(task_status(&os_store, "os1"), "approved");

    os_spawn.handle().shutdown_all().await;
    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn reconcile_survives_8192_event_truncation_and_seeds_role_cursor() {
    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
max_concurrent_tasks = 4

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
workspace_mode = "none"
max_concurrent = 4
model = "w-m"

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 4
model = "r-m"
"#,
    )
    .unwrap();
    let store = open_store_with_swarm(Some(&cfg_path));
    let (spawn, _bridge, _ctx) =
        build_proc_supervisor(store.clone(), &root, fake_imp, Some(cfg_path.clone()), false);
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // Emit a historical `role:auditor` event BEFORE any `auditor` pool is enabled.
    store
        .emit_event(
            &Caller::new("lead"),
            "wake",
            "role:auditor",
            Some(json!({ "thread_id": "old-thread" })),
        )
        .unwrap();

    // Keep an old task's worker slot open at a low `dispatch_seq` (disjoint `file_scopes` so
    // `fresh` is not held back by the default global lock).
    let hold_old = log_dir.join("hold-worker-old");
    fs::write(&hold_old, "1").unwrap();
    put_task(&store, "old", "todo", 1, &[], json!({ "file_scopes": ["old.rs"] }));
    let s0 = dispatcher.run_once().await.unwrap();
    assert_eq!(s0.dispatched.len(), 1);
    assert_eq!(s0.dispatched[0].worker_id, "worker-old");

    // Push `head_seq` > 8,192 events past `worker-old`'s `dispatch_seq` in fast batches.
    let lead = Caller::new("lead");
    for _ in 0..17 {
        let ops: Vec<CommitOp> = (0..500)
            .map(|_| CommitOp::EmitEvent {
                kind: "noise.tick".into(),
                target: "node:noise".into(),
                actor: "agent:lead".into(),
                payload: json!({}),
            })
            .collect();
        store.commit_as(&lead, &[], &ops).unwrap();
    }
    assert!(store.head_seq().unwrap() > 8_500);

    // (a1) Newer task `fresh`: worker finishes, moves `in_review`, receives `changes` back to
    // `in_progress` all before the next sweep -> must be classified as `HandedOff` and resumed.
    put_task(&store, "fresh", "todo", 1, &[], json!({ "file_scopes": ["fresh.rs"] }));
    // (a2) Newer task `frev`: reviewer finishes, records `changes`, task cycles back to
    // `in_review` between sweeps -> must detect `verdict_seq` + re-entry and resume R2.
    put_task(&store, "frev", "in_review", 1, &[], json!({ "file_scopes": ["frev.rs"] }));
    let s1 = dispatcher.run_once().await.unwrap();
    assert!(s1.dispatched.iter().any(|d| d.worker_id == "worker-fresh"), "s1={s1:?}");
    assert!(s1.role_dispatched.iter().any(|d| d.principal == "reviewer-frev"), "s1={s1:?}");
    wait_until_stopped(&spawn, "worker-fresh").await;
    wait_until_stopped(&spawn, "reviewer-frev").await;

    set_task_status(&store, "worker-fresh", "fresh", "in_review");
    task_review(
        &store,
        &Caller::new("human:alice"),
        TaskReviewReq {
            task_id: "fresh".into(),
            verdict: ReviewVerdict::Changes,
            comment: Some("tweak".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(task_status(&store, "fresh"), "in_progress");

    task_review(
        &store,
        &Caller::new("reviewer-frev"),
        TaskReviewReq {
            task_id: "frev".into(),
            verdict: ReviewVerdict::Changes,
            comment: Some("r1 fix".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    set_task_status(&store, "lead", "frev", "in_review");

    let s2 = dispatcher.run_once().await.unwrap();
    assert!(
        s2.dispatched.iter().any(|d| d.worker_id == "worker-fresh" && d.resumed),
        "fresh worker must resume (not crash-fail) despite >8192 events since old slot: {s2:?}"
    );
    assert!(
        s2.role_dispatched
            .iter()
            .any(|d| d.principal == "reviewer-frev" && d.round == 2 && d.resumed),
        "fresh reviewer must detect between-sweep re-entry despite >8192 events: {s2:?}"
    );
    wait_until_stopped(&spawn, "worker-fresh").await;
    wait_until_stopped(&spawn, "reviewer-frev").await;

    // (b) Enabling a `binding = "role"` pool on the already-initialized ledger must seed
    // `role_event_cursor` to `head_seq` without replaying the historical `old-thread` wake.
    let pre_ledger = dispatcher.load_ledger().unwrap();
    assert!(pre_ledger.active_boot_token.is_some());
    assert_eq!(pre_ledger.role_event_cursor, 0);

    let mut cfg_with_auditor = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    cfg_with_auditor.pools.insert(
        "auditor".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Oneshot,
            scope: PoolScope::Thread,
            binding: PoolBinding::Role,
            max_concurrent: Some(2),
            model: Some("aud-m".into()),
            ..Default::default()
        },
    );
    let head_before = store.head_seq().unwrap();
    let disp2 = TaskDispatcher::new(store.clone(), spawn.handle(), cfg_with_auditor).unwrap();
    let s3 = disp2.run_once().await.unwrap();
    assert!(
        !s3.role_dispatched.iter().any(|d| d.role == "auditor"),
        "must not replay historical role:auditor event: {s3:?}"
    );
    assert!(disp2.load_ledger().unwrap().role_event_cursor >= head_before);

    // Subsequent `role:auditor` wake IS dispatched.
    store
        .emit_event(
            &Caller::new("lead"),
            "wake",
            "role:auditor",
            Some(json!({ "thread_id": "new-thread" })),
        )
        .unwrap();
    let s4 = disp2.run_once().await.unwrap();
    assert!(
        s4.role_dispatched
            .iter()
            .any(|d| d.role == "auditor" && d.principal == "auditor-new-thread-r1"),
        "new role:auditor event must dispatch: {s4:?}"
    );
    wait_until_stopped(&spawn, "auditor-new-thread-r1").await;

    fs::remove_file(&hold_old).unwrap();
    wait_until_stopped(&spawn, "worker-old").await;
    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn post_rebase_in_review_reentry_rewakes_non_retired_approved_seat_and_retracts_stale_approval()
{
    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    // Use a custom pool name (`critic`) to verify zero hardcoded `reviewer` special-casing.
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
max_consecutive_failures = 3
canary_retry_backoff_ms = 60000
auto_promote_approved = false

[swarm.pools.critic]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 4
model = "critic-m"
"#,
    )
    .unwrap();
    let store = open_store_with_swarm(Some(&cfg_path));
    let (spawn, _bridge, _ctx) =
        build_proc_supervisor(store.clone(), &root, fake_imp, Some(cfg_path.clone()), false);
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // 1. Exact R1-approve -> submit-conflict -> in_progress (before reviewer exit reconciled) ->
    //    actor node deleted -> R2 in_review race.
    let hold = log_dir.join("hold-critic-t23");
    fs::write(&hold, "1").unwrap();
    put_task(&store, "t23", "in_review", 1, &["ui"], json!({ "pending_cl": "1001" }));
    let s1 = dispatcher.run_once().await.unwrap();
    assert_eq!(s1.role_dispatched.len(), 1, "s1={s1:?}");
    assert_eq!(s1.role_dispatched[0].principal, "critic-t23");

    task_review(
        &store,
        &Caller::new("critic-t23"),
        TaskReviewReq {
            task_id: "t23".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("R1 LGTM".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(task_status(&store, "t23"), "approved");

    // While `critic-t23` is still running, external promoter hits a rebase conflict and
    // reverts `t23` from `approved` to `in_progress`.
    set_task_status(&store, "lead", "t23", "in_progress");
    assert_eq!(task_status(&store, "t23"), "in_progress");

    // Reviewer exits after `t23` is already `in_progress` (non-terminal -> `retired == false`).
    fs::remove_file(&hold).unwrap();
    wait_until_stopped(&spawn, "critic-t23").await;
    let s_exit = dispatcher.run_once().await.unwrap();
    assert!(s_exit.role_dispatched.is_empty(), "s_exit={s_exit:?}");
    assert!(s_exit.role_failed.is_empty(), "R1 approval must not count as failure: {s_exit:?}");
    let slot_after_exit =
        dispatcher.load_ledger().unwrap().tasks["t23"].role_slots["critic#1"].clone();
    assert_eq!(slot_after_exit.last_outcome, Some(RunOutcome::Approved));
    assert!(!slot_after_exit.retired);
    assert!(slot_after_exit.resumable);

    // Simulate watchdog deleting the offline ephemeral actor node while rework is in flight.
    store
        .commit_as(
            &Caller::new("agent:critic-t23"),
            &[],
            &[CommitOp::DeleteNode {
                actor: "agent:critic-t23".into(),
                id: "agent:critic-t23".into(),
            }],
        )
        .unwrap();

    // Worker rebases and flips `t23` back to `in_review` -> `critic-t23` must re-wake for R2.
    set_task_status(&store, "lead", "t23", "in_review");
    let s_r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(s_r2.role_dispatched.len(), 1, "expected R2 critic dispatch: {s_r2:?}");
    assert_eq!(s_r2.role_dispatched[0].principal, "critic-t23");
    assert_eq!(s_r2.role_dispatched[0].round, 2);
    assert!(s_r2.role_dispatched[0].resumed);
    assert!(
        store
            .edge_list_kind(Some("agent:critic-t23"), Some("node:t23"), Some(EDGE_APPROVES))
            .unwrap()
            .is_empty(),
        "R2 re-entry after post-approval rebase must retract stale R1 pool approves edge"
    );
    wait_until_stopped(&spawn, "critic-t23").await;

    task_review(
        &store,
        &Caller::new("critic-t23"),
        TaskReviewReq {
            task_id: "t23".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("R2 LGTM after rebase".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(task_status(&store, "t23"), "approved");
    set_task_status(&store, "lead", "t23", "cancelled");

    // 2. Between-sweep `in_review -> approved -> in_progress -> in_review` (manual reopen without
    //    `FailureKind::Submit`, leaving the stale R1 `approves` edge live): must still re-wake and
    //    retract the stale R1 `approves` edge on same-principal resume.
    put_task(&store, "t23b", "in_review", 1, &["ui"], json!({ "pending_cl": "1002" }));
    let b1 = dispatcher.run_once().await.unwrap();
    assert_eq!(b1.role_dispatched[0].principal, "critic-t23b");
    wait_until_stopped(&spawn, "critic-t23b").await;
    task_review(
        &store,
        &Caller::new("critic-t23b"),
        TaskReviewReq {
            task_id: "t23b".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("R1 ok".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    set_task_status(&store, "lead", "t23b", "in_progress");
    set_task_status(&store, "lead", "t23b", "in_review");
    let b2 = dispatcher.run_once().await.unwrap();
    assert_eq!(b2.role_dispatched.len(), 1, "expected between-sweep R2 dispatch: {b2:?}");
    assert_eq!(b2.role_dispatched[0].principal, "critic-t23b");
    assert_eq!(b2.role_dispatched[0].round, 2);
    assert!(
        store
            .edge_list_kind(Some("agent:critic-t23b"), Some("node:t23b"), Some(EDGE_APPROVES))
            .unwrap()
            .is_empty(),
        "same-principal R2 resume must retract stale R1 approves edge"
    );
    wait_until_stopped(&spawn, "critic-t23b").await;
    set_task_status(&store, "lead", "t23b", "cancelled");

    // 3. Pre-existing stuck slot (`active=false, retired=false, last_outcome=Approved,
    //    last_status_seen=in_review`, stale `approves` edge still live, actor deleted).
    put_task(&store, "t23c", "in_review", 1, &["ui"], json!({ "pending_cl": "1003" }));
    let c1 = dispatcher.run_once().await.unwrap();
    assert_eq!(c1.role_dispatched[0].principal, "critic-t23c");
    wait_until_stopped(&spawn, "critic-t23c").await;
    task_review(
        &store,
        &Caller::new("critic-t23c"),
        TaskReviewReq {
            task_id: "t23c".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("R1 ok".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    set_task_status(&store, "lead", "t23c", "in_progress");
    let _ = dispatcher.run_once().await.unwrap();
    store
        .commit_as(
            &Caller::new("agent:critic-t23c"),
            &[],
            &[CommitOp::DeleteNode {
                actor: "agent:critic-t23c".into(),
                id: "agent:critic-t23c".into(),
            }],
        )
        .unwrap();
    set_task_status(&store, "lead", "t23c", "in_review");
    let sid = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    let mut led = dispatcher.load_ledger().unwrap();
    let c_slot = led.tasks.get_mut("t23c").unwrap().role_slots.get_mut("critic#1").unwrap();
    c_slot.last_status_seen = Some("in_review".into());
    c_slot.pending_resume = false;
    store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some(sid),
                tags: vec!["state".into()],
                body: serde_json::to_value(&led).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    let c2 = dispatcher.run_once().await.unwrap();
    assert_eq!(c2.role_dispatched.len(), 1, "expected stuck R2 recovery: {c2:?}");
    assert_eq!(c2.role_dispatched[0].principal, "critic-t23c");
    assert!(
        store
            .edge_list_kind(Some("agent:critic-t23c"), Some("node:t23c"), Some(EDGE_APPROVES))
            .unwrap()
            .is_empty(),
        "stale R1 approves edge must be retracted when recovering stuck slot"
    );
    wait_until_stopped(&spawn, "critic-t23c").await;
    set_task_status(&store, "lead", "t23c", "cancelled");

    // 4. Multi-seat scoped task: seat 1 approval stays valid across metadata edits while the task
    //    never leaves `in_review`, and IS re-run (with stale edge retracted) after seat 2 requests
    //    changes and the task cycles `in_progress -> in_review`.
    let hold_ms2 = log_dir.join("hold-critic-ms2-2");
    fs::write(&hold_ms2, "1").unwrap();
    put_task(&store, "ms2", "in_review", 1, &["ui"], json!({ "required_approvals": 2 }));
    let m1 = dispatcher.run_once().await.unwrap();
    assert_eq!(m1.role_dispatched.len(), 2, "m1={m1:?}");
    wait_until_stopped(&spawn, "critic-ms2-1").await;
    task_review(
        &store,
        &Caller::new("critic-ms2-1"),
        TaskReviewReq {
            task_id: "ms2".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("seat 1 R1 ok".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    // Metadata-only update while still `in_review` must NOT re-dispatch seat 1.
    set_task_status(&store, "lead", "ms2", "in_review");
    let m2 = dispatcher.run_once().await.unwrap();
    assert!(m2.role_dispatched.is_empty(), "seat 1 must not re-run while still in_review: {m2:?}");

    fs::remove_file(&hold_ms2).unwrap();
    wait_until_stopped(&spawn, "critic-ms2-2").await;
    task_review(
        &store,
        &Caller::new("critic-ms2-2"),
        TaskReviewReq {
            task_id: "ms2".into(),
            verdict: ReviewVerdict::Changes,
            comment: Some("seat 2 wants fix".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(task_status(&store, "ms2"), "in_progress");
    let _ = dispatcher.run_once().await.unwrap();
    set_task_status(&store, "lead", "ms2", "in_review");
    let m3 = dispatcher.run_once().await.unwrap();
    let mut m3_ids: Vec<&str> = m3.role_dispatched.iter().map(|d| d.principal.as_str()).collect();
    m3_ids.sort();
    assert_eq!(m3_ids, vec!["critic-ms2-1", "critic-ms2-2"], "m3={m3:?}");
    wait_until_stopped(&spawn, "critic-ms2-1").await;
    wait_until_stopped(&spawn, "critic-ms2-2").await;
    // Seat 2 approving alone must NOT satisfy 2/2 using seat 1's stale R1 approval.
    task_review(
        &store,
        &Caller::new("critic-ms2-2"),
        TaskReviewReq {
            task_id: "ms2".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("seat 2 R2 ok".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(task_status(&store, "ms2"), "in_review");
    task_review(
        &store,
        &Caller::new("critic-ms2-1"),
        TaskReviewReq {
            task_id: "ms2".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("seat 1 R2 ok".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(task_status(&store, "ms2"), "approved");

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn orphaned_in_review_rewakes_after_grace_respects_live_and_caps_retries() {
    // Rollback serde safety: default `RoleSlotState` omits the new orphan-tracking fields.
    let default_slot_json = serde_json::to_value(RoleSlotState::default()).unwrap();
    assert!(default_slot_json.get("orphan_rewake_key").is_none());
    assert!(default_slot_json.get("orphan_rewakes").is_none());

    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
max_concurrent_tasks = 8
max_consecutive_failures = 5
escalation_target = "agent:lead"

[swarm.pools.critic]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 8
max_consecutive_failures = 5
model = "critic-m"
"#,
    )
    .unwrap();
    let store = open_store_with_swarm(Some(&cfg_path));
    let (spawn, _bridge, _ctx) = build_proc_supervisor(
        store.clone(),
        &root,
        fake_imp.clone(),
        Some(cfg_path.clone()),
        false,
    );
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let grace = DEFAULT_ORPHAN_REVIEW_GRACE_MS;
    assert_eq!(grace, 180_000);
    assert_eq!(DEFAULT_MAX_ORPHAN_REVIEW_REWAKES, 2);

    let save_ledger = |led: &DispatchLedger| {
        let sid = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
        store
            .node_put(
                &Caller::new("agent:lead"),
                NodePutReq {
                    id: Some(sid),
                    tags: vec!["state".into()],
                    body: serde_json::to_value(led).unwrap(),
                    expected_version: None,
                },
            )
            .unwrap();
    };
    let count_escalations = |task_id: &str| -> usize {
        let mut cursor = 0u64;
        let mut count = 0usize;
        loop {
            let batch = store.events_since(cursor, Some(1024)).unwrap();
            if batch.is_empty() {
                break;
            }
            for ev in &batch {
                cursor = cursor.max(ev.seq);
                if ev.kind == EVENT_ROLE_ESCALATED
                    && ev.payload.get("task_id").and_then(Value::as_str) == Some(task_id)
                {
                    count += 1;
                }
            }
            if batch.len() < 1024 {
                break;
            }
        }
        count
    };

    // Anchor deterministic sweep clock strictly ahead of real wall-clock `node.updated_at`.
    let wall_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let t0 = wall_ms + 60_000;

    // (a) Consumed initial wake cursor + reviewer exited without calling `task_review`.
    put_task(
        &store,
        "orph",
        "in_review",
        1,
        &[],
        json!({ "pending_cl": "2001", "updated_at_ms": t0 }),
    );
    // (b1) Single-seat live running review process -> must NEVER double-wake.
    let hold_live = log_dir.join("hold-critic-live");
    fs::write(&hold_live, "1").unwrap();
    put_task(&store, "live", "in_review", 1, &[], json!({ "updated_at_ms": t0 }));
    // (b2) Two-seat task with seat 1 orphaned and seat 2 still live -> must NOT orphan-rewake seat 1.
    let hold_pair2 = log_dir.join("hold-critic-pair-2");
    fs::write(&hold_pair2, "1").unwrap();
    put_task(
        &store,
        "pair",
        "in_review",
        1,
        &[],
        json!({ "required_approvals": 2, "updated_at_ms": t0 }),
    );
    // (c1) Already-approved task (1/1) -> must NOT re-wake.
    put_task(&store, "done-app", "in_review", 1, &[], json!({ "updated_at_ms": t0 }));
    // (c2) Partially approved task (1/2, pinned human reviewer pending) -> pool seat 1 stays put.
    put_task(
        &store,
        "part-app",
        "in_review",
        1,
        &[],
        json!({ "required_approvals": 2, "reviewers": ["human:alice"], "updated_at_ms": t0 }),
    );
    // (c3) Blocked and circuit-open (tag + body flag) -> never dispatch.
    put_task(&store, "blk", "blocked", 1, &[], json!({ "updated_at_ms": t0 }));
    put_task(&store, "co-tag", "in_review", 1, &[TAG_CIRCUIT_OPEN], json!({ "updated_at_ms": t0 }));
    put_task(
        &store,
        "co-body",
        "in_review",
        1,
        &[],
        json!({ "circuit_open": true, "updated_at_ms": t0 }),
    );

    let init = dispatcher.run_once_at(t0 - 5_000).await.unwrap();
    let mut init_ids: Vec<&str> =
        init.role_dispatched.iter().map(|d| d.principal.as_str()).collect();
    init_ids.sort();
    assert_eq!(
        init_ids,
        vec![
            "critic-done-app",
            "critic-live",
            "critic-orph",
            "critic-pair-1",
            "critic-pair-2",
            "critic-part-app",
        ],
        "init={init:?}"
    );

    for p in ["critic-orph", "critic-pair-1", "critic-done-app", "critic-part-app"] {
        wait_until_stopped(&spawn, p).await;
    }
    for (tid, actor) in [("done-app", "critic-done-app"), ("part-app", "critic-part-app")] {
        task_review(
            &store,
            &Caller::new(actor),
            TaskReviewReq {
                task_id: tid.into(),
                verdict: ReviewVerdict::Approve,
                comment: Some("LGTM".into()),
                store: None,
                defect_class: None,
            },
        )
        .unwrap();
    }
    assert_eq!(task_status(&store, "done-app"), "approved");
    assert_eq!(task_status(&store, "part-app"), "in_review");

    // Simulate `orph` and `pair#1` having consumed their initial wake cursor and exited without
    // calling `task_review` (inactive, `pending_resume = false`, `last_status_seen = in_review`).
    {
        let mut led = dispatcher.load_ledger().unwrap();
        for tid in ["orph", "pair"] {
            let slot = led.tasks.get_mut(tid).unwrap().role_slots.get_mut("critic#1").unwrap();
            slot.active = false;
            slot.pid = None;
            slot.resumable = false;
            slot.pending_resume = false;
            slot.retired = true;
            slot.last_outcome = Some(RunOutcome::Retired);
            slot.last_status_seen = Some("in_review".into());
            slot.completed_at_ms = Some(t0);
        }
        save_ledger(&led);
    }

    // Before grace window elapses: zero re-wakes.
    let s_early = dispatcher.run_once_at(t0 + grace - 1).await.unwrap();
    assert!(s_early.role_dispatched.is_empty(), "must wait full grace window: {s_early:?}");

    // At exact grace boundary: ONLY `orph` re-wakes (not `live`, `pair`, `done-app`, `part-app`,
    // `blk`, `co-tag`, or `co-body`).
    let t1 = t0 + grace;
    let s_rw1 = dispatcher.run_once_at(t1).await.unwrap();
    assert_eq!(s_rw1.role_dispatched.len(), 1, "s_rw1={s_rw1:?}");
    assert_eq!(s_rw1.role_dispatched[0].scope_id, "orph");
    let rw1_principal = s_rw1.role_dispatched[0].principal.clone();
    assert_eq!(
        dispatcher.load_ledger().unwrap().tasks["orph"].role_slots["critic#1"].orphan_rewakes,
        1
    );

    // Re-wake #1 exits without recording a verdict -> cooldown of `grace` applies (no spin-loop).
    wait_until_stopped(&spawn, &rw1_principal).await;
    let t1_exit = t1 + 1_000;
    let s_fail1 = dispatcher.run_once_at(t1_exit).await.unwrap();
    assert_eq!(s_fail1.role_failed, vec!["critic:orph"], "s_fail1={s_fail1:?}");
    assert!(s_fail1.role_dispatched.is_empty(), "cooldown must block immediate retry: {s_fail1:?}");
    let s_cool1 = dispatcher.run_once_at(t1_exit + grace - 1).await.unwrap();
    assert!(s_cool1.role_dispatched.is_empty(), "cooldown still active: {s_cool1:?}");

    // Re-wake #2 fires once cooldown elapses.
    let t2 = t1_exit + grace;
    let s_rw2 = dispatcher.run_once_at(t2).await.unwrap();
    assert_eq!(s_rw2.role_dispatched.len(), 1, "s_rw2={s_rw2:?}");
    assert_eq!(s_rw2.role_dispatched[0].scope_id, "orph");
    let rw2_principal = s_rw2.role_dispatched[0].principal.clone();
    assert_eq!(
        dispatcher.load_ledger().unwrap().tasks["orph"].role_slots["critic#1"].orphan_rewakes,
        2
    );

    // Re-wake #2 also exits without a verdict -> after cooldown, slot parks and escalates ONCE
    // even though `max_consecutive_failures = 5 > DEFAULT_MAX_ORPHAN_REVIEW_REWAKES (2)`.
    wait_until_stopped(&spawn, &rw2_principal).await;
    let t2_exit = t2 + 1_000;
    let s_fail2 = dispatcher.run_once_at(t2_exit).await.unwrap();
    assert_eq!(s_fail2.role_failed, vec!["critic:orph"], "s_fail2={s_fail2:?}");
    assert!(s_fail2.role_dispatched.is_empty(), "s_fail2={s_fail2:?}");

    let t_cap = t2_exit + grace;
    let s_cap = dispatcher.run_once_at(t_cap).await.unwrap();
    assert!(s_cap.role_dispatched.is_empty(), "must not exceed orphan re-wake cap: {s_cap:?}");
    assert_eq!(s_cap.role_escalated, vec!["critic:orph"], "s_cap={s_cap:?}");
    assert!(dispatcher.load_ledger().unwrap().tasks["orph"].role_slots["critic#1"].parked);
    assert_eq!(count_escalations("orph"), 1);

    // Subsequent sweeps well past grace stay completely quiet (no loop, no duplicate escalation,
    // and live processes still never double-wake).
    let s_quiet = dispatcher.run_once_at(t_cap + 5 * grace).await.unwrap();
    assert!(s_quiet.role_dispatched.is_empty(), "s_quiet={s_quiet:?}");
    assert!(s_quiet.role_escalated.is_empty(), "s_quiet={s_quiet:?}");
    assert_eq!(count_escalations("orph"), 1);

    // A new revision (`pending_cl` / `updated_at_ms`) unparks and resets the orphan cap, still
    // honoring the grace window before re-waking.
    let t3 = t_cap + 6 * grace;
    put_task(
        &store,
        "orph",
        "in_review",
        1,
        &[],
        json!({ "pending_cl": "2002", "updated_at_ms": t3 }),
    );
    let s_new_rev_early = dispatcher.run_once_at(t3 + grace - 1).await.unwrap();
    assert!(s_new_rev_early.role_dispatched.is_empty(), "s_new_rev_early={s_new_rev_early:?}");
    let orph_slot = dispatcher.load_ledger().unwrap().tasks["orph"].role_slots["critic#1"].clone();
    assert!(!orph_slot.parked);
    assert_eq!(orph_slot.orphan_rewakes, 0);
    let s_new_rev = dispatcher.run_once_at(t3 + grace).await.unwrap();
    assert_eq!(s_new_rev.role_dispatched.len(), 1, "s_new_rev={s_new_rev:?}");
    assert_eq!(s_new_rev.role_dispatched[0].scope_id, "orph");
    wait_until_stopped(&spawn, &s_new_rev.role_dispatched[0].principal).await;
    set_task_status(&store, "lead", "orph", "cancelled");

    // (d) Stale `approves` quorum whose `in_progress` transition fell strictly inside the gap
    //     between the 8,192-event primary and tail scan windows recovers after grace and retracts
    //     the stale `approves` edge.
    let emit_noise = || {
        let lead = Caller::new("lead");
        for _ in 0..17 {
            let ops: Vec<CommitOp> = (0..500)
                .map(|_| CommitOp::EmitEvent {
                    kind: "noise.tick".into(),
                    target: "node:noise".into(),
                    actor: "agent:lead".into(),
                    payload: json!({}),
                })
                .collect();
            store.commit_as(&lead, &[], &ops).unwrap();
        }
    };
    let t4 = t3 + 2 * grace;
    put_task(
        &store,
        "trunc",
        "in_review",
        1,
        &[],
        json!({ "pending_cl": "3001", "updated_at_ms": t4 }),
    );
    let st0 = dispatcher.run_once_at(t4).await.unwrap();
    assert_eq!(st0.role_dispatched.len(), 1, "st0={st0:?}");
    assert_eq!(st0.role_dispatched[0].principal, "critic-trunc");
    wait_until_stopped(&spawn, "critic-trunc").await;

    emit_noise();
    task_review(
        &store,
        &Caller::new("critic-trunc"),
        TaskReviewReq {
            task_id: "trunc".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("R1 ok".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    set_task_status(&store, "lead", "trunc", "in_progress");
    emit_noise();

    let t5 = t4 + 10_000;
    put_task(
        &store,
        "trunc",
        "in_review",
        1,
        &[],
        json!({ "pending_cl": "3001", "updated_at_ms": t5 }),
    );
    {
        let mut led = dispatcher.load_ledger().unwrap();
        let slot = led.tasks.get_mut("trunc").unwrap().role_slots.get_mut("critic#1").unwrap();
        slot.active = false;
        slot.pid = None;
        slot.resumable = true;
        slot.pending_resume = false;
        slot.retired = false;
        slot.last_outcome = Some(RunOutcome::Approved);
        slot.last_status_seen = Some("in_review".into());
        slot.completed_at_ms = Some(t4 + 1_000);
        save_ledger(&led);
    }
    let st_early = dispatcher.run_once_at(t5 + grace - 1).await.unwrap();
    assert!(
        st_early.role_dispatched.is_empty(),
        "truncated stale approval must wait for grace window: {st_early:?}"
    );
    let st_rw = dispatcher.run_once_at(t5 + grace).await.unwrap();
    assert_eq!(st_rw.role_dispatched.len(), 1, "st_rw={st_rw:?}");
    assert_eq!(st_rw.role_dispatched[0].principal, "critic-trunc");
    assert!(
        store
            .edge_list_kind(Some("agent:critic-trunc"), Some("node:trunc"), Some(EDGE_APPROVES))
            .unwrap()
            .is_empty(),
        "stale approves edge must be retracted on orphan re-wake"
    );
    wait_until_stopped(&spawn, "critic-trunc").await;

    // (e) Ungated store checks: `in_review` with `body.fast_track_approval` present (which
    //     `ReviewGate` normally restricts to `in_review -> approved`) and `in_review` with a fresh
    //     `approves` edge (`created_at >= task_updated_ms`) must both stay untouched past grace.
    let raw_root = TempDir::new().unwrap();
    let raw_store = in_memory_store();
    let (raw_spawn, _raw_bridge, _raw_ctx) =
        build_proc_supervisor(raw_store.clone(), &raw_root, fake_imp, Some(cfg_path.clone()), false);
    let raw_cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let raw_disp = TaskDispatcher::new(raw_store.clone(), raw_spawn.handle(), raw_cfg).unwrap();
    put_task(
        &raw_store,
        "ft",
        "in_review",
        1,
        &[],
        json!({ "fast_track_approval": { "change_id": "2005" } }),
    );
    put_task(&raw_store, "fresh-app", "in_review", 1, &[], json!({}));
    let r_init = raw_disp.run_once_at(wall_ms).await.unwrap();
    assert_eq!(r_init.role_dispatched.len(), 1, "r_init={r_init:?}");
    assert_eq!(r_init.role_dispatched[0].principal, "critic-fresh-app");
    wait_until_stopped(&raw_spawn, "critic-fresh-app").await;
    raw_store
        .commit_as(
            &Caller::new("agent:critic-fresh-app"),
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:critic-fresh-app".into(),
                src: "agent:critic-fresh-app".into(),
                dst: Handle::parse("node:fresh-app").unwrap(),
                kind: Some(EDGE_APPROVES.into()),
            }],
        )
        .unwrap();
    assert_eq!(task_status(&raw_store, "fresh-app"), "in_review");
    let r_rec = raw_disp.run_once_at(wall_ms + 1_000).await.unwrap();
    assert!(r_rec.role_dispatched.is_empty(), "r_rec={r_rec:?}");
    let r_late = raw_disp.run_once_at(wall_ms + 10 * grace).await.unwrap();
    assert!(
        r_late.role_dispatched.is_empty(),
        "fast-track and freshly approved in_review tasks must not re-wake: {r_late:?}"
    );
    assert!(r_late.role_escalated.is_empty(), "r_late={r_late:?}");
    raw_spawn.handle().shutdown_all().await;

    let _ = fs::remove_file(&hold_live);
    let _ = fs::remove_file(&hold_pair2);
    spawn.handle().shutdown_all().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn restart_readopts_offline_tagged_worker_and_resumes_sigterm_reviewer_and_tapeless_worker() {
    use impromptu_swarm::{
        actor_get, actor_patch_meta, is_live_non_zombie_pid, mark_actor_offline,
    };

    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
max_consecutive_failures = 1

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 3
workspace_mode = "none"

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 2
workspace_mode = "none"
"#,
    )
    .unwrap();

    let store = open_store_with_swarm(Some(&cfg_path));
    fs::write(log_dir.join("hold-worker-wlive"), "1").unwrap();
    fs::write(log_dir.join("hold-reviewer-rev1"), "1").unwrap();

    let (spawn1, _b1, _c1) = build_proc_supervisor(
        store.clone(),
        &root,
        fake_imp.clone(),
        Some(cfg_path.clone()),
        false,
    );
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let disp1 = TaskDispatcher::new(store.clone(), spawn1.handle(), cfg.clone()).unwrap();

    put_task(&store, "wlive", "todo", 1, &[], json!({ "file_scopes": ["src/wlive.rs"] }));
    put_task(
        &store,
        "rev1",
        "in_review",
        1,
        &[],
        json!({ "pending_cl": "555", "file_scopes": ["src/rev1.rs"] }),
    );
    let s1 = disp1.run_once().await.unwrap();
    assert_eq!(s1.dispatched.len(), 1, "s1={s1:?}");
    assert_eq!(s1.role_dispatched.len(), 1, "s1={s1:?}");

    let _ = wait_for_tape(root.path(), "worker-wlive").await;
    let rev_tape = wait_for_tape(root.path(), "reviewer-rev1").await;
    let l1 = disp1.load_ledger().unwrap();
    let wlive_pid = l1.tasks["wlive"].role_slots["worker#1"].pid.expect("wlive pid");
    let rev_pid1 = l1.tasks["rev1"].role_slots["reviewer#1"].pid.expect("rev1 pid");

    // 1. Clean SIGTERM on scoped reviewer resumes with its prior tape and 0 failure penalty.
    let _ = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(rev_pid1 as i32),
        nix::sys::signal::Signal::SIGTERM,
    );
    wait_until_stopped(&spawn1, "reviewer-rev1").await;
    let s2 = disp1.run_once().await.unwrap();
    assert!(s2.role_escalated.is_empty() && s2.failed.is_empty(), "s2={s2:?}");
    assert_eq!(s2.role_dispatched.len(), 1, "expected resumed reviewer: {s2:?}");
    assert_eq!(s2.role_dispatched[0].principal, "reviewer-rev1");
    let l2 = disp1.load_ledger().unwrap();
    assert_eq!(l2.tasks["rev1"].role_slots["reviewer#1"].consecutive_failures, 0);
    let rev_pid2 = l2.tasks["rev1"].role_slots["reviewer#1"].pid.expect("rev1 pid2");
    let dl = Instant::now() + Duration::from_secs(10);
    let rev_logs = loop {
        let logs = read_invocation_logs(&log_dir, "reviewer-rev1");
        if logs.len() >= 2 {
            break logs;
        }
        assert!(Instant::now() < dl, "timed out waiting for reviewer round-2 log");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(
        log_field(&rev_logs[1], "RESUME").as_deref(),
        Some(rev_tape.to_string_lossy().as_ref()),
        "resumed reviewer must reuse prior tape: {}",
        rev_logs[1]
    );

    // 2. Graceful restart preserves `worker-wlive` even if `TAG_OFFLINE` was stamped during a
    //    transient heartbeat gap and `meta.trace_id` was overwritten by a turn checkpoint
    //    (`meta.pool_trace_id` remains intact).
    spawn1.handle().shutdown_for_restart().await;
    assert!(is_live_non_zombie_pid(wlive_pid));
    assert!(is_live_non_zombie_pid(rev_pid2));
    mark_actor_offline(&store, "worker-wlive");
    actor_patch_meta(
        &store,
        &Caller::new("worker-wlive"),
        "worker-wlive",
        [("trace_id".into(), Some(json!("turn-trace-overwritten")))],
        None,
    )
    .unwrap();
    assert!(
        actor_get(&store, "worker-wlive")
            .unwrap()
            .unwrap()
            .meta
            .get("pool_trace_id")
            .and_then(Value::as_str)
            .is_some(),
        "pool_trace_id must be persisted alongside trace_id"
    );

    let (spawn2, _b2, _c2) = build_proc_supervisor(
        store.clone(),
        &root,
        fake_imp,
        Some(cfg_path.clone()),
        false,
    );
    let disp2 = TaskDispatcher::new(store.clone(), spawn2.handle(), cfg.clone()).unwrap();
    let s3 = disp2.run_once().await.unwrap();
    assert!(s3.dispatched.is_empty(), "live offline-tagged worker must not double-spawn: {s3:?}");
    assert!(s3.role_dispatched.is_empty(), "live reviewer must not double-spawn: {s3:?}");
    assert!(s3.failed.is_empty() && s3.role_escalated.is_empty(), "s3={s3:?}");

    // 3. Explicit `tool_stop` on the restarted supervisor terminates re-adopted detached children.
    for (p, pid) in [("worker-wlive", wlive_pid), ("reviewer-rev1", rev_pid2)] {
        let res = spawn2
            .handle()
            .tool_stop(AgentStopArgs {
                principal: p.into(),
                delete: Some(false),
                reason: Some("operator_stop".into()),
            })
            .await
            .unwrap();
        assert_eq!(res["status"], json!("stopped"), "p={p} res={res}");
        assert!(!is_live_non_zombie_pid(pid), "tool_stop must kill adopted {p} (pid {pid})");
    }

    // 4. Worker exiting with SIGTERM status (143) before creating any tape is re-queued to `todo`
    //    with `workspace_id`, `pending_cl`, and `steps` intact and 0 failure/circuit penalty.
    let no_tape_bin = root.path().join("exit143.sh");
    fs::write(&no_tape_bin, "#!/bin/sh\nexit 143\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&no_tape_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let store_nt = open_store_with_swarm(Some(&cfg_path));
    let (spawn_nt, _bnt, _cnt) = build_proc_supervisor(
        store_nt.clone(),
        &root,
        no_tape_bin,
        Some(cfg_path),
        false,
    );
    let disp_nt = TaskDispatcher::new(store_nt.clone(), spawn_nt.handle(), cfg).unwrap();
    put_task(
        &store_nt,
        "notape",
        "todo",
        1,
        &[],
        json!({
            "file_scopes": ["src/notape.rs"],
            "workspace_id": "dev-notape-a1",
            "pending_cl": "9001",
            "steps": ["[x] step 1", "[~] step 2"],
        }),
    );
    let nt1 = disp_nt.run_once().await.unwrap();
    assert_eq!(nt1.dispatched.len(), 1, "nt1={nt1:?}");
    let first_worker = nt1.dispatched[0].worker_id.clone();
    wait_until_stopped(&spawn_nt, &first_worker).await;
    // Phase 1 recovers the interrupted tapeless worker back to `todo` with zero failure penalty,
    // and Phase 2 re-plans and immediately re-dispatches it in the same sweep.
    let nt2 = disp_nt.run_once().await.unwrap();
    assert!(nt2.failed.is_empty() && nt2.circuit_opened.is_empty(), "nt2={nt2:?}");
    assert_eq!(nt2.dispatched.len(), 1, "expected immediate penalty-free re-dispatch: {nt2:?}");
    let second_worker = nt2.dispatched[0].worker_id.clone();
    let nt_ledger = disp_nt.load_ledger().unwrap();
    assert_eq!(nt_ledger.tasks["notape"].consecutive_failures, 0);
    assert!(!nt_ledger.tasks["notape"].parked);
    assert!(
        nt_ledger.tasks["notape"]
            .runs
            .iter()
            .any(|r| r.principal == first_worker && r.outcome == impromptu_swarm::RunOutcome::Interrupted),
        "first tapeless exit-143 run must be recorded as Interrupted: {:?}",
        nt_ledger.tasks["notape"].runs
    );
    let nt_node = store_nt.node_get("notape").unwrap().unwrap();
    assert_eq!(nt_node.body["status"], json!("in_progress"));
    assert_eq!(nt_node.body["workspace_id"], json!("dev-notape-a1"));
    assert_eq!(nt_node.body["pending_change"], json!("9001"));
    assert!(nt_node.body.get("pending_cl").is_none());
    assert_eq!(nt_node.body["steps"], json!(["[x] step 1", "[~] step 2"]));

    // Second consecutive exit 143 without a supervisor restart must still be bounded
    // (`max_consecutive_failures = 1` trips the per-task circuit breaker immediately).
    wait_until_stopped(&spawn_nt, &second_worker).await;
    let nt3 = disp_nt.run_once().await.unwrap();
    assert_eq!(
        nt3.circuit_opened,
        vec!["notape"],
        "second consecutive exit 143 must fail and open circuit: {nt3:?}"
    );
    let nt_ledger_after = disp_nt.load_ledger().unwrap();
    assert_eq!(nt_ledger_after.tasks["notape"].consecutive_failures, 1);
    assert!(nt_ledger_after.tasks["notape"].parked);
    spawn_nt.handle().shutdown_all().await;
    spawn2.handle().shutdown_all().await;
}

#[test]
fn build_pool_child_spec_preserves_session_affinity_across_attempt_retries() {
    let mut pools = std::collections::BTreeMap::new();
    pools.insert(
        "worker".to_string(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            scope: PoolScope::Task,
            binding: PoolBinding::TaskClaim,
            model: Some("pool-worker".into()),
            ..Default::default()
        },
    );
    let td = TaskDispatchConfig { pools, ..Default::default() };
    let resolved = resolve_role_pools(&td);
    let pool = &resolved["worker"];
    let r1 = PoolSpawnRequest {
        pool,
        scope_kind: PoolScope::Task,
        scope_id: "task-6526",
        principal: "worker-task-6526-a1",
        seat: 1,
        round: 1,
        attempt: 1,
        trace_id: "tr-1",
        session_id: "worker-task-6526",
        resume_target: None,
        model: None,
        prompt: "step 1".into(),
        cwd: None,
        workspace: None,
        reused_workspace_id: None,
        pending_cl: None,
        file_scopes: &[],
        channel: None,
        extra_tags: &[],
    };
    let r2 = PoolSpawnRequest {
        pool,
        scope_kind: PoolScope::Task,
        scope_id: "task-6526",
        principal: "worker-task-6526-a2",
        seat: 1,
        round: 1,
        attempt: 2,
        trace_id: "tr-1",
        session_id: "worker-task-6526",
        resume_target: None,
        model: None,
        prompt: "step 2".into(),
        cwd: None,
        workspace: None,
        reused_workspace_id: None,
        pending_cl: None,
        file_scopes: &[],
        channel: None,
        extra_tags: &[],
    };
    let c1 = build_pool_child_spec(r1).unwrap();
    let c2 = build_pool_child_spec(r2).unwrap();
    assert_eq!(c1.env.get("IMP_SESSION_ID").map(String::as_str), Some("worker-task-6526"));
    assert_eq!(c2.env.get("IMP_SESSION_ID").map(String::as_str), Some("worker-task-6526"));
    assert_eq!(c1.principal, "worker-task-6526-a1");
    assert_eq!(c2.principal, "worker-task-6526-a2");
}

#[tokio::test]
async fn role_pool_emits_symmetric_completed_and_failed_across_scoped_and_oneshot_exits() {
    use impromptu_swarm::{EVENT_ROLE_COMPLETED, EVENT_ROLE_DISPATCHED, EVENT_ROLE_FAILED};

    let root = TempDir::new().unwrap();
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[plugins.review_gate]
enabled = true
mode = "pool"
default_required_approvals = 1

[swarm.task_dispatch]
enabled = true
worker_target_scheme = "mock"
auto_promote_approved = false

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
workspace_mode = "none"
max_concurrent = 4
max_consecutive_failures = 2
model = "w-model"

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 4
max_consecutive_failures = 2
model = "r-model"

[swarm.pools.prover]
lifecycle = "oneshot"
scope = "task"
binding = "role"
on_status = "in_review"
max_concurrent = 2
max_consecutive_failures = 1
model = "p-model"
"#,
    )
    .unwrap();

    let store = open_store_with_swarm(Some(&cfg_path));
    let (spawn, _bridge, _remote, _ctx) =
        build_mock_supervisor(store.clone(), &root, Some(cfg_path.clone()));
    let mut cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    cfg.dev_workspace = None;
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // 1. Clean scoped reviewer + oneshot prover on `t-ok` -> `role_pool.dispatched` + `role_pool.completed`
    //    for BOTH scoped AND oneshot slots!
    put_task(&store, "t-ok", "in_review", 1, &["scope:ui", "pool:prover"], json!({ "pending_cl": "9001" }));
    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.role_dispatched.len(), 2, "r1={r1:?}");
    let rev_ok = r1.role_dispatched.iter().find(|d| d.role == "reviewer").unwrap().principal.clone();
    let prov_ok = r1.role_dispatched.iter().find(|d| d.role == "prover").unwrap().principal.clone();
    task_review(
        &store,
        &Caller::new(&rev_ok),
        TaskReviewReq {
            task_id: "t-ok".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("LGTM".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    stop_mock(&spawn, &rev_ok).await;
    stop_mock(&spawn, &prov_ok).await;
    dispatcher.run_once().await.unwrap();

    // 2. Verdict-less scoped reviewer crash on `t-fail` -> emits symmetric `role_pool.failed`!
    put_task(&store, "t-fail", "in_review", 1, &["scope:eval", "pool:prover"], json!({ "pending_cl": "9002" }));
    let r2 = dispatcher.run_once().await.unwrap();
    let rev_fail =
        r2.role_dispatched.iter().find(|d| d.role == "reviewer").unwrap().principal.clone();
    let prov_fail =
        r2.role_dispatched.iter().find(|d| d.role == "prover").unwrap().principal.clone();
    stop_mock(&spawn, &rev_fail).await;
    stop_mock(&spawn, &prov_fail).await;
    // Sweep observes dead `rev_fail` without a review verdict (fails + spawns retry `-a2`), and
    // oneshot `prov_fail` completes cleanly; then close retry `-a2` via cancellation so total
    // `dispatched == completed + failed` holds with 0 active slots remaining!
    let r2b = dispatcher.run_once().await.unwrap();
    assert_eq!(r2b.role_dispatched.len(), 1, "expected 1 reviewer retry, got {r2b:?}");
    let rev_retry = r2b.role_dispatched[0].principal.clone();
    set_task_status(&store, "lead", "t-fail", "cancelled");
    stop_mock(&spawn, &rev_retry).await;
    dispatcher.run_once().await.unwrap();

    // 3. `task_claim` worker slot (`todo -> in_progress -> in_review`) -> emits symmetric
    //    `role_pool.dispatched` + `role_pool.completed` (and no duplicate on subsequent sweep).
    put_task(&store, "t-work", "todo", 1, &["scope:core"], json!({ "required_approvals": 0 }));
    let r3 = dispatcher.run_once().await.unwrap();
    assert_eq!(r3.dispatched.len(), 1, "r3={r3:?}");
    let w_done = r3.dispatched[0].worker_id.clone();
    set_task_status(&store, "lead", "t-work", "done");
    stop_mock(&spawn, &w_done).await;
    dispatcher.run_once().await.unwrap();
    // Extra idle sweep must NOT double-emit any terminal event.
    dispatcher.run_once().await.unwrap();

    let evs = store.events_since(0, None).unwrap();
    let dispatched: Vec<_> = evs.iter().filter(|e| e.kind == EVENT_ROLE_DISPATCHED).collect();
    let completed: Vec<_> = evs.iter().filter(|e| e.kind == EVENT_ROLE_COMPLETED).collect();
    let failed: Vec<_> = evs.iter().filter(|e| e.kind == EVENT_ROLE_FAILED).collect();

    // 6 total slots dispatched: (rev_ok, prov_ok, rev_fail, prov_fail, rev_retry, w_stop).
    // 5 completed (completed/cancelled/interrupted) + 1 failed (rev_fail) == 6!
    assert_eq!(dispatched.len(), 6, "dispatched={dispatched:?}");
    assert_eq!(failed.len(), 1, "failed={failed:?}");
    assert_eq!(completed.len(), 5, "completed={completed:?}");
    assert_eq!(dispatched.len(), completed.len() + failed.len());

    fn find_terminal<'a>(
        list: &[&'a impromptu_store::StoreEvent],
        principal: &str,
    ) -> &'a impromptu_store::StoreEvent {
        list.iter()
            .copied()
            .find(|e| e.payload["principal"].as_str() == Some(principal))
            .unwrap_or_else(|| panic!("missing terminal event for {principal} in {list:?}"))
    }

    let ok_ev = find_terminal(&completed, &rev_ok);
    assert_eq!(ok_ev.target, "node:t-ok");
    assert_eq!(ok_ev.payload["role"], "reviewer");
    assert_eq!(ok_ev.payload["lifecycle"], "scoped");
    assert_eq!(ok_ev.payload["scope_kind"], "task");
    assert_eq!(ok_ev.payload["scope_id"], "t-ok");
    assert_eq!(ok_ev.payload["attempt"], 1);
    assert_eq!(ok_ev.payload["outcome"], "approved");
    assert!(ok_ev.payload["trace_id"].as_str().is_some_and(|s| !s.is_empty()));

    let prov_ev = find_terminal(&completed, &prov_ok);
    assert_eq!(prov_ev.target, "node:t-ok");
    assert_eq!(prov_ev.payload["role"], "prover");
    assert_eq!(prov_ev.payload["lifecycle"], "oneshot");
    assert_eq!(prov_ev.payload["outcome"], "completed");

    let cancel_ev = find_terminal(&completed, &rev_retry);
    assert_eq!(cancel_ev.target, "node:t-fail");
    assert_eq!(cancel_ev.payload["outcome"], "retired");

    let work_ev = find_terminal(&completed, &w_done);
    assert_eq!(work_ev.target, "node:t-work");
    assert_eq!(work_ev.payload["role"], "worker");
    assert_eq!(work_ev.payload["outcome"], "handed_off");

    let fail_ev = find_terminal(&failed, &rev_fail);
    assert_eq!(fail_ev.target, "node:t-fail");
    assert_eq!(fail_ev.payload["role"], "reviewer");
    assert_eq!(fail_ev.payload["outcome"], "failed");
    assert!(fail_ev.payload["reason"].as_str().is_some_and(|s| s.contains("verdict")));

    spawn.handle().shutdown_all().await;
}

const ROLE_POOL_SCOPED_PROBE_ENV: &str = "IMP_TEST_ROLE_POOL_SCOPED_PROBE";

#[test]
fn role_pool_scoped_register_spec_probe_entry() {
    let Ok(raw) = std::env::var(ROLE_POOL_SCOPED_PROBE_ENV) else {
        return;
    };
    let cfg: Value = serde_json::from_str(&raw).unwrap();
    let principal = cfg["principal"].as_str().unwrap();
    let role = cfg["role"].as_str();
    let store = in_memory_store();
    store.seed_owner("human:owner").unwrap();
    support::configure_swarm_store(&store);
    if let Some(node) = cfg.get("node").filter(|v| !v.is_null()) {
        let tags: Vec<String> = serde_json::from_value(node["tags"].clone()).unwrap();
        store
            .node_put(
                &impromptu_store::human_caller(),
                NodePutReq {
                    id: Some(format!("agent:{principal}")),
                    tags,
                    body: node["body"].clone(),
                    expected_version: None,
                },
            )
            .unwrap();
    } else if cfg["deleted"].as_bool().unwrap_or(false) {
        actor_upsert_host_spawn(
            &store,
            &Caller::new(principal),
            ActorUpsertReq { id: Some(principal.into()), ..Default::default() },
            &[],
        )
        .unwrap();
        impromptu_swarm::actor_delete(&store, &impromptu_store::human_caller(), principal).unwrap();
    }
    let before = store.node_get(&format!("agent:{principal}")).unwrap().map(|n| n.version);
    let spec = impromptu_swarm::StoreAgentSpec {
        model: Some("pool/m".into()),
        command: Some("imp".into()),
        args: vec!["--principal".into(), principal.into()],
        cwd: None,
    };
    if let Err(err) =
        impromptu_swarm::register_agent_spec(&store, principal, role, &spec, Some("pool/m"))
    {
        let after = store.node_get(&format!("agent:{principal}")).unwrap().map(|n| n.version);
        assert_eq!(after, before, "failed scoped register_agent_spec must not mutate store");
        eprintln!("{err}");
        std::process::exit(42);
    }
}

fn run_role_pool_scoped_register_spec(
    store: &Store,
    principal: &str,
    role: &str,
    deleted: bool,
) -> Result<(), String> {
    let node = store
        .node_get(&format!("agent:{principal}"))
        .unwrap()
        .map(|n| json!({ "tags": n.tags, "body": n.body }));
    let payload = json!({ "principal": principal, "role": role, "node": node, "deleted": deleted });
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "role_pool_scoped_register_spec_probe_entry", "--nocapture"])
        .env(ROLE_POOL_SCOPED_PROBE_ENV, payload.to_string())
        .env(
            impromptu_store::STORE_AUTH_TOKEN_ENV,
            format!("agent:{principal}.{}", "b".repeat(64)),
        )
        .output()
        .unwrap();
    if out.status.success() {
        Ok(())
    } else {
        assert_eq!(out.status.code(), Some(42), "stderr={}", String::from_utf8_lossy(&out.stderr));
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

async fn assert_pool_actor_resists_late_writes(
    store: &Store,
    tape: &Path,
    id: &str,
    role: &str,
    task_id: &str,
    deleted: bool,
) {
    use impromptu_swarm::{
        actor_upsert, promote_turn_activity, promote_turn_thinking, record_actor_turn_checkpoint,
        record_turn_end, record_turn_start, register_agent_tools, set_working_on,
        touch_actor_heartbeat, touch_actor_heartbeat_online_if, TurnCheckpoint,
    };
    let caller = Caller::new(id);
    touch_actor_heartbeat(store, id);
    touch_actor_heartbeat_online_if(store, id, || true);
    assert!(record_turn_start(store, id, &json!({ "node_id": task_id }), Some(1)).unwrap().is_none());
    assert!(promote_turn_thinking(store, id).unwrap().is_none());
    assert!(promote_turn_activity(store, id).unwrap().is_none());
    assert!(record_turn_end(store, id, Some(2)).unwrap().is_none());
    assert!(!record_actor_turn_checkpoint(
        store,
        id,
        &TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("sess-pool".into()),
            tape_path: Some(tape.to_string_lossy().into_owned()),
            trace_id: None,
            prefix_path: None,
        },
    )
    .unwrap());
    assert!(set_working_on(store, &caller, Some(task_id)).is_err());
    assert!(actor_upsert(
        store,
        &caller,
        ActorUpsertReq {
            id: Some(id.into()),
            working_on: Some(task_id.into()),
            meta: Some(json!({ "status": "online" })),
            ..Default::default()
        },
    )
    .is_err());
    let mut ctx = Context::new();
    let router = impromptu_store::StoreRouter::new(store.clone(), caller);
    register_agent_tools(&mut ctx, &router);
    let upsert_fn = ctx.funcs.into_iter().find(|f| f.name == "agent_upsert").unwrap();
    assert!(upsert_fn
        .invoke(
            impromptu_core::Input::new(
                "agent_upsert",
                Event::new("tool.call", json!({ "meta": { "status": "online" } })),
                1,
            ),
            None,
        )
        .await
        .is_err());
    assert!(run_role_pool_scoped_register_spec(store, id, role, deleted).is_err());
}

#[tokio::test]
async fn scoped_role_pool_fences_late_resurrection_and_reactivates_cleanly_on_r2() {
    use impromptu_store::human_caller;
    use impromptu_swarm::{
        actor_delete, is_retired_actor, mark_actor_retired_as, roster_agent_list,
    };

    let root = TempDir::new().unwrap();
    let late_tape = root.path().join("sess-pool.jsonl");
    fs::write(
        &late_tape,
        "{\"id\":\"sess-pool:turn-1\",\"session\":\"sess-pool\",\"ts_ms\":2,\"kind\":\"turn.done\",\"input\":{\"turn\":1,\"steps\":1,\"status\":\"completed\"},\"output\":{\"reply\":\"ok\"},\"duration_ms\":0}\n",
    )
    .unwrap();
    let (fake_imp, _log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(
        &cfg_path,
        format!(
            r#"
[roles.worker]
system_prompt = "STATIC_WORKER_PROMPT"
model = "model-worker-v1"

[roles.reviewer]
system_prompt = "STATIC_REVIEWER_PROMPT"
model = "model-reviewer-v1"

[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
require_review_approval = true

[swarm.pools.lead]
lifecycle = "standing"

[swarm.pools.worker]
lifecycle = "scoped"
scope = "task"
binding = "task_claim"
max_concurrent = 4
system_prompt = "STATIC_WORKER_PROMPT"
workspace_mode = "isolated"

[swarm.pools.worker.workspace]
backend = "tempdir"
source_cwd = "{src}"

[swarm.pools.reviewer]
lifecycle = "scoped"
scope = "task"
binding = "task_review"
max_concurrent = 4
system_prompt = "STATIC_REVIEWER_PROMPT"
workspace_mode = "inherit"
"#,
            src = src_dir.display()
        ),
    )
    .unwrap();

    let store = open_store_with_swarm(Some(&cfg_path));

    let (spawn, _bridge, _ctx) =
        build_proc_supervisor(store.clone(), &root, fake_imp, Some(cfg_path.clone()), true);
    let mut cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    cfg.auto_promote_approved = false;
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // R1 worker + R1 reviewer run and exit (and retire mid-task before R2 reopen).
    put_task(&store, "tfence", "todo", 1, &["core"], json!({}));
    let s1 = dispatcher.run_once().await.unwrap();
    assert_eq!(s1.dispatched[0].worker_id, "worker-tfence");
    wait_until_stopped(&spawn, "worker-tfence").await;
    set_task_status(&store, "worker-tfence", "tfence", "in_review");
    mark_actor_retired_as(&store, Some(&Caller::new("worker-tfence")), "worker-tfence", Some("r1_handoff"))
        .unwrap();
    let w_r1_hb = actor_get(&store, "worker-tfence").unwrap().unwrap().heartbeat_ms;
    assert_pool_actor_resists_late_writes(
        &store,
        &late_tape,
        "worker-tfence",
        "worker",
        "tfence",
        false,
    )
    .await;
    let w_r1_after = actor_get(&store, "worker-tfence").unwrap().unwrap();
    assert!(w_r1_after.offline && is_retired_actor(&w_r1_after));
    assert_eq!(w_r1_after.heartbeat_ms, w_r1_hb);
    assert_eq!(
        classify_actor_lifecycle(&w_r1_after, 120, store.now_ms()),
        ActorLifecycle::EphemeralRetired
    );

    let s2 = dispatcher.run_once().await.unwrap();
    assert_eq!(s2.role_dispatched[0].principal, "reviewer-tfence");
    wait_until_stopped(&spawn, "reviewer-tfence").await;
    task_review(
        &store,
        &Caller::new("reviewer-tfence"),
        TaskReviewReq {
            task_id: "tfence".into(),
            verdict: ReviewVerdict::Changes,
            comment: Some("fix edge case".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    mark_actor_retired_as(&store, Some(&Caller::new("reviewer-tfence")), "reviewer-tfence", Some("r1_changes"))
        .unwrap();
    let r_r1_hb = actor_get(&store, "reviewer-tfence").unwrap().unwrap().heartbeat_ms;
    assert_pool_actor_resists_late_writes(
        &store,
        &late_tape,
        "reviewer-tfence",
        "reviewer",
        "tfence",
        false,
    )
    .await;
    let r_r1_after = actor_get(&store, "reviewer-tfence").unwrap().unwrap();
    assert!(r_r1_after.offline && is_retired_actor(&r_r1_after));
    assert_eq!(r_r1_after.heartbeat_ms, r_r1_hb);

    // R2 reopen: hold both children briefly so we observe clean live reactivation (`!offline`,
    // `!retired`) and successful scoped-child `register_agent_spec` before they finish.
    let w_hold = root.path().join("invocations/hold-worker-tfence");
    let r_hold = root.path().join("invocations/hold-reviewer-tfence");
    fs::write(&w_hold, "1").unwrap();
    fs::write(&r_hold, "1").unwrap();

    let s3 = dispatcher.run_once().await.unwrap();
    assert_eq!(s3.dispatched[0].worker_id, "worker-tfence");
    let w_r2_live = actor_get(&store, "worker-tfence").unwrap().unwrap();
    assert!(!w_r2_live.offline && !is_retired_actor(&w_r2_live));
    assert_eq!(
        classify_actor_lifecycle(&w_r2_live, 120, store.now_ms()),
        ActorLifecycle::EphemeralActive
    );
    run_role_pool_scoped_register_spec(&store, "worker-tfence", "worker", false)
        .expect("live host-reactivated R2 worker must pass scoped register_agent_spec");
    fs::remove_file(&w_hold).unwrap();
    wait_until_stopped(&spawn, "worker-tfence").await;

    set_task_status(&store, "worker-tfence", "tfence", "in_review");
    let s4 = dispatcher.run_once().await.unwrap();
    assert_eq!(s4.role_dispatched[0].principal, "reviewer-tfence");
    let r_r2_live = actor_get(&store, "reviewer-tfence").unwrap().unwrap();
    assert!(!r_r2_live.offline && !is_retired_actor(&r_r2_live));
    assert_eq!(
        classify_actor_lifecycle(&r_r2_live, 120, store.now_ms()),
        ActorLifecycle::EphemeralActive
    );
    run_role_pool_scoped_register_spec(&store, "reviewer-tfence", "reviewer", false)
        .expect("live host-reactivated R2 reviewer must pass scoped register_agent_spec");
    fs::remove_file(&r_hold).unwrap();
    wait_until_stopped(&spawn, "reviewer-tfence").await;

    // R2 approve -> TaskDispatcher retires both actors; all late writes stay fenced (`0` online).
    task_review(
        &store,
        &Caller::new("reviewer-tfence"),
        TaskReviewReq {
            task_id: "tfence".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("lgtm".into()),
            defect_class: None,
            store: None,
        },
    )
    .unwrap();
    dispatcher.run_once().await.unwrap();

    for (id, role) in [("worker-tfence", "worker"), ("reviewer-tfence", "reviewer")] {
        let snap = actor_get(&store, id).unwrap().unwrap();
        assert_eq!(
            classify_actor_lifecycle(&snap, 120, store.now_ms()),
            ActorLifecycle::EphemeralRetired
        );
        assert_pool_actor_resists_late_writes(&store, &late_tape, id, role, "tfence", false).await;
        let post = actor_get(&store, id).unwrap().unwrap();
        assert!(post.offline && is_retired_actor(&post) && post.working_on.is_none());
        assert_eq!(post.heartbeat_ms, snap.heartbeat_ms);
    }
    assert!(roster_agent_list(&store, 120, store.now_ms()).unwrap().is_empty());

    // Delete both scoped actors -> late writes produce `0` resurrected nodes; host respawn works.
    store.seed_owner("human:owner").unwrap();
    for (id, role) in [("worker-tfence", "worker"), ("reviewer-tfence", "reviewer")] {
        assert!(actor_delete(&store, &human_caller(), id).unwrap());
        assert_pool_actor_resists_late_writes(&store, &late_tape, id, role, "tfence", true).await;
        assert!(actor_get(&store, id).unwrap().is_none());
    }
    let respawned = actor_upsert_host_spawn(
        &store,
        &Caller::new("worker-tfence"),
        ActorUpsertReq {
            id: Some("worker-tfence".into()),
            tags: vec!["ephemeral".into()],
            handles: vec!["role:worker".into()],
            meta: Some(json!({ "ephemeral": true })),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    assert!(!respawned.offline && !is_retired_actor(&respawned));
    assert!(impromptu_swarm::record_actor_turn_checkpoint(
        &store,
        "worker-tfence",
        &impromptu_swarm::TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("sess-pool".into()),
            tape_path: Some(late_tape.to_string_lossy().into_owned()),
            trace_id: None,
            prefix_path: None,
        },
    )
    .unwrap());

    spawn.handle().shutdown_all().await;
}

#[test]
fn fake_imp_stages_log_in_same_dir_tmp_and_reader_ignores_tmp() {
    let root = TempDir::new().unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let tape = root.path().join("prior.jsonl");
    let state_dir = root.path().join("state");

    // Simulate a SIGTERM mid-write leaving a truncated sibling `.log.tmp`.
    let partial_tmp = log_dir.join("worker-tmp-r0-0.log.tmp");
    fs::write(&partial_tmp, "PID=0\n").unwrap();
    assert!(read_invocation_logs(&log_dir, "worker-tmp").is_empty());

    // Simulate termination right before the atomic rename: the full payload must already
    // live in a same-directory `.log.tmp` while `read_invocation_logs` still sees nothing.
    let shim_dir = root.path().join("shim");
    fs::create_dir_all(&shim_dir).unwrap();
    write_executable(&shim_dir.join("mv"), "#!/bin/sh\nexit 1\n");
    let base_path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![shim_dir];
    paths.extend(std::env::split_paths(&base_path));
    let shim_path = std::env::join_paths(paths).unwrap();

    let aborted = std::process::Command::new(&fake_imp)
        .args(["--principal", "worker-tmp", "--resume"])
        .arg(&tape)
        .env("IMP_ROUND", "1")
        .env("XDG_STATE_HOME", &state_dir)
        .env("PATH", shim_path)
        .status()
        .unwrap();
    assert!(!aborted.success(), "fake-imp must abort when rename fails");
    assert!(read_invocation_logs(&log_dir, "worker-tmp").is_empty());

    let list_tmps = || -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = fs::read_dir(&log_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("tmp"))
            .collect();
        out.sort();
        out
    };
    let tmps_before = list_tmps();
    assert_eq!(tmps_before.len(), 2, "expected seeded + staged same-dir .tmp: {tmps_before:?}");
    let staged = tmps_before.iter().find(|p| **p != partial_tmp).unwrap();
    let staged_body = fs::read_to_string(staged).unwrap();
    assert_eq!(log_field(&staged_body, "RESUME").as_deref(), Some(tape.to_string_lossy().as_ref()));

    // Normal execution publishes the complete `.log` and leaves no new `.tmp` behind.
    let ok = std::process::Command::new(&fake_imp)
        .args(["--principal", "worker-tmp", "--resume"])
        .arg(&tape)
        .env("IMP_ROUND", "2")
        .env("XDG_STATE_HOME", &state_dir)
        .status()
        .unwrap();
    assert!(ok.success());
    let logs = read_invocation_logs(&log_dir, "worker-tmp");
    assert_eq!(logs.len(), 1);
    assert!(log_field(&logs[0], "PID").is_some());
    assert!(log_field(&logs[0], "CWD").is_some());
    assert_eq!(log_field(&logs[0], "RESUME").as_deref(), Some(tape.to_string_lossy().as_ref()));
    assert_eq!(list_tmps(), tmps_before);
}

#[test]
fn model_by_tag_priority_tiers_beat_alphabetical_order() {
    use impromptu_swarm::{ModelTagTier, TAG_MODEL_ROUTE_REWORK};

    assert!(ModelTagTier::Rework < ModelTagTier::Critical);
    assert!(ModelTagTier::Critical < ModelTagTier::Large);
    assert!(ModelTagTier::Large < ModelTagTier::Custom);
    assert!(ModelTagTier::Custom < ModelTagTier::Medium);
    assert!(ModelTagTier::Medium < ModelTagTier::Small);
    assert!(ModelTagTier::Small < ModelTagTier::ExtraSmall);
    assert!(ModelTagTier::ExtraSmall < ModelTagTier::Routine);

    let store = open_store_with_swarm(None);
    let tiered: BTreeMap<String, String> = [
        (TAG_MODEL_ROUTE_REWORK, "model-rework"),
        ("abi", "model-flagship"),
        ("core", "model-flagship"),
        ("security", "model-flagship"),
        ("spec", "model-flagship"),
        ("size:l", "model-large"),
        ("cuda", "model-gpu"),
        ("alpha", "model-alpha"),
        ("rust", "model-rust"),
        ("size:m", "model-med"),
        ("size:s", "model-fast"),
        ("size:xs", "model-xs"),
        ("ui", "model-routine"),
        ("docs", "model-routine"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    let mut cfg = TaskDispatchConfig {
        enabled: true,
        default_worker_model: Some("model-default".into()),
        model_by_tag: tiered.clone(),
        ..Default::default()
    };
    cfg.pools.insert(
        "reviewer".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            scope: PoolScope::Task,
            binding: PoolBinding::TaskReview,
            model: Some("model-rev-default".into()),
            model_by_tag: tiered.clone(),
            ..Default::default()
        },
    );
    let pools = resolve_role_pools(&cfg);
    let worker = &pools["worker"];
    let reviewer = &pools["reviewer"];

    let cases: &[(&str, &[&str], &str)] = &[
        ("t-docs-l-core", &["docs", "size:l", "core"], "model-flagship"),
        ("t-docs-l", &["docs", "size:l"], "model-large"),
        ("t-docs-sec-l-spec", &["docs", "security", "size:l", "spec"], "model-flagship"),
        ("t-s-spec", &["size:s", "spec"], "model-flagship"),
        ("t-sec-s-ui", &["security", "size:s", "ui"], "model-flagship"),
        ("t-abi-docs", &["abi", "docs"], "model-flagship"),
        ("t-m-docs", &["docs", "size:m"], "model-med"),
        ("t-s-xs", &["size:xs", "size:s"], "model-fast"),
        ("t-xs-ui", &["ui", "size:xs"], "model-xs"),
        ("t-cuda-s", &["cuda", "size:s"], "model-gpu"),
        ("t-custom-tie", &["RUST", "alpha"], "model-alpha"),
        ("t-ui", &["ui"], "model-routine"),
        ("t-docs", &["docs"], "model-routine"),
        ("t-untagged", &["misc"], "model-default"),
        ("t-rework-tag", &["rework", "size:s", "core"], "model-rework"),
    ];
    for (id, tags, expected) in cases {
        put_task(&store, id, "todo", 1, tags, json!({}));
        let node = store.node_get(id).unwrap().unwrap();
        assert_eq!(
            worker.resolve_model_for_node(&node, &cfg).as_deref(),
            Some(*expected),
            "case {id} tags={tags:?}"
        );
    }

    // Rework escalation on `TaskClaim` vs `TaskReview` (which does not escalate on `is_rework`).
    put_task(&store, "t-small", "in_progress", 1, &["size:s", "docs"], json!({}));
    let small = store.node_get("t-small").unwrap().unwrap();
    assert_eq!(worker.resolve_model_for_node_with_rework(&small, &cfg, false).as_deref(), Some("model-fast"));
    assert_eq!(worker.resolve_model_for_node_with_rework(&small, &cfg, true).as_deref(), Some("model-rework"));
    assert_eq!(reviewer.resolve_model_for_node_with_rework(&small, &cfg, true).as_deref(), Some("model-fast"));

    // Explicit per-task pins stay above rework escalation.
    put_task(&store, "t-pin-wl", "in_progress", 1, &["size:s", "wl:model:model-pin"], json!({}));
    put_task(&store, "t-pin-body", "in_progress", 1, &["size:s"], json!({"model": "model-body"}));
    put_task(
        &store,
        "t-pin-role",
        "in_progress",
        1,
        &["size:s", "wl:model:model-pin"],
        json!({"role_models": {"worker": "model-rm"}}),
    );
    assert_eq!(
        worker.resolve_model_for_node_with_rework(&store.node_get("t-pin-wl").unwrap().unwrap(), &cfg, true).as_deref(),
        Some("model-pin")
    );
    assert_eq!(
        worker.resolve_model_for_node_with_rework(&store.node_get("t-pin-body").unwrap().unwrap(), &cfg, true).as_deref(),
        Some("model-body")
    );
    assert_eq!(
        worker.resolve_model_for_node_with_rework(&store.node_get("t-pin-role").unwrap().unwrap(), &cfg, true).as_deref(),
        Some("model-rm")
    );

    // When `rework` is omitted, rework falls back to `size:l` without downgrading `Critical` tags.
    let mut no_rework_map = tiered;
    no_rework_map.remove(TAG_MODEL_ROUTE_REWORK);
    let no_rework_cfg = TaskDispatchConfig {
        enabled: true,
        default_worker_model: Some("model-default".into()),
        model_by_tag: no_rework_map,
        ..Default::default()
    };
    let no_rework_worker = &resolve_role_pools(&no_rework_cfg)["worker"];
    assert_eq!(
        no_rework_worker.resolve_model_for_node_with_rework(&small, &no_rework_cfg, true).as_deref(),
        Some("model-large")
    );
    let spec_node = store.node_get("t-s-spec").unwrap().unwrap();
    assert_eq!(
        no_rework_worker.resolve_model_for_node_with_rework(&spec_node, &no_rework_cfg, true).as_deref(),
        Some("model-flagship")
    );
}

#[tokio::test]
async fn task_claim_rework_after_changes_verdict_escalates_model_end_to_end() {
    use impromptu_swarm::task_dispatch::plan_dispatch_cycle;
    use impromptu_swarm::{LockIndex, RoleRunReceipt, TAG_MODEL_ROUTE_REWORK};
    use std::collections::HashSet;

    let root = TempDir::new().unwrap();
    let store = open_store_with_swarm(None);
    let (spawn, _bridge, remote, _ctx) = build_mock_supervisor(store.clone(), &root, None);

    let model_by_tag: BTreeMap<String, String> = [
        (TAG_MODEL_ROUTE_REWORK, "model-flagship"),
        ("size:l", "model-flagship"),
        ("size:s", "model-fast"),
        ("docs", "model-fast"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    let mut cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "mock".into(),
        default_worker_model: Some("model-default".into()),
        dev_workspace: None,
        ..Default::default()
    };
    cfg.pools.insert(
        "worker".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            scope: PoolScope::Task,
            binding: PoolBinding::TaskClaim,
            target_scheme: Some("mock".into()),
            model: Some("model-default".into()),
            model_by_tag,
            ..Default::default()
        },
    );

    put_task(&store, "t-r2", "todo", 1, &["size:s", "docs"], json!({"file_scopes": ["a.rs"]}));
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone()).unwrap();

    // R1 dispatches the routine `size:s` task on `model-fast`.
    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.dispatched.len(), 1, "{r1:?}");
    let r1_spawned = remote.take();
    assert_eq!(r1_spawned.len(), 1);
    assert_eq!(r1_spawned[0].model.as_deref(), Some("model-fast"));
    let w_id = r1.dispatched[0].worker_id.clone();

    // Worker hands off to `in_review` and exits cleanly.
    set_task_status(&store, &w_id, "t-r2", "in_review");
    stop_mock(&spawn, &w_id).await;
    let mid = dispatcher.run_once().await.unwrap();
    assert!(mid.dispatched.is_empty(), "{mid:?}");

    // Standing/human reviewer records `verdict=changes` (adds `requests_changes` edge and flips
    // back to `in_progress`, with no ephemeral reviewer slot in the ledger).
    task_review(
        &store,
        &Caller::new("agent:reviewer-1"),
        TaskReviewReq {
            task_id: "t-r2".into(),
            verdict: ReviewVerdict::Changes,
            comment: Some("Handle boundary case".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(task_status(&store, "t-r2"), "in_progress");

    // R2 rework dispatch automatically escalates to `model-flagship`.
    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(r2.dispatched.len(), 1, "{r2:?}");
    let r2_spawned = remote.take();
    assert_eq!(r2_spawned.len(), 1);
    assert_eq!(r2_spawned[0].model.as_deref(), Some("model-flagship"));

    // Ledger-only `RunOutcome::ChangesRequested` (even without a live edge) also escalates,
    // while a fresh `size:s` task remains on `model-fast`.
    put_task(&store, "t-ledger", "todo", 1, &["size:s"], json!({"file_scopes": ["b.rs"]}));
    put_task(&store, "t-fresh", "todo", 1, &["size:s"], json!({"file_scopes": ["c.rs"]}));
    let nodes = vec![
        store.node_get("t-ledger").unwrap().unwrap(),
        store.node_get("t-fresh").unwrap().unwrap(),
    ];
    let mut ledger = DispatchLedger::default();
    let mut rec = TaskDispatchRecord::default();
    rec.runs.push(RoleRunReceipt {
        role: "reviewer".into(),
        scope_kind: PoolScope::Task,
        scope_id: "t-ledger".into(),
        scope_title: None,
        thread_id: None,
        seat: 1,
        principal: "reviewer-t-ledger".into(),
        round: 1,
        attempt: 1,
        resumed: false,
        resumed_from: None,
        session_id: None,
        tape_path: None,
        trace_id: "tr-1".into(),
        model: None,
        started_at_ms: 100,
        finished_at_ms: Some(200),
        outcome: RunOutcome::ChangesRequested,
        summary: None,
    });
    ledger.tasks.insert("t-ledger".into(), rec);
    let plan = plan_dispatch_cycle(
        1_000,
        &cfg,
        &nodes,
        &LockIndex::default(),
        &[],
        &HashSet::new(),
        &ledger,
    );
    let by_id: BTreeMap<_, _> =
        plan.dispatches.into_iter().map(|d| (d.task_id, d.model)).collect();
    assert_eq!(by_id.get("t-ledger").and_then(Option::as_deref), Some("model-flagship"));
    assert_eq!(by_id.get("t-fresh").and_then(Option::as_deref), Some("model-fast"));
}

#[cfg(unix)]
#[tokio::test]
async fn scoped_worker_resume_first_and_corrupt_or_missing_workspace_fallback() {
    use std::os::unix::fs::PermissionsExt;

    let root = TempDir::new().unwrap();
    let src_dir = root.path().join("src_repo");
    fs::create_dir_all(&src_dir).unwrap();
    let (fake_imp, log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        format!(
            r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
max_consecutive_failures = 3
auto_promote_approved = false
escalation_target = "role:lead"

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 4
max_consecutive_failures = 3
workspace_mode = "isolated"

[swarm.pools.worker.workspace]
backend = "tempdir"
source_cwd = "{src}"
fork = false
"#,
            src = src_dir.display(),
        ),
    )
    .unwrap();

    let store = open_store_with_swarm(Some(&cfg_path));
    let (spawn, _bridge, _ctx) =
        build_proc_supervisor(store.clone(), &root, fake_imp, Some(cfg_path.clone()), true);
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    let set_turn_err = |principal: &str, msg: &str| {
        let aid = format!("agent:{principal}");
        let cur = store.node_get(&aid).unwrap().expect("actor exists");
        let mut body = cur.body;
        if !body.get("meta").is_some_and(serde_json::Value::is_object) {
            body["meta"] = json!({});
        }
        body["meta"]["last_turn_error"] = json!({ "error": msg, "status": "error" });
        store
            .node_put(
                &Caller::new(principal),
                NodePutReq {
                    id: Some(aid),
                    tags: cur.tags,
                    body,
                    expected_version: Some(cur.version),
                },
            )
            .unwrap();
    };
    let patch_task = |id: &str, status: &str, extra: serde_json::Value| {
        let cur = store.node_get(id).unwrap().expect("task exists");
        let mut tags: Vec<String> =
            cur.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
        tags.push(format!("status:{status}"));
        let mut body = cur.body;
        body["status"] = json!(status);
        body["required_approvals"] = json!(0);
        if let (Some(dst), Some(src)) = (body.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        store
            .node_put(
                &Caller::new("human:owner"),
                NodePutReq {
                    id: Some(id.into()),
                    tags,
                    body,
                    expected_version: Some(cur.version),
                },
            )
            .unwrap();
    };

    // (a) Step-cap exit resumes same principal + tape + workspace (clearing stale last_turn_error);
    // (b) a subsequent bare unclean crash (rc=1, no turn error) on the resumed run falls back to
    //     fresh `-a3` without looping.
    put_task(&store, "step1", "todo", 1, &[], json!({ "file_scopes": ["src/step1.rs"] }));
    let s1 = dispatcher.run_once().await.unwrap();
    assert_eq!(s1.dispatched[0].worker_id, "worker-step1");
    assert!(!s1.dispatched[0].resumed);
    wait_until_stopped(&spawn, "worker-step1").await;
    let step1_tape = wait_for_tape(root.path(), "worker-step1").await;
    let step1_ws = dispatcher.load_ledger().unwrap().tasks["step1"]
        .last_workspace_path
        .clone()
        .expect("isolated ws");
    set_turn_err(
        "worker-step1",
        "[turn step cap reached: step 101 exceeds max_steps_per_turn 100]",
    );
    fs::write(log_dir.join("rc-worker-step1"), "1").unwrap();

    let s2 = dispatcher.run_once().await.unwrap();
    assert_eq!(s2.failed, vec!["step1"]);
    assert_eq!(s2.dispatched[0].worker_id, "worker-step1");
    assert!(s2.dispatched[0].resumed, "step-cap retry must resume: {s2:?}");
    wait_until_stopped(&spawn, "worker-step1").await;
    let r2_logs = read_invocation_logs(&log_dir, "worker-step1-r2-");
    assert_eq!(r2_logs.len(), 1);
    assert_eq!(
        log_field(&r2_logs[0], "RESUME").as_deref(),
        Some(step1_tape.to_string_lossy().as_ref())
    );
    assert!(r2_logs[0].contains("exited before review handoff"), "{}", r2_logs[0]);
    assert_eq!(
        dispatcher.load_ledger().unwrap().tasks["step1"].last_workspace_path.as_deref(),
        Some(step1_ws.as_str())
    );

    // Round 2 was resumed and crashed with rc=1 (stale step-cap error was cleared pre-spawn) ->
    // round 3 must fall back to fresh `worker-step1-a3` with NO `--resume`.
    let s3 = dispatcher.run_once().await.unwrap();
    assert_eq!(s3.failed, vec!["step1"]);
    assert_eq!(s3.dispatched[0].worker_id, "worker-step1-a3");
    assert!(!s3.dispatched[0].resumed, "resumed-run crash must fall back fresh: {s3:?}");
    wait_until_stopped(&spawn, "worker-step1-a3").await;
    let r3_logs = read_invocation_logs(&log_dir, "worker-step1-a3-");
    assert_eq!(log_field(&r3_logs[0], "RESUME").as_deref(), Some(""));
    set_task_status(&store, "lead", "step1", "cancelled");

    // (c) HandedOff with trailing step-cap -> approved (retired while approved) -> peeled back to
    //     in_progress with needs_redispatch=true re-arms and resumes same principal + tape.
    put_task(&store, "peel1", "todo", 1, &[], json!({ "file_scopes": ["src/peel1.rs"] }));
    let p1 = dispatcher.run_once().await.unwrap();
    assert_eq!(p1.dispatched[0].worker_id, "worker-peel1");
    wait_until_stopped(&spawn, "worker-peel1").await;
    let peel1_tape = wait_for_tape(root.path(), "worker-peel1").await;
    set_turn_err(
        "worker-peel1",
        "[turn step cap reached: step 101 exceeds max_steps_per_turn 100]",
    );
    patch_task("peel1", "in_review", json!({}));
    let _ = dispatcher.run_once().await.unwrap();
    assert!(dispatcher.load_ledger().unwrap().tasks["peel1"].role_slots["worker#1"].resumable);
    patch_task("peel1", "approved", json!({}));
    let _ = dispatcher.run_once().await.unwrap();
    let app_slot = dispatcher.load_ledger().unwrap().tasks["peel1"].role_slots["worker#1"].clone();
    assert!(app_slot.retired && !app_slot.resumable);
    patch_task(
        "peel1",
        "in_progress",
        json!({ "needs_redispatch": true, "last_submit_error": "merge conflict" }),
    );
    let p2 = dispatcher.run_once().await.unwrap();
    assert_eq!(p2.dispatched.len(), 1, "{p2:?}");
    assert_eq!(p2.dispatched[0].worker_id, "worker-peel1");
    assert!(p2.dispatched[0].resumed, "approved peel must resume: {p2:?}");
    wait_until_stopped(&spawn, "worker-peel1").await;
    let p2_logs = read_invocation_logs(&log_dir, "worker-peel1-r2-");
    assert_eq!(
        log_field(&p2_logs[0], "RESUME").as_deref(),
        Some(peel1_tape.to_string_lossy().as_ref())
    );
    set_task_status(&store, "lead", "peel1", "cancelled");

    // (d) blocked -> unblocked to todo re-arms and resumes same principal + tape.
    put_task(&store, "blk1", "todo", 1, &[], json!({ "file_scopes": ["src/blk1.rs"] }));
    let b1 = dispatcher.run_once().await.unwrap();
    assert_eq!(b1.dispatched[0].worker_id, "worker-blk1");
    wait_until_stopped(&spawn, "worker-blk1").await;
    let blk1_tape = wait_for_tape(root.path(), "worker-blk1").await;
    patch_task("blk1", "blocked", json!({}));
    let _ = dispatcher.run_once().await.unwrap();
    assert!(dispatcher.load_ledger().unwrap().tasks["blk1"].role_slots["worker#1"].retired);
    patch_task("blk1", "todo", json!({}));
    let b2 = dispatcher.run_once().await.unwrap();
    assert_eq!(b2.dispatched[0].worker_id, "worker-blk1");
    assert!(b2.dispatched[0].resumed, "unblocked task must resume: {b2:?}");
    wait_until_stopped(&spawn, "worker-blk1").await;
    let b2_logs = read_invocation_logs(&log_dir, "worker-blk1-r2-");
    assert_eq!(
        log_field(&b2_logs[0], "RESUME").as_deref(),
        Some(blk1_tape.to_string_lossy().as_ref())
    );
    set_task_status(&store, "lead", "blk1", "cancelled");

    // (e) Corrupt tape and unreadable tape fall back cleanly to fresh `-a2` without looping.
    put_task(&store, "bad1", "todo", 1, &[], json!({ "file_scopes": ["src/bad1.rs"] }));
    let _ = dispatcher.run_once().await.unwrap();
    wait_until_stopped(&spawn, "worker-bad1").await;
    let bad1_tape = wait_for_tape(root.path(), "worker-bad1").await;
    fs::write(&bad1_tape, "{corrupt jsonl\n").unwrap();
    let bad2 = dispatcher.run_once().await.unwrap();
    assert_eq!(bad2.dispatched[0].worker_id, "worker-bad1-a2");
    assert!(!bad2.dispatched[0].resumed, "corrupt tape must fall back fresh: {bad2:?}");
    wait_until_stopped(&spawn, "worker-bad1-a2").await;
    assert_eq!(
        log_field(&read_invocation_logs(&log_dir, "worker-bad1-a2-")[0], "RESUME").as_deref(),
        Some("")
    );
    set_task_status(&store, "lead", "bad1", "cancelled");

    put_task(&store, "unr1", "todo", 1, &[], json!({ "file_scopes": ["src/unr1.rs"] }));
    let _ = dispatcher.run_once().await.unwrap();
    wait_until_stopped(&spawn, "worker-unr1").await;
    let unr1_tape = wait_for_tape(root.path(), "worker-unr1").await;
    fs::set_permissions(&unr1_tape, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&unr1_tape).is_err() {
        let unr2 = dispatcher.run_once().await.unwrap();
        assert_eq!(unr2.dispatched[0].worker_id, "worker-unr1-a2");
        assert!(!unr2.dispatched[0].resumed, "unreadable tape must fall back fresh: {unr2:?}");
        wait_until_stopped(&spawn, "worker-unr1-a2").await;
    }
    fs::set_permissions(&unr1_tape, fs::Permissions::from_mode(0o600)).unwrap();
    set_task_status(&store, "lead", "unr1", "cancelled");

    // (f) Fatal context overflow falls back cleanly to fresh `-a2`.
    put_task(&store, "ovf1", "todo", 1, &[], json!({ "file_scopes": ["src/ovf1.rs"] }));
    let _ = dispatcher.run_once().await.unwrap();
    wait_until_stopped(&spawn, "worker-ovf1").await;
    let _ = wait_for_tape(root.path(), "worker-ovf1").await;
    set_turn_err("worker-ovf1", "context_length_exceeded: prompt is too long");
    let ovf2 = dispatcher.run_once().await.unwrap();
    assert_eq!(ovf2.dispatched[0].worker_id, "worker-ovf1-a2");
    assert!(!ovf2.dispatched[0].resumed, "context overflow must fall back fresh: {ovf2:?}");
    wait_until_stopped(&spawn, "worker-ovf1-a2").await;
    set_task_status(&store, "lead", "ovf1", "cancelled");

    // (g) Deleted isolated workspace falls back cleanly to fresh `-a2` with a new workspace.
    put_task(&store, "delws1", "todo", 1, &[], json!({ "file_scopes": ["src/delws1.rs"] }));
    let _ = dispatcher.run_once().await.unwrap();
    wait_until_stopped(&spawn, "worker-delws1").await;
    let _ = wait_for_tape(root.path(), "worker-delws1").await;
    let old_ws = PathBuf::from(
        dispatcher.load_ledger().unwrap().tasks["delws1"]
            .last_workspace_path
            .clone()
            .expect("old ws"),
    );
    fs::remove_dir_all(&old_ws).unwrap();
    let d2 = dispatcher.run_once().await.unwrap();
    assert_eq!(d2.dispatched[0].worker_id, "worker-delws1-a2");
    assert!(!d2.dispatched[0].resumed, "deleted workspace must fall back fresh: {d2:?}");
    wait_until_stopped(&spawn, "worker-delws1-a2").await;
    let new_ws = PathBuf::from(
        dispatcher.load_ledger().unwrap().tasks["delws1"]
            .last_workspace_path
            .clone()
            .expect("new ws"),
    );
    assert_ne!(new_ws, old_ws);
    assert!(new_ws.is_dir());
    assert_eq!(
        log_field(&read_invocation_logs(&log_dir, "worker-delws1-a2-")[0], "RESUME").as_deref(),
        Some("")
    );

    // (h) Spawn rejected during supervisor shutdown rolls back without wiping resumable state or
    //     charging an extra consecutive failure.
    spawn.handle().config().shutdown.cancel();
    spawn.handle().shutdown_all().await;
    let sd = dispatcher.run_once().await.unwrap();
    assert!(sd.dispatched.is_empty(), "{sd:?}");
    assert_eq!(sd.deferred_pool_cap, vec!["delws1"], "{sd:?}");
    let sd_rec = dispatcher.load_ledger().unwrap().tasks["delws1"].clone();
    assert_eq!(sd_rec.consecutive_failures, 2, "only stale exit counts, not shutdown spawn");
    assert!(sd_rec.role_slots["worker#1"].resumable, "shutdown must keep slot resumable");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_gate_verdict_deletion_and_stale_approval_freshness_boundaries() {
    let store = open_store_with_swarm(None);

    let set_status_with_stage_ms =
        |store: &Store, id: &str, new_status: &str, stage_entered_ms: Option<Value>| {
            let cur = store.node_get(id).unwrap().expect("task exists");
            let mut tags: Vec<String> =
                cur.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
            tags.push(format!("status:{new_status}"));
            let mut body = cur.body;
            body["status"] = json!(new_status);
            if let Some(obj) = body.as_object_mut() {
                match stage_entered_ms {
                    Some(v) => {
                        obj.insert("stage_entered_ms".into(), v);
                    }
                    None => {
                        obj.remove("stage_entered_ms");
                    }
                }
            }
            store
                .node_put(
                    &Caller::new("lead"),
                    NodePutReq {
                        id: Some(id.into()),
                        tags,
                        body,
                        expected_version: Some(cur.version),
                    },
                )
                .unwrap();
        };

    let put_verdict = |store: &Store, reviewer: &str, task_id: &str, kind: &str| -> i64 {
        let src = format!("agent:{reviewer}");
        store
            .commit_as(
                &Caller::new(&src),
                &[],
                &[CommitOp::PutEdge {
                    actor: src.clone(),
                    src: src.clone(),
                    dst: Handle::parse(&format!("node:{task_id}")).unwrap(),
                    kind: Some(kind.into()),
                }],
            )
            .unwrap();
        store
            .edge_list_kind(Some(&src), Some(&format!("node:{task_id}")), Some(kind))
            .unwrap()
            .into_iter()
            .map(|e| e.created_at)
            .max()
            .expect("verdict edge persisted")
    };

    let delete_verdict = |store: &Store, reviewer: &str, task_id: &str, kind: &str| {
        let src = format!("agent:{reviewer}");
        store
            .commit_as(
                &Caller::new(&src),
                &[],
                &[CommitOp::DeleteEdge {
                    actor: src.clone(),
                    src,
                    dst: Handle::parse(&format!("node:{task_id}")).unwrap(),
                    kind: Some(kind.into()),
                }],
            )
            .unwrap();
    };

    let last_seq = |store: &Store| -> u64 {
        store.events_since(0, None).unwrap().last().map_or(0, |e| e.seq)
    };

    let approved_events_since = |store: &Store, since_seq: u64, task_id: &str| -> usize {
        store
            .events_since(since_seq, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EVENT_TASK_APPROVED && e.target == task_id)
            .count()
    };

    // EC1a: Direct `edge.deleted(approves)` with 2/1 `approves` edges after
    // `approved -> in_progress -> in_review` (both with `stage_entered_ms` set and omitted)
    // must keep the task `in_review` with 0 `task.approved` events, then still promote once R3
    // approves via `task_review`.
    for (task_id, with_stage_ms) in [("ec1-dir-ts", true), ("ec1-dir-nots", false)] {
        put_task(&store, task_id, "in_review", 1, &[], json!({ "required_approvals": 1 }));
        let r1_ts = put_verdict(&store, "rev-ec1-r1", task_id, EDGE_APPROVES);
        assert_eq!(task_status(&store, task_id), "approved");
        let r2_ts = put_verdict(&store, "rev-ec1-r2", task_id, EDGE_APPROVES);
        assert_eq!(task_status(&store, task_id), "approved");

        set_status_with_stage_ms(&store, task_id, "in_progress", None);
        let stage_val = with_stage_ms.then(|| json!(r1_ts.max(r2_ts) + 10_000));
        set_status_with_stage_ms(&store, task_id, "in_review", stage_val);

        let seq_before = last_seq(&store);
        delete_verdict(&store, "rev-ec1-r2", task_id, EDGE_APPROVES);
        assert_eq!(
            task_status(&store, task_id),
            "in_review",
            "{task_id}: deleting approves must never auto-approve"
        );
        assert_eq!(
            approved_events_since(&store, seq_before, task_id),
            0,
            "{task_id}: deleting approves must emit 0 task.approved events"
        );

        task_review(
            &store,
            &Caller::new("rev-ec1-r3"),
            TaskReviewReq {
                task_id: task_id.into(),
                verdict: ReviewVerdict::Approve,
                comment: Some("R3 fresh LGTM".into()),
                store: None,
                defect_class: None,
            },
        )
        .unwrap();
        assert_eq!(task_status(&store, task_id), "approved");
        assert_eq!(approved_events_since(&store, seq_before, task_id), 1);
    }

    // EC1c: `edge.deleted(approves)` while `status:approved` or `status:in_progress` is a no-op.
    put_task(&store, "ec1-noop", "in_review", 1, &[], json!({ "required_approvals": 1 }));
    let _ = put_verdict(&store, "rev-noop-1", "ec1-noop", EDGE_APPROVES);
    let _ = put_verdict(&store, "rev-noop-2", "ec1-noop", EDGE_APPROVES);
    assert_eq!(task_status(&store, "ec1-noop"), "approved");
    let seq_noop = last_seq(&store);
    delete_verdict(&store, "rev-noop-2", "ec1-noop", EDGE_APPROVES);
    assert_eq!(task_status(&store, "ec1-noop"), "approved");
    assert_eq!(approved_events_since(&store, seq_noop, "ec1-noop"), 0);
    set_status_with_stage_ms(&store, "ec1-noop", "in_progress", None);
    let seq_prog = last_seq(&store);
    delete_verdict(&store, "rev-noop-1", "ec1-noop", EDGE_APPROVES);
    assert_eq!(task_status(&store, "ec1-noop"), "in_progress");
    assert_eq!(approved_events_since(&store, seq_prog, "ec1-noop"), 0);

    // EC1b: End-to-end `TaskDispatcher` 2/1 `approved -> in_progress -> in_review` seat-rotation
    // repro (both with `stage_entered_ms` set and omitted).
    let root = TempDir::new().unwrap();
    let (fake_imp, _log_dir) = write_fake_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
max_consecutive_failures = 3

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 4
model = "rev-m"
"#,
    )
    .unwrap();
    let dstore = open_store_with_swarm(Some(&cfg_path));
    let (spawn, _bridge, _ctx) =
        build_proc_supervisor(dstore.clone(), &root, fake_imp, Some(cfg_path.clone()), false);
    let cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let dispatcher = TaskDispatcher::new(dstore.clone(), spawn.handle(), cfg).unwrap();

    put_task(&dstore, "ec1-rot", "in_review", 1, &[], json!({ "required_approvals": 1 }));
    let s1 = dispatcher.run_once().await.unwrap();
    assert_eq!(s1.role_dispatched.len(), 1, "s1={s1:?}");
    assert_eq!(s1.role_dispatched[0].principal, "reviewer-ec1-rot");
    wait_until_stopped(&spawn, "reviewer-ec1-rot").await;

    let warm_ts = put_verdict(&dstore, "reviewer-warm-1", "ec1-rot", EDGE_APPROVES);
    assert_eq!(task_status(&dstore, "ec1-rot"), "approved");
    task_review(
        &dstore,
        &Caller::new("reviewer-ec1-rot"),
        TaskReviewReq {
            task_id: "ec1-rot".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("R1 LGTM".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    let _ = dispatcher.run_once().await.unwrap();

    for (expected_rev, stage_ms_opt) in [
        ("reviewer-ec1-rot-a2", Some(json!(warm_ts + 10_000))),
        ("reviewer-ec1-rot-a3", None),
    ] {
        set_status_with_stage_ms(&dstore, "ec1-rot", "in_progress", None);
        let _ = dispatcher.run_once().await.unwrap();
        set_status_with_stage_ms(&dstore, "ec1-rot", "in_review", stage_ms_opt);

        let seq_rot = last_seq(&dstore);
        let s_rot = dispatcher.run_once().await.unwrap();
        assert_eq!(s_rot.role_dispatched.len(), 1, "s_rot={s_rot:?}");
        assert_eq!(s_rot.role_dispatched[0].principal, expected_rev);
        assert_eq!(
            task_status(&dstore, "ec1-rot"),
            "in_review",
            "seat rotation retracting prior approves must not auto-promote with 2/1 stale approves"
        );
        assert_eq!(
            approved_events_since(&dstore, seq_rot, "ec1-rot"),
            0,
            "seat rotation must emit 0 task.approved events"
        );
        wait_until_stopped(&spawn, expected_rev).await;

        task_review(
            &dstore,
            &Caller::new(expected_rev),
            TaskReviewReq {
                task_id: "ec1-rot".into(),
                verdict: ReviewVerdict::Approve,
                comment: Some("rotated LGTM".into()),
                store: None,
                defect_class: None,
            },
        )
        .unwrap();
        assert_eq!(task_status(&dstore, "ec1-rot"), "approved");
        assert_eq!(approved_events_since(&dstore, seq_rot, "ec1-rot"), 1);
        let _ = dispatcher.run_once().await.unwrap();
    }
    spawn.handle().shutdown_all().await;

    // EC2: `edge.deleted(requests_changes)` stale vs. fresh `approves` boundary.
    // (a) `created_at < stage_entered_ms` -> stays `in_review`, 0 `task.approved`.
    put_task(&store, "ec2-stale", "in_review", 1, &[], json!({ "required_approvals": 1 }));
    let stale_app_ts = put_verdict(&store, "rev-ec2-r1", "ec2-stale", EDGE_APPROVES);
    let _ = put_verdict(&store, "rev-ec2-r2", "ec2-stale", EDGE_REQUESTS_CHANGES);
    assert_eq!(task_status(&store, "ec2-stale"), "in_progress");
    set_status_with_stage_ms(&store, "ec2-stale", "in_review", Some(json!(stale_app_ts + 1)));
    let seq_stale = last_seq(&store);
    delete_verdict(&store, "rev-ec2-r2", "ec2-stale", EDGE_REQUESTS_CHANGES);
    assert_eq!(
        task_status(&store, "ec2-stale"),
        "in_review",
        "stale approves (created_at < stage_entered_ms) must not auto-promote on requests_changes delete"
    );
    assert_eq!(approved_events_since(&store, seq_stale, "ec2-stale"), 0);

    // (b) `created_at == stage_entered_ms`, `created_at > stage_entered_ms`, and absent / 0 /
    //     negative / non-integer `stage_entered_ms` -> promotes to `approved` and emits `task.approved`.
    type StageMsFn = fn(i64) -> Option<Value>;
    let promote_cases: [(&str, StageMsFn); 6] = [
        ("ec2-eq", |ts| Some(json!(ts))),
        ("ec2-gt", |ts| Some(json!(ts - 1))),
        ("ec2-absent", |_| None),
        ("ec2-zero", |_| Some(json!(0))),
        ("ec2-neg", |_| Some(json!(-42))),
        ("ec2-nonint", |_| Some(json!("invalid"))),
    ];
    for (task_id, stage_fn) in promote_cases {
        put_task(&store, task_id, "in_review", 1, &[], json!({ "required_approvals": 1 }));
        let app_ts = put_verdict(&store, "rev-ec2-r1", task_id, EDGE_APPROVES);
        let _ = put_verdict(&store, "rev-ec2-r2", task_id, EDGE_REQUESTS_CHANGES);
        assert_eq!(task_status(&store, task_id), "in_progress");
        set_status_with_stage_ms(&store, task_id, "in_review", stage_fn(app_ts));
        let seq_case = last_seq(&store);
        delete_verdict(&store, "rev-ec2-r2", task_id, EDGE_REQUESTS_CHANGES);
        assert_eq!(
            task_status(&store, task_id),
            "approved",
            "{task_id}: fresh or ungated stage_entered_ms must promote on requests_changes delete"
        );
        assert_eq!(approved_events_since(&store, seq_case, task_id), 1);
    }

    // EC3: Atomic `[DeleteEdge(requests_changes), PutEdge(approves)]` with 2/2 quorum and
    // `edge.put(requests_changes)` retracting same reviewer's `approves` without spurious
    // `task.approved`.
    put_task(&store, "ec3-atomic", "in_review", 1, &[], json!({ "required_approvals": 2 }));
    let r1_atomic_ts = put_verdict(&store, "rev-ec3-r1", "ec3-atomic", EDGE_APPROVES);
    assert_eq!(task_status(&store, "ec3-atomic"), "in_review");
    let _ = put_verdict(&store, "rev-ec3-r2", "ec3-atomic", EDGE_REQUESTS_CHANGES);
    assert_eq!(task_status(&store, "ec3-atomic"), "in_progress");
    set_status_with_stage_ms(
        &store,
        "ec3-atomic",
        "in_review",
        Some(json!(r1_atomic_ts + 5_000)),
    );
    let seq_atomic = last_seq(&store);
    store
        .commit_as(
            &Caller::new("agent:rev-ec3-r2"),
            &[],
            &[
                CommitOp::DeleteEdge {
                    actor: "agent:rev-ec3-r2".into(),
                    src: "agent:rev-ec3-r2".into(),
                    dst: Handle::parse("node:ec3-atomic").unwrap(),
                    kind: Some(EDGE_REQUESTS_CHANGES.into()),
                },
                CommitOp::PutEdge {
                    actor: "agent:rev-ec3-r2".into(),
                    src: "agent:rev-ec3-r2".into(),
                    dst: Handle::parse("node:ec3-atomic").unwrap(),
                    kind: Some(EDGE_APPROVES.into()),
                },
            ],
        )
        .unwrap();
    assert_eq!(task_status(&store, "ec3-atomic"), "approved");
    assert_eq!(approved_events_since(&store, seq_atomic, "ec3-atomic"), 1);

    // `edge.put(requests_changes)` from `approved` and `in_review` with 2/1 `approves` retracts
    // the same reviewer's `approves`, flips to `in_progress`, emits `review.changes_requested`,
    // and emits 0 `task.approved` events.
    for (task_id, start_status) in [("ec3-rc-app", "approved"), ("ec3-rc-rev", "in_review")] {
        put_task(&store, task_id, "in_review", 1, &[], json!({ "required_approvals": 1 }));
        let _ = put_verdict(&store, "rev-ec3-r1", task_id, EDGE_APPROVES);
        let _ = put_verdict(&store, "rev-ec3-r2", task_id, EDGE_APPROVES);
        if start_status == "in_review" {
            set_status_with_stage_ms(&store, task_id, "in_progress", None);
            set_status_with_stage_ms(&store, task_id, "in_review", None);
        }
        assert_eq!(task_status(&store, task_id), start_status);
        let seq_rc = last_seq(&store);
        let _ = put_verdict(&store, "rev-ec3-r2", task_id, EDGE_REQUESTS_CHANGES);
        assert_eq!(task_status(&store, task_id), "in_progress");
        assert!(
            store
                .edge_list_kind(
                    Some("agent:rev-ec3-r2"),
                    Some(&format!("node:{task_id}")),
                    Some(EDGE_APPROVES),
                )
                .unwrap()
                .is_empty(),
            "{task_id}: same reviewer's prior approves must be retracted"
        );
        assert_eq!(approved_events_since(&store, seq_rc, task_id), 0);
        assert!(
            store
                .events_since(seq_rc, None)
                .unwrap()
                .iter()
                .any(|e| e.kind == EVENT_REVIEW_CHANGES_REQUESTED && e.target == task_id),
            "{task_id}: review.changes_requested must be emitted"
        );
    }

    // EC4: `on_before` `approved -> done` preserved when `stage_entered_ms` is strictly newer
    // than the `approves` edge's `created_at`.
    put_task(&store, "ec4-done", "in_review", 1, &[], json!({ "required_approvals": 1 }));
    let ec4_app_ts = put_verdict(&store, "rev-ec4-r1", "ec4-done", EDGE_APPROVES);
    assert_eq!(task_status(&store, "ec4-done"), "approved");
    set_status_with_stage_ms(&store, "ec4-done", "approved", Some(json!(ec4_app_ts + 60_000)));
    set_task_status(&store, "lead", "ec4-done", "done");
    assert_eq!(task_status(&store, "ec4-done"), "done");
}

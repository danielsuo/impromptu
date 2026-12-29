//! Integration tests for retired 1:1 auto-goal sync + read-only `pm` shepherding bound strictly
//! to explicit multi-child parent tasks (`subtask_of` in `packages/tasks`), plus read compatibility
//! for legacy persisted `goal` / `step_of` / `fork_receipt` / `agent:pm-goal-*` rows in SQLite.

mod support;
#[allow(unused_imports)]
use support::configure_swarm_store;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
#[cfg(unix)]
fn is_pid_alive(pid: i32) -> bool {
    pid > 0 && nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

#[cfg(unix)]
fn signal_process_group_term(pgid: u32) -> bool {
    i32::try_from(pgid).is_ok_and(|raw| {
        raw > 1
            && nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(raw),
                nix::sys::signal::Signal::SIGTERM,
            )
            .is_ok()
    })
}

#[cfg(unix)]
fn signal_process_group_kill(pgid: u32) -> bool {
    i32::try_from(pgid).is_ok_and(|raw| {
        raw > 1
            && nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(raw),
                nix::sys::signal::Signal::SIGKILL,
            )
            .is_ok()
    })
}
use impromptu_core::{Context, Plugin};
use impromptu_store::{
    in_memory_store, open_store_path, Caller, Handle, NodePutReq, NodeQuery, Store, StoreEvent,
};
use impromptu_swarm::edges::EDGE_KIND_SUBTASK_OF;
use impromptu_swarm::task_shepherd::{
    is_multi_child_parent_sync, parent_child_ids, MIN_PM_SHEPHERD_CHILDREN,
};
use impromptu_swarm::process::has_live_child_processes;
use impromptu_swarm::{
    actor_get, actor_upsert, format_active_pm_tasks_index,
    task_declared_pm_owner, is_live_non_zombie_pid, is_pm_instance_principal, is_retired_actor,
    list_active_pm_tasks, reply_in_store, spawn_process_group, task_pm_actor_id,
    task_pm_principal, terminate_process_group, ActorBridge, ActorBridgeConfig, ActorUpsertReq,
    AttentionCap, ChildSpec, ProcessSpec, ReplyReq, Spawn, SpawnConfig, SpawnHandle, Swarm,
    TaskDispatchConfig, TaskDispatcher, EDGE_KIND_STEP_OF, EVENT_CRON_TICK, EVENT_WAKE_DELIVER,
    META_SHEPHERD_SCOPE_ID, TAG_ROLE_PM,
};
use impromptu_tasks::{
    create_task_in_store, update_task_in_store, TaskCreateReq, TaskEngine, TaskStatus,
    TaskUpdateReq, TasksConfig,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn open_immediate_store() -> Store {
    let store = in_memory_store();
    configure_swarm_store(&store);
    store.register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas).unwrap();
    store
        .install_hook_plugin(&Swarm {
            attention_cap: AttentionCap { deliver_leading_edge: true, ..AttentionCap::default() },
            ..Swarm::default()
        })
        .expect("install Swarm");
    store.set_enforce_registered_schemas(true).expect("strict schemas");
    store
}

fn register_agent(store: &Store, bare: &str, roles: &[&str], extra_tags: &[&str]) {
    let mut tags: Vec<String> = roles.iter().map(|r| format!("role:{r}")).collect();
    tags.extend(extra_tags.iter().map(|t| (*t).to_string()));
    actor_upsert(
        store,
        &Caller::new("human:owner"),
        ActorUpsertReq {
            id: Some(format!("agent:{bare}")),
            tags,
            meta: Some(json!({"liveness": "online"})),
            ..Default::default()
        },
    )
    .unwrap();
}

fn register_scoped_pm(store: &Store, bare: &str, scope_id: &str) {
    actor_upsert(
        store,
        &Caller::new("human:owner"),
        ActorUpsertReq {
            id: Some(format!("agent:{bare}")),
            tags: vec![TAG_ROLE_PM.into(), "ephemeral".into()],
            meta: Some(json!({
                "liveness": "online",
                "role": "pm",
                META_SHEPHERD_SCOPE_ID: scope_id,
                "lifecycle": "ephemeral",
            })),
            ..Default::default()
        },
    )
    .unwrap();
}

fn wake_targets_since(store: &Store, since: u64) -> BTreeSet<String> {
    store
        .events_since(since, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_WAKE_DELIVER)
        .map(|e| e.target)
        .collect()
}

fn events_of_kind_since(store: &Store, since: u64, kind: &str) -> Vec<StoreEvent> {
    store.events_since(since, None).unwrap().into_iter().filter(|e| e.kind == kind).collect()
}

fn write_fake_imp(dir: &Path) -> PathBuf {
    let bin = dir.join("imp");
    // `proc://` children launch with `Stdio::null()`, so reading stdin exits immediately on EOF.
    // `exec sleep` replaces the shell so the fake PM stays alive until `SIGTERM` and exits
    // promptly without leaving a child `sleep` process behind.
    std::fs::write(&bin, "#!/bin/sh\nset -eu\nexec sleep 300\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn pid_or_group_alive(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(is_pid_alive) || has_live_child_processes(pid)
}

/// Terminates and reaps any still-active supervised child process groups on drop.
///
/// Ephemeral `proc://` pool children intentionally set `detach_on_shutdown = true` (omitting
/// `kill_on_drop` and `PR_SET_PDEATHSIG`) to survive graceful supervisor restarts, so an early
/// panic before `SpawnHandle::shutdown_all` would otherwise leave them running.
struct SpawnReapGuard(SpawnHandle);

impl SpawnReapGuard {
    fn poll_reaped(&self, pids: &[u32], timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            // `active_count()` calls `try_wait()` on each tracked `ProcessChild` to reap zombies.
            let _ = self.0.active_count();
            if pids.iter().all(|&pid| !pid_or_group_alive(pid)) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for SpawnReapGuard {
    fn drop(&mut self) {
        let pids: Vec<u32> = self
            .0
            .list(None, false)
            .into_iter()
            .filter_map(|child| child.pid)
            .filter(|&pid| pid > 1 && pid_or_group_alive(pid))
            .collect();
        if pids.is_empty() {
            return;
        }
        self.0.config().shutdown.cancel();
        for &pid in &pids {
            let _ = signal_process_group_term(pid);
        }
        if !self.poll_reaped(&pids, Duration::from_secs(2)) {
            for &pid in &pids {
                if pid_or_group_alive(pid) {
                    let _ = signal_process_group_kill(pid);
                }
            }
            let _ = self.poll_reaped(&pids, Duration::from_secs(1));
        }
    }
}

#[test]
fn pm_naming_contract_and_no_shadow_goals_or_goal_nudges() {
    assert_eq!(MIN_PM_SHEPHERD_CHILDREN, 2);
    assert_eq!(task_pm_principal("task-7"), "pm-task-7");
    assert_eq!(task_pm_actor_id("task-7"), "agent:pm-task-7");
    assert!(is_pm_instance_principal("agent:pm-task-7"));
    assert!(is_pm_instance_principal("agent:pm-goal-legacy"));
    assert!(!is_pm_instance_principal("agent:worker1"));
    assert!(!is_pm_instance_principal("pm:new"));
    assert!(!is_pm_instance_principal("role:pm"));

    let store = open_immediate_store();
    let lead = Caller::new("agent:lead");
    register_agent(&store, "lead", &["lead"], &[]);
    register_agent(&store, "w1", &["worker"], &[]);

    let seq0 = store.head_seq().unwrap();
    let t1 = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            title: "Standalone task without shadow goal".into(),
            owner: Some("agent:w1".into()),
            status: Some(TaskStatus::InProgress),
            required_approvals: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    update_task_in_store(
        &store,
        &Caller::new("agent:w1"),
        &TasksConfig::default(),
        TaskUpdateReq {
            task_id: t1.task.id.clone(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    store.emit_event(&Caller::new("system"), EVENT_CRON_TICK, "cron", Some(json!({}))).unwrap();

    assert!(
        store.node_query(NodeQuery { tags: vec!["goal".into()], ..Default::default() }).unwrap().is_empty(),
        "standalone tasks must never mint shadow goal nodes"
    );
    assert!(
        store
            .edge_list(Some(&t1.task.id), None)
            .unwrap()
            .iter()
            .all(|e| e.kind != EDGE_KIND_STEP_OF),
        "standalone tasks must never mint step_of edges"
    );
    assert!(
        events_of_kind_since(&store, seq0, "trace.goal_nudge").is_empty(),
        "trace.goal_nudge is retired and must never fire"
    );
}

#[test]
fn multi_child_parent_task_pm_eligibility_index_and_wake_routing() {
    let store = open_immediate_store();
    let lead = Caller::new("agent:lead");
    register_agent(&store, "lead", &["lead"], &[]);
    register_agent(&store, "w1", &["worker"], &[]);
    actor_upsert(
        &store,
        &Caller::new("human:alice"),
        ActorUpsertReq { id: Some("human:alice".into()), ..Default::default() },
    )
    .unwrap();

    // Seed kickoff thread + parent task with explicit `pm_owner`.
    let root = reply_in_store(
        &store,
        &Caller::new("human:alice"),
        ReplyReq { body: "Kickoff multi-step effort".into(), ..Default::default() },
    )
    .unwrap();
    let parent = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            title: "Multi-step parent".into(),
            thread_id: Some(root.message.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let pid = parent.task.id.clone();
    let pm_bare = task_pm_principal(&pid);
    let pm_actor = task_pm_actor_id(&pid);

    let mut pnode = store.node_get(&pid).unwrap().unwrap();
    pnode.body["owner"] = json!(pm_actor);
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some(pid.clone()),
                tags: pnode.tags.clone(),
                body: pnode.body.clone(),
                expected_version: None,
            },
        )
        .unwrap();
    register_scoped_pm(&store, &pm_bare, &pid);

    // 0 children -> NOT eligible; unmentioned human reply falls back to `agent:lead`.
    let pnode = store.node_get(&pid).unwrap().unwrap();
    assert_eq!(task_declared_pm_owner(&pnode), Some(pm_actor.clone()));
    assert!(!is_multi_child_parent_sync(&store, &pnode).unwrap());
    assert!(list_active_pm_tasks(&store, 24).unwrap().is_empty());

    let before = store.head_seq().unwrap();
    reply_in_store(
        &store,
        &Caller::new("human:alice"),
        ReplyReq {
            body: "Before subtasks exist".into(),
            thread_id: Some(root.message.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wake_targets_since(&store, before), BTreeSet::from(["agent:lead".to_string()]));

    // 1 child -> still NOT multi-child eligible.
    let c1 = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            title: "Child 1".into(),
            parent_id: Some(pid.clone()),
            owner: Some("agent:w1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!is_multi_child_parent_sync(&store, &pnode).unwrap());

    // 2 `subtask_of` children -> eligible! Listed in active PM index and owns parent-thread wakes.
    let c2 = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            title: "Child 2".into(),
            parent_id: Some(pid.clone()),
            owner: Some("agent:w1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(is_multi_child_parent_sync(&store, &pnode).unwrap());
    assert_eq!(
        parent_child_ids(&store, &pid).unwrap(),
        vec![c1.task.id.clone(), c2.task.id.clone()]
    );
    let active = list_active_pm_tasks(&store, 24).unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].goal_id, pid);
    assert!(format_active_pm_tasks_index(&active).contains(&pm_bare));

    let before = store.head_seq().unwrap();
    reply_in_store(
        &store,
        &Caller::new("human:alice"),
        ReplyReq {
            body: "How are the two subtasks progressing?".into(),
            thread_id: Some(root.message.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wake_targets_since(&store, before), BTreeSet::from([pm_actor.clone()]));

    // Direct `@lead` fast-lane mention still wakes `agent:lead`.
    let before = store.head_seq().unwrap();
    reply_in_store(
        &store,
        &Caller::new("human:alice"),
        ReplyReq {
            body: "@lead urgent decision".into(),
            thread_id: Some(root.message.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(wake_targets_since(&store, before).contains("agent:lead"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dispatcher_shepherds_only_multi_child_parent_tasks_and_retires_on_done() {
    let dir = tempfile::tempdir().unwrap();
    let imp_bin = write_fake_imp(dir.path());
    let store = open_immediate_store();
    let lead = Caller::new("agent:lead");
    register_agent(&store, "lead", &["lead"], &[]);

    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[agents.lead.config]
system_prompt = "Lead."
model = "test-model"

[agents.pm.config]
system_prompt = "PM."
model = "test-model"

[agents.worker.config]
system_prompt = "Worker."
model = "test-model"

[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"

[deploy.lead]
type = "lead"
lifecycle = "standing"

[deploy.pm]
type = "pm"
lifecycle = "scoped"
scope = "goal"
binding = "goal_shepherd"
max_concurrent = 4
read_only = true
workspace_mode = "inherit"
"#,
    )
    .unwrap();

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: "proc".into(),
        imp_binary: imp_bin,
        config_path: Some(cfg_path.clone()),
        state_dir: Some(dir.path().join("spawn_state")),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    let _reap = SpawnReapGuard(handle.clone());
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), handle.clone()).with_store_host(support::test_swarm_store_host()));
    let mut ctx = Context::new();
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();

    let dispatch_cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let dispatcher = TaskDispatcher::new(store.clone(), handle.clone(), dispatch_cfg).unwrap();

    // 1. Standalone 0-child task with `pm_owner` does NOT spawn a PM shepherd.
    let solo = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq { title: "Solo task".into(), ..Default::default() },
    )
    .unwrap();
    let solo_pm = task_pm_actor_id(&solo.task.id);
    let mut snode = store.node_get(&solo.task.id).unwrap().unwrap();
    snode.body["owner"] = json!(solo_pm);
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some(solo.task.id.clone()),
                tags: snode.tags,
                body: snode.body,
                expected_version: None,
            },
        )
        .unwrap();
    dispatcher.run_once_at(10_000).await.unwrap();
    assert!(
        actor_get(&store, &solo_pm).unwrap().is_none(),
        "0-child task must never spawn an ephemeral PM shepherd"
    );

    // 2. Multi-child parent task (2 `subtask_of` children) spawns `agent:pm-task-<id>` and retires
    //    it automatically when all work reaches `done`.
    let parent = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            title: "Parent epic".into(),
            required_approvals: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let parent_pm_bare = task_pm_principal(&parent.task.id);
    let parent_pm = task_pm_actor_id(&parent.task.id);
    for title in ["Step A", "Step B"] {
        create_task_in_store(
            &store,
            &lead,
            TaskCreateReq {
                title: title.into(),
                parent_id: Some(parent.task.id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let mut pnode = store.node_get(&parent.task.id).unwrap().unwrap();
    pnode.body["owner"] = json!(parent_pm);
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some(parent.task.id.clone()),
                tags: pnode.tags,
                body: pnode.body,
                expected_version: None,
            },
        )
        .unwrap();

    dispatcher.run_once_at(20_000).await.unwrap();
    let spawned = actor_get(&store, &parent_pm).unwrap().expect("multi-child PM spawned");
    assert!(spawned.tags.contains(&TAG_ROLE_PM.to_string()));
    assert!(!is_retired_actor(&spawned));
    let pm_pid = u32::try_from(
        spawned.meta.get("pid").and_then(serde_json::Value::as_u64).expect("spawned PM pid"),
    )
    .expect("spawned PM pid fits u32");
    let pm_pid_i32 = i32::try_from(pm_pid).expect("spawned PM pid fits i32");

    // Wait past several 30ms exit-watcher polls so an immediate EOF exit on `Stdio::null()` fails
    // deterministically instead of racing the assertion above.
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(handle.is_running(&parent_pm_bare), "spawned PM must remain tracked as running");
    assert!(
        is_live_non_zombie_pid(pm_pid),
        "spawned PM pid {pm_pid} must stay alive with null stdin"
    );
    let still_spawned = actor_get(&store, &parent_pm).unwrap().expect("multi-child PM present");
    assert!(!is_retired_actor(&still_spawned), "spawned PM must not retire before parent is done");

    update_task_in_store(
        &store,
        &lead,
        &TasksConfig::default(),
        TaskUpdateReq {
            task_id: parent.task.id.clone(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    dispatcher.run_once_at(30_000).await.unwrap();
    assert!(
        actor_get(&store, &parent_pm).unwrap().is_none_or(|a| is_retired_actor(&a)),
        "PM must retire/prune once parent task is done"
    );
    assert!(!handle.is_running(&parent_pm_bare), "retired PM must no longer be running");
    assert!(!is_pid_alive(pm_pid_i32), "retired PM pid {pm_pid} must be terminated and reaped");
    assert!(
        !has_live_child_processes(pm_pid),
        "retired PM process group {pm_pid} must leave no lingering children"
    );
    assert!(
        store.node_query(NodeQuery { tags: vec!["goal".into()], ..Default::default() }).unwrap().is_empty()
    );
    handle.shutdown_all().await;
    assert_eq!(handle.active_count(), 0, "shutdown_all must leave zero active children");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fake_imp_survives_null_stdin_and_reaps_cleanly_on_sigterm_and_drop() {
    let dir = tempfile::tempdir().unwrap();
    let imp_bin = write_fake_imp(dir.path());

    // 1. Direct `pipe_stdin: false` (`Stdio::null()`) launch stays alive past immediate EOF,
    //    spawns no child `sleep`, and exits promptly on SIGTERM without SIGKILL escalation.
    let mut child = spawn_process_group(&ProcessSpec {
        program: imp_bin.clone(),
        args: vec!["run".into(), "--keep-alive".into()],
        cwd: dir.path().to_path_buf(),
        env: BTreeMap::new(),
        parent_id: "lead".into(),
        child_depth: 1,
        log_path: None,
        pipe_stdin: false,
        survive_parent_shutdown: false,
    })
    .unwrap();
    let pid = child.pid;
    let pid_i32 = i32::try_from(pid).expect("child pid fits i32");
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(child.try_wait().unwrap(), None, "fake imp must stay alive with Stdio::null()");
    assert!(!has_live_child_processes(pid), "fake imp must exec without a child sleep process");

    let outcome = tokio::task::spawn_blocking(move || {
        terminate_process_group(&mut child, Duration::from_secs(2))
    })
    .await
    .unwrap();
    assert!(!outcome.escalated_sigkill, "fake imp must exit on SIGTERM without SIGKILL");
    assert_eq!(outcome.status.and_then(|st| st.signal()), Some(15));
    assert!(!is_pid_alive(pid_i32), "terminated fake imp pid {pid} must be reaped");
    assert!(!has_live_child_processes(pid), "terminated fake imp must leave no orphan children");

    // 2. `SpawnReapGuard` terminates and reaps a `detach_on_shutdown` `proc://` child on drop
    //    (matching an early panic before `SpawnHandle::shutdown_all`).
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: "proc".into(),
        imp_binary: imp_bin,
        cwd: dir.path().to_path_buf(),
        state_dir: Some(dir.path().join("spawn_state")),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    let detached_pid = {
        let _reap = SpawnReapGuard(handle.clone());
        handle
            .spawn(ChildSpec {
                principal: "pm-drop-test".into(),
                target: "proc://pm-drop-test".into(),
                detach_on_shutdown: true,
                ..ChildSpec::default()
            })
            .await
            .unwrap();
        let pid = handle
            .list(Some("proc"), false)
            .into_iter()
            .find(|c| c.principal == "pm-drop-test")
            .and_then(|c| c.pid)
            .expect("detached proc child pid");
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(is_live_non_zombie_pid(pid), "detached fake imp pid {pid} must stay alive");
        pid
    };
    let detached_pid_i32 = i32::try_from(detached_pid).expect("detached pid fits i32");
    assert!(
        !is_pid_alive(detached_pid_i32),
        "guard drop must terminate and reap pid {detached_pid}"
    );
    assert!(
        !has_live_child_processes(detached_pid),
        "guard drop must leave no lingering children in group {detached_pid}"
    );
    handle.shutdown_all().await;
    assert_eq!(handle.active_count(), 0, "shutdown_all must leave zero active children");
}

#[test]
fn legacy_sqlite_goal_step_of_and_fork_receipt_rows_remain_readable() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("legacy_store.db");

    // Seed legacy `goal`, `step_of`, and `fork_receipt` rows as persisted in live `:7700` store.db.
    {
        let st = open_store_path(&db_path).unwrap();
        let lead = Caller::new("agent:lead");
        st.node_put(
            &lead,
            NodePutReq {
                id: Some("goal-1432".into()),
                tags: vec!["goal".into(), "status:active".into(), "channel:impromptu".into()],
                body: json!({
                    "title": "Legacy goal row",
                    "summary": "Persisted prior to Wave 3",
                    "pm_owner": "agent:pm-goal-1432",
                }),
                expected_version: None,
            },
        )
        .unwrap();
        for (id, title) in [("task-100", "Parent task"), ("task-101", "Child A"), ("task-102", "Child B")] {
            st.node_put(
                &lead,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:in_progress".into(), "channel:impromptu".into()],
                    body: json!({"title": title}),
                    expected_version: None,
                },
            )
            .unwrap();
        }
        st.edge_put_kind(&lead, "task-100", &Handle::Node("goal-1432".into()), EDGE_KIND_STEP_OF)
            .unwrap();
        for cid in ["task-101", "task-102"] {
            st.edge_put_kind(&lead, cid, &Handle::Node("task-100".into()), EDGE_KIND_SUBTASK_OF)
                .unwrap();
        }
        st.node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("state:agent:lead:fork_receipt:lead-f-0001".into()),
                tags: vec![
                    "fork_receipt".into(),
                    "fork_trunk:lead".into(),
                    "status:done".into(),
                ],
                body: json!({
                    "trunk": "lead",
                    "fork_principal": "lead-f-0001",
                    "thread_id": "msg-1",
                    "exit_code": 0,
                    "summary": "legacy receipt row",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    }

    // Reopen with full Swarm + TaskEngine + strict schema enforcement: zero panics, 100% readable.
    let st = open_store_path(&db_path).unwrap();
    configure_swarm_store(&st);
    let _engine = TaskEngine::new(Arc::new(st.clone()));
    if st.hooks().is_some() {
        st.register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas).unwrap();
        st.install_hook_plugin(&Swarm::default()).unwrap();
        st.set_enforce_registered_schemas(true).unwrap();
    }

    let goal = st.node_get("goal-1432").unwrap().expect("legacy goal readable");
    assert_eq!(goal.body["title"], json!("Legacy goal row"));
    let steps: Vec<_> = st
        .edge_list(None, Some("node:goal-1432"))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EDGE_KIND_STEP_OF)
        .collect();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].src, "task-100");

    let receipt = st
        .node_get("state:agent:lead:fork_receipt:lead-f-0001")
        .unwrap()
        .expect("legacy fork_receipt readable");
    assert!(receipt.has_tag("fork_receipt"));
    assert_eq!(receipt.body["fork_principal"], json!("lead-f-0001"));

    assert_eq!(
        st.node_query(NodeQuery { tags: vec!["goal".into()], ..Default::default() }).unwrap().len(),
        1
    );
    assert_eq!(
        st.node_query(NodeQuery { tags: vec!["fork_receipt".into()], ..Default::default() })
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        parent_child_ids(&st, "task-100").unwrap(),
        vec!["task-101".to_string(), "task-102".to_string()]
    );

    // Non-work children (e.g. a `message` node attached via `subtask_of`) do NOT count toward
    // `MIN_PM_SHEPHERD_CHILDREN = 2`.
    let mem = impromptu_store::in_memory_store();
    configure_swarm_store(&mem);
    mem.register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas).unwrap();
    let eng = TaskEngine::new(Arc::new(mem.clone()));
    let alice = Caller::human("alice").unwrap();
    let p1 = eng.create(&alice, TaskCreateReq { title: "Parent with 1 task + 1 msg".into(), ..Default::default() }).unwrap().task;
    let _c1 = eng.create(&alice, TaskCreateReq { title: "Only real task child".into(), parent_id: Some(p1.id.clone()), ..Default::default() }).unwrap();
    mem.node_put(
        &alice,
        NodePutReq {
            id: Some("m1".into()),
            tags: vec!["message".into(), "channel:main".into()],
            body: json!({"body": "not a task"}),
            expected_version: None,
        },
    )
    .unwrap();
    // New `subtask_of` writes from a non-task are rejected by `TaskSubtaskOfEdge` schema;
    // seed a pre-W5 legacy edge via `warn_only` to verify `is_multi_child_parent_sync` also ignores it.
    assert!(mem
        .edge_put_kind(&alice, "m1", &Handle::Node(p1.id.clone()), impromptu_tasks::EDGE_KIND_SUBTASK_OF)
        .is_err());
    mem.set_schema_warn_only(true).unwrap();
    mem.edge_put_kind(&alice, "m1", &Handle::Node(p1.id.clone()), impromptu_tasks::EDGE_KIND_SUBTASK_OF).unwrap();
    mem.set_schema_warn_only(false).unwrap();
    let p1_node = mem.node_get(&p1.id).unwrap().unwrap();
    assert!(
        !impromptu_swarm::task_shepherd::is_multi_child_parent_sync(&mem, &p1_node).unwrap(),
        "non-work child must not count toward MIN_PM_SHEPHERD_CHILDREN"
    );
}

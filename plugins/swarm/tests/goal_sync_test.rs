//! Behavioral, replay-idempotency, trusted-clock sweep, and OOP `config/reload` tests for the
//! `GoalSync` Store-scope policy group and `goal_upsert` capability tool.

use impromptu_core::{Context, Event, Input, Plugin};
use impromptu_core::plugin::{HostContext, PluginManifest};
use impromptu_turn::{DoorClass, FuncToolExt};
use impromptu_store::backend::{StoreBackend, StoreRead};
use impromptu_store::{
    in_memory_store, Caller, ClockFn, CommitError, CommitOp, Handle, MemoryBackend, NodeQuery,
    Store, StoreEvent, StoreEventKind, StoreRouter, EVENT_STORE_COMMIT_AFTER,
    EVENT_STORE_COMMIT_BEFORE,
};
use impromptu_tasks::{TaskStatus, TaskUpdateReq};

#[derive(Default)]
struct TaskCreateReq {
    id: Option<String>,
    title: String,
    description: Option<String>,
    status: Option<TaskStatus>,
    channel: Option<String>,
    thread_id: Option<String>,
    goal_id: Option<String>,
    goal_title: Option<String>,
    goal_summary: Option<String>,
    allow_unbound: bool,
    origin_message_id: Option<String>,
    required_approvals: Option<u32>,
}

#[derive(Debug, Clone)]
struct LegacyGoalTestTaskOut {
    task: impromptu_store::Node,
    origin_thread_id: Option<String>,
}

fn task_create(
    store: &Store,
    caller: &Caller,
    req: TaskCreateReq,
) -> Result<LegacyGoalTestTaskOut, CommitError> {
    let created = impromptu_tasks::create_task_in_store(
        store,
        caller,
        impromptu_tasks::TaskCreateReq {
            id: req.id,
            title: req.title,
            description: req.description,
            status: req.status,
            channel: req.channel,
            thread_id: req.thread_id,
            goal_id: req.goal_id,
            goal_title: req.goal_title,
            goal_summary: req.goal_summary,
            allow_unbound: req.allow_unbound.then_some(true),
            origin_message_id: req.origin_message_id,
            required_approvals: req.required_approvals,
            ..Default::default()
        },
    ).map_err(parse_goal_task_err)?;
    let node = store.node_get(&created.task.id).map_err(CommitError::Backend)?.unwrap();
    Ok(LegacyGoalTestTaskOut {
        origin_thread_id: created.task.origin_thread_id,
        task: node,
    })
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
struct GoalTestUpdateOut {
    task: impromptu_store::Node,
    thread_id: Option<String>,
    origin_thread_id: Option<String>,
}
fn parse_goal_task_err(e: String) -> CommitError {
    if let Some(rest) = e.strip_prefix("commit vetoed by '") {
        if let Some((plugin, reason)) = rest.split_once("': ") {
            if reason.contains("permission denied:") { return CommitError::PermissionDenied(reason.into()); }
            return impromptu_store::CommitError::Vetoed { func: plugin.into(), reason: reason.into() };
        }
    }
    if let Some(m) = e.strip_prefix("PermissionDenied: ") { CommitError::PermissionDenied(m.into()) }
    else if let Some(m) = e.strip_prefix("PreconditionFailed: ") { CommitError::PreconditionFailed(m.into()) }
    else if e.contains("ChannelPolicy") || e.contains("PermissionDenied") || e.contains("not permitted") { CommitError::PermissionDenied(e) }
    else if e.contains("PreconditionFailed") || e.contains("version mismatch") { CommitError::PreconditionFailed(e) }
    else { CommitError::Validation(e) }
}
fn task_update(
    store: &Store,
    caller: &Caller,
    req: TaskUpdateReq,
) -> Result<GoalTestUpdateOut, CommitError> {
    impromptu_tasks::update_task_in_store(store, caller, &impromptu_tasks::TasksConfig::default(), req)
        .map(|r| GoalTestUpdateOut {
            thread_id: r.task.thread_id.or_else(|| Some(r.node.id.clone())),
            origin_thread_id: r.task.origin_thread_id,
            task: r.node,
        })
        .map_err(parse_goal_task_err)
}
use impromptu_swarm::wake_router::EDGE_LEADS;
use impromptu_swarm::{
    actor_upsert, auto_goal_id, configure_swarm_store, goal_steps, goal_timeline,
    goal_timeline_from_events, goal_upsert, mark_actor_offline, register_swarm_domain_tools,
    ActorUpsertReq, GoalStatus, GoalSync, GoalSyncError, GoalUpsertReq, Swarm,
    CHANNEL_POLICY_NAME, EDGE_KIND_APPROVES, EDGE_KIND_RELATES_TO, EDGE_KIND_STEP_OF,
    EVENT_CRON_TICK, EVENT_TRACE_GOAL_NUDGE, EVENT_WAKE_DELIVER, GOAL_SYNC_NAME,
    MAX_GOAL_SUMMARY_CHARS, MAX_GOAL_TITLE_CHARS, MAX_NUDGES_PER_SWEEP, MAX_NUDGES_PER_WINDOW,
    NUDGE_RATE_WINDOW_MS, STATE_GOAL_SYNC_NUDGES, SWARM_DOMAIN_TOOL_NAMES, SWARM_STORE_GROUPS,
    TAG_GOAL,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn swarm_bin() -> PathBuf {
    for p in [option_env!("CARGO_BIN_EXE_impromptu-swarm"), option_env!("IMP_SWARM_BIN_REL")]
        .into_iter()
        .flatten()
    {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return std::fs::canonicalize(&pb).unwrap_or(pb);
        }
    }
    let self_exe = std::env::current_exe().unwrap();
    let dir = self_exe.parent().unwrap();
    for base in [Some(dir), dir.parent()].into_iter().flatten() {
        for name in ["impromptu-swarm", "impromptu_swarm_bin", "impromptu_swarm"] {
            let candidate = base.join(name);
            if candidate.exists() {
                return candidate;
            }
        }
    }
    panic!("could not locate impromptu-swarm binary next to {}", self_exe.display());
}

fn raw_plugin_toml() -> String {
    if let Some(rel) = option_env!("IMP_SWARM_MANIFEST_REL") {
        let p = PathBuf::from(rel);
        if p.exists() {
            return std::fs::read_to_string(&p)
                .unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
        }
    }
    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    std::fs::read_to_string(&manifest_path).expect("read plugins/swarm/plugin.toml")
}

fn write_oop_plugin_dir(root: &Path) -> PathBuf {
    let bin = swarm_bin();
    let plug_dir = root.join("swarm");
    std::fs::create_dir_all(&plug_dir).unwrap();
    let rewritten = raw_plugin_toml()
        .replace("cmd = [\"impromptu-swarm\"]", &format!("cmd = [\"{}\"]", bin.display()));
    assert!(rewritten.contains(&bin.display().to_string()));
    std::fs::write(plug_dir.join("plugin.toml"), rewritten).unwrap();
    plug_dir
}

fn write_oop_config(cfg_path: &Path, plug_dir: &Path, extra: &str) {
    std::fs::write(
        cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.swarm]\nenabled = true\ngrant_manifest = true\n\n{extra}\n",
            plug_dir.display()
        ),
    )
    .unwrap();
}

fn hooked_store(swarm: &Swarm) -> Store {
    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(swarm).expect("install Swarm");
    st
}

fn clocked_store(start_ms: i64, mut goal_sync: GoalSync) -> (Store, Arc<AtomicI64>) {
    let clock_val = Arc::new(AtomicI64::new(start_ms));
    let c1 = Arc::clone(&clock_val);
    let clock_fn: ClockFn = Arc::new(move || c1.load(Ordering::SeqCst));
    let backend = Arc::new(MemoryBackend::new().with_clock(Arc::clone(&clock_fn)));
    let st = Store::from_backend(backend);
    configure_swarm_store(&st);
    goal_sync = goal_sync.with_clock(clock_fn);
    // Keep `actor_liveness` off in synthetic-clock sweep tests so real-time/payload `now_ms`
    // in `actor_liveness` does not mark test actors offline when `cron.tick` carries spoofed `now_ms`.
    let swarm = Swarm {
        disabled: vec!["actor_liveness".into()],
        goal_sync,
        ..Swarm::default()
    };
    st.install_hook_plugin(&swarm).expect("install clocked Swarm");
    (st, clock_val)
}

fn agent(id: &str) -> Caller {
    Caller::new(format!("agent:{id}"))
}

fn human(id: &str) -> Caller {
    Caller::new(format!("human:{id}"))
}

fn register_actor(st: &Store, caller: &Caller, id: &str, roles: &[&str], extra_tags: &[&str]) {
    let mut handles = vec![id.to_string()];
    handles.extend(roles.iter().map(|r| format!("role:{r}")));
    let tags = extra_tags.iter().map(|t| (*t).to_string()).collect();
    actor_upsert(
        st,
        caller,
        ActorUpsertReq { id: Some(id.to_string()), handles, tags, ..Default::default() },
    )
    .unwrap();
}

fn put_node(
    st: &Store,
    caller: &Caller,
    id: &str,
    tags: &[&str],
    body: Value,
) -> Result<(), CommitError> {
    st.commit_as(
        caller,
        &[],
        &[CommitOp::PutNode {
            id: Some(id.to_string()),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: caller.principal.clone(),
            body,
        }],
    )
    .map(|_| ())
}

fn all_goals(st: &Store) -> Vec<impromptu_store::Node> {
    st.node_query(NodeQuery { tags: vec![TAG_GOAL.into()], limit: Some(500), ..Default::default() })
        .unwrap()
}

fn nudge_events_since(st: &Store, since: u64) -> Vec<StoreEvent> {
    st.events_since(since, Some(5000))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_TRACE_GOAL_NUDGE)
        .collect()
}

fn wake_events_since(st: &Store, since: u64) -> Vec<StoreEvent> {
    st.events_since(since, Some(5000))
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.kind == EVENT_WAKE_DELIVER
                && e.payload.get("reason").and_then(Value::as_str) == Some("goal_stale")
        })
        .collect()
}

async fn invoke_tool(
    st: &Store,
    caller: &Caller,
    name: &str,
    args: Value,
) -> Result<Value, String> {
    let mut ctx = Context::new();
    register_swarm_domain_tools(&mut ctx, &StoreRouter::new(st.clone(), caller.clone()));
    if matches!(name, "task_create" | "task_update" | "task_review") {
        let tslot = impromptu_tasks::TaskStoreSlot::with_store(
            std::sync::Arc::new(st.clone()),
            caller.clone(),
            impromptu_tasks::TasksConfig::default(),
        );
        for tf in impromptu_tasks::build_task_tools(&tslot) {
            ctx.func(tf);
        }
    }
    let func = ctx
        .funcs
        .iter()
        .find(|f| f.is_tool() && f.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
        .clone();
    let out = func.invoke(Input::new(name, Event::new("tool.call", args), 1), None).await?;
    match out.value {
        Value::String(s) => serde_json::from_str(&s).map_err(|e| format!("parse {s}: {e}")),
        other => Ok(other),
    }
}

fn swarm_with_goal_sync() -> Swarm {
    Swarm {
        goal_sync: GoalSync::default(),
        ..Swarm::default()
    }
}

fn swarm_with_all_legacy_groups() -> Swarm {
    Swarm {
        goal_sync: GoalSync::default(),
        ..Swarm::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goal_upsert_graph_model_cas_steps_and_store_event_timeline() {
    let st = hooked_store(&swarm_with_goal_sync());
    let lead = agent("lead");
    let pm = agent("pm");

    let t1 = task_create(
        &st,
        &lead,
        TaskCreateReq { id: Some("t-1".into()), title: "Step one".into(), ..Default::default() },
    )
    .unwrap();
    let t2 = task_create(
        &st,
        &lead,
        TaskCreateReq { id: Some("t-2".into()), title: "Step two".into(), ..Default::default() },
    )
    .unwrap();
    put_node(&st, &lead, "note-1", &["note"], json!({"text": "not a task"})).unwrap();

    // Auto-allocated goal-1 with managed tags stripped from caller `tags`.
    let g1 = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            title: Some("Ship goal sync".into()),
            summary: Some("Graph-only goals over Store primitives.".into()),
            owner: Some("pm".into()),
            channel: Some("#impromptu".into()),
            tags: Some(vec![
                "swarm".into(),
                "goal".into(),
                "status:shipped".into(),
                "channel:other".into(),
                "wl:model:spoof".into(),
            ]),
            add_steps: vec![t1.task.id.clone()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(g1.created);
    assert_eq!(g1.goal.id, "goal-1");
    assert_eq!(g1.status, GoalStatus::Active);
    assert_eq!(g1.owner.as_deref(), Some("agent:pm"));
    assert_eq!(g1.channel.as_deref(), Some("main"));
    assert_eq!(g1.steps, vec!["t-1"]);
    assert!(g1.goal.has_tag("goal"));
    assert!(g1.goal.has_tag("status:active"));
    assert!(g1.goal.has_tag("channel:main"));
    assert!(g1.goal.has_tag("swarm"));
    assert!(!g1.goal.has_tag("status:shipped"));
    assert!(!g1.goal.has_tag("channel:other"));
    assert!(!g1.goal.has_tag("wl:model:spoof"));

    // Verify exact `task --step_of--> node:<goal>` edge shape.
    let edges =
        st.edge_list_kind(Some("t-1"), Some("node:goal-1"), Some(EDGE_KIND_STEP_OF)).unwrap();
    assert_eq!(edges.len(), 1);

    // Second auto-allocated goal gets `goal-2`.
    let g2 = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq { title: Some("Second goal".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(g2.goal.id, "goal-2");

    // Cycle through all 4 statuses; collaborative update by `pm` preserves node owner, adds `t-2`,
    // re-adding `t-1` is idempotent, removing `t-1` deletes the edge, clearing optional fields works.
    let mut ver = g1.goal.version;
    for (status, want_tag) in [
        (GoalStatus::WaitingOnHuman, "status:waiting_on_human"),
        (GoalStatus::Shipped, "status:shipped"),
        (GoalStatus::Archived, "status:archived"),
        (GoalStatus::Active, "status:active"),
    ] {
        let upd = goal_upsert(
            &st,
            &pm,
            GoalUpsertReq {
                id: Some("goal-1".into()),
                status: Some(status),
                expected_version: Some(ver),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!upd.created);
        assert_eq!(upd.status, status);
        assert!(upd.goal.has_tag(want_tag));
        assert_eq!(upd.goal.tags.iter().filter(|t| t.starts_with("status:")).count(), 1);
        assert_eq!(upd.goal.owner, "agent:lead");
        ver = upd.goal.version;
    }

    let upd = goal_upsert(
        &st,
        &pm,
        GoalUpsertReq {
            id: Some("goal-1".into()),
            summary: Some("".into()),
            owner: Some("".into()),
            channel: Some("".into()),
            add_steps: vec!["t-1".into(), t2.task.id.clone()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(upd.steps, vec!["t-1", "t-2"]);
    assert!(upd.owner.is_none());
    assert_eq!(upd.channel.as_deref(), Some("main"));
    assert!(upd.goal.body.get("summary").is_none());
    assert!(!upd.goal.has_tag("channel:impromptu"));
    assert!(upd.goal.has_tag("channel:main"));

    // Unrelated edge targeting `node:goal-1` must NOT pollute the `step_of` timeline.
    st.edge_put_kind(&lead, "note-1", &Handle::Node("goal-1".into()), EDGE_KIND_RELATES_TO)
        .unwrap();

    let after_rm = goal_upsert(
        &st,
        &pm,
        GoalUpsertReq {
            id: Some("goal-1".into()),
            remove_steps: vec!["t-1".into(), "t-never".into()],
            include_timeline: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(after_rm.steps, vec!["t-2"]);

    // Timeline queried directly from `StoreEvent`s (matches pure filter & `include_timeline`).
    let tl = goal_timeline(&st, "goal-1", 0, None).unwrap();
    assert_eq!(after_rm.timeline.as_ref(), Some(&tl));
    let all_ev = st.events_since(0, Some(5000)).unwrap();
    assert_eq!(tl, goal_timeline_from_events(&all_ev, "goal-1"));
    let edge_puts: Vec<_> =
        tl.iter().filter(|e| e.kind == StoreEventKind::EdgePut.as_str()).collect();
    let edge_dels: Vec<_> =
        tl.iter().filter(|e| e.kind == StoreEventKind::EdgeDeleted.as_str()).collect();
    // Only `t-1` and `t-2` `step_of` (re-adding `t-1` emitted no duplicate; `relates_to` excluded).
    assert_eq!(edge_puts.len(), 2);
    assert_eq!(edge_dels.len(), 1);
    assert_eq!(edge_dels[0].payload["src"], json!("t-1"));
    assert!(tl.windows(2).all(|w| w[0].seq < w[1].seq));
    assert!(goal_timeline(&st, "goal-1", 0, Some(0)).unwrap().is_empty());
    assert_eq!(goal_timeline(&st, "goal-1", 0, Some(2)).unwrap().len(), 2);
    let tail = goal_timeline(&st, "goal-1", tl[0].seq, None).unwrap();
    assert_eq!(tail.len(), tl.len() - 1);

    // Pagination past 500 events.
    for i in 0..520 {
        st.emit_event(&lead, "noise.ping", "other", Some(json!({"i": i}))).unwrap();
    }
    goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("goal-1".into()),
            title: Some("After 520 events".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let tl_after = goal_timeline(&st, "goal-1", 0, None).unwrap();
    assert_eq!(tl_after.len(), tl.len() + 1);
    assert_eq!(tl_after.last().unwrap().payload["title"], json!("After 520 events"));

    // Zero new Store tables.
    for tbl in ["goals", "goal_steps", "goal_history", "goal_sync"] {
        let err =
            st.read(StoreRead::TableGet { table: tbl.into(), pk: "goal-1".into() }).unwrap_err();
        assert!(err.contains("not registered"), "unexpected table '{tbl}': {err}");
    }

    // CAS & validation edge cases.
    assert!(matches!(
        goal_upsert(
            &st,
            &lead,
            GoalUpsertReq {
                id: Some("goal-1".into()),
                title: Some("dup".into()),
                expected_version: Some(0),
                ..Default::default()
            },
        ),
        Err(CommitError::PreconditionFailed(_))
    ));
    assert!(matches!(
        goal_upsert(
            &st,
            &lead,
            GoalUpsertReq {
                id: Some("goal-1".into()),
                title: Some("stale".into()),
                expected_version: Some(1),
                ..Default::default()
            },
        ),
        Err(CommitError::PreconditionFailed(_))
    ));
    assert!(matches!(
        goal_upsert(
            &st,
            &lead,
            GoalUpsertReq {
                title: Some("no id".into()),
                expected_version: Some(1),
                ..Default::default()
            },
        ),
        Err(CommitError::Validation(_))
    ));
    for bad_id in [
        "new",
        "none",
        "NEW",
        "None",
        "agent:x",
        "human:x",
        "state:x",
        "channel:x",
        "tool:x",
        "g&x=1",
    ] {
        assert!(
            matches!(
                goal_upsert(
                    &st,
                    &lead,
                    GoalUpsertReq {
                        id: Some(bad_id.into()),
                        title: Some("bad".into()),
                        ..Default::default()
                    },
                ),
                Err(CommitError::Validation(_))
            ),
            "expected Validation error for goal id {bad_id:?}"
        );
    }
    // Cannot clobber non-goal node.
    assert!(matches!(
        goal_upsert(
            &st,
            &lead,
            GoalUpsertReq {
                id: Some("t-1".into()),
                title: Some("clobber".into()),
                ..Default::default()
            },
        ),
        Err(CommitError::Validation(_))
    ));
    // Missing/non-task/overlapping steps.
    for bad_req in [
        GoalUpsertReq { title: Some("x".into()), add_steps: vec!["missing".into()], ..Default::default() },
        GoalUpsertReq { title: Some("x".into()), add_steps: vec!["note-1".into()], ..Default::default() },
        GoalUpsertReq {
            title: Some("x".into()),
            add_steps: vec!["t-1".into()],
            remove_steps: vec!["t-1".into()],
            ..Default::default()
        },
        GoalUpsertReq { title: None, ..Default::default() },
        GoalUpsertReq { id: Some("goal-1".into()), title: Some("   ".into()), ..Default::default() },
        GoalUpsertReq { title: Some("a".repeat(MAX_GOAL_TITLE_CHARS + 1)), ..Default::default() },
        GoalUpsertReq {
            title: Some("ok".into()),
            summary: Some("b".repeat(MAX_GOAL_SUMMARY_CHARS + 1)),
            ..Default::default()
        },
        GoalUpsertReq { title: Some("ok".into()), owner: Some("store".into()), ..Default::default() },
    ] {
        assert!(
            matches!(goal_upsert(&st, &lead, bad_req.clone()), Err(CommitError::Validation(_))),
            "expected Validation error for {bad_req:?}"
        );
    }
    // Reserved `store` caller rejected.
    assert!(matches!(
        goal_upsert(
            &st,
            &Caller::store(),
            GoalUpsertReq { title: Some("x".into()), ..Default::default() }
        ),
        Err(CommitError::PermissionDenied(_))
    ));

    // Raw `PutNode` goal status validation by `GoalSync` (while untagged raw goal stays allowed).
    put_node(&st, &lead, "g-raw-ok", &["goal"], json!({"title": "untagged"})).unwrap();
    for (id, tags, body) in [
        ("g-bad-1", &["goal", "status:bogus"][..], json!({})),
        ("g-bad-3", &["goal", "status:active"][..], json!({"status": "shipped"})),
        ("g-bad-4", &["goal"][..], json!({"status": 42})),
        ("new", &["goal", "status:active"][..], json!({})),
        ("none", &["goal", "status:active"][..], json!({})),
    ] {
        let err = put_node(&st, &lead, id, tags, body).unwrap_err();
        assert!(
            matches!(err, CommitError::Vetoed { ref func, .. } if func == GOAL_SYNC_NAME),
            "{id}: {err:?}"
        );
    }
    // Conflicting `status:*` tags are rejected under full `Swarm` (`task_dag` runs first) and by
    // `GoalSync` itself when `task_dag` is disabled.
    assert!(matches!(
        put_node(&st, &lead, "g-bad-2", &["goal", "status:active", "status:shipped"], json!({})),
        Err(CommitError::Vetoed { .. })
    ));
    let solo = in_memory_store();
    configure_swarm_store(&solo);
    solo.install_hook_plugin(&GoalSync::default()).unwrap();
    let solo_err =
        put_node(&solo, &lead, "g-bad-2", &["goal", "status:active", "status:shipped"], json!({}))
            .unwrap_err();
    assert!(
        matches!(solo_err, CommitError::Vetoed { ref func, .. } if func == GOAL_SYNC_NAME),
        "{solo_err:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_goal_binding_directives_and_after_cursor_replay_idempotency() {
    let st = hooked_store(&swarm_with_goal_sync());
    let alice = human("alice");
    let lead = agent("lead");
    let worker = agent("w1");
    register_actor(&st, &alice, "agent:lead", &["lead"], &[]);
    register_actor(&st, &alice, "agent:w1", &["worker"], &[]);

    let pinned_goal = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("goal-pin".into()),
            title: Some("Pinned initiative".into()),
            channel: Some("core".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pinned_goal.goal.id, "goal-pin");

    // 1. `goal_id = "new"` with explicit `goal_title`/`goal_summary`.
    task_create(
        &st,
        &lead,
        TaskCreateReq {
            id: Some("t-new".into()),
            title: "Implement feature".into(),
            channel: Some("main".into()),
            goal_id: Some("new".into()),
            goal_title: Some("Feature milestone".into()),
            goal_summary: Some("Deliver the full feature end to end.".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let auto_id = auto_goal_id("t-new");
    let auto_node = st.node_get(&auto_id).unwrap().expect("auto goal created");
    assert!(auto_node.has_tag("goal"));
    assert!(auto_node.has_tag("status:active"));
    assert!(auto_node.has_tag("channel:main"));
    assert_eq!(auto_node.body["title"], json!("Feature milestone"));
    assert_eq!(auto_node.body["summary"], json!("Deliver the full feature end to end."));
    assert_eq!(auto_node.body["origin_task_id"], json!("t-new"));
    assert_eq!(goal_steps(&st, &auto_id).unwrap(), vec!["t-new"]);

    // Agent can transition a `store`-created auto-goal's status via `goal_upsert`.
    let shipped = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some(auto_id.clone()),
            status: Some(GoalStatus::Shipped),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(shipped.goal.has_tag("status:shipped"));
    assert!(!shipped.goal.has_tag("status:active"));

    // 2. `goal_id = "new"` deriving title/summary with multibyte UTF-8 truncation + long task ID.
    let long_title = "é".repeat(120);
    let long_desc = format!("{}\nsecond line", "あ".repeat(260));
    let long_tid = format!("T{}", "A".repeat(100)); // `_41` * 100 > 256 bytes -> `goal-autoh-*`
    task_create(
        &st,
        &worker,
        TaskCreateReq {
            id: Some(long_tid.clone()),
            title: long_title,
            description: Some(long_desc),
            goal_id: Some("new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let long_gid = auto_goal_id(&long_tid);
    assert!(long_gid.starts_with("goal-autoh-") && long_gid.len() <= 256);
    let long_goal = st.node_get(&long_gid).unwrap().expect("hashed auto goal");
    assert_eq!(long_goal.body["title"].as_str().unwrap().chars().count(), 80);
    assert_eq!(long_goal.body["summary"].as_str().unwrap().chars().count(), 200);
    assert_eq!(goal_steps(&st, &long_gid).unwrap(), vec![long_tid]);

    // 3. `goal_id = "<id>"` pins to existing goal; same-batch goal + task works; missing/non-goal vetoed.
    task_create(
        &st,
        &worker,
        TaskCreateReq {
            id: Some("t-pin".into()),
            title: "Pinned step".into(),
            goal_id: Some("goal-pin".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(goal_steps(&st, "goal-pin").unwrap(), vec!["t-pin"]);

    st.commit_as(
        &lead,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("goal-batch".into()),
                tags: vec!["goal".into(), "status:active".into()],
                owner: lead.principal.clone(),
                body: json!({"title": "Same batch"}),
            },
            CommitOp::PutNode {
                id: Some("t-batch".into()),
                tags: vec!["task".into(), "status:todo".into()],
                owner: lead.principal.clone(),
                body: json!({"title": "Batch step", "goal_id": "goal-batch"}),
            },
        ],
    )
    .unwrap();
    assert_eq!(goal_steps(&st, "goal-batch").unwrap(), vec!["t-batch"]);

    assert!(matches!(
        task_create(
            &st,
            &lead,
            TaskCreateReq {
                title: "Missing goal".into(),
                goal_id: Some("goal-nope".into()),
                ..Default::default()
            },
        ),
        Err(CommitError::Vetoed { ref func, .. }) if func == GOAL_SYNC_NAME
    ));
    assert!(matches!(
        task_create(
            &st,
            &lead,
            TaskCreateReq {
                title: "Non-goal".into(),
                goal_id: Some("t-pin".into()),
                ..Default::default()
            },
        ),
        Err(CommitError::Vetoed { ref func, .. }) if func == GOAL_SYNC_NAME
    ));

    // 4. Agent-originated `goal_id = "none"` and omitted `goal_id` do NOT auto-bind.
    let goals_before = all_goals(&st).len();
    for (id, gid) in [("t-agent-none", Some("none".into())), ("t-agent-omit", None)] {
        task_create(
            &st,
            &worker,
            TaskCreateReq {
                id: Some(id.into()),
                title: "Internal chore".into(),
                goal_id: gid,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(st.edge_list_kind(Some(id), None, Some(EDGE_KIND_STEP_OF)).unwrap().is_empty());
    }
    assert_eq!(all_goals(&st).len(), goals_before);

    // 5. Human-originated omitted `goal_id` auto-binds (direct, human thread, reply in human thread,
    //    and `AddTags` promoting a human node to `task`).
    task_create(
        &st,
        &alice,
        TaskCreateReq { id: Some("t-human".into()), title: "Human ask".into(), ..Default::default() },
    )
    .unwrap();
    assert_eq!(goal_steps(&st, &auto_goal_id("t-human")).unwrap(), vec!["t-human"]);

    put_node(&st, &alice, "post-h1", &["message", "channel:core"], json!({"text": "please add X"}))
        .unwrap();
    put_node(
        &st,
        &lead,
        "post-r1",
        &["message", "channel:core"],
        json!({"text": "on it", "thread_id": "post-h1"}),
    )
    .unwrap();
    task_create(
        &st,
        &lead,
        TaskCreateReq {
            id: Some("t-on-reply".into()),
            title: "Add X".into(),
            thread_id: Some("post-r1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(goal_steps(&st, &auto_goal_id("t-on-reply")).unwrap(), vec!["t-on-reply"]);

    put_node(&st, &alice, "t-promoted", &["note"], json!({"title": "Promote me"})).unwrap();
    st.node_add_tags(&lead, "t-promoted", vec!["task".into()], None).unwrap();
    assert_eq!(goal_steps(&st, &auto_goal_id("t-promoted")).unwrap(), vec!["t-promoted"]);

    // 6. Re-dispatching every committed `StoreEvent` (simulating duplicate `after_cursor` replay)
    //    is a strict no-op: zero new goals, zero new edges, zero new events!
    let snapshot_events = st.events_since(0, Some(5000)).unwrap();
    let head_before = st.head_seq().unwrap();
    let goal_count_before = all_goals(&st).len();
    let edge_count_before = st.edge_list_kind(None, None, Some(EDGE_KIND_STEP_OF)).unwrap().len();
    for ev in &snapshot_events {
        if ev.kind == StoreEventKind::NodePut.as_str()
            || ev.kind == StoreEventKind::NodeTagsAdded.as_str()
        {
            st.dispatch_store_event(Event::new(EVENT_STORE_COMMIT_AFTER, json!(ev))).await.unwrap();
        }
    }
    assert_eq!(all_goals(&st).len(), goal_count_before);
    assert_eq!(
        st.edge_list_kind(None, None, Some(EDGE_KIND_STEP_OF)).unwrap().len(),
        edge_count_before
    );
    assert_eq!(st.head_seq().unwrap(), head_before);

    // 7. Detaching an auto-created goal's step does not resurrect the edge or create a 2nd goal
    //    on subsequent task update or replay.
    goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some(auto_id.clone()),
            remove_steps: vec!["t-new".into()],
            ..Default::default()
        },
    )
    .unwrap();
    task_update(
        &st,
        &worker,
        TaskUpdateReq {
            task_id: "t-new".into(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(goal_steps(&st, &auto_id).unwrap().is_empty());
    assert_eq!(all_goals(&st).len(), goal_count_before);

    // 8. Real `replay_after_cursor()` over un-replayed backend commits (after_cursor == 0).
    let backend = Arc::new(MemoryBackend::new());
    backend
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("g-pre".into()),
                    tags: vec!["goal".into(), "status:active".into()],
                    owner: "agent:lead".into(),
                    body: json!({"title": "Pre-existing"}),
                },
                CommitOp::PutNode {
                    id: Some("t-replay-new".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: "agent:lead".into(),
                    body: json!({"title": "Replay new", "goal_id": "new"}),
                },
                CommitOp::PutNode {
                    id: Some("t-replay-pin".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: "agent:lead".into(),
                    body: json!({"title": "Replay pin", "goal_id": "g-pre"}),
                },
                CommitOp::PutNode {
                    id: Some("t-replay-human".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: "human:alice".into(),
                    body: json!({"title": "Replay human"}),
                },
                CommitOp::PutNode {
                    id: Some("t-replay-none".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: "agent:lead".into(),
                    body: json!({"title": "Replay none", "goal_id": "none"}),
                },
            ],
        )
        .unwrap();
    assert_eq!(backend.after_cursor().unwrap(), 0);
    let replay_store = Store::from_backend(backend);
    configure_swarm_store(&replay_store);
    replay_store.install_hook_plugin(&GoalSync::default()).unwrap();
    let replayed = replay_store.replay_after_cursor().await.unwrap();
    assert_eq!(replayed, 5);
    assert_eq!(
        goal_steps(&replay_store, &auto_goal_id("t-replay-new")).unwrap(),
        vec!["t-replay-new"]
    );
    assert_eq!(goal_steps(&replay_store, "g-pre").unwrap(), vec!["t-replay-pin"]);
    assert_eq!(
        goal_steps(&replay_store, &auto_goal_id("t-replay-human")).unwrap(),
        vec!["t-replay-human"]
    );
    assert!(replay_store
        .edge_list_kind(Some("t-replay-none"), None, Some(EDGE_KIND_STEP_OF))
        .unwrap()
        .is_empty());
    // Second `replay_after_cursor()` + manual re-dispatch of the 5 events changes nothing.
    let head = replay_store.head_seq().unwrap();
    assert_eq!(replay_store.replay_after_cursor().await.unwrap(), 0);
    for ev in replay_store.events_since(0, Some(5)).unwrap() {
        replay_store
            .dispatch_store_event(Event::new(EVENT_STORE_COMMIT_AFTER, json!(ev)))
            .await
            .unwrap();
    }
    assert_eq!(replay_store.head_seq().unwrap(), head);
    assert_eq!(all_goals(&replay_store).len(), 3);

    // Task ID containing query delimiter characters binds & replays safely in `GoalSync` without
    // query injection (tested on standalone `GoalSync` because pre-existing `wake_router` does not
    // escape `&` in `edges?` queries).
    put_node(
        &replay_store,
        &lead,
        "t&x=1",
        &["task", "status:todo"],
        json!({"title": "Weird id", "goal_id": "new"}),
    )
    .unwrap();
    assert_eq!(goal_steps(&replay_store, &auto_goal_id("t&x=1")).unwrap(), vec!["t&x=1"]);
    let weird_head = replay_store.head_seq().unwrap();
    for ev in replay_store.events_since(head, Some(20)).unwrap() {
        replay_store
            .dispatch_store_event(Event::new(EVENT_STORE_COMMIT_AFTER, json!(ev)))
            .await
            .unwrap();
    }
    assert_eq!(replay_store.head_seq().unwrap(), weird_head);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn allow_unbound_authz_strictly_gated_to_lead_or_owner() {
    let st = hooked_store(&swarm_with_goal_sync());
    let alice = human("alice"); // single-user board owner (no explicit non-owner role tag)
    let boss = human("boss");
    let viewer = human("viewer");
    let lead = agent("lead");
    let lead_ch = agent("lead-ui");
    let worker = agent("w1");
    let reviewer = agent("rev1");
    let pm = agent("pm");
    let anon = agent("anon");

    register_actor(&st, &alice, "human:boss", &["owner"], &[]);
    register_actor(&st, &alice, "human:viewer", &["viewer"], &[]);
    register_actor(&st, &alice, "agent:lead", &["lead"], &[]);
    register_actor(&st, &alice, "agent:w1", &["worker"], &[]);
    register_actor(&st, &alice, "agent:rev1", &["reviewer"], &[]);
    register_actor(&st, &alice, "agent:pm", &["program_manager"], &[]);
    put_node(&st, &alice, "channel:main", &["channel", "channel-kind:agent"], json!({})).unwrap();
    st.edge_put_kind(&lead_ch, "agent:lead-ui", &Handle::Node("channel:main".into()), EDGE_LEADS)
        .unwrap();
    put_node(&st, &alice, "ask-1", &["message", "channel:main"], json!({"text": "fix button"}))
        .unwrap();

    // Non-lead/non-owner callers are rejected with `PermissionDenied` on human-originated tasks
    // for `goal_id = "none"` both with and without `allow_unbound = true`.
    for caller in [&worker, &reviewer, &pm, &anon, &viewer] {
        for allow_unbound in [false, true] {
            let err = task_create(
                &st,
                caller,
                TaskCreateReq {
                    title: "Try unbound".into(),
                    thread_id: Some("ask-1".into()),
                    goal_id: Some("none".into()),
                    allow_unbound,
                    ..Default::default()
                },
            )
            .unwrap_err();
            assert!(
                matches!(err, CommitError::PermissionDenied(_)),
                "expected PermissionDenied for {} (allow_unbound={allow_unbound}), got {err:?}",
                caller.principal
            );
        }
    }

    // Tool-level `task_create` also surfaces `"PermissionDenied: ..."`.
    let tool_err = invoke_tool(
        &st,
        &worker,
        "task_create",
        json!({
            "title": "Tool unbound",
            "thread_id": "ask-1",
            "goal_id": "none",
            "allow_unbound": true,
        }),
    )
    .await
    .unwrap_err();
    assert!(tool_err.contains("permission denied:"), "{tool_err}");

    // Direct `GoalSync::check_commit` returns typed `GoalSyncError::PermissionDenied`.
    let sf = st.scoped_state_fn("store");
    let direct = GoalSync::default()
        .check_commit(
            "agent:w1",
            &[CommitOp::PutNode {
                id: Some("t-direct".into()),
                tags: vec!["task".into(), "origin:human".into()],
                owner: "agent:w1".into(),
                body: json!({"title": "x", "goal_id": "none", "allow_unbound": true}),
            }],
            &sf,
        )
        .await
        .unwrap_err();
    assert!(matches!(direct, GoalSyncError::PermissionDenied { .. }), "{direct:?}");

    // Worker passing `allow_unbound = true` on a non-human task is also denied.
    assert!(matches!(
        task_create(
            &st,
            &worker,
            TaskCreateReq {
                title: "Worker override".into(),
                goal_id: Some("none".into()),
                allow_unbound: true,
                ..Default::default()
            },
        ),
        Err(CommitError::PermissionDenied(_))
    ));

    // Same-batch `leads` self-bind cannot elevate `agent:anon` to pass `allow_unbound = true`.
    let escalate_err = st
        .commit_as(
            &anon,
            &[],
            &[
                CommitOp::PutEdge {
                    actor: anon.principal.clone(),
                    src: anon.principal.clone(),
                    dst: Handle::Node("channel:fresh".into()),
                    kind: Some(EDGE_LEADS.into()),
                },
                CommitOp::PutNode {
                    id: Some("t-esc".into()),
                    tags: vec!["task".into(), "channel:fresh".into()],
                    owner: anon.principal.clone(),
                    body: json!({
                        "title": "Escalate",
                        "requested_by": "human:alice",
                        "goal_id": "none",
                        "allow_unbound": true,
                    }),
                },
            ],
        )
        .unwrap_err();
    assert!(
        matches!(escalate_err, CommitError::Vetoed { ref func, ref reason }
            if func == GOAL_SYNC_NAME && reason.starts_with("permission denied: goal_sync: ")),
        "{escalate_err:?}"
    );

    // Stripping `origin:human` on an existing task in the same commit as `goal_id = "none"` is denied.
    put_node(
        &st,
        &worker,
        "t-orig-h",
        &["task", "origin:human", "status:todo"],
        json!({"title": "Human tagged"}),
    )
    .unwrap();
    let strip_err = put_node(
        &st,
        &worker,
        "t-orig-h",
        &["task", "status:todo"],
        json!({"title": "Human tagged", "goal_id": "none"}),
    )
    .unwrap_err();
    assert!(
        matches!(strip_err, CommitError::Vetoed { ref func, ref reason }
            if func == GOAL_SYNC_NAME && reason.starts_with("permission denied: goal_sync: ")),
        "{strip_err:?}"
    );

    // Promoting an existing human-owned non-task node carrying `goal_id = "none"` to `task`
    // is also denied for a non-lead/non-owner caller.
    put_node(
        &st,
        &alice,
        "note-h-none",
        &["note"],
        json!({"title": "Human note", "goal_id": "none"}),
    )
    .unwrap();
    let promote_err = st
        .commit_as(
            &worker,
            &[],
            &[CommitOp::AddTags {
                id: "note-h-none".into(),
                tags: vec!["task".into()],
                actor: worker.principal.clone(),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(promote_err, CommitError::Vetoed { ref func, ref reason }
            if func == GOAL_SYNC_NAME && reason.starts_with("permission denied: goal_sync: ")),
        "{promote_err:?}"
    );

    // Lead and human board owners: rejected WITHOUT `allow_unbound`, allowed WITH `allow_unbound`.
    let goals_before = all_goals(&st).len();
    for (idx, caller) in [&alice, &boss, &lead, &lead_ch].into_iter().enumerate() {
        let missing_flag = task_create(
            &st,
            caller,
            TaskCreateReq {
                title: "Forgot flag".into(),
                thread_id: Some("ask-1".into()),
                goal_id: Some("none".into()),
                allow_unbound: false,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(missing_flag, CommitError::Vetoed { ref func, ref reason }
                if func == GOAL_SYNC_NAME && reason.contains("allow_unbound=true")),
            "{}: {missing_flag:?}",
            caller.principal
        );

        let tid = format!("t-unbound-{idx}");
        task_create(
            &st,
            caller,
            TaskCreateReq {
                id: Some(tid.clone()),
                title: "Approved unbound".into(),
                thread_id: Some("ask-1".into()),
                goal_id: Some("none".into()),
                allow_unbound: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(st.edge_list_kind(Some(&tid), None, Some(EDGE_KIND_STEP_OF)).unwrap().is_empty());
    }
    assert_eq!(all_goals(&st).len(), goals_before);

    // Worker CAN update an already-unbound human task created by a lead/owner.
    let updated = task_update(
        &st,
        &worker,
        TaskUpdateReq {
            task_id: "t-unbound-2".into(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(updated.task.has_tag("status:in_progress"));

    // Spoofed substring in a missing goal ID must NOT be misclassified as `PermissionDenied`.
    let spoof = task_create(
        &st,
        &worker,
        TaskCreateReq {
            title: "Spoof".into(),
            goal_id: Some("missing-goal-permission-denied".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(spoof, CommitError::Vetoed { .. }), "{spoof:?}");

    // Missing `StateFn` on `store.commit.before` fails closed.
    let mut ctx = Context::new();
    GoalSync::default().register(&mut ctx).unwrap();
    let f = ctx.funcs.first().unwrap().clone();
    let err = f
        .invoke(
            Input::new(
                GOAL_SYNC_NAME,
                Event::new(EVENT_STORE_COMMIT_BEFORE, json!({"caller": "agent:w1", "ops": []})),
                1,
            ),
            None,
        )
        .await
        .unwrap_err();
    assert!(err.contains("fail-closed"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cron_tick_freshness_sweep_trusted_clock_cooldown_and_rate_limits() {
    let t0 = 1_000_000_000i64;
    let mut cfg = GoalSync::default();
    cfg.stale_after_ms = 60_000;
    cfg.nudge_cooldown_ms = 300_000;
    let (st, clock) = clocked_store(t0, cfg);
    let alice = human("alice");
    let lead = agent("lead");

    // 1. No deliverable recipients -> zero nudges and zero state/budget consumed.
    goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-no-recip".into()),
            title: Some("Orphan".into()),
            ..Default::default()
        },
    )
    .unwrap();
    clock.store(t0 + 120_000, Ordering::SeqCst);
    let before = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({}))).await.unwrap();
    assert!(nudge_events_since(&st, before).is_empty());
    assert!(st.node_get(&format!("state:store:{STATE_GOAL_SYNC_NUDGES}")).unwrap().is_none());

    // 2. Register PMs & leads to test routing precedence, status filtering, step freshness, and
    //    untrusted `cron.tick` payload `now_ms` (both future and past spoofs).
    clock.store(t0 + 200_000, Ordering::SeqCst);
    register_actor(&st, &alice, "agent:lead", &["lead"], &[]);
    register_actor(&st, &alice, "agent:pm-board", &["program_manager"], &[]);
    register_actor(&st, &alice, "agent:pm-ui", &["program_manager"], &["channel:ui"]);
    register_actor(&st, &alice, "agent:owner-on", &["lead"], &[]);
    register_actor(&st, &alice, "agent:owner-off", &["lead"], &[]);
    mark_actor_offline(&st, "owner-off");

    // Archive `g-no-recip` so it stays out of the routing assertions below.
    goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-no-recip".into()),
            status: Some(GoalStatus::Archived),
            ..Default::default()
        },
    )
    .unwrap();

    // Fresh goals created at `t0 + 200_000`.
    goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-owned".into()),
            title: Some("Owned".into()),
            owner: Some("agent:owner-on".into()),
            channel: Some("ui".into()),
            ..Default::default()
        },
    )
    .unwrap();
    goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-off-owner".into()),
            title: Some("Offline owner".into()),
            owner: Some("agent:owner-off".into()),
            channel: Some("ui".into()),
            ..Default::default()
        },
    )
    .unwrap();
    goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-board".into()),
            title: Some("Board goal".into()),
            channel: Some("core".into()),
            ..Default::default()
        },
    )
    .unwrap();
    // Spoofed `body.updated_at_ms = i64::MAX` must NOT hide staleness.
    put_node(
        &st,
        &lead,
        "g-spoof-ts",
        &["goal", "status:active"],
        json!({"title": "Spoofed ts", "status": "active", "updated_at_ms": i64::MAX}),
    )
    .unwrap();
    // Non-active statuses must NEVER be nudged.
    for (id, status) in [
        ("g-wait", GoalStatus::WaitingOnHuman),
        ("g-ship", GoalStatus::Shipped),
        ("g-arch", GoalStatus::Archived),
    ] {
        goal_upsert(
            &st,
            &lead,
            GoalUpsertReq {
                id: Some(id.into()),
                title: Some(id.into()),
                status: Some(status),
                ..Default::default()
            },
        )
        .unwrap();
    }
    // Goal kept fresh by a recently updated `step_of` task.
    task_create(
        &st,
        &lead,
        TaskCreateReq { id: Some("t-fresh".into()), title: "Active step".into(), ..Default::default() },
    )
    .unwrap();
    goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-fresh-step".into()),
            title: Some("Has active step".into()),
            add_steps: vec!["t-fresh".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // Untrusted future `now_ms` while trusted clock says goals are fresh -> 0 nudges!
    let before = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({"now_ms": i64::MAX})))
        .await
        .unwrap();
    assert!(nudge_events_since(&st, before).is_empty());
    assert!(wake_events_since(&st, before).is_empty());

    // Touch `t-fresh` at `t0 + 250_000`, then advance trusted clock to `t0 + 260_000` (60s stale
    // for the 4 untouched active goals, only 10s since `t-fresh` moved).
    clock.store(t0 + 250_000, Ordering::SeqCst);
    task_update(
        &st,
        &lead,
        TaskUpdateReq {
            task_id: "t-fresh".into(),
            active_form: Some("Working".into()),
            ..Default::default()
        },
    )
    .unwrap();
    clock.store(t0 + 260_000, Ordering::SeqCst);

    // Untrusted past `now_ms: 0` is ignored -> all 4 stale active goals are nudged!
    let before = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({"now_ms": 0}))).await.unwrap();
    let nudges = nudge_events_since(&st, before);
    let wakes = wake_events_since(&st, before);
    assert_eq!(nudges.len(), 4, "{nudges:?}");
    assert_eq!(wakes.len(), 4, "{wakes:?}");
    let routed: Vec<(&str, &str)> =
        nudges.iter().map(|e| (e.target.as_str(), e.payload["target"].as_str().unwrap())).collect();
    assert_eq!(
        routed,
        vec![
            ("g-board", "agent:pm-board"),
            ("g-off-owner", "agent:pm-board"),
            ("g-owned", "agent:owner-on"),
            ("g-spoof-ts", "agent:pm-board"),
        ]
    );
    // `trace.goal_nudge` appears in the goal's `StoreEvent` timeline.
    assert!(goal_timeline(&st, "g-owned", 0, None)
        .unwrap()
        .iter()
        .any(|e| e.kind == EVENT_TRACE_GOAL_NUDGE));

    // Cooldown: re-ticking at `t0 + 260_000 + 299_999` (and backward clock jump) does NOT re-nudge
    // the 4 already-nudged goals (only `g-fresh-step` becomes stale and gets nudged once).
    clock.store(t0 + 260_000 - 1_000, Ordering::SeqCst);
    let before = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({}))).await.unwrap();
    assert!(nudge_events_since(&st, before).is_empty());

    clock.store(t0 + 559_999, Ordering::SeqCst);
    let before = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({}))).await.unwrap();
    let mid: Vec<String> = nudge_events_since(&st, before).into_iter().map(|e| e.target).collect();
    assert_eq!(mid, vec!["g-fresh-step"]);

    // Once cooldown (300_000ms) elapses at `t0 + 560_000`, the 4 goals are nudged again.
    clock.store(t0 + 560_000, Ordering::SeqCst);
    let before = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({}))).await.unwrap();
    assert_eq!(nudge_events_since(&st, before).len(), 4);

    // 3. Fallback when NO `program_manager` is online: channel `leads` edge -> `role:lead`.
    let mut fb_cfg = GoalSync::default();
    fb_cfg.stale_after_ms = 1_000;
    let (fb_st, fb_clock) = clocked_store(t0, fb_cfg);
    register_actor(&fb_st, &alice, "agent:lead", &["lead"], &[]);
    register_actor(&fb_st, &alice, "agent:lead-net", &["lead"], &[]);
    fb_st
        .edge_put_kind(
            &agent("lead-net"),
            "agent:lead-net",
            &Handle::Node("channel:net".into()),
            EDGE_LEADS,
        )
        .unwrap();
    put_node(
        &fb_st,
        &lead,
        "g-net",
        &["goal", "status:active", "channel:net"],
        json!({"title": "Net", "status": "active", "channel": "net"}),
    )
    .unwrap();
    goal_upsert(
        &fb_st,
        &lead,
        GoalUpsertReq {
            id: Some("g-misc".into()),
            title: Some("Misc".into()),
            channel: Some("misc".into()),
            ..Default::default()
        },
    )
    .unwrap();
    fb_clock.store(t0 + 5_000, Ordering::SeqCst);
    let before = fb_st.head_seq().unwrap();
    fb_st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({}))).await.unwrap();
    let fb_routed: Vec<(String, String)> = nudge_events_since(&fb_st, before)
        .into_iter()
        .map(|e| (e.target, e.payload["target"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(
        fb_routed,
        vec![("g-misc".into(), "agent:lead".into()), ("g-net".into(), "agent:lead-net".into()),]
    );

    // 4. Hard rate limits: `<= 5` per sweep and `<= 20` per rolling 10-minute window.
    let mut rl_cfg = GoalSync::default();
    rl_cfg.stale_after_ms = 1_000;
    rl_cfg.nudge_cooldown_ms = 3_600_000;
    let (rl_st, rl_clock) = clocked_store(t0, rl_cfg);
    register_actor(&rl_st, &alice, "agent:pm", &["program_manager"], &[]);
    for i in 0..25 {
        rl_clock.store(t0 + i, Ordering::SeqCst);
        goal_upsert(
            &rl_st,
            &lead,
            GoalUpsertReq {
                id: Some(format!("g-{i:02}")),
                title: Some(format!("Goal {i}")),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let sweep_base = t0 + 10_000;
    let mut total = 0usize;
    for round in 0..4i64 {
        rl_clock.store(sweep_base + round * 10_000, Ordering::SeqCst);
        let before = rl_st.head_seq().unwrap();
        rl_st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({}))).await.unwrap();
        let got: Vec<String> =
            nudge_events_since(&rl_st, before).into_iter().map(|e| e.target).collect();
        assert_eq!(got.len(), MAX_NUDGES_PER_SWEEP);
        let expected: Vec<String> =
            ((round as usize * 5)..(round as usize * 5 + 5)).map(|i| format!("g-{i:02}")).collect();
        assert_eq!(got, expected, "stalest-first ordering on round {round}");
        total += got.len();
    }
    assert_eq!(total, MAX_NUDGES_PER_WINDOW);

    // 5th sweep inside 10m window, backward clock jump, and 1ms before window expiry -> all 0!
    for ts in [sweep_base + 40_000, sweep_base + 5_000, sweep_base + NUDGE_RATE_WINDOW_MS - 1] {
        rl_clock.store(ts, Ordering::SeqCst);
        let before = rl_st.head_seq().unwrap();
        rl_st
            .dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({"now_ms": i64::MAX})))
            .await
            .unwrap();
        assert!(nudge_events_since(&rl_st, before).is_empty(), "expected 0 nudges at ts={ts}");
    }

    // At `sweep_base + 10m`, the first 5 expire from the rolling window -> remaining 5 nudged.
    rl_clock.store(sweep_base + NUDGE_RATE_WINDOW_MS, Ordering::SeqCst);
    let before = rl_st.head_seq().unwrap();
    rl_st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({}))).await.unwrap();
    let final_got: Vec<String> =
        nudge_events_since(&rl_st, before).into_iter().map(|e| e.target).collect();
    assert_eq!(final_got, vec!["g-20", "g-21", "g-22", "g-23", "g-24"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_validation_manifest_contract_and_inproc_disable() {
    assert!(SWARM_STORE_GROUPS.contains(&GOAL_SYNC_NAME));
    assert!(SWARM_DOMAIN_TOOL_NAMES.contains(&"goal_upsert"));

    for bad in [
        json!({"goal_sync": {"unknown_key": true}}),
        json!({"goal_sync": {"stale_after_ms": 0}}),
        json!({"goal_sync": {"stale_after_ms": -5}}),
        json!({"goal_sync": {"nudge_cooldown_ms": 0}}),
        json!({"goal_sync": {"max_nudges_per_sweep": 6}}),
        json!({"goal_sync": {"max_nudges_per_window": 21}}),
        json!({"goal_sync": {"enabled": false, "stale_after_ms": 0}}),
        json!({"goal_sync": {"enabled": false, "max_nudges_per_sweep": 99}}),
    ] {
        assert!(Swarm::from_config_value(&bad).is_err(), "expected config rejection for {bad}");
    }

    // Manifest preserves all 16 swarm domain tools (incl. `set_waiting_on`) and declares `goal_sync`
    // + `goal_upsert` cleanly.
    let manifest: PluginManifest = toml::from_str(&raw_plugin_toml()).unwrap();
    let mut got_tools: Vec<&str> = manifest.tools.iter().map(|t| t.name.as_str()).collect();
    let mut want_tools: Vec<&str> = SWARM_DOMAIN_TOOL_NAMES.to_vec();
    got_tools.sort_unstable();
    want_tools.sort_unstable();
    assert_eq!(got_tools.len(), 13);
    assert_eq!(got_tools, want_tools);
    assert_eq!(
        got_tools,
        vec![
            "channel_subscribe",
            "channel_unsubscribe",
            "goal_upsert",
            "node_merge",
            "node_readiness",
            "set_waiting_on",
            "store_branch_lineage",
            "store_conversation",
            "store_fork",
            "store_react",
            "store_reply",
            "tags_merge",
            "tags_similar",
        ]
    );
    assert!(manifest.groups.iter().any(|g| g.name == CHANNEL_POLICY_NAME));
    assert!(manifest.groups.iter().any(|g| g.name == "review_gate"));
    let gs = manifest.groups.iter().find(|g| g.name == GOAL_SYNC_NAME).expect("goal_sync group");
    assert_eq!(gs.scope.as_deref(), Some("store"));
    assert_eq!(gs.on, vec!["store.commit.before", "store.commit.after", "cron.tick"]);
    let schema = gs.config_schema.as_ref().expect("goal_sync config_schema");
    assert_eq!(schema["additionalProperties"], json!(false));
    for key in ["stale_after_ms", "nudge_cooldown_ms", "max_nudges_per_sweep", "max_nudges_per_window"] {
        assert!(schema["properties"].get(key).is_some(), "missing goal_sync.{key}");
    }
    let tool = manifest.tools.iter().find(|t| t.name == "goal_upsert").expect("goal_upsert tool");
    assert_eq!(tool.door.as_deref(), Some(DoorClass::TwoWay.as_str()));
    assert_eq!(tool.parameters["additionalProperties"], json!(false));

    // ContractGraph is strict-clean and `goal_sync` disables as a standalone leaf policy.
    let st_on = hooked_store(&swarm_with_all_legacy_groups());
    st_on.install_hook_plugin(&impromptu_tasks::TaskDag::default()).unwrap();
    let cg = impromptu_services::ContractGraph::from_context(
        st_on.hooks_context_snapshot().expect("hooks").as_ref(),
        impromptu_services::EntityScope::Store,
    );
    assert!(cg.check().is_clean(), "{:#?}", cg.check().findings);
    let impact = cg
        .simulate_group_toggle(impromptu_services::EntityScope::Store, GOAL_SYNC_NAME, false)
        .unwrap();
    assert!(!impact.requires_confirmation(), "{impact:#?}");
    assert_eq!(impact.connected_group, vec![GOAL_SYNC_NAME.to_string()]);

    // Disabling `goal_sync` (via `enabled = false` or `Swarm.disabled`) leaves `task_create` and
    // `goal_upsert` fully operational while keeping `review_gate` active.
    let mut off_cfg = GoalSync::default();
    off_cfg.enabled = false;
    for swarm in [
        Swarm { goal_sync: off_cfg, ..Swarm::default() },
        Swarm { disabled: vec![GOAL_SYNC_NAME.into()], ..Swarm::default() },
    ] {
        let st = hooked_store(&swarm);
        let alice = human("alice");
        let worker = agent("w1");
        put_node(&st, &alice, "ask-off", &["message"], json!({"text": "hi"})).unwrap();
        task_create(
            &st,
            &worker,
            TaskCreateReq {
                id: Some("t-off".into()),
                title: "Unbound while off".into(),
                thread_id: Some("ask-off".into()),
                goal_id: Some("none".into()),
                allow_unbound: true,
                required_approvals: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        task_create(
            &st,
            &alice,
            TaskCreateReq {
                id: Some("t-no-auto".into()),
                title: "No auto-bind while off".into(),
                goal_id: Some("new".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(all_goals(&st).is_empty());

        let tool_out = invoke_tool(
            &st,
            &worker,
            "goal_upsert",
            json!({"title": "Manual goal", "add_steps": ["t-off"]}),
        )
        .await
        .unwrap();
        assert_eq!(tool_out["goal"]["id"], json!("goal-1"));
        assert_eq!(goal_steps(&st, "goal-1").unwrap(), vec!["t-off"]);

        // `review_gate` stays active.
        assert!(st
            .edge_put_kind(&worker, "agent:w1", &Handle::Node("t-off".into()), EDGE_KIND_APPROVES)
            .is_err());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_impromptu_swarm_goal_sync_live_config_reload_and_trusted_clock() {
    let dir = tempfile::tempdir().unwrap();
    let plug_dir = write_oop_plugin_dir(dir.path());
    let cfg_path = dir.path().join("config.toml");

    // 1. Start OOP `impromptu-swarm` with `[plugins.goal_sync] enabled = false`.
    write_oop_config(&cfg_path, &plug_dir, "[plugins.goal_sync]\nenabled = false");
    let st = in_memory_store();
    configure_swarm_store(&st);
    let hooks = st.hooks().expect("StoreHooks");
    assert_eq!(
        hooks.load_oop_store_plugins(Some(&cfg_path), &[], HostContext::default()).await.unwrap(),
        1
    );

    let alice = human("alice");
    let lead = agent("lead");
    let worker = agent("w1");
    register_actor(&st, &alice, "agent:lead", &["lead"], &[]);
    register_actor(&st, &alice, "agent:pm", &["program_manager"], &[]);
    register_actor(&st, &alice, "agent:w1", &["worker"], &[]);
    put_node(&st, &alice, "ask-oop", &["message", "channel:work"], json!({"text": "build it"}))
        .unwrap();

    task_create(
        &st,
        &worker,
        TaskCreateReq {
            id: Some("t-oop-off".into()),
            title: "Allowed while disabled".into(),
            thread_id: Some("ask-oop".into()),
            goal_id: Some("none".into()),
            allow_unbound: true,
            ..Default::default()
        },
    )
    .unwrap();
    let manual = goal_upsert(
        &st,
        &worker,
        GoalUpsertReq {
            id: Some("g-oop-manual".into()),
            title: Some("Manual while disabled".into()),
            add_steps: vec!["t-oop-off".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(manual.steps, vec!["t-oop-off"]);

    // 2. Live `config/reload` enabling `goal_sync` (24h stale threshold).
    write_oop_config(
        &cfg_path,
        &plug_dir,
        "[plugins.actor_liveness]\nenabled = false\n\n[plugins.goal_sync]\nenabled = true\nstale_after_ms = 86400000",
    );
    assert_eq!(hooks.reload_oop_configs(&cfg_path).await.unwrap(), 1);

    let denied = task_create(
        &st,
        &worker,
        TaskCreateReq {
            title: "Denied over OOP".into(),
            thread_id: Some("ask-oop".into()),
            goal_id: Some("none".into()),
            allow_unbound: true,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(denied, CommitError::PermissionDenied(_)), "got {denied:?}");

    task_create(
        &st,
        &lead,
        TaskCreateReq {
            id: Some("t-oop-new".into()),
            title: "Auto-bound over OOP".into(),
            channel: Some("work".into()),
            goal_id: Some("new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(goal_steps(&st, &auto_goal_id("t-oop-new")).unwrap(), vec!["t-oop-new"]);

    // Explicit pin + raw `DeleteEdge` detachment stays detached over OOP (exercises
    // `swarm.goal_sync.pin.*` state glob reads/writes across the OOP boundary).
    task_create(
        &st,
        &lead,
        TaskCreateReq {
            id: Some("t-oop-pin".into()),
            title: "Pinned over OOP".into(),
            channel: Some("work".into()),
            goal_id: Some("g-oop-manual".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(goal_steps(&st, "g-oop-manual").unwrap(), vec!["t-oop-off", "t-oop-pin"]);
    st.commit_as(
        &lead,
        &[],
        &[CommitOp::DeleteEdge {
            actor: lead.principal.clone(),
            src: "t-oop-pin".into(),
            dst: Handle::Node("g-oop-manual".into()),
            kind: Some(EDGE_KIND_STEP_OF.into()),
        }],
    )
    .unwrap();
    task_update(
        &st,
        &worker,
        TaskUpdateReq {
            task_id: "t-oop-pin".into(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(goal_steps(&st, "g-oop-manual").unwrap(), vec!["t-oop-off"]);

    // Spoofed future `now_ms` over OOP must NOT trigger nudges when `stale_after_ms = 24h`.
    let before = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({"now_ms": i64::MAX})))
        .await
        .unwrap();
    assert!(nudge_events_since(&st, before).is_empty());

    // 3. Invalid live `config/reload` fails closed and keeps `goal_sync` enforced.
    write_oop_config(
        &cfg_path,
        &plug_dir,
        "[plugins.goal_sync]\nenabled = true\nmax_nudges_per_sweep = 6",
    );
    assert!(hooks.reload_oop_configs(&cfg_path).await.is_err());
    assert!(matches!(
        task_create(
            &st,
            &worker,
            TaskCreateReq {
                title: "Still denied".into(),
                thread_id: Some("ask-oop".into()),
                goal_id: Some("none".into()),
                allow_unbound: true,
                ..Default::default()
            },
        ),
        Err(CommitError::PermissionDenied(_))
    ));

    // 4. Reload with `stale_after_ms = 1` + spoofed past `now_ms: 0` still nudges via trusted clock.
    write_oop_config(
        &cfg_path,
        &plug_dir,
        "[plugins.actor_liveness]\nenabled = false\n\n[plugins.goal_sync]\nenabled = true\nstale_after_ms = 1",
    );
    assert_eq!(hooks.reload_oop_configs(&cfg_path).await.unwrap(), 1);
    tokio::time::sleep(Duration::from_millis(15)).await;
    let before = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({"now_ms": 0}))).await.unwrap();
    let nudges = nudge_events_since(&st, before);
    assert_eq!(nudges.len(), 2, "{nudges:?}");
    assert!(nudges.iter().all(|e| e.payload["target"] == json!("agent:pm")));

    // 5. Live `config/reload` disabling `goal_sync` restores unopinionated `task_create` + `goal_upsert`.
    write_oop_config(&cfg_path, &plug_dir, "[plugins.goal_sync]\nenabled = false");
    assert_eq!(hooks.reload_oop_configs(&cfg_path).await.unwrap(), 1);
    task_create(
        &st,
        &worker,
        TaskCreateReq {
            id: Some("t-oop-off-2".into()),
            title: "Allowed again".into(),
            thread_id: Some("ask-oop".into()),
            goal_id: Some("none".into()),
            allow_unbound: true,
            ..Default::default()
        },
    )
    .unwrap();
    let updated = goal_upsert(
        &st,
        &worker,
        GoalUpsertReq {
            id: Some("g-oop-manual".into()),
            status: Some(GoalStatus::Shipped),
            add_steps: vec!["t-oop-off-2".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(updated.status, GoalStatus::Shipped);
    assert_eq!(updated.steps, vec!["t-oop-off", "t-oop-off-2"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leads_channel_scope_nested_threads_pin_detach_and_omitted_goal_allow_unbound() {
    let st = hooked_store(&swarm_with_goal_sync());
    let alice = human("alice");
    let lead = agent("lead");
    let lead_ui = agent("lead-ui");
    let scratch = agent("scratch");
    let anon = agent("anon");
    let worker = agent("w1");

    register_actor(&st, &alice, "agent:lead", &["lead"], &[]);
    register_actor(&st, &alice, "agent:w1", &["worker"], &[]);
    put_node(&st, &alice, "channel:main", &["channel", "channel-kind:agent"], json!({})).unwrap();
    put_node(&st, &alice, "channel:scratch", &["channel", "channel-kind:agent"], json!({}))
        .unwrap();
    st.edge_put_kind(&lead_ui, "agent:lead-ui", &Handle::Node("channel:main".into()), EDGE_LEADS)
        .unwrap();
    put_node(&st, &alice, "ask-ui", &["message", "channel:main"], json!({"text": "ui ask"}))
        .unwrap();
    put_node(
        &st,
        &alice,
        "ask-scratch",
        &["message", "channel:scratch"],
        json!({"text": "scratch ask"}),
    )
    .unwrap();

    // 1a. 2-commit escalation via non-channel `leads` edge (`dst = node:dummy`) is denied even
    //     though `ChannelPolicy` allows non-`channel:` `leads` targets in commit #1.
    st.edge_put_kind(&anon, "agent:anon", &Handle::Node("dummy".into()), EDGE_LEADS).unwrap();
    for goal_id in [Some("none".to_string()), None] {
        let err = task_create(
            &st,
            &anon,
            TaskCreateReq {
                title: "Dummy leads escalation".into(),
                thread_id: Some("ask-ui".into()),
                goal_id,
                allow_unbound: true,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, CommitError::PermissionDenied(_)), "got {err:?}");
    }

    // 1b. Cross-channel `leads` edge (`node:channel:scratch`) cannot pass `allow_unbound` on
    //     `channel:main`, while `lead-ui` bound to `channel:main` succeeds.
    st.edge_put_kind(
        &scratch,
        "agent:scratch",
        &Handle::Node("channel:scratch".into()),
        EDGE_LEADS,
    )
    .unwrap();
    let spoof_ch_err = task_create(
        &st,
        &scratch,
        TaskCreateReq {
            title: "Cross-channel spoof".into(),
            channel: Some("scratch".into()),
            thread_id: Some("ask-ui".into()),
            goal_id: Some("none".into()),
            allow_unbound: true,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(spoof_ch_err, CommitError::Vetoed { .. } | CommitError::PermissionDenied(_)),
        "got {spoof_ch_err:?}"
    );
    task_create(
        &st,
        &lead_ui,
        TaskCreateReq {
            id: Some("t-scratch-ok".into()),
            title: "Own channel unbound".into(),
            channel: Some("main".into()),
            thread_id: Some("ask-ui".into()),
            goal_id: Some("none".into()),
            allow_unbound: true,
            ..Default::default()
        },
    )
    .unwrap();

    // Also verify standalone `GoalSync` (with `ChannelPolicy` disabled) rejects omitted-channel
    // cross-channel threads, unchanneled tasks, and non-canonical `node:channel:UI` `leads` edges
    // directly with `CommitError::PermissionDenied`.
    let solo = in_memory_store();
    configure_swarm_store(&solo);
    solo.install_hook_plugin(&GoalSync::default()).unwrap();
    put_node(&solo, &alice, "ask-ui", &["message", "channel:ui"], json!({"text": "ui ask"}))
        .unwrap();
    solo.edge_put_kind(
        &scratch,
        "agent:scratch",
        &Handle::Node("channel:scratch".into()),
        EDGE_LEADS,
    )
    .unwrap();
    let upper = agent("upper");
    solo.edge_put_kind(&upper, "agent:upper", &Handle::Node("channel:UI".into()), EDGE_LEADS)
        .unwrap();
    for (caller, thread_id, channel, goal_id) in [
        (&scratch, Some("ask-ui"), None, Some("none")),
        (&scratch, Some("ask-ui"), None, None),
        (&scratch, Some("ask-ui"), Some("ui"), Some("none")),
        (&scratch, None, None, Some("none")),
        (&upper, Some("ask-ui"), Some("ui"), Some("none")),
    ] {
        let err = task_create(
            &solo,
            caller,
            TaskCreateReq {
                title: "Scoped leads denial".into(),
                thread_id: thread_id.map(str::to_string),
                channel: channel.map(str::to_string),
                goal_id: goal_id.map(str::to_string),
                allow_unbound: true,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, CommitError::PermissionDenied(_)),
            "caller={} thread={thread_id:?} ch={channel:?} gid={goal_id:?}: {err:?}",
            caller.principal
        );
    }

    // 2. Nested 4-hop reply chain (`m0` human in `channel:main` -> `m1` -> `m2` -> `m3` -> `m4`,
    //    replies omit `channel:main`) plus a `thread_id` cycle guard.
    put_node(&st, &alice, "m0", &["message", "channel:main"], json!({"text": "root"})).unwrap();
    put_node(&st, &lead, "m1", &["message"], json!({"text": "r1", "thread_id": "m0"})).unwrap();
    put_node(&st, &worker, "m2", &["message"], json!({"text": "r2", "thread_id": "m1"})).unwrap();
    put_node(&st, &worker, "m3", &["message"], json!({"text": "r3", "thread_id": "m2"})).unwrap();
    put_node(&st, &lead, "m4", &["message"], json!({"text": "r4", "thread_id": "m3"})).unwrap();

    for allow_unbound in [false, true] {
        let err = task_create(
            &st,
            &worker,
            TaskCreateReq {
                title: "Deep unbound".into(),
                thread_id: Some("m4".into()),
                goal_id: Some("none".into()),
                allow_unbound,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, CommitError::PermissionDenied(_)), "allow={allow_unbound}: {err:?}");
    }
    // `lead_ui` owns `m0`'s `channel:main` across the 4-hop chain (whereas `scratch` is denied).
    assert!(matches!(
        task_create(
            &st,
            &scratch,
            TaskCreateReq {
                title: "Deep cross-channel".into(),
                channel: Some("scratch".into()),
                thread_id: Some("m4".into()),
                goal_id: Some("none".into()),
                allow_unbound: true,
                ..Default::default()
            },
        ),
        Err(CommitError::Vetoed { .. } | CommitError::PermissionDenied(_))
    ));
    task_create(
        &st,
        &lead_ui,
        TaskCreateReq {
            id: Some("t-deep-ui-unbound".into()),
            title: "Deep ui unbound".into(),
            channel: Some("main".into()),
            thread_id: Some("m4".into()),
            goal_id: Some("none".into()),
            allow_unbound: true,
            ..Default::default()
        },
    )
    .unwrap();
    // Omitted `goal_id` on 4-hop nested reply auto-binds a goal.
    task_create(
        &st,
        &lead,
        TaskCreateReq {
            id: Some("t-deep-auto".into()),
            title: "Deep auto-bind".into(),
            thread_id: Some("m4".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(goal_steps(&st, &auto_goal_id("t-deep-auto")).unwrap(), vec!["t-deep-auto"]);

    // Cycle in `thread_id` terminates cleanly.
    put_node(&st, &worker, "cyc-a", &["message"], json!({"text": "a", "thread_id": "cyc-b"}))
        .unwrap();
    put_node(&st, &worker, "cyc-b", &["message"], json!({"text": "b", "thread_id": "cyc-a"}))
        .unwrap();
    task_create(
        &st,
        &worker,
        TaskCreateReq {
            id: Some("t-cyc".into()),
            title: "Cyclic agent thread".into(),
            thread_id: Some("cyc-a".into()),
            goal_id: Some("none".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // 3. `allow_unbound: true` with omitted `goal_id` stays unbound for lead/owner (no auto-goal),
    //    and is rejected with `PermissionDenied` for workers.
    let goals_before_unbound = all_goals(&st).len();
    for (idx, caller) in [&lead, &alice].into_iter().enumerate() {
        let tid = format!("t-omit-unbound-{idx}");
        task_create(
            &st,
            caller,
            TaskCreateReq {
                id: Some(tid.clone()),
                title: "Omitted goal_id with allow_unbound".into(),
                thread_id: Some("ask-ui".into()),
                allow_unbound: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(st.edge_list_kind(Some(&tid), None, Some(EDGE_KIND_STEP_OF)).unwrap().is_empty());
        assert!(st.node_get(&auto_goal_id(&tid)).unwrap().is_none());
    }
    assert_eq!(all_goals(&st).len(), goals_before_unbound);
    assert!(matches!(
        task_create(
            &st,
            &worker,
            TaskCreateReq {
                title: "Worker omitted goal_id allow_unbound".into(),
                thread_id: Some("ask-ui".into()),
                allow_unbound: true,
                ..Default::default()
            },
        ),
        Err(CommitError::PermissionDenied(_))
    ));

    // 4. Explicit `Pin` detachment via `goal_upsert(remove_steps)` and raw `DeleteEdge` is never
    //    zombie-resurrected on `task_update`, `AddTags`, or stale `v1` replay; explicit re-pin works.
    goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-pin".into()),
            title: Some("Pin target".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let seq_before_pin = st.head_seq().unwrap();
    task_create(
        &st,
        &alice,
        TaskCreateReq {
            id: Some("t-pin-rm".into()),
            title: "Human pinned task".into(),
            goal_id: Some("g-pin".into()),
            ..Default::default()
        },
    )
    .unwrap();
    task_create(
        &st,
        &worker,
        TaskCreateReq {
            id: Some("t-pin-raw".into()),
            title: "Raw detached pinned task".into(),
            goal_id: Some("g-pin".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(goal_steps(&st, "g-pin").unwrap(), vec!["t-pin-raw", "t-pin-rm"]);
    let v1_events: Vec<StoreEvent> = st
        .events_since(seq_before_pin, Some(100))
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.kind == StoreEventKind::NodePut.as_str()
                && (e.target == "t-pin-rm" || e.target == "t-pin-raw")
                && e.payload.get("version").and_then(Value::as_u64) == Some(1)
        })
        .collect();
    assert_eq!(v1_events.len(), 2);

    // Detach `t-pin-rm` via `goal_upsert(remove_steps)` (also clears `body.goal_id`).
    goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-pin".into()),
            remove_steps: vec!["t-pin-rm".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(st.node_get("t-pin-rm").unwrap().unwrap().body.get("goal_id").is_none());

    // Detach `t-pin-raw` via raw `DeleteEdge` (leaves `body.goal_id == "g-pin"`).
    st.commit_as(
        &lead,
        &[],
        &[CommitOp::DeleteEdge {
            actor: lead.principal.clone(),
            src: "t-pin-raw".into(),
            dst: Handle::Node("g-pin".into()),
            kind: Some(EDGE_KIND_STEP_OF.into()),
        }],
    )
    .unwrap();
    assert_eq!(
        st.node_get("t-pin-raw").unwrap().unwrap().body.get("goal_id"),
        Some(&json!("g-pin"))
    );
    assert!(goal_steps(&st, "g-pin").unwrap().is_empty());

    let goals_before_mut = all_goals(&st).len();
    for tid in ["t-pin-rm", "t-pin-raw"] {
        task_update(
            &st,
            &worker,
            TaskUpdateReq {
                task_id: tid.into(),
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
        st.node_add_tags(&worker, tid, vec!["extra".into()], None).unwrap();
    }
    let head_before_replay = st.head_seq().unwrap();
    for ev in &v1_events {
        st.dispatch_store_event(Event::new(EVENT_STORE_COMMIT_AFTER, json!(ev))).await.unwrap();
    }
    assert!(goal_steps(&st, "g-pin").unwrap().is_empty());
    assert_eq!(all_goals(&st).len(), goals_before_mut, "stale v1 replay must not create auto-goal");
    assert_eq!(st.head_seq().unwrap(), head_before_replay);

    // Explicit re-pin after `goal_upsert(remove_steps)` re-attaches `t-pin-rm`.
    let cur = st.node_get("t-pin-rm").unwrap().unwrap();
    let mut repin_body = cur.body.as_object().cloned().unwrap();
    repin_body.insert("goal_id".into(), json!("g-pin"));
    st.commit_as(
        &lead,
        &[],
        &[CommitOp::PutNode {
            id: Some("t-pin-rm".into()),
            tags: cur.tags,
            owner: cur.owner,
            body: Value::Object(repin_body),
        }],
    )
    .unwrap();
    assert_eq!(goal_steps(&st, "g-pin").unwrap(), vec!["t-pin-rm"]);

    // 5. `goal_upsert` update path canonicalizes existing bare `body.owner` when `req.owner` is None.
    put_node(
        &st,
        &lead,
        "g-raw-owner",
        &["goal", "status:active"],
        json!({"title": "Raw owner", "owner": "pm"}),
    )
    .unwrap();
    let canon = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-raw-owner".into()),
            title: Some("Canonicalized owner".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(canon.owner.as_deref(), Some("agent:pm"));
    assert_eq!(canon.goal.body["owner"], json!("agent:pm"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goal_upsert_and_auto_goal_record_bidirectional_origin_provenance() {
    use impromptu_swarm::{
        derived_work_for_message, origin_messages_for, reply_in_store, DerivedWorkKind, ReplyReq,
        EDGE_KIND_DERIVED_FROM,
    };

    let st = hooked_store(&swarm_with_goal_sync());
    let alice = human("alice");
    let lead = agent("lead");
    register_actor(&st, &alice, "agent:lead", &["lead"], &[]);

    let root = reply_in_store(
        &st,
        &alice,
        ReplyReq { body: "Unify message and goal provenance".into(), ..Default::default() },
    )
    .unwrap()
    .message;
    let followup = reply_in_store(
        &st,
        &alice,
        ReplyReq {
            thread_id: Some(root.id.clone()),
            body: "Keep follow-up messages attached too".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .message;

    // Explicit `goal_upsert` records `derived_from` and supports N:1 follow-ups + CAS + removal.
    let g = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-prov".into()),
            title: Some("Provenance initiative".into()),
            origin_message_id: Some(root.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g.origin_message_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(g.origin_thread_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(g.origins, vec![root.id.clone()]);

    let stale = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-prov".into()),
            add_origins: vec![followup.id.clone()],
            expected_version: Some(99),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(stale, CommitError::PreconditionFailed(_)));

    let g2 = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-prov".into()),
            add_origins: vec![followup.id.clone()],
            expected_version: Some(g.goal.version),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g2.origin_message_id.as_deref(), Some(root.id.as_str()));
    assert_eq!(g2.origins, vec![root.id.clone(), followup.id.clone()]);
    assert_eq!(origin_messages_for(&st, &g2.goal).unwrap().len(), 2);

    // `GoalSync` recognizes a detached-thread task as human-originated via `origin_message_id`.
    let unbound = task_create(
        &st,
        &lead,
        TaskCreateReq {
            id: Some("t-unbound".into()),
            title: "Should require allow_unbound".into(),
            goal_id: Some("none".into()),
            origin_message_id: Some(followup.id.clone()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(unbound.to_string().contains("allow_unbound"), "got {unbound:?}");

    // Auto-created goal inherits `origin_message_id`, `origin_thread_id`, and `derived_from` edge.
    let task = task_create(
        &st,
        &lead,
        TaskCreateReq {
            id: Some("t-auto-prov".into()),
            title: "Implement provenance".into(),
            origin_message_id: Some(followup.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(task.origin_thread_id.as_deref(), Some(root.id.as_str()));
    let gid = auto_goal_id("t-auto-prov");
    let auto_goal = st.node_get(&gid).unwrap().expect("auto goal created");
    assert_eq!(auto_goal.body["origin_message_id"], json!(followup.id));
    assert_eq!(auto_goal.body["origin_thread_id"], json!(root.id));
    let edges = st.edge_list_kind(Some(&gid), None, Some(EDGE_KIND_DERIVED_FROM)).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].dst, format!("node:{}", followup.id));

    let derived = derived_work_for_message(&st, &followup.id).unwrap();
    let task_ref = derived.iter().find(|w| w.id == "t-auto-prov").unwrap();
    assert_eq!(task_ref.kind, DerivedWorkKind::Task);
    assert_eq!(task_ref.goal_id.as_deref(), Some(gid.as_str()));
    assert!(derived.iter().any(|w| w.id == gid && w.kind == DerivedWorkKind::Goal));
    assert!(derived.iter().any(|w| w.id == "g-prov" && w.kind == DerivedWorkKind::Goal));

    // Removing the only remaining origins clears primary metadata on `goal_upsert`.
    let cleared = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-prov".into()),
            remove_origins: vec![root.id, followup.id],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(cleared.origin_message_id.is_none());
    assert!(cleared.origin_thread_id.is_none());
    assert!(cleared.origins.is_empty());
}

#[test]
fn swarm_default_disables_task_dag_and_goal_sync_and_migrated_goal_upsert_delegates_to_tasks() {
    let st = in_memory_store();
    // Composing `Tasks::TaskDag` + `Swarm::default()` does not double-register `task_dag` or `goal_sync`.
    st.install_hook_plugin(&impromptu_tasks::TaskDag::default()).unwrap();
    let mut swarm = impromptu_swarm::Swarm::default();
    swarm.review_gate.default_required_approvals = 0;
    st.install_hook_plugin(&swarm).unwrap();

    let lead = Caller::new("human:alice");
    let worker = Caller::new("agent:w1");
    for (id, tags) in [
        ("human:alice", vec!["kind:human", "role:owner"]),
        (impromptu_tasks::TASKS_MIGRATION_V1_NODE_ID, vec!["meta"]),
        (impromptu_tasks::TASKS_DAG_EPOCH_NODE_ID, vec!["meta"]),
    ] {
        st.node_put(
            &lead,
            impromptu_store::NodePutReq {
                id: Some(id.into()),
                tags: tags.into_iter().map(str::to_string).collect(),
                body: json!({"v": 1}),
                expected_version: None,
            },
        )
        .unwrap();
    }

    // Create two tasks first, then wire them via `goal_upsert` on a migrated store.
    task_create(&st, &worker, TaskCreateReq { id: Some("t-m1".into()), title: "Step 1".into(), ..Default::default() }).unwrap();
    task_create(&st, &worker, TaskCreateReq { id: Some("t-m2".into()), title: "Step 2".into(), ..Default::default() }).unwrap();

    let goal = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-migrated".into()),
            title: Some("Unified Task Container".into()),
            add_steps: vec!["t-m1".into(), "t-m2".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(goal.goal.id, "g-migrated");
    let container = st.node_get("g-migrated").unwrap().unwrap();
    assert!(container.has_tag("task"));
    assert!(container.has_tag(impromptu_tasks::TAG_TASK_CONTAINER));
    assert!(!container.has_tag("goal"));

    // Steps are wired via `subtask_of` (no legacy `step_of`).
    let sub1 = st.edge_list_kind(Some("t-m1"), Some("node:g-migrated"), Some("subtask_of")).unwrap();
    assert_eq!(sub1.len(), 1);
    assert!(st.edge_list_kind(Some("t-m1"), Some("node:g-migrated"), Some("step_of")).unwrap().is_empty());

    // Closing all child steps allows reading steps via `goal_steps`.
    impromptu_tasks::update_task_in_store(
        &st, &worker, &impromptu_tasks::TasksConfig::default(),
        impromptu_tasks::TaskUpdateReq {
            task_id: "t-m1".into(),
            status: Some(impromptu_tasks::TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    impromptu_tasks::update_task_in_store(
        &st, &worker, &impromptu_tasks::TasksConfig::default(),
        impromptu_tasks::TaskUpdateReq {
            task_id: "t-m2".into(),
            status: Some(impromptu_tasks::TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    let steps = goal_steps(&st, "g-migrated").unwrap();
    assert_eq!(steps.len(), 2);
}

#[test]
fn r2_goal_upsert_via_tasks_origins_status_manual_and_safe_remove_steps() {
    let st = in_memory_store();
    st.install_hook_plugin(&impromptu_tasks::TaskDag::default()).unwrap();
    let mut swarm = impromptu_swarm::Swarm::default();
    swarm.review_gate.default_required_approvals = 0;
    st.install_hook_plugin(&swarm).unwrap();

    let lead = Caller::new("human:alice");
    let worker = Caller::new("agent:w1");
    for (id, tags, body) in [
        ("human:alice", vec!["kind:human", "role:owner"], json!({})),
        (impromptu_tasks::TASKS_MIGRATION_V1_NODE_ID, vec!["meta"], json!({ "version": 1 })),
        (impromptu_tasks::TASKS_DAG_EPOCH_NODE_ID, vec!["meta"], json!({ "epoch": 1 })),
        ("msg-1", vec!["message"], json!({ "text": "origin msg" })),
    ] {
        st.node_put(
            &lead,
            impromptu_store::NodePutReq {
                id: Some(id.into()),
                tags: tags.into_iter().map(str::to_string).collect(),
                body,
                expected_version: None,
            },
        )
        .unwrap();
    }

    // 1. Childless goal_upsert gets TAG_MANUAL, WaitingOnHuman opens decision, and origins strip `node:`.
    let g_leaf = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-leaf-dec".into()),
            title: Some("Childless decision goal".into()),
            status: Some(GoalStatus::WaitingOnHuman),
            origin_message_id: Some("msg-1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g_leaf.status, GoalStatus::WaitingOnHuman);
    assert!(g_leaf.goal.has_tag(impromptu_tasks::TAG_MANUAL));
    assert!(g_leaf.goal.body.get("decision").is_some());
    assert_eq!(g_leaf.origin_message_id.as_deref(), Some("msg-1"));
    assert_eq!(g_leaf.origins, vec!["msg-1".to_string()]);

    // Updating summary with status=None must preserve the open decision!
    let g_leaf_meta = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-leaf-dec".into()),
            summary: Some("Updated summary".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g_leaf_meta.status, GoalStatus::WaitingOnHuman);
    assert!(g_leaf_meta.goal.body.get("decision").is_some());

    // Transitioning WaitingOnHuman -> Shipped resolves open decision cleanly.
    let g_shipped = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-leaf-dec".into()),
            status: Some(GoalStatus::Shipped),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g_shipped.status, GoalStatus::Shipped);
    assert!(g_shipped.goal.body.get("decision").is_none());

    // 2. Container goal_upsert supports WaitingOnHuman <-> Active without container-status veto,
    //    and remove_steps does NOT detach a step already reparented to another container.
    task_create(&st, &worker, TaskCreateReq { id: Some("t-s1".into()), title: "S1".into(), ..Default::default() }).unwrap();
    task_create(&st, &worker, TaskCreateReq { id: Some("t-s2".into()), title: "S2".into(), ..Default::default() }).unwrap();
    let g_c1 = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-c1".into()),
            title: Some("Container 1".into()),
            add_steps: vec!["t-s1".into(), "t-s2".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g_c1.status, GoalStatus::Active);
    let g_c1_wait = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-c1".into()),
            status: Some(GoalStatus::WaitingOnHuman),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g_c1_wait.status, GoalStatus::WaitingOnHuman);
    let g_c1_resumed = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-c1".into()),
            status: Some(GoalStatus::Active),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g_c1_resumed.status, GoalStatus::Active);

    // Reparent t-s2 to g-c2, then pass remove_steps=["t-s2"] to g-c1: t-s2 must stay under g-c2!
    let _g_c2 = goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-c2".into()),
            title: Some("Container 2".into()),
            add_steps: vec!["t-s2".into()],
            ..Default::default()
        },
    )
    .unwrap();
    goal_upsert(
        &st,
        &lead,
        GoalUpsertReq {
            id: Some("g-c1".into()),
            remove_steps: vec!["t-s2".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(goal_steps(&st, "g-c2").unwrap(), vec!["t-s2".to_string()]);
}


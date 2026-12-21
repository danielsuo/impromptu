//! Behavioral unit, integration, and E2E tests for deterministic `turn: false` `NodeWatch`
//! CAS dependency unblocking (`TODO.md` #7 + #10).

use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt};
use agent_test_common::{reply_calls, reply_text, tc, MockModel};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_swarm::{
    reconcile_dependency_event, try_unblock_node, unblock_ready_dependents,
    wire_store_agent_lifecycle, NodeWatch, NodeWatchConfig, StoreWiringOpts,
    EVENT_NODE_UNBLOCKED as NODE_UNBLOCKED_EVENT_KIND,
};
use impromptu_turn::Turn;
use impromptu_store::{open_store_path, Caller, CommitError, CommitOp, CommitResult, Handle, NodePutReq, Precondition, RpcStoreOpener, Store, StoreBackend, StoreOpener, StoreRead, StoreReadResult, StoreSubscription, StoreTarget, StoreWatchFilter, StoreWatcher, StoreWatcherConfig, TableSchema, TableSpec};
use impromptu_swarm::{EDGE_KIND_BLOCKS, EDGE_KIND_DEPENDS_ON};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn put_task(store: &Store, owner: &str, id: &str, body: Value, expected_version: Option<u64>) {
    store
        .node_put(
            &Caller::new(owner),
            NodePutReq {
                id: Some(id.into()),
                tags: vec!["task".into()],
                body,
                expected_version,
            },
        )
        .unwrap();
}

async fn wait_until<F: Fn() -> bool>(label: &str, pred: F) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while !pred() {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {label}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn open_rpc_memory_store() -> Store {
    RpcStoreOpener::default()
        .open(&StoreTarget::Memory)
        .expect("open memory store via impromptu-store RPC")
}

type CommitHook = Box<dyn FnMut(&dyn StoreBackend) + Send>;

struct HookBackend {
    inner: Arc<dyn StoreBackend>,
    reads: AtomicUsize,
    commits: AtomicUsize,
    before_commit: Mutex<Option<CommitHook>>,
}

impl HookBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: open_rpc_memory_store().backend().clone(),
            reads: AtomicUsize::new(0),
            commits: AtomicUsize::new(0),
            before_commit: Mutex::new(None),
        })
    }
}

fn spawn_ctx(
    mut ctx: Context,
) -> (Arc<tokio::sync::Notify>, tokio::task::JoinHandle<Result<Output, String>>) {
    let stop = Arc::new(tokio::sync::Notify::new());
    let s2 = Arc::clone(&stop);
    ctx.source(move |sink, ctx_stop| {
        let s2 = Arc::clone(&s2);
        async move {
            tokio::select! {
                _ = s2.notified() => {
                    sink.push(Event::new("shutdown", json!({})).with_priority(1));
                }
                _ = ctx_stop.cancelled() => {}
            }
        }
    });
    (stop, tokio::spawn(async move { ctx.run().await }))
}

impl StoreBackend for HookBackend {
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }
    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }
    fn try_read_table(
        &self,
        schema: &TableSchema,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.try_read_table(schema, req)
    }
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.read(req)
    }
    fn is_remote_rpc(&self) -> bool {
        self.inner.is_remote_rpc()
    }
    fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
        self.commits.fetch_add(1, Ordering::SeqCst);
        if let Some(mut f) = self.before_commit.lock().unwrap().take() {
            f(self.inner.as_ref());
        }
        self.inner.commit(pre, ops)
    }
    fn commit_as_caller(
        &self,
        caller: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        self.commits.fetch_add(1, Ordering::SeqCst);
        if let Some(mut f) = self.before_commit.lock().unwrap().take() {
            f(self.inner.as_ref());
        }
        self.inner.commit_as_caller(caller, pre, ops, delegated_tags)
    }
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }
}

async fn run_diamond_dag_scenario(store: Store) {
    let model = Arc::new(MockModel::static_reply("must-never-be-called"));
    let mut watch_ctx = Context::with_model(model.clone());
    let turn_hooks = Arc::new(AtomicUsize::new(0));
    let th = Arc::clone(&turn_hooks);
    watch_ctx.on("no-turns", ["turn.start", "model.call", "turn.done"], move |_, _| {
        th.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });
    NodeWatch::with_defaults(store.clone()).register(&mut watch_ctx).unwrap();
    let (stop, driver) = spawn_ctx(watch_ctx);

    // Diamond + fan-out + chained downstream DAG:
    //   a (todo), b (todo)
    //   e (blocked, owner w-fast) --depends_on--> a
    //   c (blocked, owner w1, extra fields) --depends_on--> a  AND  b --blocks--> c
    //   d (blocked, owner w2) --depends_on--> c
    put_task(&store, "lead", "a", json!({"title": "A", "status": "todo"}), None);
    put_task(&store, "lead", "b", json!({"title": "B", "status": "todo"}), None);
    put_task(&store, "w-fast", "e", json!({"title": "E", "status": "blocked", "keep": 7}), None);
    put_task(
        &store,
        "w1",
        "c",
        json!({"title": "Join C", "status": "blocked", "prompt": "preserve-me", "priority": 1}),
        None,
    );
    put_task(&store, "w2", "d", json!({"title": "After C", "status": "blocked"}), None);
    // Already-todo dependent of `a` must not be touched or re-notified.
    put_task(&store, "w3", "already-todo", json!({"title": "Ready", "status": "todo"}), None);

    let lead = Caller::new("lead");
    store.edge_put_kind(&lead, "e", &Handle::Node("a".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    store.edge_put_kind(&lead, "c", &Handle::Node("a".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    store.edge_put_kind(&lead, "b", &Handle::Node("c".into()), EDGE_KIND_BLOCKS).unwrap();
    store.edge_put_kind(&lead, "d", &Handle::Node("c".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    store
        .edge_put_kind(&lead, "already-todo", &Handle::Node("a".into()), EDGE_KIND_DEPENDS_ON)
        .unwrap();

    // Non-done progress on `a` keeps both `e` and `c` blocked.
    put_task(&store, "lead", "a", json!({"title": "A", "status": "in_progress"}), Some(1));
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(store.node_get("e").unwrap().unwrap().body["status"], "blocked");
    assert_eq!(store.node_get("c").unwrap().unwrap().body["status"], "blocked");

    // Completing `a` unblocks single-blocker `e` immediately, leaves `c` and `d` blocked,
    // and leaves `already-todo` untouched at version 1.
    put_task(&store, "lead", "a", json!({"title": "A", "status": "done"}), Some(2));
    wait_until("e unblocked to todo", || {
        store.node_get("e").unwrap().unwrap().body["status"] == "todo"
    })
    .await;
    let e = store.node_get("e").unwrap().unwrap();
    assert_eq!((e.version, e.owner.as_str(), e.body["keep"].as_i64()), (2, "agent:w-fast", Some(7)));
    assert_eq!(store.node_get("c").unwrap().unwrap().body["status"], "blocked");
    assert_eq!(store.node_get("c").unwrap().unwrap().version, 1);
    assert_eq!(store.node_get("d").unwrap().unwrap().body["status"], "blocked");
    assert_eq!(store.node_get("already-todo").unwrap().unwrap().version, 1);

    // Partial non-"done" transitions on `b` (including "in_review" and "cancelled") keep `c` blocked.
    put_task(&store, "lead", "b", json!({"title": "B", "status": "in_review"}), Some(1));
    put_task(&store, "lead", "b", json!({"title": "B", "status": "cancelled"}), Some(2));
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(store.node_get("c").unwrap().unwrap().body["status"], "blocked");
    assert_eq!(store.node_get("c").unwrap().unwrap().version, 1);

    // Completing final blocker `b` -> "done" flips `c` blocked -> todo via CAS (preserving owner
    // and all body fields) and wakes `agent:w1` once; `d` stays blocked until `c` finishes.
    put_task(&store, "lead", "b", json!({"title": "B", "status": "done"}), Some(3));
    wait_until("c unblocked to todo", || {
        store.node_get("c").unwrap().unwrap().body["status"] == "todo"
    })
    .await;
    let c = store.node_get("c").unwrap().unwrap();
    assert_eq!(c.version, 2);
    assert_eq!(c.owner, "agent:w1");
    assert_eq!(c.body["title"], "Join C");
    assert_eq!(c.body["prompt"], "preserve-me");
    assert_eq!(c.body["priority"], 1);
    assert_eq!(store.node_get("d").unwrap().unwrap().body["status"], "blocked");

    // Re-saving `b` while still "done" is idempotent (no duplicate wake or rewrite of `c`).
    put_task(&store, "lead", "b", json!({"title": "B edited", "status": "done"}), Some(4));
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(store.node_get("c").unwrap().unwrap().version, 2);

    // Completing `c` -> "done" cascades cleanly to unblock `d` -> "todo" and wake `agent:w2`.
    put_task(&store, "w1", "c", json!({"title": "Join C", "status": "done"}), Some(2));
    wait_until("d unblocked to todo", || {
        store.node_get("d").unwrap().unwrap().body["status"] == "todo"
    })
    .await;
    assert_eq!(store.node_get("d").unwrap().unwrap().version, 2);

    stop.notify_one();
    tokio::time::timeout(Duration::from_secs(3), driver).await.unwrap().unwrap().unwrap();

    // Strictly zero LLM calls and zero turn lifecycle callbacks fired across the entire DAG run.
    assert_eq!(model.requests.lock().unwrap().len(), 0);
    assert_eq!(turn_hooks.load(Ordering::SeqCst), 0);

    // Exactly one `node.unblocked` wake per unblocked node, each targeting ONLY its owner.
    let wakes: Vec<_> = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|ev| ev.kind == NODE_UNBLOCKED_EVENT_KIND)
        .map(|ev| {
            (
                ev.actor,
                ev.target,
                ev.payload["id"].as_str().unwrap_or("").to_string(),
                ev.payload["previous_status"].as_str().unwrap_or("").to_string(),
                ev.payload["status"].as_str().unwrap_or("").to_string(),
                ev.payload["unblocked_by"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    assert_eq!(
        wakes,
        vec![
            ("agent:node-watch".into(), "agent:w-fast".into(), "e".into(), "blocked".into(), "todo".into(), "a".into()),
            ("agent:node-watch".into(), "agent:w1".into(), "c".into(), "blocked".into(), "todo".into(), "b".into()),
            ("agent:node-watch".into(), "agent:w2".into(), "d".into(), "blocked".into(), "todo".into(), "c".into()),
        ],
    );
}

#[tokio::test] // allow_core_test
async fn diamond_dag_cas_unblocking_memory_and_sqlite_rpc_parity() {
    run_diamond_dag_scenario(open_rpc_memory_store()).await;
    let dir = tempfile::tempdir().unwrap();
    let sqlite_store = open_store_path(dir.path().join("dag.db")).unwrap();
    run_diamond_dag_scenario(sqlite_store).await;
}

#[test]
fn fast_path_skips_non_done_node_put_and_untyped_edge_delete_with_zero_store_reads() {
    let hb = HookBackend::new();
    let store = Store::from_backend(hb.clone());
    let cfg = NodeWatchConfig::default();

    for ev in [
        json!({"kind": "node.put", "payload": {"id": "t1", "status": "todo", "version": 1}}),
        json!({"kind": "node.put", "payload": {"id": "t1", "status": "in_progress", "version": 2}}),
        json!({"kind": "node.put", "payload": {"id": "t1", "status": "blocked", "version": 3}}),
        json!({"kind": "node.put", "payload": {"id": "t1", "version": 4}}),
        json!({"kind": "edge.deleted", "payload": {"src": "t2", "dst": "role:worker"}}),
        json!({"kind": "edge.deleted", "payload": {"src": "t2", "dst": "node:t1", "kind": "reply"}}),
        json!({"kind": "edge.put", "payload": {"src": "t2", "dst": "node:t1", "kind": "depends_on"}}),
    ] {
        assert!(reconcile_dependency_event(&store, &cfg, &ev).unwrap().is_empty());
    }
    assert_eq!(hb.reads.load(Ordering::SeqCst), 0, "non-actionable events must do 0 Store reads");
    assert_eq!(hb.commits.load(Ordering::SeqCst), 0);
}

#[tokio::test] // allow_core_test
async fn edge_deleted_unblocks_only_when_last_blocking_dependency_is_removed() {
    let store = open_rpc_memory_store();
    let lead = Caller::new("lead");
    let mut ctx = Context::default();
    NodeWatch::with_defaults(store.clone()).register(&mut ctx).unwrap();
    let (stop, driver) = spawn_ctx(ctx);

    put_task(&store, "lead", "p1", json!({"status": "done"}), None);
    put_task(&store, "lead", "p2", json!({"status": "todo"}), None);
    put_task(&store, "lead", "p3", json!({"status": "todo"}), None);
    put_task(&store, "w1", "child", json!({"status": "blocked"}), None);
    store.edge_put_kind(&lead, "child", &Handle::Node("p1".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    store.edge_put_kind(&lead, "child", &Handle::Node("p2".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    store.edge_put_kind(&lead, "p3", &Handle::Node("child".into()), EDGE_KIND_BLOCKS).unwrap();
    store.edge_put(&lead, "child", &Handle::Agent("w1".into())).unwrap();

    // Deleting one blocker (`p2`) while `p3` still blocks keeps `child` blocked.
    store
        .edge_delete_kind(&lead, "child", &Handle::Node("p2".into()), EDGE_KIND_DEPENDS_ON)
        .unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(store.node_get("child").unwrap().unwrap().body["status"], "blocked");

    // Deleting the final remaining blocker (`p3 blocks child`) atomically flips `child` to `todo`.
    store.edge_delete_kind(&lead, "p3", &Handle::Node("child".into()), EDGE_KIND_BLOCKS).unwrap();
    wait_until("child unblocked after last blocker removed", || {
        store.node_get("child").unwrap().unwrap().body["status"] == "todo"
    })
    .await;

    stop.notify_one();
    tokio::time::timeout(Duration::from_secs(3), driver).await.unwrap().unwrap().unwrap();
    let wakes: Vec<_> = store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == NODE_UNBLOCKED_EVENT_KIND)
        .collect();
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].target, "agent:w1");
    assert_eq!(wakes[0].payload["unblocked_by"], "p3");
}

#[test]
fn concurrent_cas_race_safety_retries_body_edits_and_aborts_on_status_or_prereq_change() {
    let cfg = NodeWatchConfig::default();

    // 1. Multi-thread CAS contention: 8 workers race `try_unblock_node` on the same ready node;
    //    exactly 1 wins (version 1 -> 2) and emits exactly 1 `node.unblocked` wake.
    let shared = open_rpc_memory_store();
    let lead = Caller::new("lead");
    put_task(&shared, "lead", "up", json!({"status": "done"}), None);
    put_task(&shared, "w1", "down", json!({"status": "blocked", "title": "Race"}), None);
    shared.edge_put_kind(&lead, "down", &Handle::Node("up".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(8));
    let wins: Vec<_> = std::thread::scope(|sc| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (st, bar, c) = (shared.clone(), Arc::clone(&barrier), cfg.clone());
                sc.spawn(move || {
                    bar.wait();
                    try_unblock_node(&st, &c, "down", "up").unwrap()
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(wins.len(), 1);
    assert_eq!(wins[0].version, 2);
    assert_eq!(wins[0].wake_target.as_deref(), Some("agent:w1"));
    let final_down = shared.node_get("down").unwrap().unwrap();
    assert_eq!((final_down.version, final_down.body["status"].as_str()), (2, Some("todo")));
    let wake_cnt = shared
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == NODE_UNBLOCKED_EVENT_KIND)
        .count();
    assert_eq!(wake_cnt, 1);

    // 2. Concurrent body edit while still `blocked`: CAS conflict retries and preserves new field.
    let hb_edit = HookBackend::new();
    let st_edit = Store::from_backend(hb_edit.clone());
    put_task(&st_edit, "lead", "p", json!({"status": "done"}), None);
    put_task(&st_edit, "w1", "t", json!({"status": "blocked", "title": "orig"}), None);
    st_edit.edge_put_kind(&lead, "t", &Handle::Node("p".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    *hb_edit.before_commit.lock().unwrap() = Some(Box::new(|inner| {
        inner
            .commit(
                &[Precondition::NodeVersion { id: "t".into(), expected: 1 }],
                &[CommitOp::PutNode {
                    id: Some("t".into()),
                    tags: vec!["task".into()],
                    owner: "agent:w1".into(),
                    body: json!({"status": "blocked", "title": "orig", "note": "concurrent-edit"}),
                }],
            )
            .unwrap();
    }));
    let won = try_unblock_node(&st_edit, &cfg, "t", "p").unwrap().expect("should win on retry");
    assert_eq!(won.version, 3);
    let t = st_edit.node_get("t").unwrap().unwrap();
    assert_eq!(t.body["status"], "todo");
    assert_eq!(t.body["note"], "concurrent-edit");
    assert_eq!(
        st_edit.events_since(0, None).unwrap().iter().filter(|e| e.kind == NODE_UNBLOCKED_EVENT_KIND).count(),
        1,
    );

    // 3. Concurrent takeover (`blocked` -> `in_progress`): CAS rejects, retry returns `None`, 0 wakes.
    let hb_claim = HookBackend::new();
    let st_claim = Store::from_backend(hb_claim.clone());
    put_task(&st_claim, "lead", "p", json!({"status": "done"}), None);
    put_task(&st_claim, "w1", "t", json!({"status": "blocked"}), None);
    st_claim.edge_put_kind(&lead, "t", &Handle::Node("p".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    *hb_claim.before_commit.lock().unwrap() = Some(Box::new(|inner| {
        inner
            .commit(
                &[Precondition::NodeVersion { id: "t".into(), expected: 1 }],
                &[CommitOp::PutNode {
                    id: Some("t".into()),
                    tags: vec!["task".into()],
                    owner: "agent:w1".into(),
                    body: json!({"status": "in_progress"}),
                }],
            )
            .unwrap();
    }));
    assert_eq!(try_unblock_node(&st_claim, &cfg, "t", "p").unwrap(), None);
    assert_eq!(st_claim.node_get("t").unwrap().unwrap().body["status"], "in_progress");
    assert_eq!(
        st_claim.events_since(0, None).unwrap().iter().filter(|e| e.kind == NODE_UNBLOCKED_EVENT_KIND).count(),
        0,
    );

    // 4. Concurrent prerequisite reopen (`p`: `done` -> `in_progress`): multi-node CAS precondition
    //    catches the reopen, retries, sees `t` is blocked again, and emits 0 wakes.
    let hb_reopen = HookBackend::new();
    let st_reopen = Store::from_backend(hb_reopen.clone());
    put_task(&st_reopen, "lead", "p", json!({"status": "done"}), None);
    put_task(&st_reopen, "w1", "t", json!({"status": "blocked"}), None);
    st_reopen.edge_put_kind(&lead, "t", &Handle::Node("p".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    *hb_reopen.before_commit.lock().unwrap() = Some(Box::new(|inner| {
        inner
            .commit(
                &[Precondition::NodeVersion { id: "p".into(), expected: 1 }],
                &[CommitOp::PutNode {
                    id: Some("p".into()),
                    tags: vec!["task".into()],
                    owner: "agent:lead".into(),
                    body: json!({"status": "in_progress"}),
                }],
            )
            .unwrap();
    }));
    assert_eq!(try_unblock_node(&st_reopen, &cfg, "t", "p").unwrap(), None);
    assert_eq!(st_reopen.node_get("t").unwrap().unwrap().body["status"], "blocked");
    assert_eq!(
        st_reopen.events_since(0, None).unwrap().iter().filter(|e| e.kind == NODE_UNBLOCKED_EVENT_KIND).count(),
        0,
    );
}

#[test]
fn owner_resolution_precedence_prefers_agent_edge_then_role_then_body_owner_then_node_owner() {
    let store = open_rpc_memory_store();
    let lead = Caller::new("lead");
    put_task(&store, "lead", "root", json!({"status": "done"}), None);

    // a) agent edge beats role edge, body.owner, and node.owner
    put_task(&store, "creator", "t-agent", json!({"status": "blocked", "owner": "body-o"}), None);
    store.edge_put_kind(&lead, "t-agent", &Handle::Node("root".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    store.edge_put(&lead, "t-agent", &Handle::Role("worker".into())).unwrap();
    store.edge_put(&lead, "t-agent", &Handle::Agent("w-assigned".into())).unwrap();

    // b) role edge beats body.owner and node.owner
    put_task(&store, "creator", "t-role", json!({"status": "blocked", "owner": "body-o"}), None);
    store.edge_put_kind(&lead, "t-role", &Handle::Node("root".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    store.edge_put(&lead, "t-role", &Handle::Role("reviewer".into())).unwrap();

    // c) body.owner beats node.owner
    put_task(&store, "creator", "t-body", json!({"status": "blocked", "owner": "w-body"}), None);
    store.edge_put_kind(&lead, "t-body", &Handle::Node("root".into()), EDGE_KIND_DEPENDS_ON).unwrap();

    // d) node.owner fallback (including lead itself)
    put_task(&store, "lead", "t-lead", json!({"status": "blocked"}), None);
    store.edge_put_kind(&lead, "t-lead", &Handle::Node("root".into()), EDGE_KIND_DEPENDS_ON).unwrap();

    let got: Vec<_> = unblock_ready_dependents(&store, &NodeWatchConfig::default(), "root")
        .unwrap()
        .into_iter()
        .map(|u| (u.id, u.wake_target))
        .collect();
    assert_eq!(
        got,
        vec![
            ("t-agent".into(), Some("agent:w-assigned".into())),
            ("t-body".into(), Some("agent:w-body".into())),
            ("t-lead".into(), Some("agent:lead".into())),
            ("t-role".into(), Some("role:reviewer".into())),
        ],
    );
}

#[tokio::test] // allow_core_test
async fn e2e_lead_node_watch_wakes_only_unblocked_owner_and_honors_role_overrides_and_mid_turn() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let cfg = dir.path().join("swarm.toml");
    std::fs::write(&cfg, format!("[store]\npath = {:?}\n", db.display().to_string())).unwrap();

    // 1. Live `lead` auto-attaches a single `NodeWatch` (even while mid-turn on a busy tool call),
    //    waking ONLY `w1` (owner of `t-next`) while `w2` (bystander) and `lead` do 0 extra turns.
    let tool_started = Arc::new(tokio::sync::Notify::new());
    let release_tool = Arc::new(tokio::sync::Notify::new());
    let lead_model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("c1", "hold", json!({}))]),
        reply_text("lead-done"),
    ]));
    let mut lead_ctx = Context::with_model(lead_model.clone());
    Turn::default().register(&mut lead_ctx);
    let (ts, rt) = (Arc::clone(&tool_started), Arc::clone(&release_tool));
    lead_ctx.tool(Func::tool(json!({"name": "hold", "description": "hold"}), move |_| {
        let (ts, rt) = (Arc::clone(&ts), Arc::clone(&rt));
        async move {
            ts.notify_one();
            rt.notified().await;
            Ok(Output::text("released"))
        }
    }));
    let wr_lead = wire_store_agent_lifecycle(
        &mut lead_ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("lead"),
            role: Some("lead"),
            force_keep_alive_watch: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(wr_lead.watcher_bg);
    let st = wr_lead.store.clone().unwrap();

    // Seed tasks before launching workers: `t-next` (owned by `w1`, blocked on `t-prereq`) and
    // `t-other` (owned by `w2`, blocked on still-open `t-unfinished`).
    put_task(&st, "lead", "t-prereq", json!({"title": "Prereq", "status": "in_progress"}), None);
    put_task(&st, "lead", "t-unfinished", json!({"title": "Still open", "status": "todo"}), None);
    put_task(&st, "w1", "t-next", json!({"title": "W1 Task", "status": "blocked"}), None);
    put_task(&st, "w2", "t-other", json!({"title": "W2 Task", "status": "blocked"}), None);
    let lead_c = Caller::new("lead");
    st.edge_put_kind(&lead_c, "t-next", &Handle::Node("t-prereq".into()), EDGE_KIND_DEPENDS_ON)
        .unwrap();
    st.edge_put_kind(&lead_c, "t-other", &Handle::Node("t-unfinished".into()), EDGE_KIND_DEPENDS_ON)
        .unwrap();
    let boot_seq = st.head_seq().unwrap();

    let mk_worker = |name: &str, st: Store| {
        let m = Arc::new(MockModel::static_reply("ack"));
        let mut c = Context::with_model(m.clone());
        Turn::default().register(&mut c);
        StoreWatcher::new(
            st,
            StoreWatcherConfig {
                caller: Caller::new(name),
                filter: StoreWatchFilter {
                    targets: vec![format!("agent:{name}"), "role:worker".into()],
                    exclude_actor: Some(name.into()),
                    ..Default::default()
                },
                since_seq: Some(boot_seq),
                ..Default::default()
            },
        )
        .register_source(&mut c);
        let (stop, h) = spawn_ctx(c);
        (m, stop, h)
    };
    let (w1_model, w1_stop, w1_run) = mk_worker("w1", st.clone());
    let (w2_model, w2_stop, w2_run) = mk_worker("w2", st.clone());

    // Kick off a busy multi-step turn on `lead`, and complete `t-prereq` while `lead` is mid-turn.
    lead_ctx.source(|s, stop| async move {
        s.push(Event::new("external", json!({"source": "test", "text": "busy"})));
        stop.cancelled().await;
    });
    let (lead_stop, lead_run) = spawn_ctx(lead_ctx);

    tokio::time::timeout(Duration::from_secs(3), tool_started.notified()).await.unwrap();
    release_tool.notify_one();
    put_task(&st, "w0", "t-prereq", json!({"title": "Prereq", "status": "done"}), Some(1));

    wait_until("w1 woken exactly once by node.unblocked", || {
        w1_model.requests.lock().unwrap().len() == 1
    })
    .await;
    assert_eq!(st.node_get("t-next").unwrap().unwrap().body["status"], "todo");
    assert_eq!(st.node_get("t-other").unwrap().unwrap().body["status"], "blocked");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(w1_model.requests.lock().unwrap().len(), 1, "owner w1 must wake only once");
    assert_eq!(w2_model.requests.lock().unwrap().len(), 0, "bystander w2 must never wake");
    assert_eq!(
        lead_model.requests.lock().unwrap().len(),
        2,
        "lead runs only its 2-step turn (0 extra LLM calls for node-watch or w1 wake)",
    );

    // Lead-owned blocked node ALSO wakes lead cleanly because `NodeWatch` emits as `node-watch`.
    let lead_ready = Arc::new(MockModel::static_reply("lead-woke"));
    let mut lead2_ctx = Context::with_model(lead_ready.clone());
    Turn::default().register(&mut lead2_ctx);
    let wr_lead2 = wire_store_agent_lifecycle(
        &mut lead2_ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("lead"),
            role: Some("lead"),
            force_keep_alive_watch: true,
            ..Default::default()
        },
    )
    .unwrap();
    // Stop first lead so only one lead watcher is active.
    lead_stop.notify_one();
    tokio::time::timeout(Duration::from_secs(3), lead_run).await.unwrap().unwrap().unwrap();
    let st2 = wr_lead2.store.unwrap();
    put_task(&st2, "lead", "l-dep", json!({"status": "todo"}), None);
    put_task(&st2, "lead", "l-gate", json!({"status": "blocked"}), None);
    st2.edge_put_kind(&lead_c, "l-gate", &Handle::Node("l-dep".into()), EDGE_KIND_DEPENDS_ON)
        .unwrap();
    let (lead2_stop, lead2_run) = spawn_ctx(lead2_ctx);
    put_task(&st2, "lead", "l-dep", json!({"status": "done"}), Some(1));
    wait_until("lead woken on own unblocked node", || {
        lead_ready.requests.lock().unwrap().len() == 1
    })
    .await;
    assert_eq!(st2.node_get("l-gate").unwrap().unwrap().body["status"], "todo");
    assert_eq!(w2_model.requests.lock().unwrap().len(), 0);

    for s in [lead2_stop, w1_stop, w2_stop] {
        s.notify_one();
    }
    for h in [lead2_run, w1_run, w2_run] {
        tokio::time::timeout(Duration::from_secs(3), h).await.unwrap().unwrap().unwrap();
    }

    // 2. Role/store config precedence: one-shot lead has `watcher_bg == false`, `[roles.lead]
    //    node_watch = false` disables on lead, and invalid non-bool `node_watch` fails closed.
    let mut oneshot = Context::default();
    let wr_one = wire_store_agent_lifecycle(
        &mut oneshot,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("lead"),
            role: Some("lead"),
            force_keep_alive_watch: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!wr_one.watcher_bg);

    let db_off = dir.path().join("off.db");
    let cfg_off = dir.path().join("off.toml");
    std::fs::write(
        &cfg_off,
        format!(
            "[store]\npath = {:?}\n[roles.lead]\nnode_watch = false\n[roles.worker]\nnode_watch = true\n",
            db_off.display().to_string()
        ),
    )
    .unwrap();
    let mut off_ctx = Context::default();
    let wr_off = wire_store_agent_lifecycle(
        &mut off_ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg_off),
            principal: Some("lead"),
            role: Some("lead"),
            force_keep_alive_watch: true,
            ..Default::default()
        },
    )
    .unwrap();
    let st_off = wr_off.store.unwrap();
    let (off_stop, off_run) = spawn_ctx(off_ctx);
    put_task(&st_off, "lead", "off-p", json!({"status": "todo"}), None);
    put_task(&st_off, "w1", "off-c", json!({"status": "blocked"}), None);
    st_off
        .edge_put_kind(&lead_c, "off-c", &Handle::Node("off-p".into()), EDGE_KIND_DEPENDS_ON)
        .unwrap();
    put_task(&st_off, "lead", "off-p", json!({"status": "done"}), Some(1));
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(st_off.node_get("off-c").unwrap().unwrap().body["status"], "blocked");
    off_stop.notify_one();
    tokio::time::timeout(Duration::from_secs(3), off_run).await.unwrap().unwrap().unwrap();

    // Conversely, `[roles.worker] node_watch = true` explicitly enables `NodeWatch` on a worker
    // (running with `model: None` — zero LLM calls).
    let mut opt_in_ctx = Context::default();
    let wr_in = wire_store_agent_lifecycle(
        &mut opt_in_ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg_off),
            principal: Some("w-watch"),
            role: Some("worker"),
            force_keep_alive_watch: true,
            ..Default::default()
        },
    )
    .unwrap();
    let st_in = wr_in.store.unwrap();
    let (in_stop, in_run) = spawn_ctx(opt_in_ctx);
    put_task(&st_in, "lead", "in-p", json!({"status": "todo"}), None);
    put_task(&st_in, "w9", "in-c", json!({"status": "blocked"}), None);
    st_in.edge_put_kind(&lead_c, "in-c", &Handle::Node("in-p".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    put_task(&st_in, "lead", "in-p", json!({"status": "done"}), Some(1));
    wait_until("opt-in worker node-watch unblocks in-c", || {
        st_in.node_get("in-c").unwrap().unwrap().body["status"] == "todo"
    })
    .await;
    in_stop.notify_one();
    tokio::time::timeout(Duration::from_secs(3), in_run).await.unwrap().unwrap().unwrap();

    let cfg_bad = dir.path().join("bad.toml");
    std::fs::write(
        &cfg_bad,
        format!("[store]\npath = {:?}\nnode_watch = \"always\"\n", db.display().to_string()),
    )
    .unwrap();
    let err = wire_store_agent_lifecycle(
        &mut Context::default(),
        StoreWiringOpts {
            cfg_path: Some(&cfg_bad),
            principal: Some("lead"),
            role: Some("lead"),
            force_keep_alive_watch: true,
            ..Default::default()
        },
    )
    .err()
    .expect("non-boolean node_watch must fail closed");
    assert!(err.contains("[store].node_watch"), "unexpected error: {err}");
}

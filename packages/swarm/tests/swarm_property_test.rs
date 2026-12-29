//! Deterministic property-based tests (`proptest`) and exhaustive finite-state model checks
//! (`stateright`) covering `impromptu_swarm` task DAG acyclicity/readiness, CAS `expected_version`
//! and `claim_if_unassigned`, `wl:*` tag protection, and `ReviewGate` quorum/retraction/self-approval
//! invariants against a live `Store` with `Swarm::default()` hooks installed.

mod support;
#[allow(unused_imports)]
use support::configure_swarm_store;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use impromptu_store::{
    Caller, CommitError, CommitOp, Edge, Handle, MemoryBackend, Node, NodeQuery, Store,
    StoreBackend,
};
use impromptu_swarm::edges::{node_readiness, TAG_REVIEW};
use impromptu_tasks::{review_task_in_store as task_review, ReviewVerdict, TaskReviewReq};
use impromptu_swarm::{
    actor_upsert, ActorUpsertReq, Swarm, EDGE_KIND_APPROVES,
    EDGE_KIND_ASSIGNED_TO, EDGE_KIND_BLOCKS, EDGE_KIND_DEPENDS_ON, EDGE_KIND_REQUESTS_CHANGES,
    EDGE_KIND_REVIEW_BY,
};
use impromptu_tasks::{TaskCreateReq, TaskStatus, TaskUpdateReq, SELF_CLAIM_GRACE_MS, STALLED_OWNER_STEAL_MS};
use proptest::prelude::*;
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

use proptest::test_runner::{Config, RngAlgorithm, RngSeed, TestRunner};
use serde_json::json;
use stateright::{Checker, Model, Property};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;

const SEED_DAG: u64 = 0x5A20_0001_2026_1222;
const SEED_LIFECYCLE: u64 = 0x5A20_0002_2026_1222;

const DAG_IDS: [&str; 4] = ["t-0", "t-1", "t-2", "t-3"];
const LEAD: &str = "agent:lead";
const W1: &str = "agent:w1";
const W2: &str = "agent:w2";
const REV1: &str = "agent:rev1";
const REV2: &str = "agent:rev2";
const ALL_ACTORS: [&str; 5] = [LEAD, W1, W2, REV1, REV2];

fn run_seeded<S, F>(name: &str, default_seed: u64, cases: u32, strategy: S, test: F)
where
    S: Strategy,
    F: Fn(S::Value) -> Result<(), TestCaseError>,
{
    let seed = std::env::var("PROPTEST_RNG_SEED")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(default_seed);
    let config = Config {
        cases,
        max_shrink_iters: 256,
        failure_persistence: None,
        rng_algorithm: RngAlgorithm::ChaCha,
        rng_seed: RngSeed::Fixed(seed),
        ..Config::default()
    };
    let mut runner = TestRunner::new(config);
    if let Err(err) = runner.run(&strategy, test) {
        panic!("{name} failed (replay with PROPTEST_RNG_SEED={seed}): {err}");
    }
}

fn clocked_swarm_store(start_ms: i64) -> (Store, Arc<MemoryBackend>, Arc<AtomicI64>) {
    let clock = Arc::new(AtomicI64::new(start_ms));
    let clk = Arc::clone(&clock);
    let backend =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || clk.load(Ordering::SeqCst))));
    let store = Store::from_backend(Arc::clone(&backend) as Arc<dyn StoreBackend>);
    configure_swarm_store(&store);
    store.install_hook_plugin(&Swarm::default()).unwrap();
    store.install_hook_plugin(&impromptu_tasks::TaskDag::default()).unwrap();
    (store, backend, clock)
}

fn register_actors(store: &Store) {
    for a in ALL_ACTORS {
        actor_upsert(
            store,
            &Caller::new(a),
            ActorUpsertReq { id: Some(a.into()), ..Default::default() },
        )
        .unwrap();
    }
}

fn status_tags(node: &Node) -> Vec<&str> {
    node.tags.iter().filter_map(|t| t.strip_prefix("status:")).collect()
}

fn single_status(node: &Node) -> Result<String, String> {
    let sts = status_tags(node);
    if sts.len() != 1 {
        return Err(format!("node {} has status tags {:?}", node.id, sts));
    }
    let body_st = node.body.get("status").and_then(|v| v.as_str());
    if body_st != Some(sts[0]) {
        return Err(format!(
            "node {} status tag {:?} != body.status {:?}",
            node.id, sts[0], body_st
        ));
    }
    Ok(sts[0].to_string())
}

fn dep_edges_snapshot(store: &Store) -> Vec<Edge> {
    let mut out = store.edge_list_by_kind(None, None, Some(EDGE_KIND_DEPENDS_ON)).unwrap();
    out.extend(store.edge_list_by_kind(None, None, Some(EDGE_KIND_BLOCKS)).unwrap());
    out.sort_by(|a, b| (&a.src, &a.dst, &a.kind).cmp(&(&b.src, &b.dst, &b.kind)));
    out
}

/// Returns `(blocker, dependent)` pairs derived from live `depends_on` and `blocks` edges.
fn blocker_pairs(edges: &[Edge]) -> BTreeSet<(String, String)> {
    let mut pairs = BTreeSet::new();
    for e in edges {
        let Some(dst_id) = e.dst.strip_prefix("node:") else {
            continue;
        };
        if e.kind == EDGE_KIND_DEPENDS_ON {
            pairs.insert((dst_id.to_string(), e.src.clone()));
        } else if e.kind == EDGE_KIND_BLOCKS {
            pairs.insert((e.src.clone(), dst_id.to_string()));
        }
    }
    pairs
}

fn is_acyclic(nodes: &[&str], pairs: &BTreeSet<(String, String)>) -> bool {
    let mut indeg: BTreeMap<String, usize> = nodes.iter().map(|n| ((*n).into(), 0)).collect();
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (blocker, dep) in pairs {
        if blocker == dep {
            return false;
        }
        indeg.entry(blocker.clone()).or_insert(0);
        *indeg.entry(dep.clone()).or_insert(0) += 1;
        adj.entry(blocker.clone()).or_default().push(dep.clone());
    }
    let mut q: VecDeque<String> =
        indeg.iter().filter(|(_, &d)| d == 0).map(|(k, _)| k.clone()).collect();
    let mut visited = 0usize;
    while let Some(u) = q.pop_front() {
        visited += 1;
        if let Some(nexts) = adj.get(&u) {
            for v in nexts {
                let d = indeg.get_mut(v).unwrap();
                *d -= 1;
                if *d == 0 {
                    q.push_back(v.clone());
                }
            }
        }
    }
    visited == indeg.len()
}

fn arb_status() -> impl Strategy<Value = TaskStatus> {
    prop_oneof![
        Just(TaskStatus::Todo),
        Just(TaskStatus::InProgress),
        Just(TaskStatus::InReview),
        Just(TaskStatus::Approved),
        Just(TaskStatus::Blocked),
        Just(TaskStatus::Done),
    ]
}

#[derive(Debug, Clone)]
enum DagStep {
    PutDep { src: usize, dst: usize, use_blocks: bool },
    DeleteDep { src: usize, dst: usize, use_blocks: bool },
    BatchDeps(Vec<(bool, usize, usize, bool)>),
    SetStatus { idx: usize, status: TaskStatus },
    RawMultiStatus { idx: usize },
    RawNonNodeDep { idx: usize },
}

fn arb_dag_step() -> impl Strategy<Value = DagStep> {
    let n = 0usize..DAG_IDS.len();
    prop_oneof![
        4 => (n.clone(), n.clone(), any::<bool>())
            .prop_map(|(src, dst, use_blocks)| DagStep::PutDep { src, dst, use_blocks }),
        2 => (n.clone(), n.clone(), any::<bool>())
            .prop_map(|(src, dst, use_blocks)| DagStep::DeleteDep { src, dst, use_blocks }),
        2 => prop::collection::vec((any::<bool>(), n.clone(), n.clone(), any::<bool>()), 1..=3)
            .prop_map(DagStep::BatchDeps),
        4 => (n.clone(), arb_status()).prop_map(|(idx, status)| DagStep::SetStatus { idx, status }),
        1 => n.clone().prop_map(|idx| DagStep::RawMultiStatus { idx }),
        1 => n.prop_map(|idx| DagStep::RawNonNodeDep { idx }),
    ]
}

#[test]
fn swarm_prop_task_dag_acyclicity_and_readiness() {
    let saw_edge_added = Cell::new(0usize);
    let saw_cycle_vetoed = Cell::new(0usize);
    let saw_blocked_vetoed = Cell::new(0usize);
    let saw_done = Cell::new(0usize);
    let saw_multi_status_vetoed = Cell::new(0usize);

    run_seeded(
        "swarm_prop_task_dag_acyclicity_and_readiness",
        SEED_DAG,
        80,
        prop::collection::vec(arb_dag_step(), 1..=22),
        |steps| {
            let (store, _backend, _clock) = clocked_swarm_store(1_000_000);
            let lead = Caller::new(LEAD);
            for id in DAG_IDS {
                task_create(
                    &store,
                    &lead,
                    TaskCreateReq {
                        id: Some(id.into()),
                        title: format!("Task {id}"),
                        required_approvals: Some(0),
                        ..Default::default()
                    },
                )
                .unwrap();
            }

            for (step_idx, step) in steps.into_iter().enumerate() {
                let before_nodes: Vec<Node> =
                    DAG_IDS.iter().map(|id| store.node_get(id).unwrap().unwrap()).collect();
                let before_edges = dep_edges_snapshot(&store);
                let before_pairs = blocker_pairs(&before_edges);

                let ok = match step {
                    DagStep::PutDep { src, dst, use_blocks } => {
                        let kind = if use_blocks { EDGE_KIND_BLOCKS } else { EDGE_KIND_DEPENDS_ON };
                        let res = store.edge_put_kind(
                            &lead,
                            DAG_IDS[src],
                            &Handle::Node(DAG_IDS[dst].into()),
                            kind,
                        );
                        let mut cand = before_pairs.clone();
                        if use_blocks {
                            cand.insert((DAG_IDS[src].into(), DAG_IDS[dst].into()));
                        } else {
                            cand.insert((DAG_IDS[dst].into(), DAG_IDS[src].into()));
                        }
                        if !is_acyclic(&DAG_IDS, &cand) {
                            prop_assert!(
                                res.is_err(),
                                "step {}: cyclic edge {}->{} ({}) accepted",
                                step_idx,
                                src,
                                dst,
                                kind
                            );
                            saw_cycle_vetoed.set(saw_cycle_vetoed.get() + 1);
                        } else if res.is_ok() {
                            saw_edge_added.set(saw_edge_added.get() + 1);
                        }
                        res.is_ok()
                    }
                    DagStep::DeleteDep { src, dst, use_blocks } => {
                        let kind = if use_blocks { EDGE_KIND_BLOCKS } else { EDGE_KIND_DEPENDS_ON };
                        store
                            .edge_delete_kind(
                                &lead,
                                DAG_IDS[src],
                                &Handle::Node(DAG_IDS[dst].into()),
                                kind,
                            )
                            .is_ok()
                    }
                    DagStep::BatchDeps(items) => {
                        let ops: Vec<CommitOp> = items
                            .into_iter()
                            .map(|(add, src, dst, use_blocks)| {
                                let kind = Some(
                                    if use_blocks { EDGE_KIND_BLOCKS } else { EDGE_KIND_DEPENDS_ON }
                                        .to_string(),
                                );
                                if add {
                                    CommitOp::PutEdge {
                                        actor: LEAD.into(),
                                        src: DAG_IDS[src].into(),
                                        dst: Handle::Node(DAG_IDS[dst].into()),
                                        kind,
                                    }
                                } else {
                                    CommitOp::DeleteEdge {
                                        actor: LEAD.into(),
                                        src: DAG_IDS[src].into(),
                                        dst: Handle::Node(DAG_IDS[dst].into()),
                                        kind,
                                    }
                                }
                            })
                            .collect();
                        let res = store.commit_as(&lead, &[], &ops);
                        if res.is_err() {
                            saw_cycle_vetoed.set(saw_cycle_vetoed.get() + 1);
                        }
                        res.is_ok()
                    }
                    DagStep::SetStatus { idx, status } => {
                        let id = DAG_IDS[idx];
                        let prev_st = single_status(&before_nodes[idx]).unwrap();
                        let was_ready = node_readiness(&store, id).unwrap().ready;
                        let entering_gated = matches!(
                            status,
                            TaskStatus::InProgress | TaskStatus::InReview | TaskStatus::Approved
                        ) && prev_st != status.as_str();
                        let res = task_update(
                            &store,
                            &lead,
                            TaskUpdateReq {
                                task_id: id.into(),
                                status: Some(status),
                                ..Default::default()
                            },
                        );
                        if entering_gated && !was_ready {
                            prop_assert!(
                                res.is_err(),
                                "step {}: blocked task {} entered {:?}",
                                step_idx,
                                id,
                                status
                            );
                            saw_blocked_vetoed.set(saw_blocked_vetoed.get() + 1);
                        } else if res.is_ok() && status == TaskStatus::Done {
                            saw_done.set(saw_done.get() + 1);
                        }
                        res.is_ok()
                    }
                    DagStep::RawMultiStatus { idx } => {
                        let prev_st = single_status(&before_nodes[idx]).unwrap();
                        let other = if prev_st == "todo" { "status:blocked" } else { "status:todo" };
                        let res = store.commit_as(
                            &lead,
                            &[],
                            &[CommitOp::AddTags {
                                id: DAG_IDS[idx].into(),
                                tags: vec![other.into()],
                                actor: LEAD.into(),
                            }],
                        );
                        prop_assert!(res.is_err(), "step {}: multi-status tag accepted", step_idx);
                        saw_multi_status_vetoed.set(saw_multi_status_vetoed.get() + 1);
                        false
                    }
                    DagStep::RawNonNodeDep { idx } => {
                        let res = store.edge_put_kind(
                            &lead,
                            DAG_IDS[idx],
                            &Handle::Agent("w1".into()),
                            EDGE_KIND_DEPENDS_ON,
                        );
                        prop_assert!(res.is_err(), "step {}: non-node dep accepted", step_idx);
                        false
                    }
                };

                let after_nodes: Vec<Node> =
                    DAG_IDS.iter().map(|id| store.node_get(id).unwrap().unwrap()).collect();
                let after_edges = dep_edges_snapshot(&store);
                if !ok {
                    prop_assert_eq!(&after_nodes, &before_nodes, "step {}: node leaked", step_idx);
                    prop_assert_eq!(&after_edges, &before_edges, "step {}: edge leaked", step_idx);
                }

                let pairs = blocker_pairs(&after_edges);
                prop_assert!(
                    is_acyclic(&DAG_IDS, &pairs),
                    "step {}: live dependency graph contains cycle: {:?}",
                    step_idx,
                    pairs
                );
                let mut statuses = BTreeMap::new();
                for n in &after_nodes {
                    let st = single_status(n).map_err(TestCaseError::fail)?;
                    statuses.insert(n.id.clone(), st);
                }
                for id in DAG_IDS {
                    let ready = node_readiness(&store, id).unwrap();
                    let want_blockers: BTreeSet<String> = pairs
                        .iter()
                        .filter(|(b, d)| d == id && statuses.get(b).map(String::as_str) != Some("done"))
                        .map(|(b, _)| b.clone())
                        .collect();
                    let got_blockers: BTreeSet<String> =
                        ready.blocking.iter().map(|b| b.node_id.clone()).collect();
                    prop_assert_eq!(got_blockers, want_blockers, "step {}: readiness {}", step_idx, id);
                    prop_assert_eq!(ready.ready, ready.blocking.is_empty());
                }
            }
            Ok(())
        },
    );

    assert!(saw_edge_added.get() > 20, "edge_added={}", saw_edge_added.get());
    assert!(saw_cycle_vetoed.get() > 10, "cycle_vetoed={}", saw_cycle_vetoed.get());
    assert!(saw_blocked_vetoed.get() > 5, "blocked_vetoed={}", saw_blocked_vetoed.get());
    assert!(saw_done.get() > 10, "done={}", saw_done.get());
    assert!(saw_multi_status_vetoed.get() > 5, "multi_status={}", saw_multi_status_vetoed.get());
}

#[derive(Debug, Clone)]
enum LifecycleStep {
    Claim { worker: usize, cas_delta: Option<i8> },
    UpdateStatus { actor: usize, status: TaskStatus, cas_delta: Option<i8>, strip_req: bool },
    Review { actor: usize, verdict: ReviewVerdict },
    QuietProgress { worker: usize, cas_delta: Option<i8> },
    InjectWlTag { worker: usize },
    AdvanceClock { dt_ms: i64 },
}

fn arb_lifecycle_step() -> impl Strategy<Value = LifecycleStep> {
    let cas = prop_oneof![
        3 => Just(None),
        2 => Just(Some(0i8)),
        1 => Just(Some(-1i8)),
        1 => Just(Some(1i8)),
    ];
    prop_oneof![
        3 => (0usize..2, cas.clone()).prop_map(|(worker, cas_delta)| LifecycleStep::Claim { worker, cas_delta }),
        4 => (0usize..4, arb_status(), cas.clone(), any::<bool>())
            .prop_map(|(actor, status, cas_delta, strip_req)| LifecycleStep::UpdateStatus {
                actor,
                status,
                cas_delta,
                strip_req,
            }),
        4 => (0usize..ALL_ACTORS.len(), prop_oneof![Just(ReviewVerdict::Approve), Just(ReviewVerdict::Changes)])
            .prop_map(|(actor, verdict)| LifecycleStep::Review { actor, verdict }),
        2 => (0usize..2, cas).prop_map(|(worker, cas_delta)| LifecycleStep::QuietProgress { worker, cas_delta }),
        1 => (0usize..2).prop_map(|worker| LifecycleStep::InjectWlTag { worker }),
        2 => prop_oneof![
            Just(0i64),
            Just(1_000i64),
            Just(SELF_CLAIM_GRACE_MS + 1),
            Just(STALLED_OWNER_STEAL_MS + 1),
        ]
            .prop_map(|dt_ms| LifecycleStep::AdvanceClock { dt_ms }),
    ]
}

fn expected_ver(cur: u64, delta: Option<i8>) -> Option<u64> {
    delta.map(|d| (cur as i64 + i64::from(d)).max(0) as u64)
}

fn task_review_edges(store: &Store, tid: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let dst = Handle::Node(tid.into()).as_str();
    let app = store
        .edge_list_by_kind(None, Some(&dst), Some(EDGE_KIND_APPROVES))
        .unwrap()
        .into_iter()
        .map(|e| e.src)
        .collect();
    let chg = store
        .edge_list_by_kind(None, Some(&dst), Some(EDGE_KIND_REQUESTS_CHANGES))
        .unwrap()
        .into_iter()
        .map(|e| e.src)
        .collect();
    (app, chg)
}

fn task_assignees(store: &Store, tid: &str) -> Vec<String> {
    store
        .edge_list_by_kind(Some(tid), None, Some(EDGE_KIND_ASSIGNED_TO))
        .unwrap()
        .into_iter()
        .map(|e| e.dst)
        .collect()
}

fn review_node_count(store: &Store) -> usize {
    store
        .node_query(NodeQuery { tags: vec![TAG_REVIEW.into()], ..Default::default() })
        .unwrap()
        .len()
}

#[test]
fn swarm_prop_task_cas_claim_and_review_lifecycle() {
    let saw_approved = Cell::new(0usize);
    let saw_retracted = Cell::new(0usize);
    let saw_self_veto = Cell::new(0usize);
    let saw_cas_reject = Cell::new(0usize);
    let saw_claim = Cell::new(0usize);

    run_seeded(
        "swarm_prop_task_cas_claim_and_review_lifecycle",
        SEED_LIFECYCLE,
        80,
        (1usize..=2, any::<bool>(), prop::collection::vec(arb_lifecycle_step(), 1..=22)),
        |(req_approvals, pre_assigned, steps)| {
            let (store, _backend, clock) = clocked_swarm_store(2_000_000);
            register_actors(&store);
            let created = task_create(
                &store,
                &Caller::new(LEAD),
                TaskCreateReq {
                    title: "Lifecycle property task".into(),
                    owner: pre_assigned.then(|| W1.to_string()),
                    reviewers: vec![REV1.into(), REV2.into()],
                    required_approvals: Some(req_approvals as u32),
                    ..Default::default()
                },
            )
            .unwrap();
            let tid = created.task.id;
            let workers = [W1, W2];

            for (step_idx, step) in steps.into_iter().enumerate() {
                let before = store.node_get(&tid).unwrap().unwrap();
                let before_st = single_status(&before).unwrap();
                let before_req = before
                    .body
                    .get("required_approvals")
                    .and_then(|v| v.as_u64())
                    .map_or(2, |n| n as usize);
                let (before_app, before_chg) = task_review_edges(&store, &tid);
                let before_assignees = task_assignees(&store, &tid);
                let before_rev_nodes = review_node_count(&store);

                match step {
                    LifecycleStep::AdvanceClock { dt_ms } => {
                        clock.fetch_add(dt_ms, Ordering::SeqCst);
                    }
                    LifecycleStep::Claim { worker, cas_delta } => {
                        let ev = expected_ver(before.version, cas_delta);
                        let res = task_update(
                            &store,
                            &Caller::new(workers[worker]),
                            TaskUpdateReq {
                                task_id: tid.clone(),
                                claim_if_unassigned: Some(true),
                                expected_version: ev,
                                ..Default::default()
                            },
                        );
                        if ev.is_some_and(|v| v != before.version) {
                            prop_assert!(res.is_err(), "step {}: stale CAS claim succeeded", step_idx);
                            saw_cas_reject.set(saw_cas_reject.get() + 1);
                        } else if res.is_ok() {
                            saw_claim.set(saw_claim.get() + 1);
                        }
                        if res.is_err() {
                            prop_assert_eq!(store.node_get(&tid).unwrap().unwrap(), before.clone());
                            prop_assert_eq!(task_assignees(&store, &tid), before_assignees);
                        }
                    }
                    LifecycleStep::UpdateStatus { actor, status, cas_delta, strip_req } => {
                        let ev = expected_ver(before.version, cas_delta);
                        let res = task_update(
                            &store,
                            &Caller::new(ALL_ACTORS[actor]),
                            TaskUpdateReq {
                                task_id: tid.clone(),
                                status: Some(status),
                                expected_version: ev,
                                required_approvals: strip_req.then_some(0),
                                ..Default::default()
                            },
                        );
                        if ev.is_some_and(|v| v != before.version) {
                            prop_assert!(res.is_err(), "step {}: stale CAS update succeeded", step_idx);
                            saw_cas_reject.set(saw_cas_reject.get() + 1);
                        }
                        let entering_gated =
                            matches!(status, TaskStatus::Approved | TaskStatus::Done)
                                && before_st != status.as_str();
                        let has_quorum =
                            before_chg.is_empty() && before_app.len() >= before_req;
                        if entering_gated && !has_quorum {
                            prop_assert!(
                                res.is_err(),
                                "step {}: entered {:?} without quorum (app={:?} chg={:?} req={} strip={})",
                                step_idx,
                                status,
                                before_app,
                                before_chg,
                                before_req,
                                strip_req
                            );
                        }
                        if res.is_err() {
                            prop_assert_eq!(store.node_get(&tid).unwrap().unwrap(), before.clone());
                        }
                    }
                    LifecycleStep::Review { actor, verdict } => {
                        let who = ALL_ACTORS[actor];
                        let is_self = who == LEAD || before_assignees.iter().any(|a| a == who);
                        let res = task_review(
                            &store,
                            &Caller::new(who),
                            TaskReviewReq {
                                task_id: tid.clone(),
                                verdict,
                                comment: Some("prop review".into()),
                                defect_class: None,
                                store: None,
                            },
                        );
                        if is_self && verdict == ReviewVerdict::Approve {
                            prop_assert!(
                                res.is_err(),
                                "step {}: self-approval by {} accepted",
                                step_idx,
                                who
                            );
                            saw_self_veto.set(saw_self_veto.get() + 1);
                        }
                        match res {
                            Ok(out) => {
                                if out.retracted_verdict.is_some() {
                                    saw_retracted.set(saw_retracted.get() + 1);
                                }
                            }
                            Err(_) => {
                                prop_assert_eq!(review_node_count(&store), before_rev_nodes);
                                prop_assert_eq!(
                                    task_review_edges(&store, &tid),
                                    (before_app.clone(), before_chg.clone())
                                );
                            }
                        }
                    }
                    LifecycleStep::QuietProgress { worker, cas_delta } => {
                        let ev = expected_ver(before.version, cas_delta);
                        let res = task_update(
                            &store,
                            &Caller::new(workers[worker]),
                            TaskUpdateReq {
                                task_id: tid.clone(),
                                active_form: Some("Checking invariants".into()),
                                expected_version: ev,
                                ..Default::default()
                            },
                        );
                        if ev.is_some_and(|v| v != before.version) {
                            prop_assert!(
                                matches!(res, Err(CommitError::PreconditionFailed(_))),
                                "step {}: expected PreconditionFailed, got {:?}",
                                step_idx,
                                res
                            );
                            saw_cas_reject.set(saw_cas_reject.get() + 1);
                            prop_assert_eq!(store.node_get(&tid).unwrap().unwrap(), before.clone());
                        }
                    }
                    LifecycleStep::InjectWlTag { worker } => {
                        let _ = task_update(
                            &store,
                            &Caller::new(workers[worker]),
                            TaskUpdateReq {
                                task_id: tid.clone(),
                                tags: Some(vec!["wl:injected".into(), "topic:ok".into()]),
                                ..Default::default()
                            },
                        );
                    }
                }

                let after = store.node_get(&tid).unwrap().unwrap();
                let after_st = single_status(&after).map_err(TestCaseError::fail)?;
                prop_assert!(after.version >= before.version);
                prop_assert!(!after.has_tag("wl:injected"), "engine wl:* tag leaked");
                let (after_app, after_chg) = task_review_edges(&store, &tid);
                prop_assert!(
                    after_app.is_disjoint(&after_chg),
                    "step {}: dual verdict edges app={:?} chg={:?}",
                    step_idx,
                    after_app,
                    after_chg
                );
                let after_assignees = task_assignees(&store, &tid);
                prop_assert!(
                    after_assignees.len() <= 1,
                    "step {}: multiple assignees {:?}",
                    step_idx,
                    after_assignees
                );
                if after_st == "approved" {
                    saw_approved.set(saw_approved.get() + 1);
                }
            }
            Ok(())
        },
    );

    assert!(saw_approved.get() > 5, "approved={}", saw_approved.get());
    assert!(saw_retracted.get() > 5, "retracted={}", saw_retracted.get());
    assert!(saw_self_veto.get() > 10, "self_veto={}", saw_self_veto.get());
    assert!(saw_cas_reject.get() > 10, "cas_reject={}", saw_cas_reject.get());
    assert!(saw_claim.get() > 5, "claim={}", saw_claim.get());
}

// --- Exhaustive `stateright` model check of claim + CAS + 2/2 ReviewGate transitions ---

static MODEL_TASK_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CoreKey {
    status: MStatus,
    owner: MOwner,
    v1: MVote,
    v2: MVote,
    action: ReviewModelAction,
}

#[derive(Clone, Copy, Debug)]
struct StepOutcome {
    status: Option<MStatus>,
    owner: MOwner,
    v1: MVote,
    v2: MVote,
    retracted_changes: bool,
    no_dual_verdict: bool,
    no_self_approval: bool,
    no_claim_steal: bool,
    no_stale_cas_write: bool,
    no_unapproved_entry: bool,
    no_review_leak: bool,
}

struct ModelTemplate {
    actor_nodes: Vec<Node>,
    task_tags: Vec<String>,
    task_body: serde_json::Value,
}

impl ModelTemplate {
    fn capture() -> Self {
        let (store, _backend, _clock) = clocked_swarm_store(5_000_000);
        register_actors(&store);
        let actor_nodes = ALL_ACTORS
            .iter()
            .map(|a| store.node_get(a).unwrap().unwrap())
            .collect();
        let created = task_create(
            &store,
            &Caller::new(LEAD),
            TaskCreateReq {
                id: Some("mt-template".into()),
                title: "Model task".into(),
                reviewers: vec![REV1.into(), REV2.into()],
                required_approvals: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        let task_tags = created
            .task
            .tags
            .into_iter()
            .filter(|t| !t.starts_with("status:"))
            .collect();
        let mut task_body = created.task.body;
        if let Some(obj) = task_body.as_object_mut() {
            obj.remove("thread_id");
        }
        Self { actor_nodes, task_tags, task_body }
    }
}

struct ModelHarness {
    template: Arc<ModelTemplate>,
    store: Store,
    backend: Arc<MemoryBackend>,
    uses: usize,
    cache: BTreeMap<CoreKey, StepOutcome>,
}

impl ModelHarness {
    fn fresh_store(template: &ModelTemplate) -> (Store, Arc<MemoryBackend>) {
        let (store, backend, _clock) = clocked_swarm_store(5_000_000);
        let ops: Vec<CommitOp> = template
            .actor_nodes
            .iter()
            .map(|n| CommitOp::PutNode {
                id: Some(n.id.clone()),
                tags: n.tags.clone(),
                owner: n.owner.clone(),
                body: n.body.clone(),
            })
            .collect();
        backend.commit(&[], &ops).unwrap();
        (store, backend)
    }

    fn new() -> Self {
        let template = Arc::new(ModelTemplate::capture());
        let (store, backend) = Self::fresh_store(&template);
        Self { template, store, backend, uses: 0, cache: BTreeMap::new() }
    }

    fn reset_if_full(&mut self) {
        if self.uses >= 16 {
            let (store, backend) = Self::fresh_store(&self.template);
            self.store = store;
            self.backend = backend;
            self.uses = 0;
        }
        self.uses += 1;
    }
}

thread_local! {
    static SWARM_HARNESS: RefCell<ModelHarness> = RefCell::new(ModelHarness::new());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum MStatus {
    Todo,
    InProgress,
    InReview,
    Approved,
    Done,
}

impl MStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::InReview => "in_review",
            Self::Approved => "approved",
            Self::Done => "done",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "todo" => Some(Self::Todo),
            "in_progress" => Some(Self::InProgress),
            "in_review" => Some(Self::InReview),
            "approved" => Some(Self::Approved),
            "done" => Some(Self::Done),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum MOwner {
    None,
    W1,
    W2,
}

impl MOwner {
    fn as_str(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::W1 => Some(W1),
            Self::W2 => Some(W2),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum MVote {
    None,
    Approve,
    Changes,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ReviewModelState {
    status: MStatus,
    owner: MOwner,
    v1: MVote,
    v2: MVote,
    saw_retraction: bool,
    single_status_ok: bool,
    no_dual_verdict: bool,
    no_self_approval: bool,
    no_claim_steal: bool,
    no_stale_cas_write: bool,
    no_unapproved_entry: bool,
    no_review_leak: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ReviewModelAction {
    ClaimW1,
    ClaimW2,
    MoveInProgress,
    MoveInReview,
    MoveApproved,
    MoveDone,
    StripQuorumAndApprove,
    Review { rev: u8, approve: bool },
    SelfApprove,
    StaleCas,
}

struct ReviewGateModel;

fn materialize_task(h: &ModelHarness, st: &ReviewModelState, tid: &str) -> u64 {
    let mut tags = h.template.task_tags.clone();
    tags.push(format!("status:{}", st.status.as_str()));
    let mut body = h.template.task_body.clone();
    body["status"] = json!(st.status.as_str());
    if let Some(owner) = st.owner.as_str() {
        body["owner"] = json!(owner);
    }
    let mut ops = vec![
        CommitOp::PutNode {
            id: Some(tid.into()),
            tags,
            owner: LEAD.into(),
            body,
        },
        CommitOp::PutEdge {
            actor: LEAD.into(),
            src: tid.into(),
            dst: Handle::parse(REV1).unwrap(),
            kind: Some(EDGE_KIND_REVIEW_BY.into()),
        },
        CommitOp::PutEdge {
            actor: LEAD.into(),
            src: tid.into(),
            dst: Handle::parse(REV2).unwrap(),
            kind: Some(EDGE_KIND_REVIEW_BY.into()),
        },
    ];
    if let Some(owner) = st.owner.as_str() {
        ops.push(CommitOp::PutEdge {
            actor: LEAD.into(),
            src: tid.into(),
            dst: Handle::parse(owner).unwrap(),
            kind: Some(EDGE_KIND_ASSIGNED_TO.into()),
        });
    }
    for (rev, vote) in [(REV1, st.v1), (REV2, st.v2)] {
        let kind = match vote {
            MVote::None => continue,
            MVote::Approve => EDGE_KIND_APPROVES,
            MVote::Changes => EDGE_KIND_REQUESTS_CHANGES,
        };
        ops.push(CommitOp::PutEdge {
            actor: rev.into(),
            src: rev.into(),
            dst: Handle::Node(tid.into()),
            kind: Some(kind.into()),
        });
    }
    let res = h.backend.commit(&[], &ops).unwrap();
    res.nodes[0].version
}

impl Model for ReviewGateModel {
    type State = ReviewModelState;
    type Action = ReviewModelAction;

    fn init_states(&self) -> Vec<Self::State> {
        vec![ReviewModelState {
            status: MStatus::Todo,
            owner: MOwner::None,
            v1: MVote::None,
            v2: MVote::None,
            saw_retraction: false,
            single_status_ok: true,
            no_dual_verdict: true,
            no_self_approval: true,
            no_claim_steal: true,
            no_stale_cas_write: true,
            no_unapproved_entry: true,
            no_review_leak: true,
        }]
    }

    fn actions(&self, state: &Self::State, actions: &mut Vec<Self::Action>) {
        if !(state.single_status_ok
            && state.no_dual_verdict
            && state.no_self_approval
            && state.no_claim_steal
            && state.no_stale_cas_write
            && state.no_unapproved_entry
            && state.no_review_leak)
        {
            return;
        }
        actions.extend([
            ReviewModelAction::ClaimW1,
            ReviewModelAction::ClaimW2,
            ReviewModelAction::MoveInProgress,
            ReviewModelAction::MoveInReview,
            ReviewModelAction::MoveApproved,
            ReviewModelAction::MoveDone,
            ReviewModelAction::StripQuorumAndApprove,
            ReviewModelAction::Review { rev: 0, approve: true },
            ReviewModelAction::Review { rev: 0, approve: false },
            ReviewModelAction::Review { rev: 1, approve: true },
            ReviewModelAction::Review { rev: 1, approve: false },
            ReviewModelAction::SelfApprove,
            ReviewModelAction::StaleCas,
        ]);
    }

    fn next_state(&self, last: &Self::State, action: Self::Action) -> Option<Self::State> {
        let key = CoreKey {
            status: last.status,
            owner: last.owner,
            v1: last.v1,
            v2: last.v2,
            action,
        };
        let outcome = SWARM_HARNESS.with(|cell| {
            let mut h = cell.borrow_mut();
            if let Some(&cached) = h.cache.get(&key) {
                return cached;
            }
            h.reset_if_full();
            let tid = format!("mt-{}", MODEL_TASK_COUNTER.fetch_add(1, Ordering::Relaxed));
            let ver = materialize_task(&h, last, &tid);
            let before_rev_nodes = review_node_count(&h.store);
            let before_node = h.store.node_get(&tid).unwrap().unwrap();
            let mut next = StepOutcome {
                status: Some(last.status),
                owner: last.owner,
                v1: last.v1,
                v2: last.v2,
                retracted_changes: false,
                no_dual_verdict: true,
                no_self_approval: true,
                no_claim_steal: true,
                no_stale_cas_write: true,
                no_unapproved_entry: true,
                no_review_leak: true,
            };

            match action {
                ReviewModelAction::ClaimW1 | ReviewModelAction::ClaimW2 => {
                    let who = if action == ReviewModelAction::ClaimW1 { W1 } else { W2 };
                    let res = task_update(
                        &h.store,
                        &Caller::new(who),
                        TaskUpdateReq {
                            task_id: tid.clone(),
                            claim_if_unassigned: Some(true),
                            ..Default::default()
                        },
                    );
                    if last.owner != MOwner::None && res.is_ok() {
                        next.no_claim_steal = false;
                    }
                }
                ReviewModelAction::MoveInProgress
                | ReviewModelAction::MoveInReview
                | ReviewModelAction::MoveApproved
                | ReviewModelAction::MoveDone => {
                    let (who, target) = match action {
                        ReviewModelAction::MoveInProgress => (W1, TaskStatus::InProgress),
                        ReviewModelAction::MoveInReview => (W1, TaskStatus::InReview),
                        ReviewModelAction::MoveApproved => (LEAD, TaskStatus::Approved),
                        ReviewModelAction::MoveDone => (LEAD, TaskStatus::Done),
                        _ => unreachable!(),
                    };
                    let _ = task_update(
                        &h.store,
                        &Caller::new(who),
                        TaskUpdateReq {
                            task_id: tid.clone(),
                            status: Some(target),
                            ..Default::default()
                        },
                    );
                }
                ReviewModelAction::StripQuorumAndApprove => {
                    let res = task_update(
                        &h.store,
                        &Caller::new(LEAD),
                        TaskUpdateReq {
                            task_id: tid.clone(),
                            status: Some(TaskStatus::Approved),
                            required_approvals: Some(0),
                            ..Default::default()
                        },
                    );
                    if res.is_ok()
                        && last.status != MStatus::Approved
                        && !(last.v1 == MVote::Approve && last.v2 == MVote::Approve)
                    {
                        next.no_unapproved_entry = false;
                    }
                    // Keep `required_approvals = 2` fixed across modeled states after probing.
                    if res.is_ok() && last.status == MStatus::Approved {
                        h.cache.insert(key, next);
                        return next;
                    }
                }
                ReviewModelAction::Review { rev, approve } => {
                    let who = if rev == 0 { REV1 } else { REV2 };
                    let verdict = if approve { ReviewVerdict::Approve } else { ReviewVerdict::Changes };
                    match task_review(
                        &h.store,
                        &Caller::new(who),
                        TaskReviewReq {
                            task_id: tid.clone(),
                            verdict,
                            comment: None,
                            defect_class: None,
                            store: None,
                        },
                    ) {
                        Ok(out) => {
                            if out.retracted_verdict == Some(ReviewVerdict::Changes) {
                                next.retracted_changes = true;
                            }
                        }
                        Err(_) => {
                            if review_node_count(&h.store) != before_rev_nodes {
                                next.no_review_leak = false;
                            }
                        }
                    }
                }
                ReviewModelAction::SelfApprove => {
                    let who = last.owner.as_str().unwrap_or(LEAD);
                    let res = task_review(
                        &h.store,
                        &Caller::new(who),
                        TaskReviewReq {
                            task_id: tid.clone(),
                            verdict: ReviewVerdict::Approve,
                            comment: None,
                            defect_class: None,
                            store: None,
                        },
                    );
                    if res.is_ok() {
                        next.no_self_approval = false;
                    } else if review_node_count(&h.store) != before_rev_nodes {
                        next.no_review_leak = false;
                    }
                }
                ReviewModelAction::StaleCas => {
                    let res = task_update(
                        &h.store,
                        &Caller::new(W1),
                        TaskUpdateReq {
                            task_id: tid.clone(),
                            active_form: Some("stale".into()),
                            expected_version: Some(ver.saturating_sub(1)),
                            ..Default::default()
                        },
                    );
                    let after_node = h.store.node_get(&tid).unwrap().unwrap();
                    if res.is_ok() || after_node != before_node {
                        next.no_stale_cas_write = false;
                    }
                }
            }

            let after = h.store.node_get(&tid).unwrap().unwrap();
            next.status = single_status(&after).ok().and_then(|s| MStatus::parse(&s));
            let assignees = task_assignees(&h.store, &tid);
            if assignees.len() > 1 {
                next.no_claim_steal = false;
            }
            next.owner = match assignees.first().map(String::as_str) {
                None => MOwner::None,
                Some(W1) => MOwner::W1,
                Some(W2) => MOwner::W2,
                Some(_) => {
                    next.no_claim_steal = false;
                    last.owner
                }
            };
            if last.owner != MOwner::None && next.owner != last.owner {
                next.no_claim_steal = false;
            }
            let (app, chg) = task_review_edges(&h.store, &tid);
            if !app.is_disjoint(&chg) {
                next.no_dual_verdict = false;
            }
            let vote_of = |r: &str| {
                if app.contains(r) {
                    MVote::Approve
                } else if chg.contains(r) {
                    MVote::Changes
                } else {
                    MVote::None
                }
            };
            next.v1 = vote_of(REV1);
            next.v2 = vote_of(REV2);

            let entered_gated = next.status.is_some_and(|st| {
                matches!(st, MStatus::Approved | MStatus::Done) && st != last.status
            });
            if entered_gated && !(next.v1 == MVote::Approve && next.v2 == MVote::Approve) {
                next.no_unapproved_entry = false;
            }
            h.cache.insert(key, next);
            next
        });

        Some(ReviewModelState {
            status: outcome.status.unwrap_or(last.status),
            owner: outcome.owner,
            v1: outcome.v1,
            v2: outcome.v2,
            saw_retraction: last.saw_retraction || outcome.retracted_changes,
            single_status_ok: last.single_status_ok && outcome.status.is_some(),
            no_dual_verdict: last.no_dual_verdict && outcome.no_dual_verdict,
            no_self_approval: last.no_self_approval && outcome.no_self_approval,
            no_claim_steal: last.no_claim_steal && outcome.no_claim_steal,
            no_stale_cas_write: last.no_stale_cas_write && outcome.no_stale_cas_write,
            no_unapproved_entry: last.no_unapproved_entry && outcome.no_unapproved_entry,
            no_review_leak: last.no_review_leak && outcome.no_review_leak,
        })
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::<Self>::always("exactly one status tag matching body.status", |_, s| {
                s.single_status_ok
            }),
            Property::<Self>::always("approves and requests_changes are mutually exclusive", |_, s| {
                s.no_dual_verdict
            }),
            Property::<Self>::always("self-approval is always vetoed", |_, s| s.no_self_approval),
            Property::<Self>::always("claim_if_unassigned never steals or double-assigns", |_, s| {
                s.no_claim_steal
            }),
            Property::<Self>::always("stale expected_version never mutates task", |_, s| {
                s.no_stale_cas_write
            }),
            Property::<Self>::always("approved/done never entered without 2/2 quorum", |_, s| {
                s.no_unapproved_entry
            }),
            Property::<Self>::always("rejected review leaks zero review nodes", |_, s| {
                s.no_review_leak
            }),
            Property::<Self>::sometimes("reaches claim by w1", |_, s| s.owner == MOwner::W1),
            Property::<Self>::sometimes("reaches claim by w2", |_, s| s.owner == MOwner::W2),
            Property::<Self>::sometimes("reaches approved after retracting changes", |_, s| {
                s.status == MStatus::Approved && s.saw_retraction
            }),
            Property::<Self>::sometimes("reaches done", |_, s| s.status == MStatus::Done),
        ]
    }
}

#[test]
fn swarm_model_review_gate_and_claim_state_machine() {
    let checker = ReviewGateModel.checker().threads(1).spawn_bfs().join();
    assert!(checker.is_done(), "expected exhaustive BFS completion");
    assert!(checker.unique_state_count() > 30);
    checker.assert_properties();
}

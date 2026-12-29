//! Deterministic property-based differential tests (`proptest`) and exhaustive finite-state
//! model checks (`stateright`) verifying `MemoryBackend` vs `SqliteBackend` equivalence across
//! nodes, normalized tags, edges, CAS preconditions, `op_dedupe` idempotency, and event sequencing.

use impromptu_store::{
    normalize_tag, normalize_tags, resolve_op_status, CommitError, CommitMeta, CommitOp,
    CommitResult, Edge, Handle, MemoryBackend, Node, NodeTagEntry, OpCompletion, OpDedupeLimits,
    OpReserveResult, OpStatusKind, OpStatusRecord, Precondition, SqliteBackend, StoreBackend,
    StoreEvent, StoreRead, StoreReadResult, TagCount, OP_DEDUPE_LEASE_TTL_MS,
};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, RngSeed, TestRunner};
use serde_json::{json, Map, Value};
use stateright::{Checker, Model, Property};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;

const DEFAULT_SEED_DIFF: u64 = 0x5702_E001_2026_1222;
const DEFAULT_SEED_TAGS: u64 = 0x5702_E002_2026_1222;
const DEFAULT_SEED_DEDUPE: u64 = 0x5702_E003_2026_1222;

const NODE_IDS: [&str; 4] = ["n-0", "n-1", "n-2", "n-3"];
const CALLERS: [&str; 2] = ["agent:alice", "agent:bob"];
const OP_IDS: [&str; 4] = ["op-0", "op-1", "op-2", "op-3"];
const BOOTS: [&str; 3] = ["boot-1", "boot-2", "boot-3"];
const HASHES: [&str; 2] = [
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
];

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

fn clocked_pair(start_ms: i64) -> (MemoryBackend, SqliteBackend, Arc<AtomicI64>) {
    let clock = Arc::new(AtomicI64::new(start_ms));
    let c1 = Arc::clone(&clock);
    let c2 = Arc::clone(&clock);
    let mem = MemoryBackend::new().with_clock(Arc::new(move || c1.load(Ordering::SeqCst)));
    let sql = SqliteBackend::open_in_memory()
        .expect("open in-memory sqlite")
        .with_clock(Arc::new(move || c2.load(Ordering::SeqCst)));
    (mem, sql, clock)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrKind {
    PreconditionFailed,
    IdempotencyConflict,
    PermissionDenied,
    Vetoed,
    DepthExceeded,
    Validation,
    Backend,
}

fn err_kind(e: &CommitError) -> ErrKind {
    match e {
        CommitError::PreconditionFailed(_) => ErrKind::PreconditionFailed,
        CommitError::IdempotencyConflict(_) => ErrKind::IdempotencyConflict,
        CommitError::PermissionDenied(_) => ErrKind::PermissionDenied,
        CommitError::Vetoed { .. } => ErrKind::Vetoed,
        CommitError::DepthExceeded { .. } => ErrKind::DepthExceeded,
        CommitError::Validation(_) => ErrKind::Validation,
        CommitError::Backend(_) => ErrKind::Backend,
    }
}

#[derive(Debug, Clone, PartialEq)]
struct NormCommitResult {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    events: Vec<StoreEvent>,
    head_seq: u64,
    client_op_id: Option<String>,
    deduped: bool,
    outcome_truncated: bool,
}

impl From<CommitResult> for NormCommitResult {
    fn from(r: CommitResult) -> Self {
        Self {
            nodes: r.nodes,
            edges: r.edges,
            events: r.events,
            head_seq: r.head_seq,
            client_op_id: r.client_op_id,
            deduped: r.deduped,
            outcome_truncated: r.outcome_truncated,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct BackendSnapshot {
    by_id: Vec<Option<Node>>,
    all_nodes: Vec<Node>,
    tag_counts: Vec<TagCount>,
    tag_entries: Vec<NodeTagEntry>,
    edges: Vec<Edge>,
    events: Vec<StoreEvent>,
    head_seq: u64,
    events_floor_seq: u64,
}

fn snapshot(b: &dyn StoreBackend) -> BackendSnapshot {
    let by_id = NODE_IDS
        .iter()
        .map(|id| match b.read(StoreRead::Node { id: (*id).into() }).unwrap() {
            StoreReadResult::Node(n) => n,
            other => panic!("expected Node, got {other:?}"),
        })
        .collect();
    let mut all_nodes = match b
        .read(StoreRead::Nodes {
            owner: None,
            tags: Vec::new(),
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: None,
        })
        .unwrap()
    {
        StoreReadResult::Nodes(v) => v,
        other => panic!("expected Nodes, got {other:?}"),
    };
    all_nodes.sort_by(|a, c| a.id.cmp(&c.id));
    let mut tag_counts = match b.read(StoreRead::TagCounts { prefix: None }).unwrap() {
        StoreReadResult::TagCounts(v) => v,
        other => panic!("expected TagCounts, got {other:?}"),
    };
    tag_counts.sort_by(|a, c| a.tag.cmp(&c.tag));
    let mut tag_entries = match b
        .read(StoreRead::NodeTagEntries {
            id: None,
            tag: None,
            before_ts: None,
            before_id: None,
            limit: None,
        })
        .unwrap()
    {
        StoreReadResult::NodeTagEntries(v) => v,
        other => panic!("expected NodeTagEntries, got {other:?}"),
    };
    tag_entries.sort_by(|a, c| (&a.node_id, &a.tag).cmp(&(&c.node_id, &c.tag)));
    let mut edges = match b.read(StoreRead::Edges { src: None, dst: None, kind: None }).unwrap() {
        StoreReadResult::Edges(v) => v,
        other => panic!("expected Edges, got {other:?}"),
    };
    edges.sort_by(|a, c| (&a.src, &a.dst, &a.kind).cmp(&(&c.src, &c.dst, &c.kind)));
    let events = match b.read(StoreRead::EventsSince { since_seq: 0, limit: None }).unwrap() {
        StoreReadResult::Events(v) => v,
        other => panic!("expected Events, got {other:?}"),
    };
    let head_seq = match b.read(StoreRead::HeadSeq).unwrap() {
        StoreReadResult::HeadSeq(s) => s,
        other => panic!("expected HeadSeq, got {other:?}"),
    };
    let events_floor_seq = match b.read(StoreRead::SyncMeta).unwrap() {
        StoreReadResult::SyncMeta(m) => {
            assert_eq!(m.head_seq, head_seq, "SyncMeta.head_seq must match HeadSeq");
            m.events_floor_seq
        }
        other => panic!("expected SyncMeta, got {other:?}"),
    };
    BackendSnapshot {
        by_id,
        all_nodes,
        tag_counts,
        tag_entries,
        edges,
        events,
        head_seq,
        events_floor_seq,
    }
}

fn arb_node_id() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(NODE_IDS[0].to_string()),
        Just(NODE_IDS[1].to_string()),
        Just(NODE_IDS[2].to_string()),
        Just(NODE_IDS[3].to_string()),
    ]
}

fn arb_caller() -> impl Strategy<Value = String> {
    prop_oneof![Just(CALLERS[0].to_string()), Just(CALLERS[1].to_string())]
}

fn arb_raw_tag() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => Just("task".to_string()),
        3 => Just("TASK".to_string()),
        2 => Just("  Task ".to_string()),
        3 => Just("status:todo".to_string()),
        2 => Just("Status:Done".to_string()),
        2 => Just("ns::Alpha".to_string()),
        2 => Just("prio_1/sub-a.v2".to_string()),
        1 => Just(":bad".to_string()),
        1 => Just("bad:".to_string()),
        1 => Just("a:::b".to_string()),
        1 => Just("bad tag".to_string()),
    ]
}

fn arb_valid_tag() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("task".to_string()),
        Just("TASK".to_string()),
        Just("status:todo".to_string()),
        Just("status:done".to_string()),
        Just("ns::alpha".to_string()),
        Just("prio_1/sub-a.v2".to_string()),
    ]
}

fn arb_handle() -> impl Strategy<Value = Handle> {
    prop_oneof![
        arb_node_id().prop_map(Handle::Node),
        Just(Handle::Agent("alice".into())),
        Just(Handle::Role("worker".into())),
        Just(Handle::Human("owner".into())),
    ]
}

fn arb_edge_kind() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        Just(None),
        Just(Some(String::new())),
        Just(Some("depends_on".into())),
        Just(Some("assigned_to".into())),
        Just(Some("rel:a-1".into())),
    ]
}

fn arb_json_leaf() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        (-3i64..=3).prop_map(|n| json!(n)),
        prop_oneof![Just("x"), Just("y"), Just("")].prop_map(|s| json!(s)),
        prop::collection::vec(0i64..=2, 0..=2).prop_map(|v| json!(v)),
    ]
}

fn arb_json_obj() -> impl Strategy<Value = Value> {
    let key = prop_oneof![Just("a"), Just("b"), Just("c")];
    let inner = prop::collection::btree_map(key.clone(), arb_json_leaf(), 0..=2).prop_map(|m| {
        let mut map = Map::new();
        for (k, v) in m {
            map.insert(k.to_string(), v);
        }
        Value::Object(map)
    });
    let val = prop_oneof![3 => arb_json_leaf(), 1 => inner];
    prop::collection::btree_map(key, val, 0..=3).prop_map(|m| {
        let mut map = Map::new();
        for (k, v) in m {
            map.insert(k.to_string(), v);
        }
        Value::Object(map)
    })
}

fn arb_precondition() -> impl Strategy<Value = Precondition> {
    prop_oneof![
        3 => (arb_node_id(), 0u64..=4).prop_map(|(id, expected)| Precondition::NodeVersion { id, expected }),
        2 => (arb_node_id(), arb_handle(), arb_edge_kind(), any::<bool>())
            .prop_map(|(src, dst, kind, exists)| Precondition::EdgeExists { src, dst, kind, exists }),
    ]
}

fn arb_commit_op() -> impl Strategy<Value = CommitOp> {
    prop_oneof![
        3 => (arb_node_id(), prop::collection::vec(arb_raw_tag(), 0..=3), arb_caller(), arb_json_obj())
            .prop_map(|(id, tags, owner, body)| CommitOp::PutNode { id: Some(id), tags, owner, body }),
        2 => (arb_node_id(), arb_json_obj(), arb_caller())
            .prop_map(|(id, patch, actor)| CommitOp::PatchNode { id, patch, actor }),
        2 => (arb_node_id(), arb_caller()).prop_map(|(id, actor)| CommitOp::DeleteNode { id, actor }),
        2 => (arb_node_id(), prop::collection::vec(arb_raw_tag(), 0..=3), arb_caller())
            .prop_map(|(id, tags, actor)| CommitOp::AddTags { id, tags, actor }),
        2 => (arb_node_id(), prop::collection::vec(arb_raw_tag(), 0..=3), arb_caller())
            .prop_map(|(id, tags, actor)| CommitOp::RemoveTags { id, tags, actor }),
        2 => (arb_caller(), arb_node_id(), arb_handle(), arb_edge_kind())
            .prop_map(|(actor, src, dst, kind)| CommitOp::PutEdge { actor, src, dst, kind }),
        2 => (arb_caller(), arb_node_id(), arb_handle(), arb_edge_kind())
            .prop_map(|(actor, src, dst, kind)| CommitOp::DeleteEdge { actor, src, dst, kind }),
        1 => (
            prop_oneof![Just("note"), Just("handoff")],
            arb_caller(),
            prop_oneof![Just("node:n-0"), Just("agent:alice"), Just("*")],
            arb_json_obj(),
        )
            .prop_map(|(kind, actor, target, payload)| CommitOp::EmitEvent {
                kind: kind.into(),
                actor,
                target: target.into(),
                payload,
            }),
    ]
}

#[derive(Debug, Clone)]
enum StoreStep {
    Commit {
        caller: String,
        use_live_cas: Option<(usize, i8)>,
        pre: Vec<Precondition>,
        ops: Vec<CommitOp>,
        op_id: Option<String>,
        explicit_hash: Option<String>,
        dt_ms: i64,
    },
    ReplayPrior {
        idx: usize,
        dt_ms: i64,
    },
    QueryNodes {
        owner: Option<String>,
        tags: Vec<String>,
        any_tags: Vec<String>,
        exclude_tags: Vec<String>,
    },
    QueryEdges {
        src: Option<String>,
        dst: Option<String>,
        kind: Option<String>,
    },
    QueryEventsSince {
        since_seq: u64,
        limit: Option<usize>,
    },
}

fn arb_step() -> impl Strategy<Value = StoreStep> {
    let op_id = prop_oneof![
        3 => Just(None),
        2 => (0usize..OP_IDS.len()).prop_map(|i| Some(OP_IDS[i].to_string())),
    ];
    let explicit_hash = prop_oneof![
        4 => Just(None),
        1 => (0usize..HASHES.len()).prop_map(|i| Some(HASHES[i].to_string())),
    ];
    let live_cas = prop_oneof![
        2 => Just(None),
        2 => (0usize..NODE_IDS.len(), -1i8..=1).prop_map(Some),
    ];
    prop_oneof![
        6 => (
            arb_caller(),
            live_cas,
            prop::collection::vec(arb_precondition(), 0..=2),
            prop::collection::vec(arb_commit_op(), 0..=3),
            op_id,
            explicit_hash,
            0i64..=50,
        )
            .prop_map(|(caller, use_live_cas, pre, ops, op_id, explicit_hash, dt_ms)| {
                StoreStep::Commit { caller, use_live_cas, pre, ops, op_id, explicit_hash, dt_ms }
            }),
        2 => (0usize..16, 0i64..=20).prop_map(|(idx, dt_ms)| StoreStep::ReplayPrior { idx, dt_ms }),
        2 => (
            prop::option::of(arb_caller()),
            prop::collection::vec(arb_valid_tag(), 0..=2),
            prop::collection::vec(arb_valid_tag(), 0..=2),
            prop::collection::vec(arb_valid_tag(), 0..=2),
        )
            .prop_map(|(owner, tags, any_tags, exclude_tags)| StoreStep::QueryNodes {
                owner,
                tags,
                any_tags,
                exclude_tags,
            }),
        1 => (
            prop::option::of(arb_node_id()),
            prop::option::of(arb_handle().prop_map(|h| h.as_str())),
            arb_edge_kind(),
        )
            .prop_map(|(src, dst, kind)| StoreStep::QueryEdges { src, dst, kind }),
        1 => (0u64..=30, prop::option::of(1usize..=8))
            .prop_map(|(since_seq, limit)| StoreStep::QueryEventsSince { since_seq, limit }),
    ]
}

#[derive(Clone)]
struct RecordedCommit {
    caller: String,
    pre: Vec<Precondition>,
    ops: Vec<CommitOp>,
    meta: CommitMeta,
    original: NormCommitResult,
}

#[test]
fn store_prop_memory_sqlite_differential_equivalence() {
    let saw_ok = Cell::new(0usize);
    let saw_cas_fail = Cell::new(0usize);
    let saw_deduped = Cell::new(0usize);
    let saw_conflict = Cell::new(0usize);

    run_seeded(
        "store_prop_memory_sqlite_differential_equivalence",
        DEFAULT_SEED_DIFF,
        96,
        prop::collection::vec(arb_step(), 1..=28),
        |steps| {
            let (mem, sql, clock) = clocked_pair(1_700_000_000_000);
            let mut recorded: Vec<RecordedCommit> = Vec::new();
            let mut prev_snap = snapshot(&mem);
            prop_assert_eq!(&prev_snap, &snapshot(&sql));

            for (step_idx, step) in steps.into_iter().enumerate() {
                match step {
                    StoreStep::Commit {
                        caller,
                        use_live_cas,
                        mut pre,
                        ops,
                        op_id,
                        explicit_hash,
                        dt_ms,
                    } => {
                        clock.fetch_add(dt_ms, Ordering::SeqCst);
                        if let Some((nid_idx, delta)) = use_live_cas {
                            let id = NODE_IDS[nid_idx];
                            let cur = prev_snap.by_id[nid_idx].as_ref().map_or(0, |n| n.version);
                            let expected = (cur as i64 + i64::from(delta)).max(0) as u64;
                            pre.push(Precondition::NodeVersion { id: id.into(), expected });
                        }
                        let meta = CommitMeta {
                            client_op_id: op_id,
                            request_hash: explicit_hash,
                            delegated_tags: Vec::new(),
                            ..Default::default()
                        };
                        let mr = mem.commit_with_meta(&caller, &pre, &ops, &meta);
                        let sr = sql.commit_with_meta(&caller, &pre, &ops, &meta);
                        match (mr, sr) {
                            (Ok(m), Ok(s)) => {
                                let nm = NormCommitResult::from(m);
                                let ns = NormCommitResult::from(s);
                                prop_assert_eq!(
                                    &nm,
                                    &ns,
                                    "step {}: CommitResult diverged", step_idx
                                );
                                let after_m = snapshot(&mem);
                                let after_s = snapshot(&sql);
                                prop_assert_eq!(
                                    &after_m,
                                    &after_s,
                                    "step {}: post-commit snapshot diverged", step_idx
                                );
                                if nm.deduped {
                                    saw_deduped.set(saw_deduped.get() + 1);
                                    prop_assert_eq!(
                                        &after_m,
                                        &prev_snap,
                                        "step {}: deduped commit mutated state", step_idx
                                    );
                                } else {
                                    saw_ok.set(saw_ok.get() + 1);
                                    let expected_seqs: Vec<u64> = (prev_snap.head_seq + 1
                                        ..=prev_snap.head_seq + nm.events.len() as u64)
                                        .collect();
                                    let got_seqs: Vec<u64> =
                                        nm.events.iter().map(|e| e.seq).collect();
                                    prop_assert_eq!(got_seqs, expected_seqs);
                                    prop_assert_eq!(
                                        after_m.head_seq,
                                        prev_snap.head_seq + nm.events.len() as u64
                                    );
                                    for node in &after_m.all_nodes {
                                        let norm = normalize_tags(&node.tags).unwrap();
                                        prop_assert_eq!(&node.tags, &norm);
                                    }
                                    if meta.client_op_id.is_some() {
                                        recorded.push(RecordedCommit {
                                            caller,
                                            pre,
                                            ops,
                                            meta,
                                            original: nm,
                                        });
                                    }
                                }
                                prev_snap = after_m;
                            }
                            (Err(me), Err(se)) => {
                                let mk = err_kind(&me);
                                let sk = err_kind(&se);
                                prop_assert_eq!(
                                    mk,
                                    sk,
                                    "step {}: error kind diverged: mem={:?} sql={:?}", step_idx, me, se
                                );
                                if mk == ErrKind::PreconditionFailed {
                                    saw_cas_fail.set(saw_cas_fail.get() + 1);
                                } else if mk == ErrKind::IdempotencyConflict {
                                    saw_conflict.set(saw_conflict.get() + 1);
                                }
                                // Failed commits must be strictly atomic (no partial writes/events).
                                prop_assert_eq!(&snapshot(&mem), &prev_snap);
                                prop_assert_eq!(&snapshot(&sql), &prev_snap);
                            }
                            (m, s) => {
                                return Err(TestCaseError::fail(format!(
                                    "step {step_idx}: outcome diverged: mem={m:?} sql={s:?}"
                                )));
                            }
                        }
                    }
                    StoreStep::ReplayPrior { idx, dt_ms } => {
                        if recorded.is_empty() {
                            continue;
                        }
                        clock.fetch_add(dt_ms, Ordering::SeqCst);
                        let rec = recorded[idx % recorded.len()].clone();
                        let mr = mem
                            .commit_with_meta(&rec.caller, &rec.pre, &rec.ops, &rec.meta)
                            .map(NormCommitResult::from);
                        let sr = sql
                            .commit_with_meta(&rec.caller, &rec.pre, &rec.ops, &rec.meta)
                            .map(NormCommitResult::from);
                        let mut expected = rec.original;
                        expected.deduped = true;
                        prop_assert_eq!(mr.as_ref(), Ok(&expected));
                        prop_assert_eq!(sr.as_ref(), Ok(&expected));
                        prop_assert_eq!(&snapshot(&mem), &prev_snap);
                        prop_assert_eq!(&snapshot(&sql), &prev_snap);
                        saw_deduped.set(saw_deduped.get() + 1);
                    }
                    StoreStep::QueryNodes { owner, tags, any_tags, exclude_tags } => {
                        let req = StoreRead::Nodes {
                            owner,
                            tags,
                            any_tags,
                            exclude_tags,
                            order_by: None,
                            limit: None,
                        };
                        let mut mn = match mem.read(req.clone()).unwrap() {
                            StoreReadResult::Nodes(v) => v,
                            other => panic!("expected Nodes, got {other:?}"),
                        };
                        let mut sn = match sql.read(req).unwrap() {
                            StoreReadResult::Nodes(v) => v,
                            other => panic!("expected Nodes, got {other:?}"),
                        };
                        mn.sort_by(|a, c| a.id.cmp(&c.id));
                        sn.sort_by(|a, c| a.id.cmp(&c.id));
                        prop_assert_eq!(mn, sn, "step {}: QueryNodes diverged", step_idx);
                    }
                    StoreStep::QueryEdges { src, dst, kind } => {
                        let req = StoreRead::Edges { src, dst, kind };
                        let mut me = match mem.read(req.clone()).unwrap() {
                            StoreReadResult::Edges(v) => v,
                            other => panic!("expected Edges, got {other:?}"),
                        };
                        let mut se = match sql.read(req).unwrap() {
                            StoreReadResult::Edges(v) => v,
                            other => panic!("expected Edges, got {other:?}"),
                        };
                        me.sort_by(|a, c| (&a.src, &a.dst, &a.kind).cmp(&(&c.src, &c.dst, &c.kind)));
                        se.sort_by(|a, c| (&a.src, &a.dst, &a.kind).cmp(&(&c.src, &c.dst, &c.kind)));
                        prop_assert_eq!(me, se, "step {}: QueryEdges diverged", step_idx);
                    }
                    StoreStep::QueryEventsSince { since_seq, limit } => {
                        let req = StoreRead::EventsSince { since_seq, limit };
                        let me = mem.read(req.clone()).unwrap();
                        let se = sql.read(req).unwrap();
                        prop_assert_eq!(me, se, "step {}: QueryEventsSince diverged", step_idx);
                    }
                }
            }

            // Event log sequence numbers must be strictly contiguous 1..=head_seq.
            let seqs: Vec<u64> = prev_snap.events.iter().map(|e| e.seq).collect();
            let want: Vec<u64> = (1..=prev_snap.head_seq).collect();
            prop_assert_eq!(seqs, want);
            // Tag counts must match the live active nodes' normalized tag sets.
            let mut expected_counts: BTreeMap<String, usize> = BTreeMap::new();
            for n in &prev_snap.all_nodes {
                for t in &n.tags {
                    *expected_counts.entry(t.clone()).or_default() += 1;
                }
            }
            let got_counts: BTreeMap<String, usize> =
                prev_snap.tag_counts.iter().map(|tc| (tc.tag.clone(), tc.count)).collect();
            prop_assert_eq!(got_counts, expected_counts);
            prop_assert_eq!(mem.op_dedupe_len(), sql.op_dedupe_len().unwrap());
            Ok(())
        },
    );

    assert!(saw_ok.get() > 50, "expected successful commits, got {}", saw_ok.get());
    assert!(saw_cas_fail.get() > 10, "expected CAS failures, got {}", saw_cas_fail.get());
    assert!(saw_deduped.get() > 10, "expected deduped replays, got {}", saw_deduped.get());
    assert!(saw_conflict.get() > 5, "expected idempotency conflicts, got {}", saw_conflict.get());
}

#[test]
fn store_prop_tag_normalization_idempotent_and_canonical() {
    let raw_str = "[ -~]{0,16}";
    run_seeded(
        "store_prop_tag_normalization_idempotent_and_canonical",
        DEFAULT_SEED_TAGS,
        256,
        prop::collection::vec(raw_str, 0..=8),
        |inputs| {
            for s in &inputs {
                if let Ok(norm) = normalize_tag(s) {
                    prop_assert!(!norm.is_empty());
                    prop_assert_eq!(normalize_tag(&norm), Ok(norm.clone()));
                    prop_assert_eq!(norm.as_str(), norm.trim());
                    prop_assert_eq!(norm.clone(), norm.to_ascii_lowercase());
                    prop_assert!(!norm.starts_with(':') && !norm.ends_with(':'));
                    prop_assert!(!norm.contains(":::") && !norm.contains("://"));
                }
            }
            let all_ok = inputs.iter().all(|s| normalize_tag(s).is_ok());
            match normalize_tags(&inputs) {
                Ok(list) => {
                    prop_assert!(all_ok);
                    for pair in list.windows(2) {
                        prop_assert!(pair[0] < pair[1], "tags not strictly sorted/deduped");
                    }
                    let mut reversed = inputs.clone();
                    reversed.reverse();
                    prop_assert_eq!(normalize_tags(&reversed).unwrap(), list);
                }
                Err(_) => prop_assert!(!all_ok),
            }
            Ok(())
        },
    );
}

#[derive(Debug, Clone)]
enum DedupeStep {
    Reserve { caller: usize, op: usize, boot: usize, hash: usize, dt_ms: i64 },
    Renew { caller: usize, op: usize, boot: usize, dt_ms: i64 },
    CompleteCommit { caller: usize, op: usize, boot: usize, seq: Option<u64>, dt_ms: i64 },
    CompleteReject { caller: usize, op: usize, boot: usize, dt_ms: i64 },
    FailUnknown { caller: usize, op: usize, boot: usize, dt_ms: i64 },
    Status { caller: usize, op: usize, boot: Option<usize> },
    CommitMeta { caller: usize, op: usize, hash: usize, dt_ms: i64 },
}

fn arb_dedupe_step() -> impl Strategy<Value = DedupeStep> {
    let c = 0usize..CALLERS.len();
    let o = 0usize..3;
    let b = 0usize..BOOTS.len();
    let h = 0usize..HASHES.len();
    let dt = || {
        prop_oneof![
            4 => 0i64..=100,
            1 => Just(OP_DEDUPE_LEASE_TTL_MS / 2),
            1 => Just(OP_DEDUPE_LEASE_TTL_MS),
        ]
    };
    prop_oneof![
        3 => (c.clone(), o.clone(), b.clone(), h.clone(), dt())
            .prop_map(|(caller, op, boot, hash, dt_ms)| DedupeStep::Reserve { caller, op, boot, hash, dt_ms }),
        2 => (c.clone(), o.clone(), b.clone(), dt())
            .prop_map(|(caller, op, boot, dt_ms)| DedupeStep::Renew { caller, op, boot, dt_ms }),
        2 => (c.clone(), o.clone(), b.clone(), prop::option::of(1u64..=5), dt())
            .prop_map(|(caller, op, boot, seq, dt_ms)| DedupeStep::CompleteCommit { caller, op, boot, seq, dt_ms }),
        2 => (c.clone(), o.clone(), b.clone(), dt())
            .prop_map(|(caller, op, boot, dt_ms)| DedupeStep::CompleteReject { caller, op, boot, dt_ms }),
        2 => (c.clone(), o.clone(), b.clone(), dt())
            .prop_map(|(caller, op, boot, dt_ms)| DedupeStep::FailUnknown { caller, op, boot, dt_ms }),
        2 => (c.clone(), o.clone(), prop::option::of(b))
            .prop_map(|(caller, op, boot)| DedupeStep::Status { caller, op, boot }),
        2 => (c, o, h, dt())
            .prop_map(|(caller, op, hash, dt_ms)| DedupeStep::CommitMeta { caller, op, hash, dt_ms }),
    ]
}

#[test]
fn store_prop_op_dedupe_retention_and_two_phase_parity() {
    run_seeded(
        "store_prop_op_dedupe_retention_and_two_phase_parity",
        DEFAULT_SEED_DEDUPE,
        128,
        (
            prop_oneof![Just(500i64), Just(10_000i64), Just(OP_DEDUPE_LEASE_TTL_MS * 10)],
            2usize..=6,
            prop::collection::vec(arb_dedupe_step(), 1..=24),
        ),
        |(ttl_ms, max_rows, steps)| {
            let limits = OpDedupeLimits { ttl_ms, max_rows };
            let (mem, sql, clock) = clocked_pair(10_000);
            let mem = mem.with_dedupe_limits(limits);
            let sql = sql.with_dedupe_limits(limits);
            for (i, step) in steps.into_iter().enumerate() {
                match step {
                    DedupeStep::Reserve { caller, op, boot, hash, dt_ms } => {
                        clock.fetch_add(dt_ms, Ordering::SeqCst);
                        let mr = mem.reserve_op(CALLERS[caller], OP_IDS[op], BOOTS[boot], HASHES[hash]);
                        let sr = sql.reserve_op(CALLERS[caller], OP_IDS[op], BOOTS[boot], HASHES[hash]);
                        prop_assert_eq!(
                            mr.as_ref().map_err(err_kind),
                            sr.as_ref().map_err(err_kind),
                            "step {}: reserve_op diverged: mem={:?} sql={:?}", i, mr, sr
                        );
                    }
                    DedupeStep::Renew { caller, op, boot, dt_ms } => {
                        clock.fetch_add(dt_ms, Ordering::SeqCst);
                        let mr = mem.renew_op(CALLERS[caller], OP_IDS[op], BOOTS[boot]);
                        let sr = sql.renew_op(CALLERS[caller], OP_IDS[op], BOOTS[boot]);
                        prop_assert_eq!(
                            mr.as_ref().map_err(err_kind),
                            sr.as_ref().map_err(err_kind),
                            "step {}: renew_op diverged: mem={:?} sql={:?}", i, mr, sr
                        );
                    }
                    DedupeStep::CompleteCommit { caller, op, boot, seq, dt_ms } => {
                        clock.fetch_add(dt_ms, Ordering::SeqCst);
                        let comp = OpCompletion::Committed { seq, outcome: json!({"ok": true}) };
                        let mr = mem.complete_op(CALLERS[caller], OP_IDS[op], BOOTS[boot], comp.clone());
                        let sr = sql.complete_op(CALLERS[caller], OP_IDS[op], BOOTS[boot], comp);
                        prop_assert_eq!(
                            mr.as_ref().map_err(err_kind),
                            sr.as_ref().map_err(err_kind),
                            "step {}: complete_op(committed) diverged", i
                        );
                    }
                    DedupeStep::CompleteReject { caller, op, boot, dt_ms } => {
                        clock.fetch_add(dt_ms, Ordering::SeqCst);
                        let comp = OpCompletion::Rejected {
                            error: "denied".into(),
                            outcome: Some(json!({"code": 1})),
                        };
                        let mr = mem.complete_op(CALLERS[caller], OP_IDS[op], BOOTS[boot], comp.clone());
                        let sr = sql.complete_op(CALLERS[caller], OP_IDS[op], BOOTS[boot], comp);
                        prop_assert_eq!(
                            mr.as_ref().map_err(err_kind),
                            sr.as_ref().map_err(err_kind),
                            "step {}: complete_op(rejected) diverged", i
                        );
                    }
                    DedupeStep::FailUnknown { caller, op, boot, dt_ms } => {
                        clock.fetch_add(dt_ms, Ordering::SeqCst);
                        let mr = mem.fail_op_unknown(CALLERS[caller], OP_IDS[op], BOOTS[boot]);
                        let sr = sql.fail_op_unknown(CALLERS[caller], OP_IDS[op], BOOTS[boot]);
                        prop_assert_eq!(
                            mr.as_ref().map_err(err_kind),
                            sr.as_ref().map_err(err_kind),
                            "step {}: fail_op_unknown diverged", i
                        );
                    }
                    DedupeStep::Status { caller, op, boot } => {
                        let b = boot.map_or("", |idx| BOOTS[idx]);
                        let mr = mem.op_status(CALLERS[caller], OP_IDS[op], b).unwrap();
                        let sr = sql.op_status(CALLERS[caller], OP_IDS[op], b).unwrap();
                        prop_assert_eq!(mr, sr, "step {}: op_status diverged", i);
                    }
                    DedupeStep::CommitMeta { caller, op, hash, dt_ms } => {
                        clock.fetch_add(dt_ms, Ordering::SeqCst);
                        let meta = CommitMeta {
                            client_op_id: Some(OP_IDS[op].into()),
                            request_hash: Some(HASHES[hash].into()),
                            delegated_tags: Vec::new(),
                            ..Default::default()
                        };
                        let ops = [CommitOp::EmitEvent {
                            kind: "ping".into(),
                            actor: CALLERS[caller].into(),
                            target: "*".into(),
                            payload: json!({"h": hash}),
                        }];
                        let mr = mem
                            .commit_with_meta(CALLERS[caller], &[], &ops, &meta)
                            .map(NormCommitResult::from);
                        let sr = sql
                            .commit_with_meta(CALLERS[caller], &[], &ops, &meta)
                            .map(NormCommitResult::from);
                        prop_assert_eq!(
                            mr.as_ref().map_err(err_kind),
                            sr.as_ref().map_err(err_kind),
                            "step {}: commit_with_meta diverged", i
                        );
                    }
                }
                let ml = mem.op_dedupe_len();
                let sl = sql.op_dedupe_len().unwrap();
                prop_assert_eq!(ml, sl, "step {}: op_dedupe_len diverged", i);
                prop_assert!(ml <= max_rows, "step {}: op_dedupe_len {} > max_rows {}", i, ml, max_rows);
            }
            Ok(())
        },
    );
}

// --- Exhaustive `stateright` model check of 2-phase `op_dedupe` + crash-restart `boot_id` ---

static MODEL_OP_COUNTER: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static MODEL_BACKENDS: RefCell<(MemoryBackend, SqliteBackend, Arc<AtomicI64>)> = RefCell::new({
        let (mem, sql, clk) = clocked_pair(1_000);
        let limits = OpDedupeLimits { ttl_ms: i64::MAX / 4, max_rows: 100_000 };
        (mem.with_dedupe_limits(limits), sql.with_dedupe_limits(limits), clk)
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum TerminalKind {
    StoreCommit,
    Committed,
    Rejected,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum DedupeRowState {
    Absent,
    StoreCommit { hash: u8 },
    Pending { owner_boot: u8, hash: u8, expired: bool },
    Committed { hash: u8 },
    Rejected { hash: u8 },
    Unknown { hash: u8 },
}

impl DedupeRowState {
    fn terminal(self) -> Option<TerminalKind> {
        match self {
            Self::Absent | Self::Pending { .. } => None,
            Self::StoreCommit { .. } => Some(TerminalKind::StoreCommit),
            Self::Committed { .. } => Some(TerminalKind::Committed),
            Self::Rejected { .. } => Some(TerminalKind::Rejected),
            Self::Unknown { .. } => Some(TerminalKind::Unknown),
        }
    }

    fn materialize(self, b: &dyn StoreBackend, caller: &str, op_id: &str) {
        match self {
            Self::Absent => {}
            Self::StoreCommit { hash } => {
                let meta = CommitMeta {
                    client_op_id: Some(op_id.into()),
                    request_hash: Some(HASHES[hash as usize].into()),
                    delegated_tags: Vec::new(),
                    ..Default::default()
                };
                let ops = [CommitOp::EmitEvent {
                    kind: "seed".into(),
                    actor: caller.into(),
                    target: "*".into(),
                    payload: json!({}),
                }];
                b.commit_with_meta(caller, &[], &ops, &meta).unwrap();
            }
            Self::Pending { owner_boot, hash, .. } => {
                let r = b
                    .reserve_op(caller, op_id, BOOTS[owner_boot as usize], HASHES[hash as usize])
                    .unwrap();
                assert_eq!(r, OpReserveResult::Reserved);
            }
            Self::Committed { hash } => {
                b.reserve_op(caller, op_id, BOOTS[0], HASHES[hash as usize]).unwrap();
                b.complete_op(
                    caller,
                    op_id,
                    BOOTS[0],
                    OpCompletion::Committed { seq: Some(7), outcome: json!({"v": 1}) },
                )
                .unwrap();
            }
            Self::Rejected { hash } => {
                b.reserve_op(caller, op_id, BOOTS[0], HASHES[hash as usize]).unwrap();
                b.complete_op(
                    caller,
                    op_id,
                    BOOTS[0],
                    OpCompletion::Rejected { error: "no".into(), outcome: None },
                )
                .unwrap();
            }
            Self::Unknown { hash } => {
                b.reserve_op(caller, op_id, BOOTS[0], HASHES[hash as usize]).unwrap();
                let rec = b.fail_op_unknown(caller, op_id, BOOTS[0]).unwrap();
                assert_eq!(rec.unwrap().status, OpStatusKind::Unknown);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct OpDedupeState {
    boot: u8,
    row: DedupeRowState,
    reservations: u8,
    completions: u8,
    store_commits: u8,
    first_terminal: Option<TerminalKind>,
    terminal_mutated: bool,
    fenced_by_restart: bool,
    zombie_rejected_after_fence: bool,
    cross_caller_isolated: bool,
    backend_parity_ok: bool,
    observed_status_matches_resolver: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum OpDedupeAction {
    CrashRestart,
    ExpireLease,
    Reserve { hash: u8 },
    Renew,
    CompleteCommit,
    CompleteReject,
    FailUnknown,
    ZombieComplete { old_boot: u8 },
    StoreCommit { hash: u8 },
    OtherCallerReserve,
}

struct OpDedupeModel {
    max_boot: u8,
}

fn check_status_parity(
    mem: &dyn StoreBackend,
    sql: &dyn StoreBackend,
    caller: &str,
    op_id: &str,
    boot: u8,
) -> (bool, Option<OpStatusRecord>) {
    let ms = mem.op_status(caller, op_id, BOOTS[boot as usize]).unwrap();
    let ss = sql.op_status(caller, op_id, BOOTS[boot as usize]).unwrap();
    let raw_m = mem.op_status(caller, op_id, "").unwrap();
    let raw_s = sql.op_status(caller, op_id, "").unwrap();
    (ms == ss && raw_m == raw_s, ms)
}

impl Model for OpDedupeModel {
    type State = OpDedupeState;
    type Action = OpDedupeAction;

    fn init_states(&self) -> Vec<Self::State> {
        vec![OpDedupeState {
            boot: 0,
            row: DedupeRowState::Absent,
            reservations: 0,
            completions: 0,
            store_commits: 0,
            first_terminal: None,
            terminal_mutated: false,
            fenced_by_restart: false,
            zombie_rejected_after_fence: false,
            cross_caller_isolated: true,
            backend_parity_ok: true,
            observed_status_matches_resolver: true,
        }]
    }

    fn actions(&self, state: &Self::State, actions: &mut Vec<Self::Action>) {
        if state.boot < self.max_boot {
            actions.push(OpDedupeAction::CrashRestart);
        }
        if matches!(state.row, DedupeRowState::Pending { expired: false, .. }) {
            actions.push(OpDedupeAction::ExpireLease);
        }
        for hash in 0..2u8 {
            actions.push(OpDedupeAction::Reserve { hash });
            actions.push(OpDedupeAction::StoreCommit { hash });
        }
        actions.push(OpDedupeAction::Renew);
        actions.push(OpDedupeAction::CompleteCommit);
        actions.push(OpDedupeAction::CompleteReject);
        actions.push(OpDedupeAction::FailUnknown);
        if state.fenced_by_restart && state.boot > 0 {
            actions.push(OpDedupeAction::ZombieComplete { old_boot: 0 });
        }
        actions.push(OpDedupeAction::OtherCallerReserve);
    }

    fn next_state(&self, last: &Self::State, action: Self::Action) -> Option<Self::State> {
        let mut next = last.clone();
        let caller = CALLERS[0];
        let other = CALLERS[1];
        let op_id = format!("m-{}", MODEL_OP_COUNTER.fetch_add(1, Ordering::Relaxed));

        MODEL_BACKENDS.with(|cell| {
            let (mem, sql, clk) = &*cell.borrow();
            let seed_now = 1_000i64;
            let mut lease_exp = matches!(last.row, DedupeRowState::Pending { .. })
                .then_some(seed_now + OP_DEDUPE_LEASE_TTL_MS);
            clk.store(seed_now, Ordering::SeqCst);
            last.row.materialize(mem, caller, &op_id);
            last.row.materialize(sql, caller, &op_id);
            let mut now = if matches!(last.row, DedupeRowState::Pending { expired: true, .. }) {
                seed_now + OP_DEDUPE_LEASE_TTL_MS
            } else {
                2_000
            };
            clk.store(now, Ordering::SeqCst);

            let cur_boot = BOOTS[last.boot as usize];
            match action {
                OpDedupeAction::CrashRestart => {
                    next.boot += 1;
                }
                OpDedupeAction::ExpireLease => {
                    now = seed_now + OP_DEDUPE_LEASE_TTL_MS;
                    clk.store(now, Ordering::SeqCst);
                    if let DedupeRowState::Pending { owner_boot, hash, .. } = last.row {
                        next.row = DedupeRowState::Pending { owner_boot, hash, expired: true };
                    }
                }
                OpDedupeAction::Reserve { hash } => {
                    let h = HASHES[hash as usize];
                    let mr = mem.reserve_op(caller, &op_id, cur_boot, h);
                    let sr = sql.reserve_op(caller, &op_id, cur_boot, h);
                    if mr.as_ref().map_err(err_kind) != sr.as_ref().map_err(err_kind) {
                        next.backend_parity_ok = false;
                    }
                    match mr {
                        Ok(OpReserveResult::Reserved) => {
                            next.reservations = next.reservations.saturating_add(1);
                            next.row = DedupeRowState::Pending {
                                owner_boot: last.boot,
                                hash,
                                expired: false,
                            };
                            lease_exp = Some(now + OP_DEDUPE_LEASE_TTL_MS);
                        }
                        Ok(OpReserveResult::Existing { record }) => {
                            if let DedupeRowState::Pending { owner_boot, hash: rh, expired } =
                                last.row
                            {
                                if record.status == OpStatusKind::Unknown {
                                    if !expired {
                                        next.backend_parity_ok = false;
                                    }
                                    next.row = DedupeRowState::Unknown { hash: rh };
                                    if owner_boot != last.boot {
                                        next.fenced_by_restart = true;
                                    }
                                } else if expired {
                                    next.backend_parity_ok = false;
                                }
                            }
                        }
                        Err(CommitError::IdempotencyConflict(_)) => {}
                        Err(_) => next.backend_parity_ok = false,
                    }
                }
                OpDedupeAction::Renew => {
                    let mr = mem.renew_op(caller, &op_id, cur_boot);
                    let sr = sql.renew_op(caller, &op_id, cur_boot);
                    if mr.as_ref().map_err(err_kind) != sr.as_ref().map_err(err_kind) {
                        next.backend_parity_ok = false;
                    }
                    match (mr, last.row) {
                        (Ok(rec), DedupeRowState::Pending { owner_boot, expired: false, .. })
                            if owner_boot == last.boot && rec.status == OpStatusKind::Pending =>
                        {
                            lease_exp = Some(now + OP_DEDUPE_LEASE_TTL_MS);
                        }
                        (Ok(_), _) => next.backend_parity_ok = false,
                        (
                            Err(CommitError::IdempotencyConflict(_)),
                            DedupeRowState::Pending { owner_boot, hash, expired: true },
                        ) if owner_boot == last.boot => {
                            next.row = DedupeRowState::Unknown { hash };
                        }
                        (Err(CommitError::PreconditionFailed(_)), DedupeRowState::Absent)
                        | (Err(CommitError::IdempotencyConflict(_)), _) => {}
                        (Err(_), _) => next.backend_parity_ok = false,
                    }
                }
                OpDedupeAction::CompleteCommit => {
                    let comp =
                        OpCompletion::Committed { seq: Some(7), outcome: json!({"v": 1}) };
                    let mr = mem.complete_op(caller, &op_id, cur_boot, comp.clone());
                    let sr = sql.complete_op(caller, &op_id, cur_boot, comp);
                    if mr.as_ref().map_err(err_kind) != sr.as_ref().map_err(err_kind) {
                        next.backend_parity_ok = false;
                    }
                    if mr.is_ok() {
                        next.completions = next.completions.saturating_add(1);
                        let hash = match last.row {
                            DedupeRowState::Pending { owner_boot, hash, expired: false }
                                if owner_boot == last.boot =>
                            {
                                hash
                            }
                            _ => {
                                next.backend_parity_ok = false;
                                0
                            }
                        };
                        next.row = DedupeRowState::Committed { hash };
                    } else if let DedupeRowState::Pending { owner_boot, hash, expired: true } =
                        last.row
                    {
                        if owner_boot == last.boot {
                            next.row = DedupeRowState::Unknown { hash };
                        }
                    }
                }
                OpDedupeAction::CompleteReject => {
                    let comp = OpCompletion::Rejected { error: "no".into(), outcome: None };
                    let mr = mem.complete_op(caller, &op_id, cur_boot, comp.clone());
                    let sr = sql.complete_op(caller, &op_id, cur_boot, comp);
                    if mr.as_ref().map_err(err_kind) != sr.as_ref().map_err(err_kind) {
                        next.backend_parity_ok = false;
                    }
                    if mr.is_ok() {
                        next.completions = next.completions.saturating_add(1);
                        let hash = match last.row {
                            DedupeRowState::Pending { owner_boot, hash, expired: false }
                                if owner_boot == last.boot =>
                            {
                                hash
                            }
                            _ => {
                                next.backend_parity_ok = false;
                                0
                            }
                        };
                        next.row = DedupeRowState::Rejected { hash };
                    } else if let DedupeRowState::Pending { owner_boot, hash, expired: true } =
                        last.row
                    {
                        if owner_boot == last.boot {
                            next.row = DedupeRowState::Unknown { hash };
                        }
                    }
                }
                OpDedupeAction::FailUnknown => {
                    let mr = mem.fail_op_unknown(caller, &op_id, cur_boot);
                    let sr = sql.fail_op_unknown(caller, &op_id, cur_boot);
                    if mr.as_ref().map_err(err_kind) != sr.as_ref().map_err(err_kind) {
                        next.backend_parity_ok = false;
                    }
                    if let Ok(Some(_)) = mr {
                        let hash = match last.row {
                            DedupeRowState::Pending { owner_boot, hash, expired: false }
                                if owner_boot == last.boot =>
                            {
                                hash
                            }
                            _ => {
                                next.backend_parity_ok = false;
                                0
                            }
                        };
                        next.row = DedupeRowState::Unknown { hash };
                    } else if let DedupeRowState::Pending { owner_boot, hash, expired: true } =
                        last.row
                    {
                        if owner_boot == last.boot {
                            next.row = DedupeRowState::Unknown { hash };
                        }
                    }
                }
                OpDedupeAction::ZombieComplete { old_boot } => {
                    let comp =
                        OpCompletion::Committed { seq: Some(99), outcome: json!({"zombie": true}) };
                    let mr = mem.complete_op(caller, &op_id, BOOTS[old_boot as usize], comp.clone());
                    let sr = sql.complete_op(caller, &op_id, BOOTS[old_boot as usize], comp);
                    if mr.as_ref().map_err(err_kind) != sr.as_ref().map_err(err_kind) {
                        next.backend_parity_ok = false;
                    }
                    if mr.is_ok() {
                        next.completions = next.completions.saturating_add(1);
                        next.terminal_mutated = true;
                    } else {
                        next.zombie_rejected_after_fence = true;
                    }
                }
                OpDedupeAction::StoreCommit { hash } => {
                    let meta = CommitMeta {
                        client_op_id: Some(op_id.clone()),
                        request_hash: Some(HASHES[hash as usize].into()),
                        delegated_tags: Vec::new(),
                        ..Default::default()
                    };
                    let ops = [CommitOp::EmitEvent {
                        kind: "seed".into(),
                        actor: caller.into(),
                        target: "*".into(),
                        payload: json!({}),
                    }];
                    let mr = mem.commit_with_meta(caller, &[], &ops, &meta);
                    let sr = sql.commit_with_meta(caller, &[], &ops, &meta);
                    match (&mr, &sr) {
                        (Ok(m), Ok(s)) => {
                            if NormCommitResult::from(m.clone())
                                != NormCommitResult::from(s.clone())
                            {
                                next.backend_parity_ok = false;
                            }
                            if !m.deduped {
                                next.store_commits = next.store_commits.saturating_add(1);
                                next.row = DedupeRowState::StoreCommit { hash };
                            }
                        }
                        (Err(me), Err(se)) => {
                            if err_kind(me) != err_kind(se) {
                                next.backend_parity_ok = false;
                            }
                        }
                        _ => next.backend_parity_ok = false,
                    }
                }
                OpDedupeAction::OtherCallerReserve => {
                    let mr = mem.reserve_op(other, &op_id, cur_boot, HASHES[1]);
                    let sr = sql.reserve_op(other, &op_id, cur_boot, HASHES[1]);
                    if mr != Ok(OpReserveResult::Reserved) || sr != Ok(OpReserveResult::Reserved) {
                        next.cross_caller_isolated = false;
                    }
                }
            }

            let (same, observed) = check_status_parity(mem, sql, caller, &op_id, next.boot);
            if !same {
                next.backend_parity_ok = false;
            }
            let expected_status = match next.row {
                DedupeRowState::Absent => None,
                DedupeRowState::StoreCommit { .. } | DedupeRowState::Committed { .. } => {
                    Some(OpStatusKind::Committed)
                }
                DedupeRowState::Rejected { .. } => Some(OpStatusKind::Rejected),
                DedupeRowState::Unknown { .. } => Some(OpStatusKind::Unknown),
                DedupeRowState::Pending { .. } => {
                    Some(resolve_op_status(OpStatusKind::Pending, lease_exp, now))
                }
            };
            if observed.as_ref().map(|r| r.status) != expected_status {
                next.observed_status_matches_resolver = false;
            }
        });

        if let Some(prev_t) = last.first_terminal {
            if next.row.terminal() != Some(prev_t) {
                next.terminal_mutated = true;
            }
        } else {
            next.first_terminal = next.row.terminal();
        }
        Some(next)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::<Self>::always("memory and sqlite agree on every transition", |_, s| {
                s.backend_parity_ok
            }),
            Property::<Self>::always("at-most-once reservation or store commit per (caller, op_id)", |_, s| {
                s.reservations + s.store_commits <= 1
            }),
            Property::<Self>::always("at-most-once completion and only after reservation", |_, s| {
                s.completions <= s.reservations && s.completions <= 1
            }),
            Property::<Self>::always("terminal op_dedupe status is immutable", |_, s| !s.terminal_mutated),
            Property::<Self>::always("observed status matches resolve_op_status across boots", |_, s| {
                s.observed_status_matches_resolver
            }),
            Property::<Self>::always("distinct callers never collide on client_op_id", |_, s| {
                s.cross_caller_isolated
            }),
            Property::<Self>::sometimes("reaches committed 2-phase op", |_, s| {
                matches!(s.row, DedupeRowState::Committed { .. })
            }),
            Property::<Self>::sometimes("reaches rejected 2-phase op", |_, s| {
                matches!(s.row, DedupeRowState::Rejected { .. })
            }),
            Property::<Self>::sometimes("reaches store commit dedupe", |_, s| {
                matches!(s.row, DedupeRowState::StoreCommit { .. })
            }),
            Property::<Self>::sometimes("crash-restart fences stale pending op and rejects zombie", |_, s| {
                s.fenced_by_restart && s.zombie_rejected_after_fence
            }),
        ]
    }
}

#[test]
fn store_model_op_dedupe_two_phase_and_crash_restart() {
    let checker = OpDedupeModel { max_boot: 2 }.checker().threads(1).spawn_bfs().join();
    assert!(checker.is_done(), "expected exhaustive BFS completion");
    assert!(checker.unique_state_count() > 20);
    checker.assert_properties();
}

#[test]
fn store_sqlite_reopen_fences_pending_op_across_boot_ids() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("dedupe.db");
    let clock = Arc::new(AtomicI64::new(1_000_000));
    {
        let c = Arc::clone(&clock);
        let b1 = SqliteBackend::open(&db)
            .unwrap()
            .with_clock(Arc::new(move || c.load(Ordering::SeqCst)));
        assert_eq!(
            b1.reserve_op(CALLERS[0], "op-crash", BOOTS[0], HASHES[0]).unwrap(),
            OpReserveResult::Reserved
        );
    }
    let c = Arc::clone(&clock);
    let b2 = SqliteBackend::open(&db)
        .unwrap()
        .with_clock(Arc::new(move || c.load(Ordering::SeqCst)));
    assert_eq!(
        b2.op_status(CALLERS[0], "op-crash", BOOTS[1]).unwrap().unwrap().status,
        OpStatusKind::Pending
    );
    assert!(matches!(
        b2.renew_op(CALLERS[0], "op-crash", BOOTS[1]),
        Err(CommitError::IdempotencyConflict(_))
    ));
    assert!(matches!(
        b2.complete_op(
            CALLERS[0],
            "op-crash",
            BOOTS[1],
            OpCompletion::Committed { seq: Some(1), outcome: json!({}) },
        ),
        Err(CommitError::IdempotencyConflict(_))
    ));
    assert!(b2.fail_op_unknown(CALLERS[0], "op-crash", BOOTS[1]).unwrap().is_none());
    clock.fetch_add(OP_DEDUPE_LEASE_TTL_MS, Ordering::SeqCst);
    let status = b2.op_status(CALLERS[0], "op-crash", BOOTS[1]).unwrap().unwrap();
    assert_eq!(status.status, OpStatusKind::Unknown);
    match b2.reserve_op(CALLERS[0], "op-crash", BOOTS[1], HASHES[0]).unwrap() {
        OpReserveResult::Existing { record } => assert_eq!(record.status, OpStatusKind::Unknown),
        OpReserveResult::Reserved => panic!("crashed pending op must never be re-reserved"),
    }
    assert!(matches!(
        b2.complete_op(
            CALLERS[0],
            "op-crash",
            BOOTS[0],
            OpCompletion::Committed { seq: Some(1), outcome: json!({}) },
        ),
        Err(CommitError::IdempotencyConflict(_))
    ));
}

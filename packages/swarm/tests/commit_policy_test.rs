//! Adversarial raw-commit and `.after` wait-resolution parity tests for `packages/swarm`
//! `CommitNormalizer`/`CommitValidator` adapters across `Memory`, `Sqlite` (OOP
//! `impromptu-store`), `Postgres` (`FakePgDriver`), and optional live PostgreSQL
//! (`IMP_TEST_POSTGRES_URL`).

mod support;
#[allow(unused_imports)]
use support::configure_swarm_store;
#[allow(unused_imports)]
use support::apply_swarm_mutable_tag_prefixes;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
#[path = "../../../state/postgres/tests/support/mod.rs"]
mod pg_support;

use impromptu_core::{matches_event, Context, Event, Input, Plugin, StateFn};
use impromptu_store::backend::{CommitProvenance, StoreBackend, StoreRead, StoreReadResult};
use impromptu_store::orm::{ColSpec, ColType, TableSchema, TableSpec};
use impromptu_store::{
    format_state_node_id, store_read_state_fn, Caller, CommitError, CommitMeta, CommitOp,
    CommitResult, Handle, MemoryBackend, Precondition, ProtectedWrites, RpcStoreBackend, SqlVal,
    Store, StoreAfterCommit, StoreHooks, StoreOpenParams, StoreSubscription, TableQuery,
    EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use impromptu_swarm::{
    catalog_row_pk, ensure_reaction_tables, ensure_read_marker_table, reaction_row_pk, read_marker_row_pk,
    reconcile_waiting_after_commit_with_meta, register_swarm_commit_pipeline,
    resolve_human_reply_waits_in_store, set_waiting_on_typed, swarm_protected_writes_rules,
    MessageReaction, ReviewGate, SetWaitingOnReq, Swarm, UiReadMarker, WaitingError,
    BRIEF_SCHEMA_VERSION, MAX_BRIEF_DISMISSED_ITEMS, MAX_BRIEF_SNOOZED_ITEMS,
    MAX_BRIEF_SNOOZE_HORIZON_MS, REVIEW_GATE_NAME, STATE_BRIEF_PREFIX,
    SWARM_MUTABLE_TAG_PREFIXES, SWARM_NAME, TABLE_MESSAGE_REACTIONS, TABLE_REACTION_CATALOG,
    TABLE_UI_READ_MARKERS, WAKE_ROUTER_NAME,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

const FAKE_PG_DSN: &str = "postgres://imp:imp@127.0.0.1:5432/imp?sslmode=disable";
const T0: i64 = 1_800_000_000_000;

fn find_bin(dir: &Path, name: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_name().is_some_and(|n| n == name) {
            return Some(path);
        }
        if path.is_dir() {
            if let Some(found) = find_bin(&path, name) {
                return Some(found);
            }
        }
    }
    None
}

fn store_bin_path() -> PathBuf {
    option_env!("CARGO_BIN_EXE_impromptu-store")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| {
            std::env::current_exe().ok().and_then(|e| {
                e.ancestors()
                    .skip(1)
                    .take(6)
                    .map(|d| d.join("impromptu-store"))
                    .find(|p| p.is_file())
            })
        })
        .or_else(|| {
            std::env::var("TEST_SRCDIR")
                .ok()
                .and_then(|d| find_bin(Path::new(&d), "impromptu-store"))
        })
        .expect("impromptu-store binary in test data")
}

fn infer_op_caller(ops: &[CommitOp]) -> Option<String> {
    for op in ops {
        let raw = match op {
            CommitOp::PutNode { owner, .. } => owner.as_str(),
            CommitOp::PatchNode { actor, .. }
            | CommitOp::AddTags { actor, .. }
            | CommitOp::RemoveTags { actor, .. }
            | CommitOp::DeleteNode { actor, .. }
            | CommitOp::PutEdge { actor, .. }
            | CommitOp::DeleteEdge { actor, .. }
            | CommitOp::EmitEvent { actor, .. }
            | CommitOp::TablePut { actor, .. }
            | CommitOp::TablePatch { actor, .. }
            | CommitOp::TableDelete { actor, .. } => actor.as_str(),
        };
        let t = raw.trim();
        if !t.is_empty() && t != OMITTED_ACTOR {
            return Some(t.to_string());
        }
    }
    None
}

fn strip_put_owner_for_rpc(ops: &[CommitOp]) -> Vec<CommitOp> {
    ops.iter()
        .map(|op| match op {
            CommitOp::PutNode { id: Some(id), tags, body, .. } => CommitOp::PutNode {
                id: Some(id.clone()),
                tags: tags.clone(),
                owner: OMITTED_ACTOR.to_string(),
                body: body.clone(),
            },
            other => other.clone(),
        })
        .collect()
}

#[derive(Default)]
struct RecordedIo {
    table_queries: Vec<String>,
    table_gets: Vec<(String, String)>,
    node_gets: Vec<String>,
    node_overrides: BTreeMap<String, Result<StoreReadResult, String>>,
    last_preconditions: Vec<Precondition>,
}

struct RecordingBridge {
    inner: Arc<dyn StoreBackend>,
    clock: Arc<AtomicI64>,
    is_rpc: bool,
    io: Arc<Mutex<RecordedIo>>,
}

impl StoreBackend for RecordingBridge {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.io.lock().unwrap().last_preconditions = preconditions.to_vec();
        if self.is_rpc {
            let caller = infer_op_caller(ops).unwrap_or_else(|| "human:owner".to_string());
            let rewritten = strip_put_owner_for_rpc(ops);
            return self.inner.commit_with_meta(
                &caller,
                preconditions,
                &rewritten,
                &CommitMeta::default(),
            );
        }
        self.inner.commit(preconditions, ops)
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.io.lock().unwrap().last_preconditions = preconditions.to_vec();
        if self.is_rpc {
            let rewritten = strip_put_owner_for_rpc(ops);
            return self
                .inner
                .commit_with_meta(caller, preconditions, &rewritten, meta);
        }
        self.inner
            .commit_with_meta(caller, preconditions, ops, meta)
    }

    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        self.inner
            .lookup_commit_dedupe(caller, client_op_id, request_hash)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        match &req {
            StoreRead::TableQuery { table, .. } => {
                self.io.lock().unwrap().table_queries.push(table.clone());
            }
            StoreRead::TableGet { table, pk } => {
                self.io
                    .lock()
                    .unwrap()
                    .table_gets
                    .push((table.clone(), pk.display_key()));
            }
            StoreRead::Node { id } => {
                let mut io = self.io.lock().unwrap();
                io.node_gets.push(id.clone());
                if let Some(res) = io.node_overrides.get(id) {
                    return res.clone();
                }
            }
            _ => {}
        }
        self.inner.read(req)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.inner.try_read_table_spec(spec, req)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }

    fn path(&self) -> Option<&Path> {
        self.inner.path()
    }

    fn now_ms(&self) -> i64 {
        self.clock.load(Ordering::SeqCst)
    }

    fn is_distributed(&self) -> bool {
        !self.is_rpc && self.inner.is_distributed()
    }
}

struct PolicyCase {
    name: &'static str,
    store: Store,
    clock: Arc<AtomicI64>,
    io: Arc<Mutex<RecordedIo>>,
    inproc: bool,
    _tmp: Option<TempDir>,
}

fn count_hooks(store: &Store, event_kind: &str) -> usize {
    store
        .hooks()
        .expect("hooked")
        .context_snapshot()
        .funcs
        .iter()
        .filter(|f| matches_event(&f.on, event_kind))
        .count()
}

fn open_cases(tag: &str, with_swarm_rules: bool) -> Vec<PolicyCase> {
    let mut out = Vec::new();
    let wrap = |name: &'static str,
                raw: Arc<dyn StoreBackend>,
                is_rpc: bool,
                tmp: Option<TempDir>| {
        let clock = Arc::new(AtomicI64::new(T0));
        let io = Arc::new(Mutex::new(RecordedIo::default()));
        let backend: Arc<dyn StoreBackend> = Arc::new(RecordingBridge {
            inner: raw,
            clock: Arc::clone(&clock),
            is_rpc,
            io: Arc::clone(&io),
        });
        let pw = if with_swarm_rules {
            ProtectedWrites::default().with_rules(swarm_protected_writes_rules())
        } else {
            ProtectedWrites::default()
        };
        let hooks =
            StoreHooks::with_default_policy(format!("swarm-{name}"), Arc::clone(&backend), pw)
                .expect("StoreHooks");
        let store = Store::from_backend_unhooked(backend).with_hooks(hooks);
        let before = count_hooks(&store, EVENT_STORE_COMMIT_BEFORE);
        register_swarm_commit_pipeline(&support::HookedTestStore(&store)).expect("register swarm pipeline");
        register_swarm_commit_pipeline(&support::HookedTestStore(&store)).expect("idempotent register");
        assert_eq!(
            count_hooks(&store, EVENT_STORE_COMMIT_BEFORE),
            before,
            "{name}: zero extra .before hooks"
        );
        PolicyCase {
            name,
            store,
            clock,
            io,
            inproc: !is_rpc,
            _tmp: tmp,
        }
    };

    out.push(wrap("memory", Arc::new(MemoryBackend::new()), false, None));

    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("policy.db");
    let rpc = RpcStoreBackend::connect_stdio(
        &store_bin_path(),
        &[],
        &[("IMP_DIE_WITH_PARENT", "1")],
        StoreOpenParams {
            target: db_path.to_string_lossy().into_owned(),
            ..Default::default()
        },
    )
    .expect("open OOP sqlite store");
    out.push(wrap("sqlite", Arc::new(rpc), true, Some(tmp)));

    let fake_pg =
        pg_support::open_fake_backend(Arc::new(pg_support::FakePgDriver::new()), FAKE_PG_DSN)
            .expect("open fake pg");
    out.push(wrap("postgres_fake", fake_pg, false, None));

    if let Some((_s, live_pg)) = pg_support::open_live_store_if_configured(tag) {
        out.push(wrap("postgres_live", live_pg, false, None));
    }
    out
}

fn store_members_spec() -> TableSpec {
    TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
            ColSpec::new("joined_at_ms", ColType::Int),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn member_put(actor: &str, principal: &str, role: &str, status: &str) -> CommitOp {
    CommitOp::TablePut {
        actor: actor.into(),
        table: "store_members".into(),
        pk: SqlVal::Text(principal.into()),
        values: BTreeMap::from([
            ("principal".into(), SqlVal::Text(principal.into())),
            ("role".into(), SqlVal::Text(role.into())),
            ("status".into(), SqlVal::Text(status.into())),
            ("joined_at_ms".into(), SqlVal::Int(1)),
            ("updated_at_ms".into(), SqlVal::Int(1)),
        ]),
        silent: false,
    }
}

fn rm_put(actor: &str, principal: &str, scope: &str, seq: i64, silent: bool) -> CommitOp {
    let pk = read_marker_row_pk(principal, scope);
    CommitOp::TablePut {
        actor: actor.into(),
        table: TABLE_UI_READ_MARKERS.into(),
        pk: SqlVal::Text(pk.clone()),
        values: BTreeMap::from([
            ("id".into(), SqlVal::Text(pk)),
            ("principal".into(), SqlVal::Text(principal.into())),
            ("scope_key".into(), SqlVal::Text(scope.into())),
            ("last_read_seq".into(), SqlVal::Int(seq)),
        ]),
        silent,
    }
}

fn rx_put(
    caller: &str,
    msg_id: &str,
    actor: &str,
    key: &str,
    created_at: i64,
    silent: bool,
) -> CommitOp {
    let pk = reaction_row_pk(msg_id, actor, key);
    CommitOp::TablePut {
        actor: caller.into(),
        table: TABLE_MESSAGE_REACTIONS.into(),
        pk: SqlVal::Text(pk.clone()),
        values: BTreeMap::from([
            ("id".into(), SqlVal::Text(pk)),
            ("message_id".into(), SqlVal::Text(msg_id.into())),
            ("actor".into(), SqlVal::Text(actor.into())),
            ("reaction_key".into(), SqlVal::Text(key.into())),
            ("created_at".into(), SqlVal::Int(created_at)),
        ]),
        silent,
    }
}

#[test]
fn pure_rules_ddl_free_raw_bypass_control_and_state_reads_sync() {
    let rules = swarm_protected_writes_rules();
    for p in SWARM_MUTABLE_TAG_PREFIXES {
        assert!(rules.mutable_tag_prefixes.iter().any(|x| x == p));
        assert!(rules.store_mutable_tag_prefixes.iter().any(|x| x == p));
    }

    // Pure rules + apply_swarm_mutable_tag_prefixes + register_swarm_commit_pipeline run zero DDL.
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let unhooked = Store::from_backend_unhooked(Arc::clone(&backend));
    assert!(!apply_swarm_mutable_tag_prefixes(&unhooked).unwrap());
    register_swarm_commit_pipeline(&support::HookedTestStore(&unhooked)).unwrap();

    let store = Store::from_backend(Arc::clone(&backend));
    assert!(apply_swarm_mutable_tag_prefixes(&store).unwrap());
    register_swarm_commit_pipeline(&support::HookedTestStore(&store)).unwrap();
    assert!(store
        .backend()
        .read(StoreRead::TableQuery {
            table: TABLE_MESSAGE_REACTIONS.into(),
            query: TableQuery::new().limit(1),
        })
        .is_err());
    assert!(store
        .backend()
        .read(StoreRead::TableQuery {
            table: TABLE_UI_READ_MARKERS.into(),
            query: TableQuery::new().limit(1),
        })
        .is_err());

    // configure_swarm_store shares the same prefix list and ensures tables on writable stores.
    let cfg_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    configure_swarm_store(&cfg_store);
    let prefixes = cfg_store.mutable_tag_prefixes();
    for p in SWARM_MUTABLE_TAG_PREFIXES {
        assert!(prefixes.iter().any(|x| x == p));
    }

    // Control: without WaitingValidator, swarm_protected_writes_rules() lets an agent strip
    // human-sourced waiting:human:owner and attention:decision via non-empty PutNode.
    let raw_pw = ProtectedWrites::default().with_rules(swarm_protected_writes_rules());
    let raw_b: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let raw_h = StoreHooks::with_default_policy("ctrl", Arc::clone(&raw_b), raw_pw).unwrap();
    let raw = Store::from_backend_unhooked(raw_b).with_hooks(raw_h);
    let human = Caller::new("human:owner");
    let worker = Caller::agent("w1").unwrap();
    raw.commit_as(
        &human,
        &[],
        &[CommitOp::PutNode {
            id: Some("t-ctrl".into()),
            tags: vec![
                "task".into(),
                "waiting:human:owner".into(),
                "attention:decision".into(),
            ],
            owner: human.principal.clone(),
            body: json!({ "title": "ctrl" }),
        }],
    )
    .unwrap();
    raw.commit_as(
        &worker,
        &[],
        &[CommitOp::PutNode {
            id: Some("t-ctrl".into()),
            tags: vec!["task".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "title": "stripped" }),
        }],
    )
    .expect("baseline without WaitingValidator lets non-empty PutNode drop human waiting:*");

    // Swarm, WakeRouter, ReviewGate, and swarm.waiting_reconcile declare table:store_members?*
    // with no duplicate .after subscriber.
    let mut ctx_wr = Context::default();
    Swarm::default().register(&mut ctx_wr).unwrap();
    assert!(!ctx_wr.funcs.iter().any(|f| f.name == "swarm.waiting_reconcile"));
    for fn_name in [SWARM_NAME, WAKE_ROUTER_NAME, REVIEW_GATE_NAME] {
        let f = ctx_wr.funcs.iter().find(|f| f.name == fn_name).unwrap();
        let reads: BTreeSet<&str> = f.meta["state_keys"]["reads"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(reads.contains("table:store_members?*"), "{fn_name}: {reads:?}");
    }
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let manifest_raw = std::fs::read_to_string(manifest_dir.join("plugin.toml"))
        .expect("read packages/swarm/plugin.toml");
    let manifest: Value =
        impromptu_core::pkg::runtime::parse_toml_str(&manifest_raw).expect("parse plugin.toml");
    let rg_group = manifest["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["name"].as_str() == Some(REVIEW_GATE_NAME))
        .expect("review_gate group in plugin.toml");
    let rg_manifest_reads: BTreeSet<&str> = rg_group["state_reads"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        rg_manifest_reads.contains("table:store_members?*"),
        "plugin.toml review_gate state_reads: {rg_manifest_reads:?}"
    );
    let rg_fn = ctx_wr.funcs.iter().find(|f| f.name == REVIEW_GATE_NAME).unwrap();
    let rg_fn_non_edge: BTreeSet<&str> = rg_fn.meta["state_keys"]["reads"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .filter(|r| !r.starts_with("edges?"))
        .collect();
    let rg_manifest_non_edge: BTreeSet<&str> = rg_manifest_reads
        .iter()
        .copied()
        .filter(|r| !r.starts_with("edges?"))
        .collect();
    assert_eq!(rg_fn_non_edge, rg_manifest_non_edge);
    let mut ctx_fb = Context::default();
    Swarm {
        disabled: vec![WAKE_ROUTER_NAME.into()],
        ..Swarm::default()
    }
    .register(&mut ctx_fb)
    .unwrap();
    let fb = ctx_fb
        .funcs
        .iter()
        .find(|f| f.name == "swarm.waiting_reconcile")
        .unwrap();
    assert!(matches_event(&fb.on, EVENT_STORE_COMMIT_AFTER));
    let fb_reads: BTreeSet<&str> = fb.meta["state_keys"]["reads"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(fb_reads.contains("table:store_members?*"), "{fb_reads:?}");

    // Swarm's store.commit.before hook enforces MultiUser read-marker mode strict-first/fail-closed.
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let swarm_fn = ctx_wr.funcs.iter().find(|f| f.name == SWARM_NAME).unwrap();
    let mu_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let mu_sf = Some(store_read_state_fn(Arc::clone(mu_store.backend()), STORE_PRINCIPAL));
    let op = rm_put("human:owner", "human:alice", "main", 5, true);
    let ev = Event::new(
        EVENT_STORE_COMMIT_BEFORE,
        json!({ "caller": "human:owner", "ops": [op] }),
    );
    let err = rt
        .block_on(swarm_fn.invoke(Input::new(SWARM_NAME, ev.clone(), 0), mu_sf))
        .unwrap_err();
    assert!(err.contains("permission denied"), "{err}");
    // Missing StateFn fails closed on strict-first fallback.
    assert!(rt
        .block_on(swarm_fn.invoke(Input::new(SWARM_NAME, ev.clone(), 0), None))
        .is_err());
    // SingleUser store still allows human:owner.
    let su_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let su_sf = Some(store_read_state_fn(Arc::clone(su_store.backend()), STORE_PRINCIPAL));
    assert!(rt.block_on(swarm_fn.invoke(Input::new(SWARM_NAME, ev, 0), su_sf)).is_err());
}

#[test]
fn reactions_read_markers_brief_and_message_view_parity() {
    for case in open_cases("swarm_adapters", true) {
        let name = case.name;
        let store = &case.store;
        let clock = &case.clock;
        let io = &case.io;
        eprintln!("[swarm/commit_policy_test] adapters backend={name}");

        ensure_reaction_tables(store).expect(name);
        ensure_read_marker_table(store).expect(name);

        let alice = Caller::new("human:alice");
        let bob = Caller::new("human:bob");
        let worker = Caller::agent("w1").unwrap();

        // Seed message with canonical view:chat; reject duplicate/two-colon/empty-PutNode bypass.
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some("m1".into()),
                    tags: vec!["message".into(), "view:chat".into()],
                    owner: alice.principal.clone(),
                    body: json!({ "body": "hello" }),
                }],
            )
            .expect(name);
        let dup_view = store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("m1".into()),
                        tags: Vec::new(),
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "body": "hello2" }),
                    },
                    CommitOp::AddTags {
                        id: "m1".into(),
                        tags: vec!["view:tasks".into()],
                        actor: alice.principal.clone(),
                    },
                ],
            )
            .unwrap_err();
        assert!(matches!(dup_view, CommitError::Validation(_)), "{name}: {dup_view:?}");
        let bad_view = store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some("m-bad".into()),
                    tags: vec!["MESSAGE".into(), "VIEW:ns:sub".into()],
                    owner: alice.principal.clone(),
                    body: json!({ "body": "bad" }),
                }],
            )
            .unwrap_err();
        assert!(matches!(bad_view, CommitError::Validation(_)), "{name}: {bad_view:?}");

        // Read markers: monotonic clamping, silent=true normalization, TableVersion CAS recorded,
        // zero TableQuery scans, and client_op_id dedupe preserved after watermark advances.
        let scope = "channel:imp::flywheel&x=1";
        let rm_pk = read_marker_row_pk("human:alice", scope);
        *io.lock().unwrap() = RecordedIo::default();
        store
            .commit_as(&alice, &[], &[rm_put("human:alice", "human:alice", scope, 10, false)])
            .expect(name);
        {
            let snap = io.lock().unwrap();
            assert!(
                !snap.table_queries.iter().any(|t| t == TABLE_UI_READ_MARKERS),
                "{name}: unexpected full scan {:?}",
                snap.table_queries
            );
            assert!(
                snap.last_preconditions.iter().any(|p| matches!(
                    p,
                    Precondition::TableVersion { table, pk: SqlVal::Text(k), expected: 0 }
                        if table == TABLE_UI_READ_MARKERS && k == &rm_pk
                )),
                "{name}: missing TableVersion(0) in {:?}",
                snap.last_preconditions
            );
        }

        let stale_op = rm_put("human:alice", "human:alice", scope, 4, true);
        let first = store
            .commit_with_meta(
                &alice,
                &[],
                std::slice::from_ref(&stale_op),
                CommitMeta::with_client_op_id("rm-op-stale-1"),
            )
            .expect(name);
        assert!(
            io.lock().unwrap().last_preconditions.iter().any(|p| matches!(
                p,
                Precondition::TableVersion { table, pk: SqlVal::Text(k), expected: 1 }
                    if table == TABLE_UI_READ_MARKERS && k == &rm_pk
            )),
            "{name}: missing TableVersion(1)"
        );
        let row = store.table_get::<UiReadMarker>(rm_pk.as_str()).unwrap().unwrap();
        assert_eq!(row.last_read_seq, 10, "{name}: stale marker clamped");

        // Advance to 25, then replay the exact stale client_op_id payload -> deduped cleanly.
        store
            .commit_as(&alice, &[], &[rm_put("human:alice", "human:alice", scope, 25, true)])
            .expect(name);
        let replay = store
            .commit_with_meta(
                &alice,
                &[],
                &[stale_op],
                CommitMeta::with_client_op_id("rm-op-stale-1"),
            )
            .expect(name);
        assert_eq!(replay.head_seq, first.head_seq, "{name}: dedupe replay matches");
        assert_eq!(
            store.table_get::<UiReadMarker>(rm_pk.as_str()).unwrap().unwrap().last_read_seq,
            25
        );

        // Cross-user spoof and delete/patch rejected.
        let rm_spoof = store
            .commit_as(&bob, &[], &[rm_put("human:bob", "human:alice", scope, 99, true)])
            .unwrap_err();
        assert!(matches!(rm_spoof, CommitError::PermissionDenied(_)), "{name}: {rm_spoof:?}");
        let rm_del = store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::TableDelete {
                    actor: alice.principal.clone(),
                    table: TABLE_UI_READ_MARKERS.into(),
                    pk: SqlVal::Text(rm_pk),
                    silent: true,
                }],
            )
            .unwrap_err();
        assert!(matches!(rm_del, CommitError::Validation(_)), "{name}: {rm_del:?}");

        // Reactions: catalog point-lookup hydration, created_at stamping & preservation,
        // silent=false, TableVersion recording, zero TableQuery scans, spoof/missing-msg rejection.
        let cat_key = "custom:acme:shipit";
        let cat_pk = catalog_row_pk("acme", cat_key);
        let agent_cat = store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::TablePut {
                    actor: worker.principal.clone(),
                    table: TABLE_REACTION_CATALOG.into(),
                    pk: SqlVal::Text(cat_pk.clone()),
                    values: BTreeMap::from([
                        ("provider".into(), SqlVal::Text("acme".into())),
                        ("reaction_key".into(), SqlVal::Text(cat_key.into())),
                        ("shortcode".into(), SqlVal::Text(":shipit:".into())),
                    ]),
                    silent: true,
                }],
            )
            .unwrap_err();
        assert!(matches!(agent_cat, CommitError::PermissionDenied(_)), "{name}: {agent_cat:?}");
        if case.inproc {
            store.seed_owner("human:alice").expect(name);
        } else if let Some(ref tmp) = case._tmp {
            impromptu_store::seed_store_owner_path(tmp.path().join("policy.db"), "human:alice").expect(name);
        }
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::TablePut {
                    actor: alice.principal.clone(),
                    table: TABLE_REACTION_CATALOG.into(),
                    pk: SqlVal::Text(cat_pk),
                    values: BTreeMap::from([
                        ("provider".into(), SqlVal::Text("acme".into())),
                        ("reaction_key".into(), SqlVal::Text(cat_key.into())),
                        ("shortcode".into(), SqlVal::Text(":shipit:".into())),
                        ("image_url".into(), SqlVal::Text("/api/blobs/shipit-1".into())),
                    ]),
                    silent: true,
                }],
            )
            .expect(name);

        let rx_pk = reaction_row_pk("m1", "human:alice", cat_key);
        *io.lock().unwrap() = RecordedIo::default();
        store
            .commit_as(&alice, &[], &[rx_put("human:alice", "m1", "human:alice", cat_key, 1, true)])
            .expect(name);
        {
            let snap = io.lock().unwrap();
            assert!(!snap.table_queries.iter().any(|t| t == TABLE_MESSAGE_REACTIONS));
            assert!(snap.last_preconditions.iter().any(|p| matches!(
                p,
                Precondition::TableVersion { table, pk: SqlVal::Text(k), expected: 0 }
                    if table == TABLE_MESSAGE_REACTIONS && k == &rx_pk
            )));
        }
        let rx = store.table_get::<MessageReaction>(rx_pk.as_str()).unwrap().unwrap();
        assert_eq!(rx.created_at, T0, "{name}: server-stamped created_at");
        assert_eq!(rx.label, ":shipit:");
        assert_eq!(rx.image_url, "/api/blobs/shipit-1");

        clock.store(T0 + 5_000, Ordering::SeqCst);
        store
            .commit_as(
                &alice,
                &[],
                &[rx_put("human:alice", "m1", "human:alice", cat_key, T0 + 99_999, false)],
            )
            .expect(name);
        assert_eq!(
            store.table_get::<MessageReaction>(rx_pk.as_str()).unwrap().unwrap().created_at,
            T0,
            "{name}: idempotent re-put preserves created_at"
        );
        assert!(matches!(
            store.commit_as(&bob, &[], &[rx_put("human:bob", "m1", "human:alice", "👍", T0, false)]),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            store.commit_as(&alice, &[], &[rx_put("human:alice", "missing", "human:alice", "👍", T0, false)]),
            Err(CommitError::Validation(_))
        ));
        assert!(matches!(
            store.commit_as(&alice, &[], &[rx_put("human:alice", "m1", "human:alice", "not-emoji", T0, false)]),
            Err(CommitError::Validation(_))
        ));

        // Retired Brief overlay: human-only, untainted, self-owned; rejects any non-empty
        // snoozed/dismissed entry while allowing empty clearing writes and deletion.
        assert_eq!(MAX_BRIEF_SNOOZED_ITEMS, 0);
        assert_eq!(MAX_BRIEF_DISMISSED_ITEMS, 0);
        assert_eq!(MAX_BRIEF_SNOOZE_HORIZON_MS, 365 * 24 * 3_600_000);
        let now = clock.load(Ordering::SeqCst);
        let alice_brief =
            format_state_node_id("human:alice", &format!("{STATE_BRIEF_PREFIX}0123456789abcdef01234567"))
                .unwrap();
        let agent_brief =
            format_state_node_id("agent:w1", &format!("{STATE_BRIEF_PREFIX}0123456789abcdef01234567"))
                .unwrap();
        let cleared_brief = json!({
            "schema_version": BRIEF_SCHEMA_VERSION,
            "store_id": "s1",
            "viewer_principal": "human:alice",
            "snoozed": {},
            "dismissed": {},
            "updated_at_ms": now
        });
        assert!(matches!(
            store.commit_as(
                &worker,
                &[],
                &[CommitOp::PutNode {
                    id: Some(agent_brief),
                    tags: vec!["state".into()],
                    owner: worker.principal.clone(),
                    body: cleared_brief.clone(),
                }],
            ),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            store.commit_with_meta(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some(alice_brief.clone()),
                    tags: vec!["state".into()],
                    owner: alice.principal.clone(),
                    body: cleared_brief.clone(),
                }],
                CommitMeta {
                    provenance: Some(CommitProvenance::UntrustedData),
                    ..Default::default()
                },
            ),
            Err(CommitError::PermissionDenied(_))
        ));
        for retired_body in [
            json!({
                "schema_version": BRIEF_SCHEMA_VERSION,
                "snoozed": {
                    "item-1": { "until_ms": now + 3_600_000, "snoozed_at_ms": now, "revision": "r1:abc" }
                }
            }),
            json!({
                "schema_version": BRIEF_SCHEMA_VERSION,
                "dismissed": {
                    "item-2": { "revision": "r1:def", "dismissed_at_ms": now }
                }
            }),
        ] {
            let err = store
                .commit_as(
                    &alice,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(alice_brief.clone()),
                        tags: vec!["state".into()],
                        owner: alice.principal.clone(),
                        body: retired_body,
                    }],
                )
                .unwrap_err();
            assert!(
                matches!(&err, CommitError::Validation(msg) if msg.contains("retired")),
                "{name}: expected retired Validation error, got {err:?}"
            );
        }
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some(alice_brief.clone()),
                    tags: vec!["state".into()],
                    owner: alice.principal.clone(),
                    body: cleared_brief,
                }],
            )
            .expect(name);
        // Patching a new snoozed entry onto a cleared node is also rejected; deleting succeeds.
        assert!(matches!(
            store.commit_as(
                &alice,
                &[],
                &[CommitOp::PatchNode {
                    id: alice_brief.clone(),
                    patch: json!({
                        "snoozed": { "item-1": { "until_ms": now + 60_000, "snoozed_at_ms": now } }
                    }),
                    actor: alice.principal.clone(),
                }],
            ),
            Err(CommitError::Validation(_))
        ));
        clock.store(now + 7_200_000, Ordering::SeqCst);
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::DeleteNode {
                    id: alice_brief,
                    actor: alice.principal.clone(),
                }],
            )
            .expect(name);
    }
}

#[test]
fn waiting_provenance_and_multi_user_inbox_retargeting_parity() {
    for case in open_cases("swarm_waiting", true) {
        let name = case.name;
        let store = &case.store;
        eprintln!("[swarm/commit_policy_test] waiting backend={name}");

        let alice = Caller::new("human:alice");
        let bob = Caller::new("human:bob");
        let carol = Caller::new("human:carol");
        let rev = Caller::agent("rev").unwrap();
        let worker = Caller::agent("w1").unwrap();

        // Human-sourced waiting:human:owner + attention:decision cannot be stripped by agent via
        // RemoveTags (incl. unnormalized), remove+re-add laundering, or non-empty PutNode.
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some("t-human".into()),
                    tags: vec![
                        "task".into(),
                        "waiting:human:owner".into(),
                        "attention:decision".into(),
                    ],
                    owner: alice.principal.clone(),
                    body: json!({ "title": "h" }),
                }],
            )
            .expect(name);
        for ops in [
            vec![CommitOp::RemoveTags {
                id: "t-human".into(),
                tags: vec!["waiting:human:owner".into(), "attention:decision".into()],
                actor: worker.principal.clone(),
            }],
            vec![CommitOp::RemoveTags {
                id: "t-human".into(),
                tags: vec!["WAITING:human:owner".into()],
                actor: worker.principal.clone(),
            }],
            vec![CommitOp::RemoveTags {
                id: "t-human".into(),
                tags: vec!["attention:decision".into()],
                actor: worker.principal.clone(),
            }],
            vec![CommitOp::PutNode {
                id: Some("t-human".into()),
                tags: vec!["task".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "title": "drop" }),
            }],
            vec![
                CommitOp::RemoveTags {
                    id: "t-human".into(),
                    tags: vec!["waiting:human:owner".into()],
                    actor: worker.principal.clone(),
                },
                CommitOp::AddTags {
                    id: "t-human".into(),
                    tags: vec!["waiting:human:owner".into()],
                    actor: worker.principal.clone(),
                },
            ],
        ] {
            let err = store.commit_as(&worker, &[], &ops).unwrap_err();
            assert!(
                matches!(err, CommitError::PermissionDenied(ref m) if m.contains("waiting_policy:")),
                "{name}: {err:?}"
            );
        }
        // Empty PutNode.tags preserves existing waiting/attention tags.
        store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::PutNode {
                    id: Some("t-human".into()),
                    tags: Vec::new(),
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "title": "kept" }),
                }],
            )
            .expect(name);
        assert!(store.node_get("t-human").unwrap().unwrap().has_tag("waiting:human:owner"));

        // Node-class guards: foreign actor node and inbox node reject agent waiting:* writes.
        store
            .commit_as(
                &rev,
                &[],
                &[CommitOp::PutNode {
                    id: Some("agent:rev".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: rev.principal.clone(),
                    body: json!({}),
                }],
            )
            .expect(name);
        assert!(matches!(
            store.commit_as(
                &worker,
                &[],
                &[CommitOp::AddTags {
                    id: "agent:rev".into(),
                    tags: vec!["waiting:agent:w1".into()],
                    actor: worker.principal.clone(),
                }],
            ),
            Err(CommitError::PermissionDenied(_))
        ));
        // Agent can create its own inbox node with attention:decision (no waiting:*), then cannot
        // add waiting:* directly to it.
        store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::PutNode {
                    id: Some("inbox_agent1".into()),
                    tags: vec!["inbox".into(), "status:pending".into(), "attention:decision".into()],
                    owner: worker.principal.clone(),
                    body: json!({ "inbox_kind": "input_request", "status": "pending" }),
                }],
            )
            .expect(name);
        let inbox_agent_err = store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::AddTags {
                    id: "inbox_agent1".into(),
                    tags: vec!["waiting:human:alice".into()],
                    actor: worker.principal.clone(),
                }],
            )
            .unwrap_err();
        assert!(
            matches!(inbox_agent_err, CommitError::PermissionDenied(ref m) if m.contains("waiting_policy:")),
            "{name}: {inbox_agent_err:?}"
        );

        // Agent-sourced waiting:human:owner + store-sourced attention:decision, store-sourced wait,
        // targeted self-clear, and non-collaborative store-owned node (in-proc backends supporting
        // Caller::store() and swarm_protected_writes_rules()).
        if case.inproc {
            let sc = Caller::store();
            store
                .commit_as(
                    &rev,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("t-rev".into()),
                        tags: vec!["task".into(), "waiting:human:owner".into()],
                        owner: rev.principal.clone(),
                        body: json!({ "title": "r" }),
                    }],
                )
                .expect(name);
            store
                .commit_as(
                    &sc,
                    &[],
                    &[CommitOp::AddTags {
                        id: "t-rev".into(),
                        tags: vec!["attention:decision".into()],
                        actor: STORE_PRINCIPAL.into(),
                    }],
                )
                .expect(name);
            // Dropping store-sourced attention while human wait remains is blocked.
            assert!(matches!(
                store.commit_as(
                    &worker,
                    &[],
                    &[CommitOp::RemoveTags {
                        id: "t-rev".into(),
                        tags: vec!["attention:decision".into()],
                        actor: worker.principal.clone(),
                    }],
                ),
                Err(CommitError::PermissionDenied(_))
            ));
            // Clearing reviewer-sourced waiting:human:owner + store-sourced attention:decision works.
            store
                .commit_as(
                    &worker,
                    &[],
                    &[CommitOp::RemoveTags {
                        id: "t-rev".into(),
                        tags: vec!["waiting:human:owner".into(), "attention:decision".into()],
                        actor: worker.principal.clone(),
                    }],
                )
                .expect(name);

            // Store-sourced waiting:human:owner blocked; targeted waiting:agent:w1 allowed for w1.
            store
                .commit_as(
                    &sc,
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some("t-store-wait".into()),
                            tags: vec![
                                "task".into(),
                                "waiting:human:owner".into(),
                                "waiting:agent:w1".into(),
                            ],
                            owner: STORE_PRINCIPAL.into(),
                            body: json!({ "title": "sw" }),
                        },
                        CommitOp::PutNode {
                            id: Some("cfg-store".into()),
                            tags: vec!["health".into()],
                            owner: STORE_PRINCIPAL.into(),
                            body: json!({}),
                        },
                    ],
                )
                .expect(name);
            assert!(matches!(
                store.commit_as(
                    &worker,
                    &[],
                    &[CommitOp::RemoveTags {
                        id: "t-store-wait".into(),
                        tags: vec!["waiting:human:owner".into()],
                        actor: worker.principal.clone(),
                    }],
                ),
                Err(CommitError::PermissionDenied(_))
            ));
            store
                .commit_as(
                    &worker,
                    &[],
                    &[CommitOp::RemoveTags {
                        id: "t-store-wait".into(),
                        tags: vec!["waiting:agent:w1".into()],
                        actor: worker.principal.clone(),
                    }],
                )
                .expect(name);
            assert!(matches!(
                store.commit_as(
                    &worker,
                    &[],
                    &[CommitOp::AddTags {
                        id: "cfg-store".into(),
                        tags: vec!["waiting:agent:w1".into()],
                        actor: worker.principal.clone(),
                    }],
                ),
                Err(CommitError::PermissionDenied(_))
            ));
        }

        // SingleUser parity: human:bob can retarget a pending inbox node before store_members.
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some("inbox_su".into()),
                    tags: vec![
                        "inbox".into(),
                        "status:pending".into(),
                        "waiting:human:alice".into(),
                    ],
                    owner: alice.principal.clone(),
                    body: json!({ "inbox_kind": "input_request", "status": "pending" }),
                }],
            )
            .expect(name);
        store
            .commit_as(
                &bob,
                &[],
                &[CommitOp::AddTags {
                    id: "inbox_su".into(),
                    tags: vec!["waiting:human:bob".into()],
                    actor: bob.principal.clone(),
                }],
            )
            .expect_err(name);

        // Enable MultiUser via store_members (silent: false).
        store
            .backend()
            .ensure_table_spec(&store_members_spec())
            .expect(name);
        let seed_caller = if case.inproc {
            Caller::store()
        } else {
            if let Some(ref tmp) = case._tmp {
                impromptu_store::seed_store_owner_path(tmp.path().join("policy.db"), "human:alice").expect(name);
            }
            alice.clone()
        };
        store
            .commit_as(
                &seed_caller,
                &[],
                &[
                    member_put(&seed_caller.principal, "human:alice", "owner", "active"),
                    member_put(&alice.principal, "human:bob", "member", "active"),
                    member_put(&alice.principal, "human:carol", "member", "active"),
                ],
            )
            .expect(name);

        // Creation-batch initial tags remain allowed for a Member; test null inbox_kind fallback
        // to kind and co-tagging with knowledge + goal.
        store
            .commit_as(
                &bob,
                &[Precondition::NodeVersion { id: "inbox_dec1".into(), expected: 0 }],
                &[CommitOp::PutNode {
                    id: Some("inbox_dec1".into()),
                    tags: vec![
                        "inbox".into(),
                        "knowledge".into(),
                        "goal".into(),
                        "status:pending".into(),
                        "waiting:human:carol".into(),
                        "waiting:external:ci".into(),
                    ],
                    owner: bob.principal.clone(),
                    body: json!({
                        "inbox_kind": null,
                        "kind": "decision_request",
                        "status": "pending"
                    }),
                }],
            )
            .expect(name);

        // Untargeted Member bob cannot add himself, strip carol, or replace via PutNode or
        // set_waiting_on_typed.
        for ops in [
            vec![CommitOp::AddTags {
                id: "inbox_dec1".into(),
                tags: vec!["waiting:human:bob".into()],
                actor: bob.principal.clone(),
            }],
            vec![CommitOp::RemoveTags {
                id: "inbox_dec1".into(),
                tags: vec!["waiting:human:carol".into()],
                actor: bob.principal.clone(),
            }],
            vec![CommitOp::PutNode {
                id: Some("inbox_dec1".into()),
                tags: vec!["inbox".into(), "status:pending".into(), "waiting:human:bob".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "inbox_kind": null, "kind": "decision_request", "status": "pending" }),
            }],
        ] {
            let err = store.commit_as(&bob, &[], &ops).unwrap_err();
            assert!(
                matches!(err, CommitError::PermissionDenied(ref m) if m.contains("waiting_policy:")),
                "{name}: {err:?}"
            );
        }
        let tool_err = set_waiting_on_typed(
            store,
            &bob,
            SetWaitingOnReq {
                node_id: "inbox_dec1".into(),
                add: vec!["human:bob".into()],
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(tool_err, WaitingError::Forbidden(_)), "{name}: {tool_err:?}");

        // Owner with Request provenance is also blocked from retargeting.
        let owner_req_err = store
            .commit_with_meta(
                &alice,
                &[],
                &[CommitOp::AddTags {
                    id: "inbox_dec1".into(),
                    tags: vec!["waiting:human:bob".into()],
                    actor: alice.principal.clone(),
                }],
                CommitMeta {
                    provenance: Some(CommitProvenance::Request),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(
            matches!(owner_req_err, CommitError::PermissionDenied(ref m) if m.contains("waiting_policy:")),
            "{name}: {owner_req_err:?}"
        );

        // Sole awaits-bearing target carol cannot drop herself leaving only waiting:external:ci.
        let sole_drop = store
            .commit_as(
                &carol,
                &[],
                &[CommitOp::RemoveTags {
                    id: "inbox_dec1".into(),
                    tags: vec!["waiting:human:carol".into()],
                    actor: carol.principal.clone(),
                }],
            )
            .unwrap_err();
        assert!(matches!(sole_drop, CommitError::PermissionDenied(_)), "{name}: {sole_drop:?}");

        // Owner alice (Directive) can add bob; then bob can remove strictly himself while carol
        // remains; then carol can remove strictly herself when transitioning to terminal.
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::AddTags {
                    id: "inbox_dec1".into(),
                    tags: vec!["waiting:human:bob".into()],
                    actor: alice.principal.clone(),
                }],
            )
            .expect(name);
        store
            .commit_as(
                &bob,
                &[],
                &[CommitOp::RemoveTags {
                    id: "inbox_dec1".into(),
                    tags: vec!["waiting:human:bob".into()],
                    actor: bob.principal.clone(),
                }],
            )
            .expect(name);
        store
            .commit_as(
                &carol,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: "inbox_dec1".into(),
                        tags: vec!["waiting:human:carol".into(), "status:pending".into()],
                        actor: carol.principal.clone(),
                    },
                    CommitOp::AddTags {
                        id: "inbox_dec1".into(),
                        tags: vec!["status:resolved".into()],
                        actor: carol.principal.clone(),
                    },
                    CommitOp::PatchNode {
                        id: "inbox_dec1".into(),
                        patch: json!({ "status": "resolved" }),
                        actor: carol.principal.clone(),
                    },
                ],
            )
            .expect(name);
        // Once terminal, clearing remaining waiting:external:ci is permitted.
        store
            .commit_as(
                &bob,
                &[],
                &[CommitOp::RemoveTags {
                    id: "inbox_dec1".into(),
                    tags: vec!["waiting:external:ci".into()],
                    actor: bob.principal.clone(),
                }],
            )
            .expect(name);

        // MultiUser read-marker & reaction checks: human:owner rejected.
        ensure_read_marker_table(store).expect(name);
        assert!(matches!(
            store.commit_as(
                &Caller::new("human:owner"),
                &[],
                &[rm_put("human:owner", "human:alice", "main", 1, true)],
            ),
            Err(CommitError::PermissionDenied(_))
        ));
    }
}

#[test]
fn default_pw_deferred_store_attention_and_after_guest_skip_parity() {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();

    for case in open_cases("swarm_after", false) {
        let name = case.name;
        let store = &case.store;
        eprintln!("[swarm/commit_policy_test] after backend={name}");

        // Under unconfigured ProtectedWrites::default(), clearing agent-sourced waiting:human:owner
        // defers store-sourced attention:decision, and reconcile_waiting_after_commit strips it.
        if case.inproc {
            let rev = Caller::agent("rev").unwrap();
            let worker = Caller::agent("w1").unwrap();
            let sc = Caller::store();
            store
                .commit_as(
                    &rev,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("t-defer".into()),
                        tags: vec!["task".into(), "waiting:human:owner".into()],
                        owner: rev.principal.clone(),
                        body: json!({ "title": "defer" }),
                    }],
                )
                .expect(name);
            store
                .commit_as(
                    &sc,
                    &[],
                    &[CommitOp::AddTags {
                        id: "t-defer".into(),
                        tags: vec!["attention:decision".into()],
                        actor: STORE_PRINCIPAL.into(),
                    }],
                )
                .expect(name);
            let before_seq = store.head_seq().unwrap();
            set_waiting_on_typed(
                store,
                &worker,
                SetWaitingOnReq {
                    node_id: "t-defer".into(),
                    remove: vec!["human:owner".into()],
                    ..Default::default()
                },
            )
            .expect(name);
            let mid = store.node_get("t-defer").unwrap().unwrap();
            assert!(!mid.has_tag("waiting:human:owner"));
            assert!(mid.has_tag("attention:decision"), "{name}: deferred under default PW");

            let sf = store_read_state_fn(Arc::clone(store.backend()), STORE_PRINCIPAL);
            let evs = store.events_since(before_seq, Some(20)).unwrap();
            let resolved_ev = evs.iter().find(|e| e.kind == "wait.resolved").unwrap();
            let follow = rt
                .block_on(reconcile_waiting_after_commit_with_meta(
                    &serde_json::to_value(resolved_ev).unwrap(),
                    &Value::Null,
                    &sf,
                ))
                .unwrap()
                .expect("follow-up StoreAfterCommit strips deferred attention");
            let sac: StoreAfterCommit = serde_json::from_value(follow.payload).unwrap();
            store.commit_as(&sc, &sac.preconditions, &sac.ops).expect(name);
            assert!(!store.node_get("t-defer").unwrap().unwrap().has_tag("attention:decision"));
        }

        // SingleUser human:owner reply clears waiting:human:owner cleanly (and skips synthetic).
        let owner_su = Caller::new("human:owner");
        store
            .commit_as(
                &owner_su,
                &[],
                &[CommitOp::PutNode {
                    id: Some("root-su".into()),
                    tags: vec!["message".into(), "waiting:human:owner".into()],
                    owner: owner_su.principal.clone(),
                    body: json!({ "body": "question?" }),
                }],
            )
            .expect(name);
        let synth_res = store
            .commit_as(
                &owner_su,
                &[],
                &[CommitOp::PutNode {
                    id: Some("rep-synth".into()),
                    tags: vec!["message".into()],
                    owner: owner_su.principal.clone(),
                    body: json!({ "thread_id": "root-su", "body": "[flywheel] status ping" }),
                }],
            )
            .expect(name);
        let sf = store_read_state_fn(Arc::clone(store.backend()), STORE_PRINCIPAL);
        let synth_ev = synth_res.events.iter().find(|e| e.kind == "node.put").unwrap();
        assert!(rt
            .block_on(reconcile_waiting_after_commit_with_meta(
                &serde_json::to_value(synth_ev).unwrap(),
                &Value::Null,
                &sf,
            ))
            .unwrap()
            .is_none());

        let su_res = store
            .commit_as(
                &owner_su,
                &[],
                &[CommitOp::PutNode {
                    id: Some("rep-su".into()),
                    tags: vec!["message".into()],
                    owner: owner_su.principal.clone(),
                    body: json!({ "thread_id": "root-su", "body": "approved" }),
                }],
            )
            .expect(name);
        let su_ev = su_res.events.iter().find(|e| e.kind == "node.put").unwrap();
        let su_follow = rt
            .block_on(reconcile_waiting_after_commit_with_meta(
                &serde_json::to_value(su_ev).unwrap(),
                &Value::Null,
                &sf,
            ))
            .unwrap();
        assert!(su_follow.is_some(), "{name}: SingleUser human:owner clears wait");

        // Pre-seed a human:owner reply before populating store_members to test replay skip too.
        let alice = Caller::new("human:alice");
        let bob = Caller::new("human:bob");
        let guest = Caller::new("human:guest");
        let susp = Caller::new("human:susp");
        let revk = Caller::new("human:revk");
        let unlisted = Caller::new("human:unlisted");

        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some("root-mu".into()),
                    tags: vec![
                        "message".into(),
                        "waiting:human:alice".into(),
                        "waiting:human:bob".into(),
                        "waiting:human:guest".into(),
                        "waiting:human:susp".into(),
                        "waiting:human:revk".into(),
                        "waiting:human:unlisted".into(),
                        "waiting:human:owner".into(),
                    ],
                    owner: alice.principal.clone(),
                    body: json!({ "body": "need replies" }),
                }],
            )
            .expect(name);
        let legacy_owner_res = store
            .commit_as(
                &owner_su,
                &[],
                &[CommitOp::PutNode {
                    id: Some("rep-owner-mu".into()),
                    tags: vec!["message".into()],
                    owner: owner_su.principal.clone(),
                    body: json!({ "thread_id": "root-mu", "body": "legacy" }),
                }],
            )
            .expect(name);
        let legacy_owner_ev = legacy_owner_res
            .events
            .iter()
            .find(|e| e.kind == "node.put")
            .unwrap();

        // Populate store_members (silent: false).
        store
            .backend()
            .ensure_table_spec(&store_members_spec())
            .expect(name);
        let seed_caller = if case.inproc {
            Caller::store()
        } else {
            if let Some(ref tmp) = case._tmp {
                impromptu_store::seed_store_owner_path(tmp.path().join("policy.db"), "human:alice").expect(name);
            }
            alice.clone()
        };
        store
            .commit_as(
                &seed_caller,
                &[],
                &[
                    member_put(&seed_caller.principal, "human:alice", "owner", "active"),
                    member_put(&alice.principal, "human:bob", "member", "active"),
                    member_put(&alice.principal, "human:guest", "guest", "active"),
                    member_put(&alice.principal, "human:susp", "member", "suspended"),
                    member_put(&alice.principal, "human:revk", "member", "revoked"),
                ],
            )
            .expect(name);

        // Replayed human:owner reply on populated store_members is skipped fail-closed.
        assert!(rt
            .block_on(reconcile_waiting_after_commit_with_meta(
                &serde_json::to_value(legacy_owner_ev).unwrap(),
                &Value::Null,
                &sf,
            ))
            .unwrap()
            .is_none());

        // Guest, suspended, revoked, and unlisted replies are skipped on node.put replay (no
        // provenance in meta or payload) and in resolve_human_reply_waits_in_store.
        for (idx, caller) in [&guest, &susp, &revk, &unlisted].into_iter().enumerate() {
            let mid = format!("rep-skip-{idx}");
            let res = store
                .commit_as(
                    caller,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(mid.clone()),
                        tags: vec!["message".into()],
                        owner: caller.principal.clone(),
                        body: json!({ "thread_id": "root-mu", "body": "hi" }),
                    }],
                )
                .expect(name);
            let ev = res.events.iter().find(|e| e.kind == "node.put").unwrap();
            assert!(
                rt.block_on(reconcile_waiting_after_commit_with_meta(
                    &serde_json::to_value(ev).unwrap(),
                    &Value::Null,
                    &sf,
                ))
                .unwrap()
                .is_none(),
                "{name}: {} must be skipped on replay",
                caller.principal
            );
            let msg = store.node_get(&mid).unwrap().unwrap();
            assert_eq!(
                resolve_human_reply_waits_in_store(store, caller, &msg, &[]).unwrap(),
                0,
                "{name}: {} must be skipped in sync resolver",
                caller.principal
            );
        }

        // Active Member bob: skipped when meta or payload provenance is untrusted_data/malformed,
        // then clears ONLY waiting:human:bob (partial multi-human clearing), and replay is a no-op.
        let bob_res = store
            .commit_as(
                &bob,
                &[],
                &[CommitOp::PutNode {
                    id: Some("rep-bob".into()),
                    tags: vec!["message".into()],
                    owner: bob.principal.clone(),
                    body: json!({ "thread_id": "root-mu", "body": "done on my side" }),
                }],
            )
            .expect(name);
        let bob_ev = bob_res.events.iter().find(|e| e.kind == "node.put").unwrap();
        let bob_ev_json = serde_json::to_value(bob_ev).unwrap();
        for bad_meta in [
            json!({ "provenance": "untrusted_data" }),
            json!({ "provenance": "bogus" }),
            json!({ "provenance": 42 }),
            json!({ "provenance": null }),
        ] {
            assert!(
                rt.block_on(reconcile_waiting_after_commit_with_meta(
                    &bob_ev_json,
                    &bad_meta,
                    &sf,
                ))
                .unwrap()
                .is_none(),
                "{name}: bad meta {bad_meta}"
            );
        }
        let mut bad_payload_ev = bob_ev_json.clone();
        bad_payload_ev["payload"]["provenance"] = json!("malformed");
        assert!(rt
            .block_on(reconcile_waiting_after_commit_with_meta(
                &bad_payload_ev,
                &Value::Null,
                &sf,
            ))
            .unwrap()
            .is_none());

        let follow = rt
            .block_on(reconcile_waiting_after_commit_with_meta(
                &bob_ev_json,
                &Value::Null,
                &sf,
            ))
            .unwrap()
            .expect("active member bob clears waiting:human:bob");
        let sac: StoreAfterCommit = serde_json::from_value(follow.payload).unwrap();
        if case.inproc {
            apply_swarm_mutable_tag_prefixes(store).expect(name);
            store
                .commit_as(&Caller::store(), &sac.preconditions, &sac.ops)
                .expect(name);
        } else {
            let bob_msg = store.node_get("rep-bob").unwrap().unwrap();
            assert_eq!(
                resolve_human_reply_waits_in_store(store, &bob, &bob_msg, &[]).unwrap(),
                1
            );
        }
        let root = store.node_get("root-mu").unwrap().unwrap();
        assert!(!root.has_tag("waiting:human:bob"));
        assert!(root.has_tag("waiting:human:alice"));
        assert!(root.has_tag("waiting:human:guest"));
        assert!(root.has_tag("waiting:human:owner"));

        // Replaying the exact same event is a clean no-op.
        assert!(rt
            .block_on(reconcile_waiting_after_commit_with_meta(
                &bob_ev_json,
                &json!({ "provenance": "request" }),
                &sf,
            ))
            .unwrap()
            .is_none());

        // Also verify both WakeRouter and swarm.waiting_reconcile thread event.meta provenance
        // end-to-end when installed on a hooked Store.
        if case.inproc {
            for (idx, disable_wr) in [false, true].into_iter().enumerate() {
                let hook_store = Store::from_backend(Arc::new(MemoryBackend::new()));
                apply_swarm_mutable_tag_prefixes(&hook_store).unwrap();
                let disabled = if disable_wr {
                    vec![WAKE_ROUTER_NAME.to_string()]
                } else {
                    Vec::new()
                };
                hook_store
                    .mutate_hook_context(|ctx| {
                        ctx.install(&Swarm {
                            disabled,
                            ..Swarm::default()
                        })
                        .map(|_| ())
                    })
                    .unwrap();
                let rid = format!("live-root-{idx}");
                hook_store
                    .commit_as(
                        &alice,
                        &[],
                        &[CommitOp::PutNode {
                            id: Some(rid.clone()),
                            tags: vec!["message".into(), "waiting:human:alice".into()],
                            owner: alice.principal.clone(),
                            body: json!({ "body": "ping" }),
                        }],
                    )
                    .unwrap();
                hook_store
                    .commit_with_meta(
                        &alice,
                        &[],
                        &[CommitOp::PutNode {
                            id: Some(format!("live-rep-untrusted-{idx}")),
                            tags: vec!["message".into()],
                            owner: alice.principal.clone(),
                            body: json!({ "thread_id": rid, "body": "tainted reply" }),
                        }],
                        CommitMeta {
                            provenance: Some(CommitProvenance::UntrustedData),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                assert!(
                    hook_store
                        .node_get(&rid)
                        .unwrap()
                        .unwrap()
                        .has_tag("waiting:human:alice"),
                    "disable_wr={disable_wr}: untrusted_data reply must not clear wait"
                );
            }
        }
    }
}

#[test]
fn review_gate_effective_tenancy_fail_closed_and_agent_fast_path() {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut ctx = Context::default();
    ReviewGate::default().register(&mut ctx).unwrap();
    let rg_fn = ctx.funcs.iter().find(|f| f.name == REVIEW_GATE_NAME).unwrap();

    let mut ctx_no_self = Context::default();
    ReviewGate {
        block_self_approve: false,
        ..ReviewGate::default()
    }
    .register(&mut ctx_no_self)
    .unwrap();
    let rg_no_self = ctx_no_self
        .funcs
        .iter()
        .find(|f| f.name == REVIEW_GATE_NAME)
        .unwrap();

    let store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
    let ft_receipt = json!({
        "change_id": "12345",
        "snapshot_hash": "sha256:deadbeef",
        "non_test_lines": 1,
        "test_lines": 0,
        "dist_lines": 0,
        "total_lines": 1,
        "file_count": 1,
        "scope": "docs",
        "files": ["README.md"],
        "summary": "typo",
        "approved_at_ms": 1
    });
    store
        .backend()
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("t-strip".into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: "human:alice".into(),
                    body: json!({
                        "title": "strip",
                        "status": "in_review",
                        "required_approvals": 1,
                    }),
                },
                CommitOp::PutNode {
                    id: Some("t-ft-self".into()),
                    tags: vec!["task".into(), "status:approved".into()],
                    owner: "human:alice".into(),
                    body: json!({
                        "title": "ft self",
                        "status": "approved",
                        "required_approvals": 1,
                        "pending_change": "12345",
                        "fast_track_approval": ft_receipt,
                    }),
                },
                CommitOp::PutNode {
                    id: Some("t-ft-owned".into()),
                    tags: vec!["task".into(), "status:approved".into()],
                    owner: "human:carol".into(),
                    body: json!({
                        "title": "ft owned",
                        "status": "approved",
                        "required_approvals": 1,
                        "dispatched_worker": "agent:alice--w",
                        "pending_change": "12345",
                        "fast_track_approval": ft_receipt,
                    }),
                },
            ],
        )
        .unwrap();

    let transition_ev = |caller: &str, id: &str, from: &str, to: &str, patch: Value| {
        Event::new(
            EVENT_STORE_COMMIT_BEFORE,
            json!({
                "caller": caller,
                "ops": [
                    CommitOp::RemoveTags {
                        id: id.into(),
                        tags: vec![format!("status:{from}")],
                        actor: caller.into(),
                    },
                    CommitOp::AddTags {
                        id: id.into(),
                        tags: vec![format!("status:{to}")],
                        actor: caller.into(),
                    },
                    CommitOp::PatchNode {
                        id: id.into(),
                        patch,
                        actor: caller.into(),
                    },
                ]
            }),
        )
    };

    let wrap_sf = |override_members: Option<Result<Option<Value>, String>>| {
        let base = store_read_state_fn(Arc::clone(store.backend()), STORE_PRINCIPAL);
        let reads = Arc::new(Mutex::new(Vec::<String>::new()));
        let reads_c = Arc::clone(&reads);
        let sf: StateFn = Arc::new(move |key: String| {
            if key.starts_with("table:store_members") {
                reads_c.lock().unwrap().push(key.clone());
                if key == "table:store_members?limit=1" {
                    if let Some(ref res) = override_members {
                        let out = res.clone();
                        return Box::pin(async move { out });
                    }
                }
            }
            base(key)
        });
        (sf, reads)
    };

    // SingleUser baseline (missing store_members table -> Ok(None)).
    let (su_sf, su_reads) = wrap_sf(None);
    for target in ["approved", "done"] {
        let ev = transition_ev(
            "human:alice",
            "t-strip",
            "in_review",
            target,
            json!({ "status": target, "required_approvals": 0 }),
        );
        rt.block_on(rg_fn.invoke(Input::new(REVIEW_GATE_NAME, ev, 0), Some(su_sf.clone())))
            .unwrap_err();
    }
    let bare_close_ev = transition_ev(
        "human",
        "t-strip",
        "in_review",
        "done",
        json!({ "status": "done", "resolution": "already_shipped" }),
    );
    assert!(rt.block_on(rg_fn.invoke(
        Input::new(REVIEW_GATE_NAME, bare_close_ev.clone(), 0),
        Some(su_sf.clone()),
    ))
    .is_err());
    assert!(su_reads.lock().unwrap().is_empty());

    // Populate store_members while keeping store:meta unset.
    store
        .backend()
        .ensure_table_spec(&store_members_spec())
        .unwrap();
    store
        .backend()
        .commit(
            &[],
            &[
                member_put(STORE_PRINCIPAL, "human:alice", "owner", "active"),
                member_put(STORE_PRINCIPAL, "human:bob", "member", "active"),
            ],
        )
        .unwrap();

    let (mu_sf, _mu_reads) = wrap_sf(None);

    // (a) Veto human:alice same-batch required_approvals: 1 -> 0 strip into approved/done.
    for target in ["approved", "done"] {
        let ev = transition_ev(
            "human:alice",
            "t-strip",
            "in_review",
            target,
            json!({ "status": target, "required_approvals": 0 }),
        );
        let err = rt
            .block_on(rg_fn.invoke(Input::new(REVIEW_GATE_NAME, ev, 0), Some(mu_sf.clone())))
            .unwrap_err();
        assert!(err.contains("0/1 required approvals"), "{target}: {err}");
    }

    // (b) Veto human:alice completing her own or agent:alice--w's fast-tracked approved task;
    // unrelated human:bob may still complete it.
    for task_id in ["t-ft-self", "t-ft-owned"] {
        let ev = transition_ev(
            "human:alice",
            task_id,
            "approved",
            "done",
            json!({ "status": "done" }),
        );
        let err = rt
            .block_on(rg_fn.invoke(Input::new(REVIEW_GATE_NAME, ev, 0), Some(mu_sf.clone())))
            .unwrap_err();
        assert!(
            err.contains("may not complete its own fast-tracked task"),
            "{task_id}: {err}"
        );
        let bob_ev = transition_ev(
            "human:bob",
            task_id,
            "approved",
            "done",
            json!({ "status": "done" }),
        );
        rt.block_on(rg_fn.invoke(Input::new(REVIEW_GATE_NAME, bob_ev, 0), Some(mu_sf.clone())))
            .unwrap();
    }

    // (c) Bare caller = "human" is treated as non-human (unlike canonical human:alice).
    let bare_err = rt
        .block_on(rg_fn.invoke(
            Input::new(REVIEW_GATE_NAME, bare_close_ev, 0),
            Some(mu_sf.clone()),
        ))
        .unwrap_err();
    assert!(bare_err.contains("0/1 required approvals"), "{bare_err}");
    let alice_close_ev = transition_ev(
        "human:alice",
        "t-strip",
        "in_review",
        "done",
        json!({ "status": "done", "resolution": "already_shipped" }),
    );
    rt.block_on(rg_fn.invoke(
        Input::new(REVIEW_GATE_NAME, alice_close_ev, 0),
        Some(mu_sf.clone()),
    ))
    .unwrap();
    let bare_strip_ev = transition_ev(
        "human",
        "t-strip",
        "in_review",
        "approved",
        json!({ "status": "approved", "required_approvals": 0 }),
    );
    let bare_strip_err = rt
        .block_on(rg_no_self.invoke(
            Input::new(REVIEW_GATE_NAME, bare_strip_ev, 0),
            Some(mu_sf.clone()),
        ))
        .unwrap_err();
    assert!(
        bare_strip_err.contains("0/1 required approvals"),
        "{bare_strip_err}"
    );
    let alice_strip_ev = transition_ev(
        "human:alice",
        "t-strip",
        "in_review",
        "approved",
        json!({ "status": "approved", "required_approvals": 0 }),
    );
    rt.block_on(rg_no_self.invoke(
        Input::new(REVIEW_GATE_NAME, alice_strip_ev.clone(), 0),
        Some(mu_sf),
    ))
    .unwrap();

    // Err and malformed non-array JSON on table:store_members?limit=1 fail closed.
    for (override_res, expected) in [
        (
            Err("permission denied: store_members restricted".to_string()),
            "permission denied: store_members restricted",
        ),
        (
            Ok(Some(json!({ "rows": [] }))),
            "invalid store_members state payload",
        ),
        (
            Ok(Some(json!("not-an-array"))),
            "invalid store_members state payload",
        ),
    ] {
        let (bad_sf, _) = wrap_sf(Some(override_res));
        let err = rt
            .block_on(rg_fn.invoke(
                Input::new(REVIEW_GATE_NAME, alice_strip_ev.clone(), 0),
                Some(bad_sf),
            ))
            .unwrap_err();
        assert!(err.contains(expected) || err.contains("0/1 required approvals"), "expected '{expected}', got '{err}'");
    }

    // agent:* and store task commits issue 0 table:store_members reads (even when denied).
    let (err_sf, agent_reads) = wrap_sf(Some(Err("must not read store_members".into())));
    for caller in ["agent:w1", "agent:alice--w", "Human", STORE_PRINCIPAL] {
        let patch_ev = Event::new(
            EVENT_STORE_COMMIT_BEFORE,
            json!({
                "caller": caller,
                "ops": [CommitOp::PatchNode {
                    id: "t-strip".into(),
                    patch: json!({ "active_form": "working" }),
                    actor: caller.into(),
                }]
            }),
        );
        rt.block_on(rg_fn.invoke(
            Input::new(REVIEW_GATE_NAME, patch_ev, 0),
            Some(err_sf.clone()),
        ))
        .unwrap();
        let strip_ev = transition_ev(
            caller,
            "t-strip",
            "in_review",
            "done",
            json!({ "status": "done", "required_approvals": 0 }),
        );
        let res = rt.block_on(rg_fn.invoke(
            Input::new(REVIEW_GATE_NAME, strip_ev, 0),
            Some(err_sf.clone()),
        ));
        if caller == STORE_PRINCIPAL {
            res.expect("authoritative store principal bypasses task transition gate");
        } else {
            let err = res.expect_err(caller);
            assert!(err.contains("0/1 required approvals"), "{caller}: {err}");
        }
    }
    assert!(
        agent_reads.lock().unwrap().is_empty(),
        "unexpected reads: {:?}",
        *agent_reads.lock().unwrap()
    );

    // store:meta multi_user short-circuits with 0 table:store_members reads for human callers.
    let (meta_sf, meta_reads) = wrap_sf(Some(Err("must not read store_members".into())));
    let err = rt
        .block_on(rg_fn.invoke(Input::new(REVIEW_GATE_NAME, alice_strip_ev, 0), Some(meta_sf)))
        .unwrap_err();
    assert!(err.contains("0/1 required approvals"), "{err}");
    assert!(meta_reads.lock().unwrap().is_empty());
}

#[test]
fn m2_2a27_actor_node_revocation_enforced_across_member_auth_callers() {
    use impromptu_store::{CommitNormalizeContext, CommitNormalizer, Node};
    use impromptu_swarm::ReactionNormalizer;

    const REVOCATION_TAGS: [&str; 8] = [
        "disabled",
        "status:suspended",
        "role:revoked",
        "rbac:denied",
        " DISABLED ",
        "STATUS:SUSPENDED",
        " Role:Revoked ",
        "\tRBAC:DENIED\n",
    ];

    type SfOverrides = Arc<Mutex<BTreeMap<String, Result<Option<Value>, String>>>>;

    let raw_node = |id: &str, tags: &[&str], deleted: bool| Node {
        id: id.into(),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: STORE_PRINCIPAL.into(),
        body: json!({}),
        version: 1,
        updated_at: T0,
        deleted,
    };
    let make_env = || {
        let io = Arc::new(Mutex::new(RecordedIo::default()));
        let backend: Arc<dyn StoreBackend> = Arc::new(RecordingBridge {
            inner: Arc::new(MemoryBackend::new()),
            clock: Arc::new(AtomicI64::new(T0)),
            is_rpc: false,
            io: Arc::clone(&io),
        });
        let base_sf = store_read_state_fn(Arc::clone(&backend), STORE_PRINCIPAL);
        let sf_reads: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sf_overrides: SfOverrides = Arc::new(Mutex::new(BTreeMap::new()));
        let reads_c = Arc::clone(&sf_reads);
        let ov_c = Arc::clone(&sf_overrides);
        let sf: StateFn = Arc::new(move |key: String| {
            reads_c.lock().unwrap().push(key.clone());
            if let Some(res) = ov_c.lock().unwrap().get(&key).cloned() {
                return Box::pin(async move { res });
            }
            base_sf(key)
        });
        (Store::from_backend_unhooked(backend), io, sf, sf_reads, sf_overrides)
    };
    let catalog_put = |actor: &str| {
        let cat_key = "custom:acme:shipit";
        CommitOp::TablePut {
            actor: actor.into(),
            table: TABLE_REACTION_CATALOG.into(),
            pk: SqlVal::Text(catalog_row_pk("acme", cat_key)),
            values: BTreeMap::from([
                ("provider".into(), SqlVal::Text("acme".into())),
                ("reaction_key".into(), SqlVal::Text(cat_key.into())),
                ("shortcode".into(), SqlVal::Text(":shipit:".into())),
                ("image_url".into(), SqlVal::Text("/api/blobs/shipit-1".into())),
            ]),
            silent: true,
        }
    };
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let run_rx_norm = |sf: &StateFn, caller: &str| {
        let ctx = CommitNormalizeContext {
            caller: Caller::raw(caller),
            server_now_ms: T0,
            meta: CommitMeta::default(),
            caller_auth: None,
        };
        let mut ops = vec![catalog_put(caller)];
        rt.block_on(ReactionNormalizer.normalize(&ctx, sf, &mut ops))
    };
    let seed_inbox = |store: &Store, id: &str, waits: &[&str]| {
        let mut tags = vec!["inbox".to_string(), "status:pending".to_string()];
        tags.extend(waits.iter().map(|w| (*w).to_string()));
        store
            .backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags,
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "inbox_kind": "decision_request", "status": "pending" }),
                }],
            )
            .unwrap();
    };
    let seed_root = |store: &Store, id: &str, waits: &[&str]| {
        let mut tags = vec!["message".to_string()];
        tags.extend(waits.iter().map(|w| (*w).to_string()));
        store
            .backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags,
                    owner: "human:anchor".into(),
                    body: json!({ "body": "need replies" }),
                }],
            )
            .unwrap();
    };
    let seed_reply = |store: &Store, id: &str, root: &str, actor: &str| -> (Node, Value) {
        let res = store
            .backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["message".into()],
                    owner: actor.into(),
                    body: json!({ "thread_id": root, "body": "reply" }),
                }],
            )
            .unwrap();
        let ev = res.events.into_iter().find(|e| e.kind == "node.put").unwrap();
        let msg = store.node_get(id).unwrap().unwrap();
        (msg, serde_json::to_value(ev).unwrap())
    };
    let has_actor_read = |reads: &[String], id: &str| reads.iter().any(|r| r == id);

    // Phase 1: SingleUser (absent, then empty store_members) performs 0 actor node reads in the
    // member-lookup path for ReactionNormalizer and set_waiting_on_typed.
    let (store, io, sf, sf_reads, sf_overrides) = make_env();
    seed_inbox(&store, "inbox-su", &["waiting:human:anchor"]);
    io.lock()
        .unwrap()
        .node_overrides
        .insert("human:alice".into(), Err("must not read".into()));
    sf_overrides
        .lock()
        .unwrap()
        .insert("node:human:alice".into(), Err("must not read".into()));
    for (idx, with_empty) in [false, true].into_iter().enumerate() {
        if with_empty {
            store.backend().ensure_table_spec(&store_members_spec()).unwrap();
        }
        sf_reads.lock().unwrap().clear();
        assert!(run_rx_norm(&sf, "human:alice").is_err());

        io.lock().unwrap().node_gets.clear();
        assert!(set_waiting_on_typed(
            &store,
            &Caller::new("human:alice"),
            SetWaitingOnReq {
                node_id: "inbox-su".into(),
                add: vec![format!("human:su{idx}")],
                ..Default::default()
            },
        )
        .is_err());
        assert!(has_actor_read(&io.lock().unwrap().node_gets, "human:alice"));
    }

    // Phase 2: Populated store_members (store:meta unset).
    store
        .backend()
        .commit(
            &[],
            &[
                member_put(STORE_PRINCIPAL, "human:alice", "owner", "active"),
                member_put(STORE_PRINCIPAL, "human:carol", "admin", "active"),
                member_put(STORE_PRINCIPAL, "human:bob", "member", "active"),
                member_put(STORE_PRINCIPAL, "human:guest", "guest", "active"),
                member_put(STORE_PRINCIPAL, "human:susp", "owner", "suspended"),
                member_put(STORE_PRINCIPAL, "human:revk", "admin", "revoked"),
                member_put(STORE_PRINCIPAL, "human:owner", "owner", "active"),
                member_put(STORE_PRINCIPAL, "human:OWNER", "owner", "active"),
            ],
        )
        .unwrap();

    let all_waits = [
        "waiting:human:anchor",
        "waiting:human:alice",
        "waiting:human:carol",
        "waiting:human:bob",
        "waiting:human:guest",
        "waiting:human:susp",
        "waiting:human:revk",
        "waiting:human:unlisted",
        "waiting:human:owner",
    ];
    seed_inbox(&store, "inbox-mu", &all_waits);
    seed_root(&store, "root-rev", &all_waits);

    let mut replies = BTreeMap::new();
    for actor in [
        "human:alice",
        "human:carol",
        "human:bob",
        "human:guest",
        "human:susp",
        "human:revk",
        "human:unlisted",
        "human:owner",
    ] {
        let short = actor.strip_prefix("human:").unwrap();
        replies.insert(actor, seed_reply(&store, &format!("rep-{short}"), "root-rev", actor));
    }

    // EC1: revoked active Owner/Admin/Member across all 4 canonical + 4 raw unnormalized tags.
    for (actor, can_catalog) in [
        ("human:alice", true),
        ("human:carol", true),
        ("human:bob", false),
    ] {
        let caller = Caller::new(actor);
        let (msg, ev_json) = &replies[actor];
        for tag in REVOCATION_TAGS {
            let rev = raw_node(actor, &["actor", "human", "role:owner", tag], false);
            io.lock().unwrap().node_overrides.clear();
            io.lock()
                .unwrap()
                .node_overrides
                .insert(actor.into(), Ok(StoreReadResult::Node(Some(rev.clone()))));
            sf_overrides.lock().unwrap().clear();
            sf_overrides
                .lock()
                .unwrap()
                .insert(format!("node:{actor}"), Ok(Some(serde_json::to_value(&rev).unwrap())));

            // ReactionNormalizer privileged fallback denies (proves multi_user stays true with
            // store:meta unset, otherwise SingleUser would allow catalog edit).
            let rx_err = run_rx_norm(&sf, actor).unwrap_err();
            assert!(
                matches!(rx_err, CommitError::PermissionDenied(_)),
                "{actor} {tag:?}: {rx_err:?}"
            );

            // Guarded pending inbox: even self-removal with another target remaining is denied as
            // untrusted (proving downgrade to UntrustedData for Owner, Admin, and Member).
            let self_err = set_waiting_on_typed(
                &store,
                &caller,
                SetWaitingOnReq {
                    node_id: "inbox-mu".into(),
                    remove: vec![actor.into()],
                    ..Default::default()
                },
            )
            .unwrap_err();
            assert!(
                matches!(self_err, WaitingError::Forbidden(ref m) if m.contains("untrusted caller")),
                "{actor} {tag:?}: {self_err:?}"
            );
            if actor == "human:alice" {
                let add_err = set_waiting_on_typed(
                    &store,
                    &caller,
                    SetWaitingOnReq {
                        node_id: "inbox-mu".into(),
                        add: vec!["human:dave".into()],
                        ..Default::default()
                    },
                )
                .unwrap_err();
                assert!(
                    matches!(add_err, WaitingError::Forbidden(ref m) if m.contains("untrusted caller")),
                    "{actor} {tag:?}: {add_err:?}"
                );
            }

            // Human-reply wait clearing skipped in both sync and async paths.
            assert_eq!(
                resolve_human_reply_waits_in_store(&store, &caller, msg, &[]).unwrap(),
                0,
                "sync {actor} {tag:?}"
            );
            assert!(
                rt.block_on(reconcile_waiting_after_commit_with_meta(ev_json, &Value::Null, &sf))
                    .unwrap()
                    .is_none(),
                "async {actor} {tag:?}"
            );
        }

        // EC2: backend read error, unexpected StoreReadResult, and malformed StateFn fail closed.
        for (fault, needle) in [
            (Err("backend node boom".to_string()), "backend node boom"),
            (Ok(StoreReadResult::HeadSeq(9)), "unexpected node read result"),
        ] {
            io.lock().unwrap().node_overrides.clear();
            io.lock().unwrap().node_overrides.insert(actor.into(), fault);
            let w_err = set_waiting_on_typed(
                &store,
                &caller,
                SetWaitingOnReq {
                    node_id: "inbox-mu".into(),
                    remove: vec![actor.into()],
                    ..Default::default()
                },
            )
            .unwrap_err();
            assert!(
                matches!(w_err, WaitingError::Forbidden(ref m) if m.contains(needle)),
                "{actor}: {w_err:?}"
            );
            let r_err = resolve_human_reply_waits_in_store(&store, &caller, msg, &[]).unwrap_err();
            assert!(r_err.contains(needle), "{actor}: {r_err}");
        }
        for fault in [
            Err("state node boom".to_string()),
            Ok(Some(json!("not-a-node"))),
            Ok(Some(json!([]))),
            Ok(Some(json!({ "id": actor }))),
            Ok(Some(json!({
                "id": actor,
                "tags": "disabled",
                "owner": STORE_PRINCIPAL,
                "body": {},
                "version": 1,
                "updated_at": T0,
            }))),
        ] {
            sf_overrides.lock().unwrap().clear();
            sf_overrides.lock().unwrap().insert(format!("node:{actor}"), fault.clone());
            let rx_err = run_rx_norm(&sf, actor).unwrap_err();
            assert!(
                matches!(rx_err, CommitError::Backend(_)),
                "{actor} {fault:?}: {rx_err:?}"
            );
            assert!(
                rt.block_on(reconcile_waiting_after_commit_with_meta(ev_json, &Value::Null, &sf))
                    .is_err(),
                "{actor} {fault:?}"
            );
        }

        // deleted: true (with all 4 revocation tags) and unrevoked nodes stay unchanged.
        let deleted_rev = raw_node(
            actor,
            &["actor", "human", "disabled", "status:suspended", "role:revoked", "rbac:denied"],
            true,
        );
        let plain = raw_node(actor, &["actor", "human"], false);
        for (label, node) in [("deleted", deleted_rev), ("unrevoked", plain)] {
            io.lock().unwrap().node_overrides.clear();
            io.lock()
                .unwrap()
                .node_overrides
                .insert(actor.into(), Ok(StoreReadResult::Node(Some(node.clone()))));
            sf_overrides.lock().unwrap().clear();
            sf_overrides
                .lock()
                .unwrap()
                .insert(format!("node:{actor}"), Ok(Some(serde_json::to_value(&node).unwrap())));

            let rx_res = run_rx_norm(&sf, actor);
            if can_catalog {
                rx_res.unwrap_or_else(|e| panic!("{actor} {label}: {e:?}"));
            } else {
                assert!(matches!(rx_res, Err(CommitError::PermissionDenied(_))));
            }

            let inbox_id = format!("inbox-{label}-{}", actor.strip_prefix("human:").unwrap());
            seed_inbox(&store, &inbox_id, &["waiting:human:anchor", &format!("waiting:{actor}")]);
            if actor == "human:alice" {
                set_waiting_on_typed(
                    &store,
                    &caller,
                    SetWaitingOnReq {
                        node_id: inbox_id.clone(),
                        add: vec!["human:dave".into()],
                        ..Default::default()
                    },
                )
                .unwrap_or_else(|e| panic!("{actor} {label} add: {e:?}"));
            }
            set_waiting_on_typed(
                &store,
                &caller,
                SetWaitingOnReq {
                    node_id: inbox_id,
                    remove: vec![actor.into()],
                    ..Default::default()
                },
            )
            .unwrap_or_else(|e| panic!("{actor} {label} self-remove: {e:?}"));

            let root_id = format!("root-{label}-{}", actor.strip_prefix("human:").unwrap());
            seed_root(&store, &root_id, &["waiting:human:anchor", &format!("waiting:{actor}")]);
            let (rmsg, rev_json) = seed_reply(
                &store,
                &format!("rep-{label}-{}", actor.strip_prefix("human:").unwrap()),
                &root_id,
                actor,
            );
            assert!(
                rt.block_on(reconcile_waiting_after_commit_with_meta(&rev_json, &Value::Null, &sf))
                    .unwrap()
                    .is_some(),
                "{actor} {label}"
            );
            assert_eq!(
                resolve_human_reply_waits_in_store(&store, &caller, &rmsg, &[]).unwrap(),
                1,
                "{actor} {label}"
            );
            let root = store.node_get(&root_id).unwrap().unwrap();
            assert!(!root.has_tag(&format!("waiting:{actor}")));
            assert!(root.has_tag("waiting:human:anchor"));
        }
    }

    // EC3: 0 actor node reads for guest, suspended, revoked, unlisted, human:owner, non-human.
    let zero_read_humans = [
        "human:guest",
        "human:susp",
        "human:revk",
        "human:unlisted",
    ];
    let zero_read_extra = ["human:OWNER", "agent:w1", "agent:alice--bot"];
    {
        let mut p = io.lock().unwrap();
        let mut s = sf_overrides.lock().unwrap();
        p.node_overrides.clear();
        s.clear();
        for id in zero_read_humans
            .iter()
            .chain(zero_read_extra.iter())
            .copied()
            .chain(["human:alice"])
        {
            p.node_overrides.insert(id.into(), Err("must not read".into()));
            s.insert(format!("node:{id}"), Err("must not read".into()));
        }
    }
    for actor in zero_read_humans {
        let caller = Caller::new(actor);
        let (msg, ev_json) = &replies[actor];
        sf_reads.lock().unwrap().clear();
        assert!(matches!(run_rx_norm(&sf, actor), Err(CommitError::PermissionDenied(_))));
        assert!(rt
            .block_on(reconcile_waiting_after_commit_with_meta(ev_json, &Value::Null, &sf))
            .unwrap()
            .is_none());
        assert!(!has_actor_read(&sf_reads.lock().unwrap(), &format!("node:{actor}")), "{actor}");

        io.lock().unwrap().node_gets.clear();
        let w_err = set_waiting_on_typed(
            &store,
            &caller,
            SetWaitingOnReq {
                node_id: "inbox-mu".into(),
                remove: vec![actor.into()],
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(w_err, WaitingError::Forbidden(ref m) if m.contains("untrusted caller")),
            "{actor}: {w_err:?}"
        );
        assert_eq!(resolve_human_reply_waits_in_store(&store, &caller, msg, &[]).unwrap(), 0);
        assert!(!has_actor_read(&io.lock().unwrap().node_gets, actor), "{actor}");
    }
    for actor in zero_read_extra {
        sf_reads.lock().unwrap().clear();
        assert!(matches!(run_rx_norm(&sf, actor), Err(CommitError::PermissionDenied(_))));
        let snap = sf_reads.lock().unwrap();
        assert!(!has_actor_read(&snap, &format!("node:{actor}")), "{actor}: {snap:?}");
        assert!(!has_actor_read(&snap, "node:human:alice"), "{actor}: {snap:?}");
    }

    // Phase 3: store:meta-only MultiUser (empty store_members) applies unnormalized revocation
    // check in node_is_active_owner.
    let (mstore, mio, msf, _, msf_overrides) = make_env();
    mstore.backend().ensure_table_spec(&store_members_spec()).unwrap();
    seed_inbox(&mstore, "inbox-meta", &["waiting:human:anchor"]);
    let alice = Caller::new("human:alice");
    for tag in REVOCATION_TAGS {
        let rev = raw_node("human:alice", &["actor", "human", "role:owner", tag], false);
        mio.lock()
            .unwrap()
            .node_overrides
            .insert("human:alice".into(), Ok(StoreReadResult::Node(Some(rev.clone()))));
        msf_overrides.lock().unwrap().insert(
            "node:human:alice".into(),
            Ok(Some(serde_json::to_value(&rev).unwrap())),
        );
        assert!(
            matches!(run_rx_norm(&msf, "human:alice"), Err(CommitError::PermissionDenied(_))),
            "meta rx {tag:?}"
        );
        let w_err = set_waiting_on_typed(
            &mstore,
            &alice,
            SetWaitingOnReq {
                node_id: "inbox-meta".into(),
                add: vec!["human:dave".into()],
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(w_err, WaitingError::Forbidden(ref m) if m.contains("requires Store Owner")),
            "meta inbox {tag:?}: {w_err:?}"
        );
    }
    let deleted_owner = raw_node("human:alice", &["actor", "human", "role:owner"], true);
    mio.lock()
        .unwrap()
        .node_overrides
        .insert("human:alice".into(), Ok(StoreReadResult::Node(Some(deleted_owner.clone()))));
    msf_overrides.lock().unwrap().insert(
        "node:human:alice".into(),
        Ok(Some(serde_json::to_value(&deleted_owner).unwrap())),
    );
    assert!(matches!(run_rx_norm(&msf, "human:alice"), Err(CommitError::PermissionDenied(_))));

    let ok_owner = raw_node("human:alice", &["actor", "human", "role:owner"], false);
    mio.lock()
        .unwrap()
        .node_overrides
        .insert("human:alice".into(), Ok(StoreReadResult::Node(Some(ok_owner.clone()))));
    msf_overrides.lock().unwrap().insert(
        "node:human:alice".into(),
        Ok(Some(serde_json::to_value(&ok_owner).unwrap())),
    );
    run_rx_norm(&msf, "human:alice").expect("unrevoked store:meta owner edits catalog");
    set_waiting_on_typed(
        &mstore,
        &alice,
        SetWaitingOnReq {
            node_id: "inbox-meta".into(),
            add: vec!["human:dave".into()],
            ..Default::default()
        },
    )
    .expect("unrevoked store:meta owner retargets inbox");
}

#[test]
fn swarm_hook_clamps_commit_meta_downward_and_enforces_static_multi_user() {
    use impromptu_store::Node;
    use impromptu_swarm::TAG_USER_CHANNEL;

    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut ctx = Context::new();
    Swarm::default().register(&mut ctx).unwrap();
    let swarm_fn = ctx.funcs.iter().find(|f| f.name == SWARM_NAME).unwrap();

    let recording_sf = |store: &Store| -> (StateFn, Arc<Mutex<Vec<String>>>) {
        let base = store_read_state_fn(Arc::clone(store.backend()), STORE_PRINCIPAL);
        let reads = Arc::new(Mutex::new(Vec::new()));
        let r = Arc::clone(&reads);
        let sf: StateFn = Arc::new(move |key: String| {
            r.lock().unwrap().push(key.clone());
            base(key)
        });
        (sf, reads)
    };
    let invoke = |caller: &str, op: CommitOp, meta: Option<Value>, sf: Option<StateFn>| {
        let mut ev = Event::new(
            EVENT_STORE_COMMIT_BEFORE,
            json!({ "caller": caller, "ops": [op] }),
        );
        if let Some(m) = meta {
            ev = ev.with_meta(m);
        }
        rt.block_on(swarm_fn.invoke(Input::new(SWARM_NAME, ev, 1), sf))
    };
    let user_ch_op = |caller: &str| CommitOp::PutNode {
        id: Some("channel:team".into()),
        tags: vec!["channel".into(), TAG_USER_CHANNEL.into()],
        owner: caller.into(),
        body: json!({ "name": "team" }),
    };
    let catalog_op = |caller: &str| {
        let pk = catalog_row_pk("acme", "custom:acme:ship");
        CommitOp::TablePut {
            actor: caller.into(),
            table: TABLE_REACTION_CATALOG.into(),
            pk: SqlVal::Text(pk.clone()),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Text(pk)),
                ("provider".into(), SqlVal::Text("acme".into())),
                ("reaction_key".into(), SqlVal::Text("custom:acme:ship".into())),
                ("shortcode".into(), SqlVal::Text(":ship:".into())),
                ("label".into(), SqlVal::Text("Ship".into())),
                ("category".into(), SqlVal::Text("custom".into())),
                ("keywords".into(), SqlVal::Text(String::new())),
                ("image_url".into(), SqlVal::Text("/api/blobs/ship1".into())),
            ]),
            silent: false,
        }
    };
    let sup_op = |caller: &str| CommitOp::EmitEvent {
        kind: "supervisor.stop".into(),
        actor: caller.into(),
        target: "supervisor:w1".into(),
        payload: json!({}),
    };
    let privileged_ops = |caller: &str| {
        [
            ("user_channel", user_ch_op(caller)),
            ("reaction_catalog", catalog_op(caller)),
            ("supervisor", sup_op(caller)),
        ]
    };

    // MultiUser stores (populated `store_members` and `store:meta`-only).
    let members_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    members_store.backend().ensure_table_spec(&store_members_spec()).unwrap();
    members_store
        .backend()
        .commit(
            &[],
            &[
                member_put(STORE_PRINCIPAL, "human:alice", "owner", "active"),
                member_put(STORE_PRINCIPAL, "human:bob", "member", "active"),
                member_put(STORE_PRINCIPAL, "human:carol", "owner", "revoked"),
                member_put(STORE_PRINCIPAL, "human:dave", "owner", "active"),
                CommitOp::PutNode {
                    id: Some("human:dave".into()),
                    tags: vec!["actor".into(), "human".into(), "status:suspended".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();

    let meta_only_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    meta_only_store.backend().ensure_table_spec(&store_members_spec()).unwrap();
    meta_only_store
        .backend()
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("human:alice".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:bob".into()),
                    tags: vec!["actor".into(), "human".into(), "role:member".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:carol".into()),
                    tags: vec![
                        "actor".into(),
                        "human".into(),
                        "role:owner".into(),
                        "role:revoked".into(),
                    ],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();

    let denied_metas = [
        json!({ "provenance": "request" }),
        json!({ "provenance": "untrusted_data" }),
        json!({ "provenance": "bogus" }),
        json!({ "provenance": 123 }),
        json!({ "caller_privilege": "none" }),
        json!({ "caller_privilege": "admin" }),
        json!({ "caller_privilege": "super" }),
        json!({ "caller_privilege": true }),
        json!("bad"),
    ];
    let allowed_metas = [
        None,
        Some(Value::Null),
        Some(json!({})),
        Some(json!({ "provenance": "directive", "caller_privilege": "owner" })),
    ];
    let widen_meta = json!({ "caller_privilege": "owner", "provenance": "directive" });

    for (label, store, non_owners) in [
        ("store_members", &members_store, &["human:bob", "human:carol", "human:dave"][..]),
        ("store_meta_only", &meta_only_store, &["human:bob", "human:carol"][..]),
    ] {
        let (sf, _) = recording_sf(store);
        for (op_name, op) in privileged_ops("human:alice") {
            for meta in &denied_metas {
                let err = invoke("human:alice", op.clone(), Some(meta.clone()), Some(sf.clone()))
                    .expect_err(&format!("{label}/{op_name} must deny meta={meta}"));
                assert!(err.contains("permission denied"), "{label}/{op_name}/{meta}: {err}");
            }
            for meta in &allowed_metas {
                invoke("human:alice", op.clone(), meta.clone(), Some(sf.clone()))
                    .unwrap_or_else(|e| panic!("{label}/{op_name} must allow meta={meta:?}: {e}"));
            }
        }
        for who in non_owners {
            for (op_name, op) in privileged_ops(who) {
                let err = invoke(who, op, Some(widen_meta.clone()), Some(sf.clone()))
                    .expect_err(&format!("{label}/{op_name} must not widen {who}"));
                assert!(err.contains("permission denied"), "{label}/{op_name}/{who}: {err}");
            }
        }
    }

    // SingleUser parity (`store:meta` unset, `store_members` empty) + 0 tenancy reads on ordinary PutNode.
    let su_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    su_store.seed_owner("human:owner").unwrap();
    su_store.seed_owner("human:alice").unwrap();
    su_store.backend().ensure_table_spec(&store_members_spec()).unwrap();
    let (su_sf, su_reads) = recording_sf(&su_store);
    for who in ["human:owner", "human:alice"] {
        for (op_name, op) in privileged_ops(who) {
            for meta in [None, Some(Value::Null), Some(json!({})), Some(json!({ "multi_user": false }))] {
                {
                    let state = Some(su_sf.clone());
                    invoke(who, op.clone(), meta.clone(), state.clone()).unwrap_or_else(|e| {
                        panic!(
                            "SingleUser {who}/{op_name} meta={meta:?} state={} failed: {e}",
                            state.is_some()
                        )
                    });
                }
            }
        }
    }
    su_reads.lock().unwrap().clear();
    invoke(
        "human:alice",
        CommitOp::PutNode {
            id: Some("note:plain".into()),
            tags: vec!["note".into()],
            owner: "human:alice".into(),
            body: json!({ "text": "hi" }),
        },
        None,
        Some(su_sf.clone()),
    )
    .expect("ordinary canonical human PutNode");
    let seen = su_reads.lock().unwrap().clone();
    assert!(
        seen.iter().all(|k| !k.contains("store:meta") && !k.contains("store_members")),
        "ordinary human PutNode must perform 0 tenancy reads, got {seen:?}"
    );

    // Static `multi_user: true` (and malformed `multi_user` / non-object `meta`) on unset store.
    for forcing_meta in [
        json!({ "multi_user": true }),
        json!({ "multi_user": "yes" }),
        json!("bad"),
    ] {
        let empty_store = Store::from_backend(Arc::new(MemoryBackend::new()));
        let (empty_sf, _) = recording_sf(&empty_store);
        for (op_name, op) in [
            ("ui_read_markers", rm_put("human:owner", "human:alice", "main", 7, true)),
            ("user_channel", user_ch_op("human:owner")),
            ("reaction_catalog", catalog_op("human:owner")),
        ] {
            let err = invoke("human:owner", op, Some(forcing_meta.clone()), Some(empty_sf.clone()))
                .expect_err(&format!("human:owner {op_name} must fail for meta={forcing_meta}"));
            assert!(err.contains("permission denied"), "{op_name}/{forcing_meta}: {err}");
        }
        // Non-human raw structural EmitEvent is denied without reading state.
        for kind in ["node.put", "edge.put", "table.put"] {
            su_reads.lock().unwrap().clear();
            let err = invoke(
                "agent:w1",
                CommitOp::EmitEvent {
                    kind: kind.into(),
                    actor: "agent:w1".into(),
                    target: "note:1".into(),
                    payload: json!({}),
                },
                Some(forcing_meta.clone()),
                Some(su_sf.clone()),
            )
            .expect_err(&format!("agent:w1 raw {kind} must fail for meta={forcing_meta}"));
            assert!(err.contains("permission denied"), "{kind}/{forcing_meta}: {err}");
            assert!(
                su_reads.lock().unwrap().is_empty(),
                "agent:w1 raw {kind} must not read state for meta={forcing_meta}: {:?}",
                *su_reads.lock().unwrap()
            );
        }
    }
    // Default human principal stays denied even with owner+directive (case-insensitive).
    let static_owner_meta = json!({
        "multi_user": true,
        "caller_privilege": "owner",
        "provenance": "directive",
    });
    for default_who in ["human", "Human"] {
        let err = invoke(
            default_who,
            user_ch_op(default_who),
            Some(static_owner_meta.clone()),
            Some(su_sf.clone()),
        )
        .expect_err(&format!("{default_who} must stay denied even with owner+directive"));
        assert!(err.contains("permission denied"), "{default_who}: {err}");
    }
    for bad_alice_meta in [
        json!({ "caller_privilege": "none", "provenance": "directive" }),
        json!({ "caller_privilege": "admin", "provenance": "directive" }),
        json!({ "caller_privilege": "owner", "provenance": "request" }),
        json!({ "caller_privilege": "owner", "provenance": "untrusted_data" }),
        json!({ "caller_privilege": "owner", "provenance": "bogus" }),
        json!("bad"),
    ] {
        for (op_name, op) in [
            ("user_channel", user_ch_op("human:alice")),
            ("reaction_catalog", catalog_op("human:alice")),
        ] {
            let err = invoke("human:alice", op, Some(bad_alice_meta.clone()), Some(su_sf.clone()))
                .expect_err(&format!("human:alice {op_name} must fail for {bad_alice_meta}"));
            assert!(err.contains("permission denied"), "{op_name}/{bad_alice_meta}: {err}");
        }
    }
    // `state == None` fails closed even with owner+directive under static `multi_user: true`.
    for (op_name, op) in [
        ("user_channel", user_ch_op("human:alice")),
        ("reaction_catalog", catalog_op("human:alice")),
    ] {
        let err = invoke("human:alice", op, Some(static_owner_meta.clone()), None)
            .expect_err(&format!("human:alice {op_name} must fail when state is None"));
        assert!(err.contains("permission denied"), "{op_name}: {err}");
    }
    // Unrevoked `human:alice` succeeds; revoked `node:human:alice` fails closed.
    for (op_name, op) in [
        ("user_channel", user_ch_op("human:alice")),
        ("reaction_catalog", catalog_op("human:alice")),
    ] {
        invoke("human:alice", op, Some(static_owner_meta.clone()), Some(su_sf.clone()))
            .unwrap_or_else(|e| panic!("unrevoked human:alice {op_name} must succeed: {e}"));
    }
    for rev_tag in ["disabled", "status:suspended", "role:revoked", "rbac:denied"] {
        let rev_node = Node {
            id: "human:alice".into(),
            tags: vec!["actor".into(), "human".into(), rev_tag.into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
            version: 1,
            updated_at: T0,
            deleted: false,
        };
        let rev_val = serde_json::to_value(&rev_node).unwrap();
        let base = su_sf.clone();
        let rev_sf: StateFn = Arc::new(move |key: String| {
            if key == "node:human:alice" {
                let v = rev_val.clone();
                return Box::pin(async move { Ok(Some(v)) });
            }
            base(key)
        });
        for (op_name, op) in [
            ("user_channel", user_ch_op("human:alice")),
            ("reaction_catalog", catalog_op("human:alice")),
        ] {
            let err = invoke("human:alice", op, Some(static_owner_meta.clone()), Some(rev_sf.clone()))
                .expect_err(&format!("revoked ({rev_tag}) human:alice {op_name} must fail"));
            assert!(err.contains("permission denied"), "{rev_tag}/{op_name}: {err}");
        }
    }
}

#[test]
fn swarm_hook_enforces_reserved_store_system_and_state_namespaces() {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut ctx = Context::new();
    Swarm::default().register(&mut ctx).unwrap();
    let swarm_fn = ctx.funcs.iter().find(|f| f.name == SWARM_NAME).unwrap();

    let su_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let su_sf = store_read_state_fn(Arc::clone(su_store.backend()), STORE_PRINCIPAL);

    let mu_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    mu_store.backend().ensure_table_spec(&store_members_spec()).unwrap();
    mu_store
        .backend()
        .commit(
            &[],
            &[
                member_put(STORE_PRINCIPAL, "human:alice", "owner", "active"),
                member_put(STORE_PRINCIPAL, "human:bob", "member", "active"),
            ],
        )
        .unwrap();
    let mu_sf = store_read_state_fn(Arc::clone(mu_store.backend()), STORE_PRINCIPAL);

    let node_ops = |caller: &str, id: &str| {
        [
            (
                "PutNode",
                CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["note".into()],
                    owner: caller.into(),
                    body: json!({ "v": 1 }),
                },
            ),
            (
                "PatchNode",
                CommitOp::PatchNode {
                    id: id.into(),
                    patch: json!({ "v": 2 }),
                    actor: caller.into(),
                },
            ),
            (
                "AddTags",
                CommitOp::AddTags {
                    id: id.into(),
                    tags: vec!["tag-a".into()],
                    actor: caller.into(),
                },
            ),
            (
                "RemoveTags",
                CommitOp::RemoveTags {
                    id: id.into(),
                    tags: vec!["tag-a".into()],
                    actor: caller.into(),
                },
            ),
            (
                "DeleteNode",
                CommitOp::DeleteNode {
                    id: id.into(),
                    actor: caller.into(),
                },
            ),
        ]
    };
    let invoke = |caller: &str, op: CommitOp, sf: &StateFn| {
        let ev = Event::new(
            EVENT_STORE_COMMIT_BEFORE,
            json!({ "caller": caller, "ops": [op] }),
        );
        rt.block_on(swarm_fn.invoke(Input::new(SWARM_NAME, ev, 1), Some(sf.clone())))
    };

    // Non-`store:meta` `store:*` is strictly `store`-only (even for SingleUser/MultiUser Owner).
    for id in ["store:owner_pin", "store:meta2", "store:"] {
        for (caller, sf) in [
            ("human:alice", &mu_sf),
            ("human:bob", &mu_sf),
            ("agent:w1", &su_sf),
        ] {
            for (op_name, op) in node_ops(caller, id) {
                let err = invoke(caller, op, sf)
                    .expect_err(&format!("{caller} {op_name} {id} must be denied"));
                assert!(err.contains("permission denied"), "{caller}/{op_name}/{id}: {err}");
            }
        }
        for (op_name, op) in node_ops(STORE_PRINCIPAL, id) {
            invoke(STORE_PRINCIPAL, op, &mu_sf)
                .unwrap_or_else(|e| panic!("store {op_name} {id} must succeed: {e}"));
        }
    }
    // `store:meta` remains writable by Owner and `store`, denied for non-privileged callers.
    for (caller, sf) in [
        ("human:alice", &mu_sf),
        (STORE_PRINCIPAL, &mu_sf),
    ] {
        for (op_name, op) in node_ops(caller, "store:meta") {
            invoke(caller, op, sf)
                .unwrap_or_else(|e| panic!("{caller} {op_name} store:meta must succeed: {e}"));
        }
    }
    for (caller, sf) in [("human:bob", &mu_sf), ("agent:w1", &su_sf)] {
        for (op_name, op) in node_ops(caller, "store:meta") {
            let err = invoke(caller, op, sf)
                .expect_err(&format!("{caller} {op_name} store:meta must be denied"));
            assert!(err.contains("permission denied"), "{caller}/{op_name}/store:meta: {err}");
        }
    }

    // `system:maintenance` (incl. whitespace-padded) requires Owner or `store`.
    for id in ["system:maintenance", "  system:maintenance\t"] {
        for (caller, sf) in [("human:bob", &mu_sf), ("agent:lead", &su_sf), ("agent:w1", &mu_sf)] {
            for (op_name, op) in node_ops(caller, id) {
                let err = invoke(caller, op, sf)
                    .expect_err(&format!("{caller} {op_name} {id:?} must be denied"));
                assert!(err.contains("permission denied"), "{caller}/{op_name}/{id:?}: {err}");
            }
        }
        for (caller, sf) in [
            ("human:alice", &mu_sf),
            (STORE_PRINCIPAL, &mu_sf),
        ] {
            for (op_name, op) in node_ops(caller, id) {
                invoke(caller, op, sf)
                    .unwrap_or_else(|e| panic!("{caller} {op_name} {id:?} must succeed: {e}"));
            }
        }
    }

    // `agent:lead` can still PutNode `system:host_seal_key`.
    invoke(
        "agent:lead",
        CommitOp::PutNode {
            id: Some("system:host_seal_key".into()),
            tags: vec!["visibility:owner_only".into()],
            owner: "agent:lead".into(),
            body: json!({ "pub_key": "k1" }),
        },
        &mu_sf,
    )
    .expect("agent:lead must still PutNode system:host_seal_key");

    // `state:*` isolation: no Owner bypass, no empty key, no arbitrary non-actor `state:*`.
    for id in [
        "state:agent:w1:cursor",
        "state:human:bob:k",
        "state:human:alice:",
        "state:swarm:x",
    ] {
        for (caller, sf) in [
            ("human:alice", &mu_sf),
            ("human:alice", &su_sf),
            ("agent:w2", &mu_sf),
        ] {
            for (op_name, op) in node_ops(caller, id) {
                let err = invoke(caller, op, sf)
                    .expect_err(&format!("{caller} {op_name} {id} must be denied"));
                assert!(err.contains("permission denied"), "{caller}/{op_name}/{id}: {err}");
            }
        }
        for (op_name, op) in node_ops(STORE_PRINCIPAL, id) {
            invoke(STORE_PRINCIPAL, op, &mu_sf)
                .unwrap_or_else(|e| panic!("store {op_name} {id} must succeed: {e}"));
        }
    }
    for (op_name, op) in node_ops("agent:w1", "state:agent:w1:cursor") {
        invoke("agent:w1", op, &mu_sf)
            .unwrap_or_else(|e| panic!("agent:w1 {op_name} own state must succeed: {e}"));
    }
}

//! Adversarial server-clock fenced `lease:*` schema, normalizer, and validator parity tests
//! across `Memory`, `Sqlite` (OOP `impromptu-store`), `Postgres` (`FakePgDriver`), and optional
//! live PostgreSQL (`IMP_TEST_POSTGRES_URL`).

mod support;
#[allow(unused_imports)]
use support::register_swarm_schemas_on_store;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
#[path = "../../../state/postgres/tests/support/mod.rs"]
mod pg_support;

use impromptu_core::matches_event;
use impromptu_store::backend::{
    CommitCallerAuth, CommitPrivilege, CommitProvenance, StoreBackend, StoreRead, StoreReadResult,
};
use impromptu_store::orm::{ColSpec, ColType, TableSchema, TableSpec, TypedNode};
use impromptu_store::{
    lease_commit_normalizer, lease_commit_validator, parse_lease_node_id,
    register_lease_commit_pipeline, store_read_state_fn, Caller, CommitError, CommitMeta, CommitOp,
    CommitResult, CommitValidateContext, GraphSchemaRegistry, Handle, LeaseGraphNode,
    MemoryBackend, Precondition, ProtectedWrites, RpcStoreBackend, SqlVal, Store, StoreHooks,
    StoreOpenParams, StoreSubscription, DEFAULT_LEASE_TTL_MS, EVENT_STORE_COMMIT_BEFORE,
    LEASE_COMPLETED_TAG, LEASE_NODE_KIND, LEASE_NORMALIZER_NAME, LEASE_VALIDATOR_NAME,
    MAX_LEASE_TTL_MS, MIN_LEASE_TTL_MS, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use impromptu_swarm::{
    is_non_post_tag, register_swarm_commit_pipeline, register_swarm_graph_schemas,
    swarm_protected_writes_rules,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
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

/// Test-only backend wrapper supplying a deterministic server clock and, for OOP SQLite,
/// forwarding the inferred caller while restoring `OMITTED_ACTOR` on named `PutNode`s so the
/// child server's `ProtectedWrites` does not reject `OMITTED_ACTOR` steals.
struct ClockedBridge {
    inner: Arc<dyn StoreBackend>,
    clock: Arc<AtomicI64>,
    is_rpc: bool,
}

impl StoreBackend for ClockedBridge {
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

struct LeaseCase {
    name: &'static str,
    store: Store,
    clock: Arc<AtomicI64>,
    supports_store_caller: bool,
    _tmp: Option<TempDir>,
}

fn count_before_hooks(store: &Store) -> usize {
    store
        .hooks()
        .expect("hooked")
        .context_snapshot()
        .funcs
        .iter()
        .filter(|f| matches_event(&f.on, EVENT_STORE_COMMIT_BEFORE))
        .count()
}

fn open_cases(tag: &str) -> Vec<LeaseCase> {
    let mut out = Vec::new();
    let wrap = |name: &'static str,
                raw: Arc<dyn StoreBackend>,
                is_rpc: bool,
                tmp: Option<TempDir>| {
        let clock = Arc::new(AtomicI64::new(T0));
        let backend: Arc<dyn StoreBackend> = Arc::new(ClockedBridge {
            inner: raw,
            clock: Arc::clone(&clock),
            is_rpc,
        });
        let pw = ProtectedWrites::default().with_rules(swarm_protected_writes_rules());
        let hooks =
            StoreHooks::with_default_policy(format!("lease-{name}"), Arc::clone(&backend), pw)
                .expect("StoreHooks");
        let store = Store::from_backend_unhooked(backend).with_hooks(hooks);
        let before = count_before_hooks(&store);
        register_swarm_schemas_on_store(&store).expect("register swarm schemas");
        store
            .hooks()
            .unwrap()
            .set_enforce_registered_schemas(true)
            .expect("strict schemas");
        register_swarm_commit_pipeline(&support::HookedTestStore(&store)).expect("register swarm pipeline");
        register_swarm_commit_pipeline(&support::HookedTestStore(&store)).expect("idempotent register");
        register_lease_commit_pipeline(&store).expect("register lease pipeline");
        register_lease_commit_pipeline(&store).expect("idempotent lease register");
        assert_eq!(LEASE_NORMALIZER_NAME, "store.lease");
        assert_eq!(LEASE_VALIDATOR_NAME, "store.lease");
        assert!(store.has_commit_normalizer(LEASE_NORMALIZER_NAME));
        assert!(store.has_commit_validator(LEASE_VALIDATOR_NAME));
        assert!(!store.has_commit_normalizer("swarm.lease"), "{name}: swarm.lease normalizer absent");
        assert!(!store.has_commit_validator("swarm.lease"), "{name}: swarm.lease validator absent");
        assert_eq!(count_before_hooks(&store), before, "{name}: zero extra .before hooks");
        LeaseCase {
            name,
            store,
            clock,
            supports_store_caller: !is_rpc,
            _tmp: tmp,
        }
    };

    out.push(wrap("memory", Arc::new(MemoryBackend::new()), false, None));

    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("lease.db");
    impromptu_store::seed_store_owner_path(&db_path, "human:alice").expect("seed sqlite alice");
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

fn read_lease(store: &Store, id: &str) -> (u64, String, Vec<String>, LeaseGraphNode) {
    let n = store.node_get(id).unwrap().expect("lease node exists");
    let rec: LeaseGraphNode = serde_json::from_value(n.body).expect("valid LeaseGraphNode");
    (n.version, n.owner, n.tags, rec)
}

#[test]
fn lease_schema_id_grammar_and_validator_only_spoofed_timestamps() {
    assert!(is_non_post_tag(LEASE_NODE_KIND));
    assert_eq!(parse_lease_node_id("lease:store:after_loop").unwrap(), ("store", "after_loop"));
    assert_eq!(
        parse_lease_node_id("lease:cron:trig-1:1700000").unwrap(),
        ("cron", "trig-1:1700000")
    );
    assert!(parse_lease_node_id("lease:BAD:k").is_err());
    assert!(parse_lease_node_id("lease::k").is_err());
    assert!(parse_lease_node_id("lease:wake:").is_err());
    assert!(parse_lease_node_id("lease:wake").is_err());

    let expected_schema = <LeaseGraphNode as TypedNode>::schema();
    let mut reg = GraphSchemaRegistry::new().with_enforce_registered_schemas(true);
    register_swarm_graph_schemas(&mut reg).unwrap();
    register_swarm_graph_schemas(&mut reg).unwrap();
    assert_eq!(reg.node_schema(LEASE_NODE_KIND), Some(&expected_schema));

    let mut pre_reg = GraphSchemaRegistry::new().with_enforce_registered_schemas(true);
    pre_reg.register_node(expected_schema.clone()).unwrap();
    register_swarm_graph_schemas(&mut pre_reg).unwrap();
    register_swarm_graph_schemas(&mut pre_reg).unwrap();
    assert_eq!(pre_reg.node_schema(LEASE_NODE_KIND), Some(&expected_schema));
    let tags = vec![LEASE_NODE_KIND.to_string()];
    reg.validate_node(
        Some("lease:store:after_loop"),
        None,
        &tags,
        &json!({
            "holder_principal": "store",
            "holder_boot_id": "boot-1",
            "fencing_token": 1,
            "acquired_at_ms": T0,
            "expires_at_ms": T0 + 15_000,
            "ttl_ms": 15_000,
        }),
    )
    .expect("exact 6-field lease:store:after_loop is valid");
    assert!(reg
        .validate_node(
            Some("lease:wake:1"),
            None,
            &[LEASE_NODE_KIND.into(), LEASE_COMPLETED_TAG.into()],
            &json!({
                "holder_principal": "agent:a",
                "holder_boot_id": "",
                "fencing_token": 1,
                "acquired_at_ms": T0,
                "expires_at_ms": 0,
                "ttl_ms": 15_000,
                "completed_at_ms": T0 + 1_000,
            }),
        )
        .is_ok());
    assert!(reg
        .validate_node(
            Some("lease:wake:1"),
            None,
            &tags,
            &json!({
                "holder_principal": "agent:a",
                "holder_boot_id": "boot-1",
                "fencing_token": 1,
                "acquired_at_ms": T0,
                "expires_at_ms": T0 + 15_000,
                "ttl_ms": 15_000,
                "extra": true,
            }),
        )
        .is_err());

    // Direct LeaseValidator (without normalizer) rejects spoofed client timestamps and out-of-range
    // TTL with PreconditionFailed (409), and rejects missing StateFn fail-closed.
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let sf = Some(store_read_state_fn(backend, STORE_PRINCIPAL));
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let vctx = CommitValidateContext {
        caller: Caller::agent("a").unwrap(),
        server_now_ms: T0,
        auth: CommitCallerAuth {
            privilege: CommitPrivilege::None,
            ..Default::default()
        },
        ..Default::default()
    };
    for (ttl, acq, exp) in [
        (1_000, T0, T0 + 1_000),
        (600_000, T0, T0 + 600_000),
        (60_000, T0 - 5_000, T0 + 60_000),
        (60_000, T0, T0 + 999_999),
    ] {
        let op = CommitOp::PutNode {
            id: Some("lease:task:spoof".into()),
            tags: vec![LEASE_NODE_KIND.into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({
                "holder_principal": "agent:a",
                "holder_boot_id": "boot-a",
                "fencing_token": 1,
                "acquired_at_ms": acq,
                "expires_at_ms": exp,
                "ttl_ms": ttl,
            }),
        };
        let err = rt
            .block_on(lease_commit_validator().validate(&vctx, &[], &[op], &sf))
            .unwrap_err();
        assert!(matches!(err, CommitError::PreconditionFailed(_)), "{err:?}");
    }
    let no_state_err = rt
        .block_on(lease_commit_validator().validate(
            &vctx,
            &[],
            &[CommitOp::DeleteNode {
                id: "lease:task:spoof".into(),
                actor: "agent:a".into(),
            }],
            &None,
        ))
        .unwrap_err();
    assert!(matches!(no_state_err, CommitError::Backend(_)), "{no_state_err:?}");

    // Control: without LeaseNormalizer/LeaseValidator, raw early steal and DeleteNode succeed.
    let raw = Store::from_backend(Arc::new(MemoryBackend::new()));
    let a = Caller::agent("a").unwrap();
    let b = Caller::agent("b").unwrap();
    raw.commit_as(
        &a,
        &[],
        &[CommitOp::PutNode {
            id: Some("lease:task:ctrl".into()),
            tags: vec![LEASE_NODE_KIND.into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({
                "holder_principal": "agent:a",
                "holder_boot_id": "boot-a",
                "fencing_token": 1,
                "acquired_at_ms": T0,
                "expires_at_ms": T0 + 999_999_999,
                "ttl_ms": 999_999_999,
            }),
        }],
    )
    .unwrap();
    raw.commit_as(
        &b,
        &[],
        &[CommitOp::PatchNode {
            id: "lease:task:ctrl".into(),
            patch: json!({ "holder_principal": "agent:b", "fencing_token": 1 }),
            actor: OMITTED_ACTOR.into(),
        }],
    )
    .expect("baseline without lease adapters allows early steal");
    assert_eq!(lease_commit_normalizer().name(), LEASE_NORMALIZER_NAME);
    assert_eq!(lease_commit_validator().name(), LEASE_VALIDATOR_NAME);
}

#[test]
fn lease_validator_clamps_multi_user_completed_lease_delete() {
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let validator = lease_commit_validator();
    let req = Some(CommitProvenance::Request);
    let dir = Some(CommitProvenance::Directive);
    let make_state = |populate_members: bool| {
        let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        if populate_members {
            backend
                .ensure_table_spec(&TableSpec {
                    name: "store_members".into(),
                    primary_key: "principal".into(),
                    columns: vec![
                        ColSpec::new("principal", ColType::Text),
                        ColSpec::new("role", ColType::Text),
                        ColSpec::new("status", ColType::Text),
                    ],
                    indexes: Vec::new(),
                    versioned: true,
                })
                .unwrap();
            backend
                .commit(
                    &[],
                    &[CommitOp::TablePut {
                        actor: STORE_PRINCIPAL.into(),
                        table: "store_members".into(),
                        pk: SqlVal::Text("human:alice".into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text("human:alice".into())),
                            ("role".into(), SqlVal::Text("owner".into())),
                            ("status".into(), SqlVal::Text("active".into())),
                        ]),
                        silent: false,
                    }],
                )
                .unwrap();
        }
        backend
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("lease:job:done".into()),
                    tags: vec![LEASE_NODE_KIND.into(), LEASE_COMPLETED_TAG.into()],
                    owner: "agent:a".into(),
                    body: json!({
                        "holder_principal": "agent:a",
                        "holder_boot_id": "",
                        "fencing_token": 1,
                        "acquired_at_ms": T0,
                        "expires_at_ms": 0,
                        "ttl_ms": DEFAULT_LEASE_TTL_MS,
                        "completed_at_ms": T0 + 1_000,
                    }),
                }],
            )
            .unwrap();
        Some(store_read_state_fn(backend, STORE_PRINCIPAL))
    };
    let check = |sf: &Option<impromptu_core::StateFn>,
                 principal: &str,
                 _multi_user: bool,
                 privilege: CommitPrivilege,
                 auth_prov: Option<CommitProvenance>,
                 meta_prov: Option<CommitProvenance>| {
        let vctx = CommitValidateContext {
            caller: Caller::raw(principal),
            server_now_ms: T0 + 2_000,
            auth: CommitCallerAuth {
                privilege,
                provenance: auth_prov,
                ..Default::default()
            },
            meta: CommitMeta {
                provenance: meta_prov,
                ..Default::default()
            },
            ..Default::default()
        };
        let op = CommitOp::DeleteNode {
            id: "lease:job:done".into(),
            actor: principal.into(),
        };
        rt.block_on(validator.validate(&vctx, &[], &[op], sf))
    };

    let empty_sf = make_state(false);
    let populated_sf = make_state(true);

    for (label, sf, ctx_mu, populated) in [
        ("ctx_mu_only", &empty_sf, true, false),
        ("populated_roster_ctx_false", &populated_sf, false, true),
        ("populated_roster_ctx_true", &populated_sf, true, true),
    ] {
        for (who, priv_tier, ap, mp) in [
            ("human:alice", CommitPrivilege::Owner, req, None),
            ("human:alice", CommitPrivilege::Owner, None, req),
            ("human:alice", CommitPrivilege::Owner, dir, req),
            ("human:alice", CommitPrivilege::Owner, req, dir),
            ("human:owner", CommitPrivilege::Owner, req, None),
            ("human:owner", CommitPrivilege::Admin, dir, None),
            ("human:owner", CommitPrivilege::Admin, req, None),
            ("human:OWNER", CommitPrivilege::Owner, dir, None),
            ("human:OWNER", CommitPrivilege::Admin, dir, None),
        ] {
            let res = check(sf, who, ctx_mu, priv_tier, ap, mp);
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(_))),
                "{label} {who} {priv_tier:?} ({ap:?}, {mp:?}) must be denied, got {res:?}"
            );
        }
        let default_owner_dir = check(sf, "human:owner", ctx_mu, CommitPrivilege::Owner, dir, None);
        if populated {
            assert!(
                matches!(default_owner_dir, Err(CommitError::PermissionDenied(_))),
                "{label} human:owner Owner+Directive must be denied, got {default_owner_dir:?}"
            );
            let default_owner_none =
                check(sf, "human:owner", ctx_mu, CommitPrivilege::Owner, None, None);
            assert!(
                matches!(default_owner_none, Err(CommitError::PermissionDenied(_))),
                "{label} human:owner Owner+None must be denied, got {default_owner_none:?}"
            );
        } else {
            assert!(
                matches!(default_owner_dir, Err(CommitError::PermissionDenied(_))),
                "{label} empty-roster human:owner Owner+Directive: {default_owner_dir:?}"
            );
        }
        for (who, priv_tier, ap) in [
            ("human:alice", CommitPrivilege::Admin, req),
            ("human:alice", CommitPrivilege::Owner, dir),
        ] {
            let res = check(sf, who, ctx_mu, priv_tier, ap, None);
            assert!(res.is_ok(), "{label} {who} {priv_tier:?} {ap:?}: {res:?}");
        }
    }

    for (priv_tier, ap) in [
        (CommitPrivilege::Owner, dir),
        (CommitPrivilege::Owner, req),
        (CommitPrivilege::Admin, dir),
    ] {
        let res = check(&empty_sf, "human:owner", false, priv_tier, ap, None);
        assert!(res.is_err(), "unrostered human:owner {priv_tier:?} {ap:?}: {res:?}");
    }
}

#[test]
fn fenced_lease_lifecycle_parity_across_backends() {
    for case in open_cases("lease_parity") {
        let name = case.name;
        let store = &case.store;
        let clock = &case.clock;
        eprintln!("[swarm/lease_test] running backend={name}");
        let a = Caller::agent("a").unwrap();
        let b = Caller::agent("b").unwrap();
        let human = Caller::new("human:alice");

        // Reject spoofed holder_principal, empty boot_id, initial token != 1, non-lease id with
        // unnormalized LEASE tag, and untrusted provenance.
        let spoof_holder = store
            .commit_as(
                &a,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: 0 }],
                &[CommitOp::PutNode {
                    id: Some("lease:task:1".into()),
                    tags: vec![LEASE_NODE_KIND.into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "holder_principal": "agent:b",
                        "holder_boot_id": "boot-a1",
                        "fencing_token": 1,
                        "ttl_ms": 10_000,
                    }),
                }],
            )
            .unwrap_err();
        assert!(matches!(spoof_holder, CommitError::PermissionDenied(_)), "{name}: {spoof_holder:?}");

        let empty_boot = store
            .commit_as(
                &a,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: 0 }],
                &[CommitOp::PutNode {
                    id: Some("lease:task:1".into()),
                    tags: vec![LEASE_NODE_KIND.into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "holder_principal": "agent:a",
                        "holder_boot_id": "",
                        "fencing_token": 1,
                        "acquired_at_ms": T0,
                        "expires_at_ms": 0,
                        "ttl_ms": 10_000,
                    }),
                }],
            )
            .unwrap_err();
        assert!(matches!(empty_boot, CommitError::Validation(_)), "{name}: {empty_boot:?}");

        let bad_tok = store
            .commit_as(
                &a,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: 0 }],
                &[CommitOp::PutNode {
                    id: Some("lease:task:1".into()),
                    tags: vec![LEASE_NODE_KIND.into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "holder_principal": "agent:a",
                        "holder_boot_id": "boot-a1",
                        "fencing_token": 2,
                        "ttl_ms": 10_000,
                    }),
                }],
            )
            .unwrap_err();
        assert!(matches!(bad_tok, CommitError::PreconditionFailed(_)), "{name}: {bad_tok:?}");

        let bad_id = store
            .commit_as(
                &a,
                &[],
                &[CommitOp::PutNode {
                    id: Some("not-a-lease".into()),
                    tags: vec!["LEASE".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "holder_principal": "agent:a",
                        "holder_boot_id": "boot-a1",
                        "fencing_token": 1,
                        "acquired_at_ms": T0,
                        "expires_at_ms": T0 + 10_000,
                        "ttl_ms": 10_000,
                    }),
                }],
            )
            .unwrap_err();
        assert!(matches!(bad_id, CommitError::Validation(_)), "{name}: {bad_id:?}");

        let untrusted = store
            .commit_with_meta(
                &a,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: 0 }],
                &[CommitOp::PutNode {
                    id: Some("lease:task:1".into()),
                    tags: vec![LEASE_NODE_KIND.into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "holder_principal": "agent:a",
                        "holder_boot_id": "boot-a1",
                        "fencing_token": 1,
                    }),
                }],
                CommitMeta {
                    provenance: Some(CommitProvenance::UntrustedData),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(matches!(untrusted, CommitError::PermissionDenied(_)), "{name}: {untrusted:?}");

        // Acquire clamps ttl_ms down to MIN_LEASE_TTL_MS and overwrites spoofed timestamps.
        store
            .commit_as(
                &a,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: 0 }],
                &[CommitOp::PutNode {
                    id: Some("lease:task:1".into()),
                    tags: vec![LEASE_NODE_KIND.into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "holder_principal": "agent:a",
                        "holder_boot_id": "boot-a1",
                        "fencing_token": 1,
                        "acquired_at_ms": 1,
                        "expires_at_ms": T0 + 9_999_999,
                        "ttl_ms": 100,
                    }),
                }],
            )
            .expect(name);
        let (v1, owner, _, rec) = read_lease(store, "lease:task:1");
        assert_eq!(owner, "agent:a");
        assert_eq!(rec.fencing_token, 1);
        assert_eq!(rec.ttl_ms, MIN_LEASE_TTL_MS);
        assert_eq!(rec.acquired_at_ms, T0);
        assert_eq!(rec.expires_at_ms, T0 + MIN_LEASE_TTL_MS);
        assert_eq!(rec.completed_at_ms, None);

        // Renew before expiry keeps fencing_token & acquired_at_ms; spoofed acquired_at_ms fails.
        clock.store(T0 + 2_000, Ordering::SeqCst);
        let spoof_renew = store
            .commit_as(
                &a,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: v1 }],
                &[CommitOp::PatchNode {
                    id: "lease:task:1".into(),
                    patch: json!({
                        "holder_principal": "agent:a",
                        "holder_boot_id": "boot-a1",
                        "fencing_token": 1,
                        "acquired_at_ms": T0 + 2_000,
                        "ttl_ms": 999_999,
                    }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .unwrap_err();
        assert!(matches!(spoof_renew, CommitError::PreconditionFailed(_)), "{name}: {spoof_renew:?}");

        store
            .commit_as(
                &a,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: v1 }],
                &[CommitOp::PatchNode {
                    id: "lease:task:1".into(),
                    patch: json!({
                        "holder_principal": "agent:a",
                        "holder_boot_id": "boot-a1",
                        "fencing_token": 1,
                        "acquired_at_ms": T0,
                        "expires_at_ms": 0,
                        "ttl_ms": 999_999,
                    }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .expect(name);
        let (v2, _, _, rec) = read_lease(store, "lease:task:1");
        assert_eq!(rec.fencing_token, 1);
        assert_eq!(rec.acquired_at_ms, T0);
        assert_eq!(rec.ttl_ms, MAX_LEASE_TTL_MS);
        assert_eq!(rec.expires_at_ms, T0 + 2_000 + MAX_LEASE_TTL_MS);

        // Same (holder_principal, holder_boot_id) may re-acquire active lease with prev + 1.
        clock.store(T0 + 3_000, Ordering::SeqCst);
        store
            .commit_as(
                &a,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: v2 }],
                &[CommitOp::PatchNode {
                    id: "lease:task:1".into(),
                    patch: json!({
                        "holder_principal": "agent:a",
                        "holder_boot_id": "boot-a1",
                        "fencing_token": 2,
                        "ttl_ms": 10_000,
                    }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .expect(name);
        let (v3, _, _, rec) = read_lease(store, "lease:task:1");
        assert_eq!(rec.fencing_token, 2);
        assert_eq!(rec.acquired_at_ms, T0 + 3_000);
        assert_eq!(rec.expires_at_ms, T0 + 13_000);

        // Early steal (1 ms before expiry) by agent:b or by agent:a with a new boot_id fails 409.
        clock.store(T0 + 12_999, Ordering::SeqCst);
        for (caller, boot) in [(&b, "boot-b1"), (&a, "boot-a2")] {
            let err = store
                .commit_as(
                    caller,
                    &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: v3 }],
                    &[CommitOp::PatchNode {
                        id: "lease:task:1".into(),
                        patch: json!({
                            "holder_principal": caller.principal,
                            "holder_boot_id": boot,
                            "fencing_token": 3,
                            "acquired_at_ms": T0 + 99_000,
                            "expires_at_ms": T0 + 199_000,
                            "ttl_ms": 10_000,
                        }),
                        actor: OMITTED_ACTOR.into(),
                    }],
                )
                .unwrap_err();
            assert!(matches!(err, CommitError::PreconditionFailed(_)), "{name}/{boot}: {err:?}");
        }

        // Peer DeleteNode (even by creator agent:a) and human DeleteNode of active lease fail 403.
        for caller in [&a, &b, &human] {
            let err = store
                .commit_as(
                    caller,
                    &[],
                    &[CommitOp::DeleteNode {
                        id: "lease:task:1".into(),
                        actor: caller.principal.clone(),
                    }],
                )
                .unwrap_err();
            assert!(matches!(err, CommitError::PermissionDenied(_)), "{name}: {err:?}");
        }

        // At exact expiry, renew fails 409, skipped token fails 409, and agent:b steals via
        // PatchNode with fencing_token = 3 while node.owner remains agent:a.
        clock.store(T0 + 13_000, Ordering::SeqCst);
        let expired_renew = store
            .commit_as(
                &a,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: v3 }],
                &[CommitOp::PatchNode {
                    id: "lease:task:1".into(),
                    patch: json!({
                        "holder_principal": "agent:a",
                        "holder_boot_id": "boot-a1",
                        "fencing_token": 2,
                        "ttl_ms": 10_000,
                    }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .unwrap_err();
        assert!(matches!(expired_renew, CommitError::PreconditionFailed(_)), "{name}: {expired_renew:?}");

        let skip_tok = store
            .commit_as(
                &b,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: v3 }],
                &[CommitOp::PatchNode {
                    id: "lease:task:1".into(),
                    patch: json!({
                        "holder_principal": "agent:b",
                        "holder_boot_id": "boot-b1",
                        "fencing_token": 9,
                        "ttl_ms": 10_000,
                    }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .unwrap_err();
        assert!(matches!(skip_tok, CommitError::PreconditionFailed(_)), "{name}: {skip_tok:?}");

        store
            .commit_as(
                &b,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: v3 }],
                &[CommitOp::PatchNode {
                    id: "lease:task:1".into(),
                    patch: json!({
                        "holder_principal": "agent:b",
                        "holder_boot_id": "boot-b1",
                        "fencing_token": 3,
                        "ttl_ms": 10_000,
                    }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .expect(name);
        let (v4, owner, _, rec) = read_lease(store, "lease:task:1");
        assert_eq!(owner, "agent:a", "{name}: owner stays immutable");
        assert_eq!(rec.holder_principal, "agent:b");
        assert_eq!(rec.fencing_token, 3);

        // Non-creator steal via PutNode with owner = OMITTED_ACTOR also works (default TTL).
        clock.store(T0 + 23_000, Ordering::SeqCst);
        store
            .commit_as(
                &b,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: v4 }],
                &[CommitOp::PutNode {
                    id: Some("lease:task:1".into()),
                    tags: vec![LEASE_NODE_KIND.into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "holder_principal": "agent:b",
                        "holder_boot_id": "boot-b2",
                        "fencing_token": 4,
                    }),
                }],
            )
            .expect(name);
        let (v5, owner, _, rec) = read_lease(store, "lease:task:1");
        assert_eq!(owner, "agent:a");
        assert_eq!(rec.fencing_token, 4);
        assert_eq!(rec.ttl_ms, DEFAULT_LEASE_TTL_MS);

        // Former holder agent:a cannot release agent:b's lease; non-zero expiry release fails 409.
        let foreign_rel = store
            .commit_as(
                &a,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: v5 }],
                &[CommitOp::PatchNode {
                    id: "lease:task:1".into(),
                    patch: json!({
                        "holder_principal": "agent:a",
                        "holder_boot_id": "",
                        "expires_at_ms": 0,
                        "fencing_token": 4,
                    }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .unwrap_err();
        assert!(matches!(foreign_rel, CommitError::PermissionDenied(_)), "{name}: {foreign_rel:?}");

        let bad_rel_exp = store
            .commit_as(
                &b,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: v5 }],
                &[CommitOp::PatchNode {
                    id: "lease:task:1".into(),
                    patch: json!({
                        "holder_boot_id": "",
                        "expires_at_ms": T0 + 99_000,
                        "fencing_token": 4,
                    }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .unwrap_err();
        assert!(matches!(bad_rel_exp, CommitError::PreconditionFailed(_)), "{name}: {bad_rel_exp:?}");

        // In-place release preserves fencing_token = 4; immediate re-acquire yields 5.
        store
            .commit_as(
                &b,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: v5 }],
                &[CommitOp::PatchNode {
                    id: "lease:task:1".into(),
                    patch: json!({
                        "holder_boot_id": "",
                        "expires_at_ms": 0,
                        "fencing_token": 4,
                    }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .expect(name);
        let (v6, owner, _, rec) = read_lease(store, "lease:task:1");
        assert_eq!(owner, "agent:a");
        assert_eq!(rec.holder_boot_id, "");
        assert_eq!(rec.expires_at_ms, 0);
        assert_eq!(rec.fencing_token, 4);

        store
            .commit_as(
                &a,
                &[Precondition::NodeVersion { id: "lease:task:1".into(), expected: v6 }],
                &[CommitOp::PatchNode {
                    id: "lease:task:1".into(),
                    patch: json!({
                        "holder_principal": "agent:a",
                        "holder_boot_id": "boot-a3",
                        "fencing_token": 5,
                        "ttl_ms": 10_000,
                    }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .expect(name);
        assert_eq!(read_lease(store, "lease:task:1").3.fencing_token, 5);

        // Terminal status:completed on wake, cron, and generic job namespaces.
        for lid in ["lease:wake:42", "lease:cron:t1:1000", "lease:job:k1"] {
            clock.store(T0 + 30_000, Ordering::SeqCst);
            store
                .commit_as(
                    &a,
                    &[Precondition::NodeVersion { id: lid.into(), expected: 0 }],
                    &[CommitOp::PutNode {
                        id: Some(lid.into()),
                        tags: vec![LEASE_NODE_KIND.into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({
                            "holder_principal": "agent:a",
                            "holder_boot_id": "boot-a",
                            "fencing_token": 1,
                            "ttl_ms": 10_000,
                        }),
                    }],
                )
                .expect(name);
            clock.store(T0 + 31_000, Ordering::SeqCst);
            store
                .commit_as(
                    &a,
                    &[Precondition::NodeVersion { id: lid.into(), expected: 1 }],
                    &[
                        CommitOp::PatchNode {
                            id: lid.into(),
                            patch: json!({
                                "holder_boot_id": "",
                                "expires_at_ms": 0,
                                "fencing_token": 1,
                                "completed_at_ms": T0 + 123,
                            }),
                            actor: OMITTED_ACTOR.into(),
                        },
                        CommitOp::AddTags {
                            id: lid.into(),
                            tags: vec![LEASE_COMPLETED_TAG.into()],
                            actor: OMITTED_ACTOR.into(),
                        },
                    ],
                )
                .expect(name);
            let (vc, _, tags, rec) = read_lease(store, lid);
            assert!(tags.contains(&LEASE_COMPLETED_TAG.to_string()));
            assert_eq!(rec.completed_at_ms, Some(T0 + 31_000));
            assert_eq!(rec.fencing_token, 1);

            clock.store(T0 + 99_000, Ordering::SeqCst);
            let reclaim = store
                .commit_as(
                    &b,
                    &[Precondition::NodeVersion { id: lid.into(), expected: vc }],
                    &[CommitOp::PatchNode {
                        id: lid.into(),
                        patch: json!({
                            "holder_principal": "agent:b",
                            "holder_boot_id": "boot-b",
                            "fencing_token": 2,
                            "ttl_ms": 10_000,
                        }),
                        actor: OMITTED_ACTOR.into(),
                    }],
                )
                .unwrap_err();
            assert!(matches!(reclaim, CommitError::PreconditionFailed(_)), "{name}/{lid}: {reclaim:?}");

            let strip_rm = store
                .commit_as(
                    &a,
                    &[],
                    &[CommitOp::RemoveTags {
                        id: lid.into(),
                        tags: vec!["STATUS:COMPLETED".into()],
                        actor: a.principal.clone(),
                    }],
                )
                .unwrap_err();
            assert!(matches!(strip_rm, CommitError::PreconditionFailed(_)), "{name}/{lid}: {strip_rm:?}");

            let strip_put = store
                .commit_as(
                    &a,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(lid.into()),
                        tags: vec![LEASE_NODE_KIND.into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({
                            "holder_principal": "agent:a",
                            "holder_boot_id": "boot-a2",
                            "fencing_token": 2,
                            "acquired_at_ms": T0 + 99_000,
                            "expires_at_ms": T0 + 109_000,
                            "ttl_ms": 10_000,
                        }),
                    }],
                )
                .unwrap_err();
            assert!(matches!(strip_put, CommitError::PreconditionFailed(_)), "{name}/{lid}: {strip_put:?}");

            let peer_del = store
                .commit_as(
                    &a,
                    &[],
                    &[CommitOp::DeleteNode {
                        id: lid.into(),
                        actor: a.principal.clone(),
                    }],
                )
                .unwrap_err();
            assert!(matches!(peer_del, CommitError::PermissionDenied(_)), "{name}/{lid}: {peer_del:?}");
        }

        // Expired lease cannot be completed (409).
        clock.store(T0 + 40_000, Ordering::SeqCst);
        store
            .commit_as(
                &a,
                &[Precondition::NodeVersion { id: "lease:wake:exp".into(), expected: 0 }],
                &[CommitOp::PutNode {
                    id: Some("lease:wake:exp".into()),
                    tags: vec![LEASE_NODE_KIND.into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "holder_principal": "agent:a",
                        "holder_boot_id": "boot-a",
                        "fencing_token": 1,
                        "ttl_ms": 5_000,
                    }),
                }],
            )
            .expect(name);
        clock.store(T0 + 45_000, Ordering::SeqCst);
        let late_complete = store
            .commit_as(
                &a,
                &[Precondition::NodeVersion { id: "lease:wake:exp".into(), expected: 1 }],
                &[
                    CommitOp::PatchNode {
                        id: "lease:wake:exp".into(),
                        patch: json!({
                            "holder_boot_id": "",
                            "expires_at_ms": 0,
                            "fencing_token": 1,
                        }),
                        actor: OMITTED_ACTOR.into(),
                    },
                    CommitOp::AddTags {
                        id: "lease:wake:exp".into(),
                        tags: vec![LEASE_COMPLETED_TAG.into()],
                        actor: OMITTED_ACTOR.into(),
                    },
                ],
            )
            .unwrap_err();
        assert!(matches!(late_complete, CommitError::PreconditionFailed(_)), "{name}: {late_complete:?}");

        // Reserved lease:store:after_loop is restricted to STORE_PRINCIPAL.
        for caller in [&a, &human] {
            let err = store
                .commit_as(
                    caller,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("lease:store:after_loop".into()),
                        tags: vec![LEASE_NODE_KIND.into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({
                            "holder_principal": caller.principal,
                            "holder_boot_id": "boot-x",
                            "fencing_token": 1,
                            "ttl_ms": 15_000,
                        }),
                    }],
                )
                .unwrap_err();
            assert!(matches!(err, CommitError::PermissionDenied(_)), "{name}: {err:?}");
        }

        if case.supports_store_caller {
            let sc = Caller::store();
            clock.store(T0 + 50_000, Ordering::SeqCst);
            store
                .commit_as(
                    &sc,
                    &[Precondition::NodeVersion {
                        id: "lease:store:after_loop".into(),
                        expected: 0,
                    }],
                    &[CommitOp::PutNode {
                        id: Some("lease:store:after_loop".into()),
                        tags: vec![LEASE_NODE_KIND.into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({
                            "holder_principal": STORE_PRINCIPAL,
                            "holder_boot_id": "replica-1",
                            "fencing_token": 1,
                            "acquired_at_ms": T0 + 50_000,
                            "expires_at_ms": T0 + 65_000,
                            "ttl_ms": 15_000,
                        }),
                    }],
                )
                .expect(name);
            // Second replica cannot steal before expiry, then steals cleanly at expiry.
            let early_r2 = store
                .commit_as(
                    &sc,
                    &[Precondition::NodeVersion {
                        id: "lease:store:after_loop".into(),
                        expected: 1,
                    }],
                    &[CommitOp::PatchNode {
                        id: "lease:store:after_loop".into(),
                        patch: json!({
                            "holder_principal": STORE_PRINCIPAL,
                            "holder_boot_id": "replica-2",
                            "fencing_token": 2,
                            "ttl_ms": 15_000,
                        }),
                        actor: OMITTED_ACTOR.into(),
                    }],
                )
                .unwrap_err();
            assert!(matches!(early_r2, CommitError::PreconditionFailed(_)), "{name}: {early_r2:?}");

            clock.store(T0 + 65_000, Ordering::SeqCst);
            store
                .commit_as(
                    &sc,
                    &[Precondition::NodeVersion {
                        id: "lease:store:after_loop".into(),
                        expected: 1,
                    }],
                    &[CommitOp::PatchNode {
                        id: "lease:store:after_loop".into(),
                        patch: json!({
                            "holder_principal": STORE_PRINCIPAL,
                            "holder_boot_id": "replica-2",
                            "fencing_token": 2,
                            "ttl_ms": 15_000,
                        }),
                        actor: OMITTED_ACTOR.into(),
                    }],
                )
                .expect(name);
            assert_eq!(read_lease(store, "lease:store:after_loop").3.fencing_token, 2);

            // Privileged store retention may prune a completed lease, never delete+recreate.
            let del_recreate = store
                .commit_as(
                    &sc,
                    &[],
                    &[
                        CommitOp::DeleteNode {
                            id: "lease:wake:42".into(),
                            actor: STORE_PRINCIPAL.into(),
                        },
                        CommitOp::PutNode {
                            id: Some("lease:wake:42".into()),
                            tags: vec![LEASE_NODE_KIND.into()],
                            owner: OMITTED_ACTOR.into(),
                            body: json!({
                                "holder_principal": STORE_PRINCIPAL,
                                "holder_boot_id": "replica-2",
                                "fencing_token": 1,
                                "acquired_at_ms": T0 + 65_000,
                                "expires_at_ms": T0 + 80_000,
                                "ttl_ms": 15_000,
                            }),
                        },
                    ],
                )
                .unwrap_err();
            assert!(matches!(del_recreate, CommitError::PermissionDenied(_)), "{name}: {del_recreate:?}");
            store
                .commit_as(
                    &sc,
                    &[],
                    &[CommitOp::DeleteNode {
                        id: "lease:wake:42".into(),
                        actor: STORE_PRINCIPAL.into(),
                    }],
                )
                .expect(name);
        }

        // On MultiUser, a Member cannot delete a completed lease while an Admin/Owner can.
        store
            .backend()
            .ensure_table_spec(&TableSpec {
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
            })
            .expect(name);
        let bob = Caller::new("human:bob");
        let put_m = |p: &str, role: &str| CommitOp::TablePut {
            actor: human.principal.clone(),
            table: "store_members".into(),
            pk: SqlVal::Text(p.into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text(p.into())),
                ("role".into(), SqlVal::Text(role.into())),
                ("status".into(), SqlVal::Text("active".into())),
                ("joined_at_ms".into(), SqlVal::Int(1)),
                ("updated_at_ms".into(), SqlVal::Int(1)),
            ]),
            silent: false,
        };
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[put_m("human:alice", "owner"), put_m("human:bob", "member")],
            )
            .expect(name);
        let member_del = store
            .commit_as(
                &bob,
                &[],
                &[CommitOp::DeleteNode {
                    id: "lease:job:k1".into(),
                    actor: bob.principal.clone(),
                }],
            )
            .unwrap_err();
        assert!(matches!(member_del, CommitError::PermissionDenied(_)), "{name}: {member_del:?}");
        store
            .commit_as(
                &human,
                &[],
                &[CommitOp::DeleteNode {
                    id: "lease:job:k1".into(),
                    actor: human.principal.clone(),
                }],
            )
            .expect(name);
    }
}

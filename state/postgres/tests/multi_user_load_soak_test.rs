//! Permanent CI `M6.2` Multi-User PostgreSQL Load, Concurrency, `p95` Latency Budget, Fenced
//! Cursor, Scope Isolation, and `Owner`-Only Audit Export Regression Suite
//! (`specs/multi-user.md` §7 & §`M6.2`).
//!
//! Runs deterministically against hermetic `FakePgDriver` in sandboxed CI (and exercises live
//! PostgreSQL too whenever `IMP_TEST_POSTGRES_URL` is configured).

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use impromptu_postgres_store::{
    PostgresBackend, PostgresConfig, PostgresStoreOpener, PostgresStoreOptions,
};
use impromptu_store::policy::EDGE_KIND_OWNED_BY;
use impromptu_store::rpc::StoreOpenParams;
use impromptu_store::rpc_server::{
    connect_in_process_authenticated_for_test, StoreServerAuth, StoreServerOpener,
};
use impromptu_store::{
    is_valid_store_uid, mint_store_auth_token, register_lease_commit_pipeline, Caller, ColSpec,
    ColType, CommitError, CommitMeta, CommitOp, Handle, NodePutReq, Precondition, ReadAuthContext,
    ReadAuthorizer, ReadAuthorizerHandle, SessionReadPolicy, SqlVal, Store, StoreBackend,
    StoreExportRequest, StoreExportResult, StoreRead, StoreReadFn, StoreReadResult, TableQuery,
    TableSpec, DEFAULT_HUMAN_PRINCIPAL, LEASE_NODE_TAG, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use serde_json::json;
use support::{open_fake_store, open_live_store_if_configured, FakePgDriver};
use tokio::task::JoinSet;

struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        (self.next_u64() % (upper as u64)) as usize
    }
}

fn p95_us(samples: &mut [u64]) -> u64 {
    assert!(!samples.is_empty(), "p95 requires at least one sample");
    samples.sort_unstable();
    let idx = ((samples.len() as f64) * 0.95).ceil() as usize;
    samples[idx.saturating_sub(1).min(samples.len() - 1)]
}

/// Deterministic `ReadAuthorizer` enforcing `owner_only` + private channel ACLs directly over
/// `PostgresBackend` without introducing a dependency cycle on `impromptu_services`.
#[derive(Debug)]
struct PgMultiUserReadAuthz {
    owners: BTreeSet<String>,
    guests: BTreeSet<String>,
    revoked: Arc<std::sync::RwLock<BTreeSet<String>>>,
}

impl ReadAuthorizer for PgMultiUserReadAuthz {
    fn name(&self) -> &str {
        "pg_soak_authz"
    }

    fn enforces_rbac(&self, _read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
        Ok(true)
    }

    fn allows_owner_only(
        &self,
        ctx: &ReadAuthContext,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        Ok(!self.revoked.read().unwrap().contains(ctx.principal.as_str())
            && self.owners.contains(ctx.principal.as_str()))
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &impromptu_store::Node,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        if self.revoked.read().unwrap().contains(ctx.principal.as_str()) {
            return Ok(false);
        }
        if node.tags.iter().any(|t| t == "visibility:owner_only") {
            return Ok(self.owners.contains(ctx.principal.as_str()));
        }
        if node.tags.iter().any(|t| t == "channel:exec-only") {
            return Ok(self.owners.contains(ctx.principal.as_str()));
        }
        if self.guests.contains(ctx.principal.as_str()) {
            return Ok(node.tags.iter().any(|t| t == "channel:guest-intake"));
        }
        Ok(true)
    }

    fn can_read_event(
        &self,
        ctx: &ReadAuthContext,
        event: &impromptu_store::StoreEvent,
        _read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        if self.revoked.read().unwrap().contains(ctx.principal.as_str()) {
            return Ok(false);
        }
        if event.target.contains("exec-only") || event.payload.to_string().contains("exec-only") {
            return Ok(self.owners.contains(ctx.principal.as_str()));
        }
        if self.guests.contains(ctx.principal.as_str()) {
            return Ok(event.payload.to_string().contains("guest-intake"));
        }
        Ok(true)
    }

    fn can_read_table(
        &self,
        ctx: &ReadAuthContext,
        table: &str,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        if self.revoked.read().unwrap().contains(ctx.principal.as_str()) {
            return Ok(false);
        }
        if table == "audit_secrets" {
            return Ok(self.owners.contains(ctx.principal.as_str()));
        }
        Ok(true)
    }

    fn can_read_target(
        &self,
        ctx: &ReadAuthContext,
        req: &StoreRead,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        if self.revoked.read().unwrap().contains(ctx.principal.as_str()) {
            return Ok(false);
        }
        if let StoreRead::Node { id } = req {
            if let StoreReadResult::Node(Some(n)) = read(StoreRead::Node { id: id.clone() })? {
                return self.can_read_node(ctx, &n, Some(read));
            }
        }
        Ok(true)
    }
}

fn store_members_table_spec() -> TableSpec {
    TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        versioned: true,
        columns: vec![
            ColSpec { name: "principal".into(), ty: ColType::Text, nullable: false },
            ColSpec { name: "role".into(), ty: ColType::Text, nullable: false },
            ColSpec { name: "status".into(), ty: ColType::Text, nullable: false },
            ColSpec { name: "updated_at_ms".into(), ty: ColType::Int, nullable: false },
        ],
        indexes: Vec::new(),
    }
}

fn run_pg_50_member_20_agent_soak_sync(
    store: &Store,
    pg_backend: &Arc<PostgresBackend>,
    sibling_backend: &Arc<PostgresBackend>,
    driver: Option<&Arc<FakePgDriver>>,
) {
    let now = 1_800_000_000_000i64;
    let store_uid = store.sync_meta().unwrap().store_uid;
    assert!(is_valid_store_uid(&store_uid), "invalid store_uid '{store_uid}'");
    let sib_uid = Store::from_backend_unhooked(Arc::clone(sibling_backend) as Arc<dyn StoreBackend>)
        .sync_meta()
        .unwrap()
        .store_uid;
    assert_ne!(
        store_uid, sib_uid,
        "distinct PostgreSQL scopes must keep distinct store_uid"
    );

    store.backend().ensure_table_spec(&store_members_table_spec()).unwrap();
    let owner0 = Caller::human("u00").unwrap();
    let owner1 = Caller::human("u01").unwrap();

    // Seed 50 members (2 Owners, 5 Admins, 33 Members, 10 Guests) + 20 agents (10 team, 10 owned).
    let mut owners = BTreeSet::new();
    let mut guests = BTreeSet::new();
    let mut all_humans = Vec::with_capacity(50);
    for i in 0..50 {
        let p = format!("human:u{i:02}");
        let role = if i < 2 {
            owners.insert(p.clone());
            "owner"
        } else if i < 7 {
            "admin"
        } else if i < 40 {
            "member"
        } else {
            guests.insert(p.clone());
            "guest"
        };
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(p.clone()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(p.clone())),
                        ("role".into(), SqlVal::Text(role.into())),
                        ("status".into(), SqlVal::Text("active".into())),
                        ("updated_at_ms".into(), SqlVal::Int(now)),
                    ]),
                    actor: STORE_PRINCIPAL.into(),
                    silent: false,
                }],
            )
            .unwrap();
        store
            .node_put(
                &Caller::new(&p),
                NodePutReq {
                    id: Some(p.clone()),
                    tags: vec!["actor".into(), "human".into()],
                    body: json!({ "role": role }),
                    expected_version: None,
                },
            )
            .unwrap();
        all_humans.push((p, role));
    }

    let mut all_agents = Vec::with_capacity(20);
    for a in 0..10 {
        let aid = format!("agent:team-{a:02}");
        store
            .node_put(
                &Caller::new(&aid),
                NodePutReq {
                    id: Some(aid.clone()),
                    tags: vec!["actor".into(), "agent".into(), "standing".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
        all_agents.push(aid);
    }
    for a in 0..10 {
        let owner_idx = a + 7;
        let owner_h = format!("human:u{owner_idx:02}");
        let aid = format!("agent:u{owner_idx:02}--lead");
        store
            .commit_as(
                &Caller::new(&owner_h),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(aid.clone()),
                        tags: vec!["actor".into(), "agent".into(), "standing".into()],
                        owner: owner_h.clone(),
                        body: json!({}),
                    },
                    CommitOp::PutEdge {
                        actor: owner_h,
                        src: aid.clone(),
                        dst: Handle::Human(format!("u{owner_idx:02}")),
                        kind: Some(EDGE_KIND_OWNED_BY.into()),
                    },
                ],
            )
            .unwrap();
        all_agents.push(aid);
    }

    // Seed protected & channel-scoped records.
    store
        .node_put(
            &owner0,
            NodePutReq {
                id: Some("pg-msg-main".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "channel": "main", "text": "public team chat" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &owner1,
            NodePutReq {
                id: Some("pg-msg-exec".into()),
                tags: vec!["message".into(), "channel:exec-only".into()],
                body: json!({ "channel": "exec-only", "text": "exec secret" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &owner0,
            NodePutReq {
                id: Some("pg-msg-intake".into()),
                tags: vec!["message".into(), "channel:guest-intake".into()],
                body: json!({ "channel": "guest-intake", "text": "guest welcome" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &owner0,
            NodePutReq {
                id: Some("pg-note-owner".into()),
                tags: vec!["note".into(), "visibility:owner_only".into()],
                body: json!({ "text": "PG_OWNER_ONLY_SECRET" }),
                expected_version: None,
            },
        )
        .unwrap();

    // Multi-user guards: reject omitted / bare human / human:owner on MultiUser PG.
    for bad in [OMITTED_ACTOR, "", "human", DEFAULT_HUMAN_PRINCIPAL] {
        let err = store
            .commit_as(
                &Caller::raw(bad),
                &[],
                &[CommitOp::PutNode {
                    id: Some("pg-forged".into()),
                    tags: vec!["note".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                }],
            )
            .unwrap_err();
        assert!(matches!(err, CommitError::PermissionDenied(_)), "bad caller {bad}: {err:?}");
    }

    // Seed 20 task nodes for concurrent CAS contention across 20 agents (+ 40001 serialization retry).
    for k in 0..20 {
        store
            .node_put(
                &owner0,
                NodePutReq {
                    id: Some(format!("pg-task-{k:02}")),
                    tags: vec!["task".into(), "status:todo".into()],
                    body: json!({ "title": format!("PG Task {k}"), "status": "todo" }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    // Verify 40001 serialization retry succeeds cleanly before the 50+20 wave.
    if let Some(drv) = driver {
        drv.fail_next_commits_serialization(2);
    }
    store
        .node_put(
            &owner0,
            NodePutReq {
                id: Some("pg-retry-probe".into()),
                tags: vec!["note".into()],
                body: json!({ "ok": true }),
                expected_version: None,
            },
        )
        .unwrap();

    let revoked = Arc::new(std::sync::RwLock::new(BTreeSet::new()));
    let authz: Arc<dyn ReadAuthorizer> = Arc::new(PgMultiUserReadAuthz {
        owners: owners.clone(),
        guests: guests.clone(),
        revoked: Arc::clone(&revoked),
    });

    // Warm uncontended read p95 check (<= 50 ms).
    let warm_pol = SessionReadPolicy::Principal {
        bound: "human:u10".into(),
        is_human: true,
        restricted_tables: BTreeSet::new(),
        multi_user: true,
        authorizer: Some(ReadAuthorizerHandle::new(Arc::clone(&authz))),
    };
    let mut warm_read_us = Vec::with_capacity(20);
    for _ in 0..20 {
        let t0 = Instant::now();
        let res = warm_pol.execute_read(pg_backend.as_ref(), StoreRead::Node { id: "pg-msg-main".into() });
        warm_read_us.push(t0.elapsed().as_micros() as u64);
        assert!(matches!(res, Ok(StoreReadResult::Node(Some(_)))));
    }
    let warm_p95 = p95_us(&mut warm_read_us);
    assert!(warm_p95 <= 50_000, "warm PG read p95 exceeded 50ms: {warm_p95}us");

    // Run 50 concurrent member workers + 20 concurrent agent workers on blocking pool.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .max_blocking_threads(32)
        .enable_all()
        .build()
        .unwrap();

    let (read_us, event_us, commit_us, claimed_tasks) = rt.block_on(async {
        let mut mem_set: JoinSet<(Vec<u64>, Vec<u64>, Vec<u64>)> = JoinSet::new();
        for (idx, (principal, role)) in all_humans.iter().cloned().enumerate() {
            let st = store.clone();
            let be = Arc::clone(pg_backend);
            let az = Arc::clone(&authz);
            mem_set.spawn_blocking(move || {
                let mut rng = SplitMix64::new(0x9600_0000 + idx as u64);
                let pol = SessionReadPolicy::Principal {
                    bound: principal.clone(),
                    is_human: true,
                    restricted_tables: BTreeSet::new(),
                    multi_user: true,
                    authorizer: Some(ReadAuthorizerHandle::new(az)),
                };
                let caller = Caller::new(&principal);
                let targets = [
                    ("pg-msg-main", role != "guest"),
                    ("pg-msg-exec", role == "owner"),
                    ("pg-msg-intake", true),
                    ("pg-note-owner", role == "owner"),
                ];
                let mut r_us = Vec::new();
                let mut e_us = Vec::new();
                let mut c_us = Vec::new();
                for step in 0..2 {
                    let (nid, expect_vis) = targets[rng.gen_range(targets.len())];
                    let t0 = Instant::now();
                    let res = pol.execute_read(be.as_ref(), StoreRead::Node { id: nid.into() });
                    r_us.push(t0.elapsed().as_micros() as u64);
                    assert_eq!(
                        matches!(res, Ok(StoreReadResult::Node(Some(_)))),
                        expect_vis,
                        "PG ACL leak/mismatch for {principal} ({role}) reading {nid}"
                    );

                    let t1 = Instant::now();
                    let ev_res = pol
                        .execute_read(
                            be.as_ref(),
                            StoreRead::EventsSince { since_seq: 0, limit: Some(25) },
                        )
                        .unwrap();
                    e_us.push(t1.elapsed().as_micros() as u64);
                    if let StoreReadResult::Events(evs) = ev_res {
                        if role != "owner" {
                            assert!(
                                !evs.iter().any(|e| e.target.contains("exec-only")),
                                "exec-only event leaked to {principal}"
                            );
                        }
                    }

                    if step == 0 {
                        let t2 = Instant::now();
                        let op_id = format!("pg-m-{idx:02}-{step}");
                        let commit_res = st
                            .commit_with_meta(
                                &caller,
                                &[],
                                &[CommitOp::PutNode {
                                    id: Some(format!("pg-post-{idx:02}")),
                                    tags: vec!["message".into(), "channel:guest-intake".into()],
                                    owner: principal.clone(),
                                    body: json!({ "channel": "guest-intake", "text": "soak" }),
                                }],
                                CommitMeta::with_client_op_id(op_id.clone()),
                            )
                            .unwrap();
                        c_us.push(t2.elapsed().as_micros() as u64);
                        // Idempotent replay with same client_op_id succeeds cleanly.
                        let replay = st
                            .commit_with_meta(
                                &caller,
                                &[],
                                &[CommitOp::PutNode {
                                    id: Some(format!("pg-post-{idx:02}")),
                                    tags: vec!["message".into(), "channel:guest-intake".into()],
                                    owner: principal.clone(),
                                    body: json!({ "channel": "guest-intake", "text": "soak" }),
                                }],
                                CommitMeta::with_client_op_id(op_id),
                            )
                            .unwrap();
                        assert!(replay.deduped);
                        assert_eq!(replay.head_seq, commit_res.head_seq);
                    }
                }
                (r_us, e_us, c_us)
            });
        }

        // 20 agents race CAS-guarded claims across 20 tasks (each task claimed at most once).
        let mut ag_set: JoinSet<(String, Vec<String>, Vec<u64>)> = JoinSet::new();
        for (idx, aid) in all_agents.iter().cloned().enumerate() {
            let st = store.clone();
            ag_set.spawn_blocking(move || {
                let caller = Caller::new(&aid);
                let mut claimed = Vec::new();
                let mut c_us = Vec::new();
                for k in 0..20 {
                    let tid = format!("pg-task-{:02}", (idx + k) % 20);
                    let cur = st.node_get(&tid).unwrap().unwrap();
                    if cur.tags.iter().any(|t| t == "status:in_progress") {
                        continue;
                    }
                    let t0 = Instant::now();
                    let res = st.commit_as(
                        &caller,
                        &[Precondition::NodeVersion {
                            id: tid.clone(),
                            expected: cur.version,
                        }],
                        &[
                            CommitOp::RemoveTags {
                                id: tid.clone(),
                                tags: vec!["status:todo".into()],
                                actor: aid.clone(),
                            },
                            CommitOp::AddTags {
                                id: tid.clone(),
                                tags: vec!["status:in_progress".into()],
                                actor: aid.clone(),
                            },
                        ],
                    );
                    c_us.push(t0.elapsed().as_micros() as u64);
                    if res.is_ok() {
                        claimed.push(tid);
                    }
                }
                (aid, claimed, c_us)
            });
        }

        let mut all_r = Vec::new();
        let mut all_e = Vec::new();
        let mut all_c = Vec::new();
        while let Some(res) = mem_set.join_next().await {
            let (r, e, c) = res.unwrap();
            all_r.extend(r);
            all_e.extend(e);
            all_c.extend(c);
        }
        let mut claims: BTreeSet<String> = BTreeSet::new();
        while let Some(res) = ag_set.join_next().await {
            let (aid, ids, c) = res.unwrap();
            all_c.extend(c);
            for tid in ids {
                assert!(claims.insert(tid.clone()), "PG CAS double-claim on {tid} by {aid}");
            }
        }
        (all_r, all_e, all_c, claims)
    });

    assert_eq!(claimed_tasks.len(), 20, "all 20 PG tasks must be claimed exactly once");

    // Scope isolation: sibling PostgreSQL scope sees 0 rows/nodes from primary scope.
    assert!(sibling_backend.read(StoreRead::Node { id: "pg-note-owner".into() }).is_ok());
    let sib_nodes = sibling_backend
        .read(StoreRead::Nodes {
            owner: None,
            tags: Vec::new(),
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: Some(100),
        })
        .unwrap();
    match sib_nodes {
        StoreReadResult::Nodes(ns) => assert!(ns.is_empty(), "sibling scope leaked nodes: {ns:?}"),
        other => panic!("unexpected result: {other:?}"),
    }

    // Revoke human:u15 immediately via ReadAuth invalidation + verify zero reads.
    revoked.write().unwrap().insert("human:u15".into());
    let rev_pol = SessionReadPolicy::Principal {
        bound: "human:u15".into(),
        is_human: true,
        restricted_tables: BTreeSet::new(),
        multi_user: true,
        authorizer: Some(ReadAuthorizerHandle::new(authz)),
    };
    assert!(rev_pol
        .execute_read(pg_backend.as_ref(), StoreRead::Node { id: "pg-msg-main".into() })
        .is_err());

    let mut r_samples = read_us;
    let mut e_samples = event_us;
    let mut c_samples = commit_us;
    let r_p95 = p95_us(&mut r_samples);
    let e_p95 = p95_us(&mut e_samples);
    let c_p95 = p95_us(&mut c_samples);
    let wave_budget_us = if driver.is_some() { 2_000_000 } else { 150_000 };
    assert!(r_p95 <= wave_budget_us, "PG 50-member read p95 exceeded budget: {r_p95}us");
    assert!(e_p95 <= wave_budget_us, "PG 50-member SSE/event-tail p95 exceeded budget: {e_p95}us");
    assert!(c_p95 <= wave_budget_us, "PG 50-member/20-agent CAS commit p95 exceeded budget: {c_p95}us");

    // Verify table_query on store_members returns all 50 members.
    let rows = pg_backend
        .read(StoreRead::TableQuery {
            table: "store_members".into(),
            query: TableQuery::new().limit(100),
        })
        .unwrap();
    match rows {
        StoreReadResult::TableRows(r) => assert_eq!(r.len(), 50),
        other => panic!("unexpected table rows result: {other:?}"),
    }
    let _ = STORE_PRINCIPAL;
}

#[test]
fn pg_multi_user_load_soak_50_members_20_agents_and_p95() {
    let driver = Arc::new(FakePgDriver::new());
    let (store, pg) = open_fake_store(
        Arc::clone(&driver),
        "postgres://imp@127.0.0.1:5432/app?scope=mu_soak_a",
    );
    let store = store.with_multi_user(true).unwrap();
    let sib = Arc::new(pg.with_scope("mu_soak_b").unwrap());
    sib.migrate().unwrap();

    run_pg_50_member_20_agent_soak_sync(&store, &pg, &sib, Some(&driver));

    if let Some((live_store, live_pg)) = open_live_store_if_configured("pg_mu_soak_live") {
        let live_store = live_store.with_multi_user(true).unwrap();
        let live_sib = Arc::new(live_pg.with_scope("pg_mu_soak_live_sib").unwrap());
        live_sib.migrate().unwrap();
        run_pg_50_member_20_agent_soak_sync(&live_store, &live_pg, &live_sib, None);
    }
}

#[test]
fn pg_multi_user_fenced_cursor_lease_and_owner_only_export() {
    let driver = Arc::new(FakePgDriver::new());
    let clock = Arc::new(AtomicI64::new(100_000));
    let c_clone = Arc::clone(&clock);
    let cfg = PostgresConfig::parse("postgres://imp@127.0.0.1:5432/app?scope=mu_fence").unwrap();
    let pg = Arc::new(
        PostgresBackend::from_driver(driver.clone(), cfg)
            .unwrap()
            .with_clock(Arc::new(move || c_clone.load(Ordering::SeqCst))),
    );
    pg.migrate().unwrap();

    let store = Store::from_backend(pg.clone()).with_multi_user(true).unwrap();
    register_lease_commit_pipeline(&store).unwrap();

    // Seed lease:store:after_loop with fencing_token=1, advance cursor monotonically, reject stale token!
    store
        .node_put(
            &Caller::store(),
            NodePutReq {
                id: Some("lease:store:after_loop".into()),
                tags: vec![LEASE_NODE_TAG.into()],
                body: json!({
                    "holder_principal": "store",
                    "holder_boot_id": "boot-a",
                    "fencing_token": 1,
                    "acquired_at_ms": 100_000,
                    "expires_at_ms": 160_000,
                    "ttl_ms": 60_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let seq1 = store.head_seq().unwrap();
    assert_eq!(pg.advance_after_cursor_fenced(seq1, "lease:store:after_loop", 1).unwrap(), seq1);
    // Stale/wrong fencing token fails closed!
    assert!(pg.advance_after_cursor_fenced(seq1 + 1, "lease:store:after_loop", 99).is_err());

    // Advance clock & bump fencing_token -> 2; old token 1 fails closed, token 2 succeeds!
    clock.store(170_000, Ordering::SeqCst);
    store
        .node_put(
            &Caller::store(),
            NodePutReq {
                id: Some("lease:store:after_loop".into()),
                tags: vec![LEASE_NODE_TAG.into()],
                body: json!({
                    "holder_principal": "store",
                    "holder_boot_id": "boot-b",
                    "fencing_token": 2,
                    "acquired_at_ms": 170_000,
                    "expires_at_ms": 230_000,
                    "ttl_ms": 60_000,
                }),
                expected_version: Some(1),
            },
        )
        .unwrap();
    assert!(pg.advance_after_cursor_fenced(seq1 + 2, "lease:store:after_loop", 1).is_err());
    assert_eq!(pg.advance_after_cursor_fenced(seq1 + 2, "lease:store:after_loop", 2).unwrap(), seq1 + 2);

    // Owner-only audit export: scoped Member/Agent token denied; Admin/Owner export succeeds.
    let dsn = "postgres://imp@127.0.0.1:5432/app?scope=mu_fence";
    let d = Arc::clone(&driver);
    let opener: Arc<dyn StoreServerOpener> = Arc::new(
        impromptu_store::BackendStoreServerOpener::new(PostgresStoreOpener::with_factory(
            PostgresStoreOptions::default(),
            Arc::new(move |c| {
                PostgresBackend::from_driver(d.clone(), c)
                    .map(|b| Arc::new(b) as Arc<dyn StoreBackend>)
            }),
        )),
    );
    let secret = [7u8; 32];
    let member_tok = mint_store_auth_token(&secret, None, "human:bob").unwrap();
    let admin_tok: String = secret.iter().map(|b| format!("{b:02x}")).collect();
    let auth = StoreServerAuth::with_secret(secret, None).with_primary_target(dsn);

    let member_rpc = connect_in_process_authenticated_for_test(
        Arc::clone(&opener),
        auth.clone(),
        Some(member_tok),
        StoreOpenParams { target: dsn.into(), ..Default::default() },
    )
    .unwrap();
    let member_err = member_rpc
        .export(StoreExportRequest::Events { after_seq: 0, through_seq: None, limit: Some(100) })
        .unwrap_err();
    assert!(member_err.contains("permission denied"), "non-owner export must fail: {member_err}");

    let owner_rpc = connect_in_process_authenticated_for_test(
        opener,
        auth,
        Some(admin_tok),
        StoreOpenParams { target: dsn.into(), ..Default::default() },
    )
    .unwrap();
    let exported = owner_rpc
        .export(StoreExportRequest::Events { after_seq: 0, through_seq: None, limit: Some(100) })
        .unwrap();
    assert!(matches!(exported, StoreExportResult::Events { .. }));
}

//! Adversarial `TaskUnparkValidator`, `LandingReceiptValidator`, and pure-store vs legacy
//! `LandingGate` / `WorkspaceCleaner` / `flywheel/cleanup` parity tests across `Memory`, `Sqlite`
//! (via `impromptu-store`), and `Postgres` (hermetic `FakePgDriver` + optional live
//! `IMP_TEST_POSTGRES_URL`).

#[path = "../../postgres_store/tests/support/mod.rs"]
mod pg_support;

use std::collections::BTreeMap;
use std::sync::Arc;

use impromptu_core::plugin::{
    GroupConfigEntry, HelloParams, HelloReply, HostContext, CORE_PLUGIN_RPC_VERSION,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::{Context, Plugin};
use impromptu_flywheel::{
    build_landing_receipt_put_op, check_landing_receipt_state, landing_receipt_node_id,
    parse_pure_store_env, register_flywheel_graph_schemas, run_plugin_io_with_store,
    validate_receipt_writers, CleanupReport, CleanupReq, FlywheelConfig, LandingGate,
    LandingReceiptValidator, LandingVerificationReceipt, TaskUnparkValidator, WorkspaceCleaner,
    FLYWHEEL_LANDING_RECEIPT_TAG, GUARDED_TASK_UNPARK_FIELDS, LANDING_RECEIPT_VALIDATOR_NAME,
    METHOD_FLYWHEEL_CLEANUP, TASK_UNPARK_VALIDATOR_NAME,
};
use impromptu_store::{
    in_memory_store, Caller, ColSpec, ColType, CommitCallerAuth, CommitError, CommitMeta, CommitOp,
    CommitPrivilege, CommitProvenance, CommitResult, CommitValidateContext, CommitValidator,
    GraphSchemaRegistry, Handle, NodePutReq, Precondition, RpcStoreOpener, SqlVal, Store,
    StoreBackend, StoreOpener, StoreRead, StoreReadResult, StoreSubscription, StoreTarget,
    TableSchema, TableSpec, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE, OMITTED_ACTOR,
    STORE_PRINCIPAL,
};
use serde_json::json;

struct BackendHarness {
    label: &'static str,
    store: Store,
    _tmp: Option<tempfile::TempDir>,
}

/// Restores `OMITTED_ACTOR` on live-node `PutNode` updates (forwarding the stamped caller via
/// `commit_as_caller`) when local `StoreHooks` runs in-process validators ahead of OOP
/// `impromptu-store`, avoiding double-stamping `PutNode.owner` against the server's
/// `ProtectedWrites` while keeping `impromptu_store_sqlite` private to `packages/store` and `imp`.
struct SqliteRpcPutOwnerBridge(Arc<dyn StoreBackend>);

impl StoreBackend for SqliteRpcPutOwnerBridge {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.0.ensure_table(schema)
    }
    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.0.ensure_table_spec(spec)
    }
    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        let mut caller: Option<String> = None;
        let mut rewritten = Vec::with_capacity(ops.len());
        for op in ops {
            match op {
                CommitOp::PutNode { id: Some(id), tags, owner, body } => {
                    if caller.is_none() && owner != OMITTED_ACTOR {
                        caller = Some(owner.clone());
                    }
                    let exists = matches!(
                        self.0.read(StoreRead::Node { id: id.clone() }),
                        Ok(StoreReadResult::Node(Some(n))) if !n.deleted
                    );
                    rewritten.push(CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: tags.clone(),
                        owner: if exists { OMITTED_ACTOR.to_string() } else { owner.clone() },
                        body: body.clone(),
                    });
                }
                other => rewritten.push(other.clone()),
            }
        }
        match caller {
            Some(c) => self.0.commit_as_caller(&c, preconditions, &rewritten, &[]),
            None => self.0.commit(preconditions, &rewritten),
        }
    }
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        self.0.read(req)
    }
    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.0.try_read_table_spec(spec, req)
    }
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.0.subscribe(handles)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.0.subscribe_all()
    }
    fn now_ms(&self) -> i64 {
        self.0.now_ms()
    }
}

fn open_sqlite_store(tag: &str) -> (Store, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = tmp.path().join("empty.toml");
    std::fs::write(&cfg_path, "[plugins]\npaths = []\n").expect("write sqlite config");
    let db_path = tmp.path().join(format!("{tag}.db"));
    let raw = RpcStoreOpener::from_config_path(Some(&cfg_path))
        .expect("sqlite opener")
        .open(&StoreTarget::Sqlite(db_path))
        .expect("open sqlite store via impromptu-store");
    let hooked = Store::from_backend_unhooked(Arc::new(SqliteRpcPutOwnerBridge(Arc::clone(
        raw.backend(),
    ))))
        .ensure_hooks(format!("sqlite-{tag}"))
        .expect("attach local hooks over sqlite backend");
    (hooked, tmp)
}

fn open_parity_backends(tag: &str) -> Vec<BackendHarness> {
    let mut out = vec![BackendHarness {
        label: "memory",
        store: in_memory_store(),
        _tmp: None,
    }];
    let (sqlite_store, tmp) = open_sqlite_store(tag);
    out.push(BackendHarness {
        label: "sqlite",
        store: sqlite_store,
        _tmp: Some(tmp),
    });
    let driver = Arc::new(pg_support::FakePgDriver::new());
    let (pg_store, _) = pg_support::open_fake_store(
        driver,
        &format!("postgres://localhost/impromptu?scope={tag}"),
    );
    out.push(BackendHarness {
        label: "postgres_fake",
        store: pg_store,
        _tmp: None,
    });
    if let Some((live_store, _)) = pg_support::open_live_store_if_configured(tag) {
        out.push(BackendHarness {
            label: "postgres_live",
            store: live_store,
            _tmp: None,
        });
    } else if std::env::var("IMP_TEST_POSTGRES_URL")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        panic!("IMP_TEST_POSTGRES_URL is set but postgres-client feature is disabled");
    }
    out
}

fn seed_store_members(store: &Store) {
    let spec = TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        versioned: true,
        columns: vec![
            ColSpec { name: "principal".into(), ty: ColType::Text, nullable: false },
            ColSpec { name: "role".into(), ty: ColType::Text, nullable: false },
            ColSpec { name: "status".into(), ty: ColType::Text, nullable: false },
            ColSpec { name: "joined_at_ms".into(), ty: ColType::Int, nullable: false },
            ColSpec { name: "updated_at_ms".into(), ty: ColType::Int, nullable: false },
        ],
        indexes: vec![],
    };
    store
        .backend()
        .ensure_table_spec(&spec)
        .expect("ensure store_members");
    let alice = Caller::new("human:alice");
    for (p, role, status) in [
        ("human:alice", "owner", "active"),
        ("human:carol", "admin", "active"),
        ("human:bob", "member", "active"),
        ("human:dave", "guest", "active"),
    ] {
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(p.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(p.into())),
                        ("role".into(), SqlVal::Text(role.into())),
                        ("status".into(), SqlVal::Text(status.into())),
                        ("joined_at_ms".into(), SqlVal::Int(1_000)),
                        ("updated_at_ms".into(), SqlVal::Int(1_000)),
                    ]),
                    actor: alice.principal.clone(),
                    silent: false,
                }],
            )
            .expect("seed store_member");
    }
}

fn count_before_hooks(store: &Store) -> usize {
    store
        .hooks()
        .unwrap()
        .context_snapshot()
        .funcs
        .iter()
        .filter(|f| f.on.iter().any(|t| t == EVENT_STORE_COMMIT_BEFORE))
        .count()
}

fn run_pure_store_parity(label: &str, store: &Store) {
    let tmp = tempfile::tempdir().unwrap();
    let verify_marker = tmp.path().join("verify_spawned");
    let cleanup_marker = tmp.path().join("cleanup_spawned");
    let ws_root = tmp.path().join("workspaces");
    let task_ws = ws_root.join("task-p1");
    std::fs::create_dir_all(&task_ws).unwrap();

    let cfg = FlywheelConfig::from_value(&json!({
        "pure_store": true,
        "workspace": {
            "mode": "custom",
            "root": ws_root.to_string_lossy(),
            "status_cmd": ["/bin/sh", "-c", format!("touch '{}'", cleanup_marker.display())],
            "remove_cmd": ["/bin/sh", "-c", format!("touch '{}'", cleanup_marker.display())],
        },
        "landing": {
            "verify_submitted_cmd": [
                "/bin/sh",
                "-c",
                format!("touch '{}'", verify_marker.display()),
            ],
            "receipt_writers": ["agent:merge-bot", "role:lander"],
        }
    }))
    .unwrap();

    let before_count = count_before_hooks(store);
    store
        .register_commit_validator(Arc::new(TaskUnparkValidator::new()))
        .unwrap();
    store
        .register_commit_validator(Arc::new(LandingReceiptValidator::from_config(&cfg)))
        .unwrap();
    assert_eq!(
        count_before_hooks(store),
        before_count,
        "[{label}] validators must add 0 store.commit.before hooks"
    );
    let names = store.commit_validator_names();
    assert!(names.contains(&TASK_UNPARK_VALIDATOR_NAME.to_string()));
    assert!(names.contains(&LANDING_RECEIPT_VALIDATOR_NAME.to_string()));

    store
        .mutate_hook_context(|hctx| {
            Plugin::register(&LandingGate::new(cfg.clone()), hctx)?;
            Plugin::register(&WorkspaceCleaner::new(cfg.clone()), hctx)
        })
        .unwrap();

    // WorkspaceCleaner::register registers 0 funcs in pure_store mode.
    let mut cl_ctx = Context::default();
    Plugin::register(&WorkspaceCleaner::new(cfg.clone()), &mut cl_ctx).unwrap();
    assert!(cl_ctx.funcs.is_empty(), "[{label}] pure_store cleaner must not register");

    seed_store_members(store);
    let alice = Caller::new("human:alice");
    let carol = Caller::new("human:carol");
    let bob = Caller::new("human:bob");
    let dave = Caller::new("human:dave");
    let worker = Caller::new("agent:w1");
    let merge_bot = Caller::new("agent:merge-bot");
    let role_lander = Caller::new("agent:lander-1");
    let revoked_lander = Caller::new("agent:lander-rev");
    let revoked_ctrl_lander = Caller::new("agent:bob--lander");
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("agent:lander-1".into()),
                tags: vec!["agent".into(), "actor".into(), "role:lander".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("agent:bob--lander".into()),
                tags: vec!["agent".into(), "actor".into(), "role:lander".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("agent:lander-rev".into()),
                tags: vec![
                    "agent".into(),
                    "actor".into(),
                    "role:lander".into(),
                    "status:suspended".into(),
                ],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();

    // 1. TaskUnparkValidator: all 5 fields guarded; unchanged values allowed; Admin allowed.
    let task_body = json!({
        "title": "Land me",
        "status": "approved",
        "pending_change": "rev-101",
        "workspace_path": task_ws.to_string_lossy(),
        "unpark_epoch": 1,
        "unpark_at_ms": 100,
        "unpark_by": "human:alice",
        "last_unpark": { "epoch": 1, "by": "human:alice" },
        "circuit_reset_at_ms": 100,
    });
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-p1".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: task_body.clone(),
                expected_version: None,
            },
        )
        .unwrap();

    for field in GUARDED_TASK_UNPARK_FIELDS {
        for unpriv in [&worker, &bob, &dave] {
            let res = store.commit_as(
                unpriv,
                &[],
                &[CommitOp::PatchNode {
                    id: "task-p1".into(),
                    patch: json!({ field: 999 }),
                    actor: unpriv.principal.clone(),
                }],
            );
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(_))),
                "[{label}] {} must not mutate {field}: {res:?}",
                unpriv.principal
            );
        }
    }
    // Stripping via empty-tags PutNode is also rejected.
    assert!(matches!(
        store.commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("task-p1".into()),
                tags: vec![],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "title": "stripped", "status": "approved" }),
            }],
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    // Pre-populating a non-task node then tagging it `task` is rejected.
    store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("sneaky-1".into()),
                tags: vec!["note".into()],
                body: json!({ "unpark_epoch": 5 }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(matches!(
        store.commit_as(
            &worker,
            &[],
            &[CommitOp::AddTags {
                id: "sneaky-1".into(),
                tags: vec!["task".into()],
                actor: worker.principal.clone(),
            }],
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(matches!(
        store.commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("sneaky-1".into()),
                tags: vec!["task".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "unpark_epoch": 5 }),
            }],
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(matches!(
        store.commit_as(
            &worker,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("sneaky-1".into()),
                    tags: vec!["task".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                },
                CommitOp::PatchNode {
                    id: "sneaky-1".into(),
                    patch: json!({ "unpark_epoch": 5 }),
                    actor: worker.principal.clone(),
                },
            ],
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    // Preserving unchanged unpark fields (including partial nested object patch) is allowed.
    let mut same_body = task_body.clone();
    same_body["title"] = json!("Land me (updated)");
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("task-p1".into()),
                tags: vec!["task".into(), "status:approved".into()],
                owner: OMITTED_ACTOR.into(),
                body: same_body.clone(),
            }],
        )
        .unwrap_or_else(|e| panic!("[{label}] unchanged unpark PutNode: {e}"));
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PatchNode {
                id: "task-p1".into(),
                patch: json!({ "last_unpark": { "epoch": 1 } }),
                actor: worker.principal.clone(),
            }],
        )
        .unwrap_or_else(|e| panic!("[{label}] unchanged nested last_unpark patch: {e}"));

    // Owner + Request and explicitly downgraded Admin are denied; Admin (Request) is allowed.
    assert!(matches!(
        store.commit_with_meta(
            &alice,
            &[],
            &[CommitOp::PatchNode {
                id: "task-p1".into(),
                patch: json!({ "unpark_epoch": 2 }),
                actor: alice.principal.clone(),
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Request),
                ..Default::default()
            },
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(matches!(
        store.commit_with_meta(
            &carol,
            &[],
            &[CommitOp::PatchNode {
                id: "task-p1".into(),
                patch: json!({ "unpark_epoch": 2 }),
                actor: carol.principal.clone(),
            }],
            CommitMeta {
                caller_privilege: Some(CommitPrivilege::None),
                ..Default::default()
            },
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    store
        .commit_as(
            &carol,
            &[],
            &[CommitOp::PatchNode {
                id: "task-p1".into(),
                patch: json!({ "unpark_epoch": 2, "circuit_reset_at_ms": 200 }),
                actor: carol.principal.clone(),
            }],
        )
        .unwrap_or_else(|e| panic!("[{label}] Admin unpark patch: {e}"));

    // 2. Pure-store LandingGate rejects status:done without a receipt and spawns 0 subprocesses.
    let mut done_body = same_body;
    done_body["unpark_epoch"] = json!(2);
    done_body["circuit_reset_at_ms"] = json!(200);
    done_body["status"] = json!("done");
    done_body["submitted_change"] = json!("rev-101");
    let close_op = CommitOp::PutNode {
        id: Some("task-p1".into()),
        tags: vec!["task".into(), "status:done".into()],
        owner: OMITTED_ACTOR.into(),
        body: done_body,
    };
    let err = store
        .commit_as(&alice, &[], std::slice::from_ref(&close_op))
        .expect_err(&format!("[{label}] missing receipt must block status:done"));
    assert!(err.to_string().contains("landing verification receipt"), "[{label}] {err}");
    assert!(!verify_marker.exists(), "[{label}] pure_store must spawn 0 verify subprocesses");

    // 3. Receipt forgery rejected for worker, Member, Guest, revoked role holder, and spoofed by.
    for bad in [&worker, &bob, &dave, &revoked_lander] {
        let rec =
            LandingVerificationReceipt::verified("task-p1", "rev-101", &bad.principal, 1_000)
                .unwrap();
        let op = build_landing_receipt_put_op(&rec, &bad.principal).unwrap();
        let res = store.commit_as(bad, &[], &[op]);
        assert!(
            matches!(res, Err(CommitError::PermissionDenied(_))),
            "[{label}] {} must not forge receipt: {res:?}",
            bad.principal
        );
    }
    let spoofed =
        LandingVerificationReceipt::verified("task-p1", "rev-101", "human:alice", 1_000).unwrap();
    assert!(store
        .commit_as(
            &merge_bot,
            &[],
            &[build_landing_receipt_put_op(&spoofed, &merge_bot.principal).unwrap()],
        )
        .is_err());

    // Owner, Admin, and configured role:lander can write receipts; worker cannot overwrite/patch/delete.
    for (tid, rev, writer) in [
        ("task-p2", "rev-202", &role_lander),
        ("task-p3", "rev-303", &alice),
        ("task-p4", "rev-404", &carol),
    ] {
        let w_rec =
            LandingVerificationReceipt::verified(tid, rev, &writer.principal, 1_000).unwrap();
        store
            .commit_as(
                writer,
                &[],
                &[build_landing_receipt_put_op(&w_rec, &writer.principal).unwrap()],
            )
            .unwrap_or_else(|e| panic!("[{label}] {} receipt write: {e}", writer.principal));
    }
    // [PutNode, DeleteNode, PatchNode, AddTags] on expected: 0 cannot bypass receipt validation.
    let bad_rec_id = landing_receipt_node_id("task-p5", "rev-505").unwrap();
    let valid_p5 =
        LandingVerificationReceipt::verified("task-p5", "rev-505", &merge_bot.principal, 1_000)
            .unwrap();
    assert!(store
        .commit_as(
            &merge_bot,
            &[Precondition::NodeVersion {
                id: bad_rec_id.clone(),
                expected: 0,
            }],
            &[
                build_landing_receipt_put_op(&valid_p5, &merge_bot.principal).unwrap(),
                CommitOp::DeleteNode {
                    id: bad_rec_id.clone(),
                    actor: merge_bot.principal.clone(),
                },
                CommitOp::PatchNode {
                    id: bad_rec_id.clone(),
                    patch: json!({ "verified": true, "verified_by": "human:alice" }),
                    actor: merge_bot.principal.clone(),
                },
                CommitOp::AddTags {
                    id: bad_rec_id,
                    tags: vec![FLYWHEEL_LANDING_RECEIPT_TAG.into()],
                    actor: merge_bot.principal.clone(),
                },
            ],
        )
        .is_err());

    // Configured agent:merge-bot writes valid receipt for task-p1; worker cannot tamper.
    let rec =
        LandingVerificationReceipt::verified("task-p1", "rev-101", &merge_bot.principal, 2_000)
            .unwrap();
    let rec_id = landing_receipt_node_id("task-p1", "rev-101").unwrap();
    store
        .commit_as(
            &merge_bot,
            &[],
            &[build_landing_receipt_put_op(&rec, &merge_bot.principal).unwrap()],
        )
        .unwrap_or_else(|e| panic!("[{label}] merge-bot receipt write: {e}"));
    assert!(store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PatchNode {
                id: rec_id.clone(),
                patch: json!({ "verified": false, "verified_by": "agent:w1" }),
                actor: worker.principal.clone(),
            }],
        )
        .is_err());
    assert!(store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::DeleteNode {
                id: rec_id,
                actor: worker.principal.clone(),
            }],
        )
        .is_err());

    // Revoking `node:human:<controller>` blocks an owned `agent:<controller>--*` receipt writer
    // even while the controller's `store_members` row is still active.
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("human:bob".into()),
                tags: vec!["human".into(), "actor".into(), "status:suspended".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap_or_else(|e| panic!("[{label}] suspend human:bob node: {e}"));
    let ctrl_rec = LandingVerificationReceipt::verified(
        "task-p6",
        "rev-606",
        &revoked_ctrl_lander.principal,
        2_000,
    )
    .unwrap();
    assert!(
        matches!(
            store.commit_as(
                &revoked_ctrl_lander,
                &[],
                &[build_landing_receipt_put_op(&ctrl_rec, &revoked_ctrl_lander.principal).unwrap()],
            ),
            Err(CommitError::PermissionDenied(_))
        ),
        "[{label}] owned receipt writer with suspended controller node must be denied"
    );

    // 4. Closing task-p1 now succeeds in O(1) with 0 subprocesses, and WorkspaceCleaner::on_after
    //    is a strict no-op (leaving task_ws untouched and spawning 0 cleanup subprocesses).
    store
        .commit_as(&alice, &[], &[close_op])
        .unwrap_or_else(|e| panic!("[{label}] close with valid receipt: {e}"));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let sf = store.scoped_state_fn("store");
    // Resolved Admin under Request provenance honors meta.caller_privilege: Some(None) is denied
    // regardless of auth.privilege, while Some(Admin) and None succeed with direct initiator.
    let admin_patch = [CommitOp::PatchNode {
        id: "task-p1".into(),
        patch: json!({ "unpark_epoch": 3 }),
        actor: carol.principal.clone(),
    }];
    let mk_admin_ctx = |privilege: CommitPrivilege, caller_privilege: Option<CommitPrivilege>| {
        CommitValidateContext {
            caller: carol.clone(),
            auth: CommitCallerAuth {
                multi_user: true,
                privilege,
                provenance: Some(CommitProvenance::Request),
                initiating_principal: Some(carol.principal.clone()),
            },
            meta: CommitMeta {
                provenance: Some(CommitProvenance::Request),
                caller_privilege,
                initiating_principal: Some(carol.principal.clone()),
                ..Default::default()
            },
            ..Default::default()
        }
    };
    let sf_opt = Some(sf.clone());
    for auth_priv in [CommitPrivilege::Admin, CommitPrivilege::None] {
        assert!(matches!(
            rt.block_on(TaskUnparkValidator::new().validate(
                &mk_admin_ctx(auth_priv, Some(CommitPrivilege::None)),
                &[],
                &admin_patch,
                &sf_opt,
            )),
            Err(CommitError::PermissionDenied(_))
        ));
    }
    for cap in [Some(CommitPrivilege::Admin), None] {
        assert!(rt
            .block_on(TaskUnparkValidator::new().validate(
                &mk_admin_ctx(CommitPrivilege::Admin, cap),
                &[],
                &admin_patch,
                &sf_opt,
            ))
            .is_ok());
    }
    let cl_out = rt
        .block_on(WorkspaceCleaner::new(cfg).on_after(
            &json!({ "kind": "node.put", "target": "task-p1" }),
            &sf,
        ))
        .unwrap();
    assert!(cl_out.emit.is_empty());
    assert!(!verify_marker.exists(), "[{label}] verify_submitted_cmd must never run");
    assert!(!cleanup_marker.exists(), "[{label}] cleanup cmd must never run in on_after");
    assert!(task_ws.exists(), "[{label}] workspace must stay untouched in pure_store on_after");
}

#[test]
fn pure_store_validators_and_landing_gate_parity_across_backends() {
    for h in open_parity_backends("s0b2_flywheel") {
        eprintln!("[pure_store_test] running backend={}", h.label);
        run_pure_store_parity(h.label, &h.store);
    }
}

#[test]
fn legacy_mode_runs_verify_submitted_cmd_and_schema_and_env_helpers_validate() {
    // Schema registration is idempotent and registers flywheel_landing_receipt.
    let mut reg = GraphSchemaRegistry::default();
    register_flywheel_graph_schemas(&mut reg).unwrap();
    register_flywheel_graph_schemas(&mut reg).unwrap();
    assert!(reg.node_schema(FLYWHEEL_LANDING_RECEIPT_TAG).is_some());

    // Env parser & receipt_writers validation.
    assert_eq!(parse_pure_store_env(None), Ok(None));
    assert_eq!(parse_pure_store_env(Some("1")), Ok(Some(true)));
    assert_eq!(parse_pure_store_env(Some("false")), Ok(Some(false)));
    assert!(parse_pure_store_env(Some("maybe")).is_err());
    assert!(validate_receipt_writers(&["agent:merge".into(), "role:lander".into()]).is_ok());
    assert!(validate_receipt_writers(&["agent:*".into()]).is_err());
    assert!(validate_receipt_writers(&["role:guest".into()]).is_err());
    assert!(validate_receipt_writers(&["bare".into()]).is_err());

    // Long (task_id, submitted_change) stays <= 256 bytes and collision-free.
    let long_id = landing_receipt_node_id(&"t".repeat(128), &"c".repeat(128)).unwrap();
    assert!(long_id.len() <= 256 && long_id.starts_with("flywheel_landing_receipt::"));

    // Legacy mode (pure_store defaults to false) still executes verify_submitted_cmd.
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("legacy_verified");
    let cfg = FlywheelConfig::from_value(&json!({
        "landing": {
            "verify_submitted_cmd": ["/bin/sh", "-c", format!("touch '{}'", marker.display())],
        }
    }))
    .unwrap();
    assert!(!cfg.pure_store);
    let store = in_memory_store();
    store
        .mutate_hook_context(|hctx| Plugin::register(&LandingGate::new(cfg), hctx))
        .unwrap();
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("task-leg".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({
                    "title": "Legacy",
                    "status": "done",
                    "pending_change": "rev-1",
                    "submitted_change": "rev-1",
                }),
                expected_version: None,
            },
        )
        .expect("legacy LandingGate passes via verify_submitted_cmd");
    assert!(marker.exists(), "legacy mode must still execute verify_submitted_cmd");
}

#[tokio::test]
async fn pure_store_rpc_keeps_flywheel_cleanup_working_and_omits_cleanup_after_callback() {
    let store = in_memory_store();
    let cfg = FlywheelConfig::from_value(&json!({ "pure_store": true })).unwrap();
    // Use two independent duplex streams so dropping the client closes the server's read half
    // cleanly without a `tokio::io::split` refcount cycle.
    let (cw, sr) = tokio::io::duplex(64 * 1024);
    let (sw, cr) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(run_plugin_io_with_store(
        tokio::io::BufReader::new(sr),
        sw,
        store,
        Caller::new("human:owner"),
        cfg,
    ));
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(cr), cw, RpcRegistry::new());
    let group_configs = BTreeMap::from([
        (
            "landing_gate".to_string(),
            GroupConfigEntry { enabled: true, config: serde_json::Value::Null },
        ),
        (
            "cleanup".to_string(),
            GroupConfigEntry { enabled: true, config: serde_json::Value::Null },
        ),
    ]);
    let hello = HelloParams {
        rpc_version: CORE_PLUGIN_RPC_VERSION,
        agent_id: "store".into(),
        host: HostContext {
            principal: Some(STORE_PRINCIPAL.into()),
            ..Default::default()
        },
        config: json!({ "pure_store": true }),
        group_configs,
        ..Default::default()
    };
    let timeout = Some(std::time::Duration::from_secs(5));
    let reply_val = peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(hello).unwrap(),
            timeout,
            None,
        )
        .await
        .expect("plugin/hello");
    let reply: HelloReply = serde_json::from_value(reply_val).expect("decode HelloReply");
    assert!(reply.events.iter().any(|e| e.pattern == EVENT_STORE_COMMIT_BEFORE));
    assert!(
        !reply.events.iter().any(|e| e.pattern == EVENT_STORE_COMMIT_AFTER),
        "pure_store must omit cleanup-only store.commit.after callback"
    );
    let report_val = peer
        .call(
            METHOD_FLYWHEEL_CLEANUP,
            serde_json::to_value(CleanupReq::default()).unwrap(),
            timeout,
            None,
        )
        .await
        .expect("flywheel/cleanup RPC must keep working");
    let report: CleanupReport = serde_json::from_value(report_val).expect("decode CleanupReport");
    assert!(!report.has_activity());
    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" }))
        .await
        .expect("shutdown notify");
    drop(peer);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), srv)
        .await
        .expect("server shutdown");
}

const RAW_REVOCATION_TAGS: &[&str] = &[
    "disabled",
    "DISABLED",
    " disabled ",
    " STATUS:SUSPENDED ",
    "ROLE:REVOKED",
    " rbac:denied ",
];

fn overlay_raw_tag_state(
    base: &impromptu_core::StateFn,
    target_id: &str,
    raw_tag: &str,
) -> impromptu_core::StateFn {
    let base = Arc::clone(base);
    let target_key = format!("node:{target_id}");
    let raw_tag = raw_tag.to_string();
    Arc::new(move |key: String| {
        let base = Arc::clone(&base);
        let target_key = target_key.clone();
        let raw_tag = raw_tag.clone();
        Box::pin(async move {
            let mut val = base(key.clone()).await?;
            if key == target_key {
                let tags = val
                    .as_mut()
                    .and_then(|v| v.get_mut("tags"))
                    .and_then(serde_json::Value::as_array_mut)
                    .unwrap_or_else(|| panic!("missing tags array for {target_key}"));
                tags.push(serde_json::Value::String(raw_tag));
            }
            Ok(val)
        })
    })
}

fn ensure_empty_store_members(store: &Store) {
    store
        .backend()
        .ensure_table_spec(&TableSpec {
            name: "store_members".into(),
            primary_key: "principal".into(),
            versioned: true,
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
                ColSpec::new("joined_at_ms", ColType::Int),
                ColSpec::new("updated_at_ms", ColType::Int),
            ],
            indexes: vec![],
        })
        .expect("ensure empty store_members");
}

fn seed_raw_actor(store: &Store, id: &str, tags: &[&str]) {
    store
        .backend()
        .commit_with_meta(
            STORE_PRINCIPAL,
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                owner: STORE_PRINCIPAL.into(),
                body: json!({}),
            }],
            &CommitMeta::default(),
        )
        .expect("seed raw actor node");
}

fn seed_raw_parked_task(store: &Store, id: &str) {
    store
        .backend()
        .commit_with_meta(
            STORE_PRINCIPAL,
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec!["task".into(), "status:blocked".into(), "parked".into()],
                owner: "agent:lead".into(),
                body: json!({ "title": id, "status": "blocked", "unpark_epoch": 1 }),
            }],
            &CommitMeta::default(),
        )
        .expect("seed parked task");
}

fn receipt_put_for(task_id: &str, change: &str, caller: &str) -> [CommitOp; 1] {
    let rec = LandingVerificationReceipt::verified(task_id, change, caller, 2_000).unwrap();
    [build_landing_receipt_put_op(&rec, caller).unwrap()]
}

fn unpark_patch_for(task_id: &str, caller: &str) -> [CommitOp; 1] {
    [CommitOp::PatchNode {
        id: task_id.into(),
        patch: json!({ "unpark_epoch": 2 }),
        actor: caller.into(),
    }]
}

fn human_ctx(
    caller: &str,
    multi_user: bool,
    privilege: CommitPrivilege,
    provenance: Option<CommitProvenance>,
) -> CommitValidateContext {
    CommitValidateContext {
        caller: Caller::raw(caller.to_string()),
        auth: CommitCallerAuth {
            multi_user,
            privilege,
            provenance,
            initiating_principal: Some(caller.to_string()),
        },
        ..Default::default()
    }
}

#[tokio::test]
async fn pure_store_rejects_disabled_and_raw_unnormalized_revocation_tags() {
    let store = in_memory_store();
    seed_store_members(&store);
    seed_raw_actor(&store, "human:alice", &["human", "actor", "role:owner"]);
    seed_raw_actor(&store, "human:bob", &["human", "actor"]);
    seed_raw_actor(&store, "agent:merge-bot", &["agent", "actor"]);
    seed_raw_actor(&store, "agent:lander-1", &["agent", "actor", "role:lander"]);
    seed_raw_actor(&store, "agent:bob--lander", &["agent", "actor", "role:lander"]);
    seed_raw_parked_task(&store, "task-rev");

    let unpark = TaskUnparkValidator::new();
    let receipt = LandingReceiptValidator::new(vec![
        "agent:merge-bot".into(),
        "role:lander".into(),
        "human:bob".into(),
    ])
    .unwrap();

    let base_sf = store.scoped_state_fn(STORE_PRINCIPAL);
    let base_opt = Some(Arc::clone(&base_sf));
    let alice_ctx = human_ctx(
        "human:alice",
        true,
        CommitPrivilege::Owner,
        Some(CommitProvenance::Directive),
    );
    let bob_ctx = human_ctx(
        "human:bob",
        true,
        CommitPrivilege::None,
        Some(CommitProvenance::Request),
    );
    let agent_ctx = |p: &str| CommitValidateContext {
        caller: Caller::raw(p.to_string()),
        auth: CommitCallerAuth {
            multi_user: true,
            ..Default::default()
        },
        ..Default::default()
    };

    // Baseline: every active principal succeeds before injecting a revocation tag.
    unpark
        .validate(&alice_ctx, &[], &unpark_patch_for("task-rev", "human:alice"), &base_opt)
        .await
        .expect("active owner unpark");
    for (ctx, caller) in [
        (&alice_ctx, "human:alice"),
        (&bob_ctx, "human:bob"),
        (&agent_ctx("agent:merge-bot"), "agent:merge-bot"),
        (&agent_ctx("agent:lander-1"), "agent:lander-1"),
        (&agent_ctx("agent:bob--lander"), "agent:bob--lander"),
    ] {
        receipt
            .validate(ctx, &[], &receipt_put_for("task-rev", "rev-1", caller), &base_opt)
            .await
            .unwrap_or_else(|e| panic!("active {caller} receipt should pass: {e}"));
    }

    let mut failures = Vec::new();
    for &raw_tag in RAW_REVOCATION_TAGS {
        let alice_sf = Some(overlay_raw_tag_state(&base_sf, "human:alice", raw_tag));
        let res = unpark
            .validate(&alice_ctx, &[], &unpark_patch_for("task-rev", "human:alice"), &alice_sf)
            .await;
        if !matches!(res, Err(CommitError::PermissionDenied(_))) {
            failures.push(format!("unpark human:alice tag={raw_tag:?}: got {res:?}"));
        }

        for (label, target, ctx, caller) in [
            ("owner caller", "human:alice", alice_ctx.clone(), "human:alice"),
            ("human writer", "human:bob", bob_ctx.clone(), "human:bob"),
            (
                "exact agent writer",
                "agent:merge-bot",
                agent_ctx("agent:merge-bot"),
                "agent:merge-bot",
            ),
            (
                "role agent writer",
                "agent:lander-1",
                agent_ctx("agent:lander-1"),
                "agent:lander-1",
            ),
            (
                "owned writer controller",
                "human:bob",
                agent_ctx("agent:bob--lander"),
                "agent:bob--lander",
            ),
        ] {
            let sf = Some(overlay_raw_tag_state(&base_sf, target, raw_tag));
            let res = receipt
                .validate(&ctx, &[], &receipt_put_for("task-rev", "rev-1", caller), &sf)
                .await;
            if !matches!(res, Err(CommitError::PermissionDenied(_))) {
                failures.push(format!("receipt {label} ({caller}) tag={raw_tag:?}: got {res:?}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "raw/disabled revocation checks failed:\n{}",
        failures.join("\n")
    );
}

#[tokio::test]
async fn pure_store_rejects_default_human_on_multi_user_and_keeps_single_user_parity() {
    let unpark = TaskUnparkValidator::new();
    let receipt_empty = LandingReceiptValidator::new(vec![]).unwrap();
    let receipt_with_owner = LandingReceiptValidator::new(vec![
        "human:owner".into(),
        "agent:owner--lander".into(),
        "human:alice".into(),
    ])
    .unwrap();

    let populated = in_memory_store();
    seed_store_members(&populated);
    seed_raw_parked_task(&populated, "task-mu");
    for p in ["human:owner", "human:OWNER"] {
        seed_raw_actor(&populated, p, &["human", "actor", "role:owner"]);
        populated
            .backend()
            .commit_with_meta(
                STORE_PRINCIPAL,
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(p.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(p.into())),
                        ("role".into(), SqlVal::Text("owner".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                        ("joined_at_ms".into(), SqlVal::Int(1_000)),
                        ("updated_at_ms".into(), SqlVal::Int(1_000)),
                    ]),
                    actor: STORE_PRINCIPAL.into(),
                    silent: false,
                }],
                &CommitMeta::default(),
            )
            .expect("seed default human row");
    }

    let empty_meta_mu = in_memory_store();
    ensure_empty_store_members(&empty_meta_mu);
    empty_meta_mu.set_multi_user(true).expect("enable multi_user");
    seed_raw_parked_task(&empty_meta_mu, "task-mu");
    for p in ["human:owner", "human:OWNER"] {
        seed_raw_actor(&empty_meta_mu, p, &["human", "actor", "role:owner"]);
    }

    let empty_no_meta = in_memory_store();
    ensure_empty_store_members(&empty_no_meta);
    seed_raw_parked_task(&empty_no_meta, "task-mu");
    for p in ["human:owner", "human:OWNER"] {
        seed_raw_actor(&empty_no_meta, p, &["human", "actor", "role:owner"]);
    }

    let populated_sf = Some(populated.scoped_state_fn(STORE_PRINCIPAL));
    let empty_meta_sf = Some(empty_meta_mu.scoped_state_fn(STORE_PRINCIPAL));
    let empty_no_meta_sf = Some(empty_no_meta.scoped_state_fn(STORE_PRINCIPAL));

    let auth_cases = [
        (CommitPrivilege::Owner, Some(CommitProvenance::Directive)),
        (CommitPrivilege::Owner, None),
        (CommitPrivilege::Admin, Some(CommitProvenance::Request)),
        (CommitPrivilege::Admin, None),
        (CommitPrivilege::None, None),
    ];

    let mut failures = Vec::new();
    for (label, sf, auth_mu) in [
        ("populated(auth_mu=true)", &populated_sf, true),
        ("empty_meta_mu(auth_mu=true)", &empty_meta_sf, true),
        ("empty_meta_mu(auth_mu=false)", &empty_meta_sf, false),
        ("empty_no_meta(auth_mu=true)", &empty_no_meta_sf, true),
    ] {
        for caller in ["human:owner", "human:OWNER"] {
            for (priv_tier, prov) in auth_cases {
                let ctx = human_ctx(caller, auth_mu, priv_tier, prov);
                let u = unpark
                    .validate(&ctx, &[], &unpark_patch_for("task-mu", caller), sf)
                    .await;
                if !matches!(u, Err(CommitError::PermissionDenied(_))) {
                    failures.push(format!(
                        "{label} unpark {caller} {priv_tier:?}/{prov:?}: got {u:?}"
                    ));
                }
                let r_empty = receipt_empty
                    .validate(&ctx, &[], &receipt_put_for("task-mu", "rev-1", caller), sf)
                    .await;
                if !matches!(r_empty, Err(CommitError::PermissionDenied(_))) {
                    failures.push(format!(
                        "{label} receipt_empty {caller} {priv_tier:?}/{prov:?}: got {r_empty:?}"
                    ));
                }
                let r_cfg = receipt_with_owner
                    .validate(&ctx, &[], &receipt_put_for("task-mu", "rev-1", caller), sf)
                    .await;
                if !matches!(r_cfg, Err(CommitError::PermissionDenied(_))) {
                    failures.push(format!(
                        "{label} receipt_cfg {caller} {priv_tier:?}/{prov:?}: got {r_cfg:?}"
                    ));
                }
            }
        }
    }

    // state == None with ctx.auth.multi_user == true rejects implicit human:owner (CI) and
    // agent:owner--* even when listed in receipt_writers.
    for caller in ["human:owner", "human:OWNER"] {
        let anon_unpark = [CommitOp::PutNode {
            id: None,
            tags: vec!["task".into()],
            owner: caller.into(),
            body: json!({ "title": "new", "unpark_epoch": 1 }),
        }];
        for (priv_tier, prov) in auth_cases {
            let ctx = human_ctx(caller, true, priv_tier, prov);
            let u = unpark.validate(&ctx, &[], &anon_unpark, &None).await;
            if !matches!(u, Err(CommitError::PermissionDenied(_))) {
                failures.push(format!(
                    "state=None unpark {caller} {priv_tier:?}/{prov:?}: got {u:?}"
                ));
            }
            let r_cfg = receipt_with_owner
                .validate(&ctx, &[], &receipt_put_for("task-mu", "rev-1", caller), &None)
                .await;
            if !matches!(r_cfg, Err(CommitError::PermissionDenied(_))) {
                failures.push(format!(
                    "state=None receipt_cfg {caller} {priv_tier:?}/{prov:?}: got {r_cfg:?}"
                ));
            }
        }
    }
    let owner_agent_ctx = CommitValidateContext {
        caller: Caller::raw("agent:owner--lander"),
        auth: CommitCallerAuth {
            multi_user: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let r_owner_agent = receipt_with_owner
        .validate(
            &owner_agent_ctx,
            &[],
            &receipt_put_for("task-mu", "rev-1", "agent:owner--lander"),
            &None,
        )
        .await;
    if !matches!(r_owner_agent, Err(CommitError::PermissionDenied(_))) {
        failures.push(format!(
            "state=None receipt_cfg agent:owner--lander: got {r_owner_agent:?}"
        ));
    }

    // Positive controls: non-default human:alice still passes on empty-roster MultiUser and
    // state == None when authorized.
    for (priv_tier, prov) in [
        (CommitPrivilege::Owner, Some(CommitProvenance::Directive)),
        (CommitPrivilege::Admin, Some(CommitProvenance::Request)),
    ] {
        let ctx = human_ctx("human:alice", true, priv_tier, prov);
        unpark
            .validate(&ctx, &[], &unpark_patch_for("task-mu", "human:alice"), &empty_meta_sf)
            .await
            .expect("non-default owner/admin unpark on empty-roster multi-user");
        receipt_empty
            .validate(&ctx, &[], &receipt_put_for("task-mu", "rev-1", "human:alice"), &empty_meta_sf)
            .await
            .expect("non-default owner/admin receipt on empty-roster multi-user");
    }
    receipt_with_owner
        .validate(
            &human_ctx("human:alice", true, CommitPrivilege::None, Some(CommitProvenance::Request)),
            &[],
            &receipt_put_for("task-mu", "rev-1", "human:alice"),
            &None,
        )
        .await
        .expect("configured non-default human writer with state=None");

    // SingleUser parity: human:owner stays allowed (absent or active node, unregistered or empty
    // store_members, direct validate including state=None, and ProtectedWrites strict-first retry).
    receipt_with_owner
        .validate(
            &human_ctx("human:owner", false, CommitPrivilege::Owner, None),
            &[],
            &receipt_put_for("task-su", "rev-1", "human:owner"),
            &None,
        )
        .await
        .expect("single-user human:owner with state=None");
    for (register_empty, seed_owner_node) in [
        (false, false),
        (false, true),
        (true, false),
        (true, true),
    ] {
        let su = in_memory_store();
        if register_empty {
            ensure_empty_store_members(&su);
        }
        if seed_owner_node {
            seed_raw_actor(&su, "human:owner", &["human", "actor"]);
        }
        seed_raw_parked_task(&su, "task-su");
        let su_sf = Some(su.scoped_state_fn(STORE_PRINCIPAL));
        let su_ctx = human_ctx("human:owner", false, CommitPrivilege::None, None);
        unpark
            .validate(&su_ctx, &[], &unpark_patch_for("task-su", "human:owner"), &su_sf)
            .await
            .expect("single-user direct unpark");
        receipt_empty
            .validate(&su_ctx, &[], &receipt_put_for("task-su", "rev-1", "human:owner"), &su_sf)
            .await
            .expect("single-user direct receipt");

        su.register_commit_validator(Arc::new(TaskUnparkValidator::new()))
            .unwrap();
        su.register_commit_validator(Arc::new(
            LandingReceiptValidator::new(vec!["human:owner".into()]).unwrap(),
        ))
        .unwrap();
        let owner = Caller::new("human:owner");
        su.commit_as(&owner, &[], &unpark_patch_for("task-su", "human:owner"))
            .expect("single-user commit_as unpark");
        su.commit_as(&owner, &[], &receipt_put_for("task-su", "rev-2", "human:owner"))
            .expect("single-user commit_as receipt");
    }

    assert!(
        failures.is_empty(),
        "multi-user default human checks failed:\n{}",
        failures.join("\n")
    );
}

#[tokio::test]
async fn pure_store_multi_user_owner_and_admin_require_direct_init_without_masking() {
    let unpark = TaskUnparkValidator::new();
    let receipt = LandingReceiptValidator::new(vec!["agent:merge-bot".into()]).unwrap();

    // Branch 1: populated store_members (human:alice = owner, human:carol = admin).
    let populated = in_memory_store();
    seed_store_members(&populated);
    seed_raw_actor(&populated, "human:alice", &["human", "actor"]);
    seed_raw_actor(&populated, "human:carol", &["human", "actor"]);
    seed_raw_parked_task(&populated, "task-di");
    let populated_sf = populated.scoped_state_fn(STORE_PRINCIPAL);
    let populated_opt = Some(Arc::clone(&populated_sf));

    // Branch 2: empty store_members with pre-resolved ctx.auth.privilege (no role tags).
    let empty_auth = in_memory_store();
    ensure_empty_store_members(&empty_auth);
    empty_auth.set_multi_user(true).expect("enable multi_user");
    seed_raw_actor(&empty_auth, "human:alice", &["human", "actor"]);
    seed_raw_actor(&empty_auth, "human:carol", &["human", "actor"]);
    seed_raw_parked_task(&empty_auth, "task-di");
    let empty_auth_opt = Some(empty_auth.scoped_state_fn(STORE_PRINCIPAL));

    // Branch 3: empty store_members with standalone role:owner / role:admin tags and
    // auth.provenance == None, meta.caller_privilege == None.
    let empty_tags = in_memory_store();
    ensure_empty_store_members(&empty_tags);
    empty_tags.set_multi_user(true).expect("enable multi_user");
    seed_raw_actor(&empty_tags, "human:alice", &["human", "actor", "role:owner"]);
    seed_raw_actor(&empty_tags, "human:carol", &["human", "actor", "role:admin"]);
    seed_raw_parked_task(&empty_tags, "task-di");
    let empty_tags_sf = empty_tags.scoped_state_fn(STORE_PRINCIPAL);
    let empty_tags_opt = Some(Arc::clone(&empty_tags_sf));

    let branches = [
        (
            "populated_owner",
            &populated_opt,
            "human:alice",
            "  HUMAN:Alice \t",
            CommitPrivilege::Owner,
            Some(CommitProvenance::Directive),
            Some(CommitPrivilege::Owner),
        ),
        (
            "empty_auth_owner",
            &empty_auth_opt,
            "human:alice",
            "  HUMAN:Alice \t",
            CommitPrivilege::Owner,
            Some(CommitProvenance::Directive),
            Some(CommitPrivilege::Owner),
        ),
        (
            "standalone_tag_owner",
            &empty_tags_opt,
            "human:alice",
            "  HUMAN:Alice \t",
            CommitPrivilege::None,
            None,
            None,
        ),
        (
            "populated_admin",
            &populated_opt,
            "human:carol",
            "  HUMAN:Carol \t",
            CommitPrivilege::Admin,
            Some(CommitProvenance::Request),
            Some(CommitPrivilege::Admin),
        ),
        (
            "empty_auth_admin",
            &empty_auth_opt,
            "human:carol",
            "  HUMAN:Carol \t",
            CommitPrivilege::Admin,
            Some(CommitProvenance::Request),
            Some(CommitPrivilege::Admin),
        ),
        (
            "standalone_tag_admin",
            &empty_tags_opt,
            "human:carol",
            "  HUMAN:Carol \t",
            CommitPrivilege::None,
            None,
            None,
        ),
    ];

    let bad_inits = ["human:bob", "agent:w1", "", "   "];
    let mut failures = Vec::new();
    for (label, sf, caller, caller_ci, privilege, auth_prov, meta_priv) in branches {
        let mk_ctx = |meta_init: Option<&str>, auth_init: Option<&str>| CommitValidateContext {
            caller: Caller::raw(caller.to_string()),
            auth: CommitCallerAuth {
                multi_user: true,
                privilege,
                provenance: auth_prov,
                initiating_principal: auth_init.map(str::to_string),
            },
            meta: CommitMeta {
                provenance: auth_prov,
                caller_privilege: meta_priv,
                initiating_principal: meta_init.map(str::to_string),
                ..Default::default()
            },
            ..Default::default()
        };

        let allowed_pairs = [
            (None, None),
            (Some(caller), None),
            (None, Some(caller)),
            (Some(caller), Some(caller)),
            (Some(caller_ci), None),
            (None, Some(caller_ci)),
            (Some(caller_ci), Some(caller)),
            (Some(caller), Some(caller_ci)),
        ];
        for (meta_init, auth_init) in allowed_pairs {
            let ctx = mk_ctx(meta_init, auth_init);
            let u = unpark
                .validate(&ctx, &[], &unpark_patch_for("task-di", caller), sf)
                .await;
            if u.is_err() {
                failures.push(format!(
                    "{label} allow unpark meta={meta_init:?} auth={auth_init:?}: {u:?}"
                ));
            }
            let r = receipt
                .validate(&ctx, &[], &receipt_put_for("task-di", "rev-1", caller), sf)
                .await;
            if r.is_err() {
                failures.push(format!(
                    "{label} allow receipt meta={meta_init:?} auth={auth_init:?}: {r:?}"
                ));
            }
        }

        for bad in bad_inits {
            for (meta_init, auth_init) in [
                (Some(bad), None),
                (None, Some(bad)),
                (Some(caller), Some(bad)),
                (Some(bad), Some(caller)),
                (Some(bad), Some(bad)),
            ] {
                let ctx = mk_ctx(meta_init, auth_init);
                let u = unpark
                    .validate(&ctx, &[], &unpark_patch_for("task-di", caller), sf)
                    .await;
                if !matches!(u, Err(CommitError::PermissionDenied(_))) {
                    failures.push(format!(
                        "{label} deny unpark meta={meta_init:?} auth={auth_init:?}: {u:?}"
                    ));
                }
                let r = receipt
                    .validate(&ctx, &[], &receipt_put_for("task-di", "rev-1", caller), sf)
                    .await;
                if !matches!(r, Err(CommitError::PermissionDenied(_))) {
                    failures.push(format!(
                        "{label} deny receipt meta={meta_init:?} auth={auth_init:?}: {r:?}"
                    ));
                }
            }
        }
    }

    // SingleUser parity stays unchanged (with and without configured single_user_owner), even when
    // initiating_principal differs or is empty.
    let su = in_memory_store();
    seed_raw_actor(&su, "human:alice", &["human", "actor"]);
    seed_raw_actor(&su, "human:bob", &["human", "actor"]);
    seed_raw_parked_task(&su, "task-su-di");
    let su_opt = Some(su.scoped_state_fn(STORE_PRINCIPAL));
    let su_unpark_owned = TaskUnparkValidator::new().with_single_user_owner(Some("human:alice".into()));
    let su_receipt_owned = LandingReceiptValidator::new(vec![])
        .unwrap()
        .with_single_user_owner(Some("human:alice".into()));
    for (meta_init, auth_init) in [
        (None, None),
        (Some("human:bob"), None),
        (Some("human:alice"), Some("agent:w1")),
        (Some(""), Some("   ")),
    ] {
        let ctx = CommitValidateContext {
            caller: Caller::raw("human:alice"),
            auth: CommitCallerAuth {
                multi_user: false,
                privilege: CommitPrivilege::Owner,
                provenance: None,
                initiating_principal: auth_init.map(str::to_string),
            },
            meta: CommitMeta {
                initiating_principal: meta_init.map(str::to_string),
                ..Default::default()
            },
            ..Default::default()
        };
        unpark
            .validate(&ctx, &[], &unpark_patch_for("task-su-di", "human:alice"), &su_opt)
            .await
            .expect("single-user unpark stays allowed");
        su_unpark_owned
            .validate(&ctx, &[], &unpark_patch_for("task-su-di", "human:alice"), &su_opt)
            .await
            .expect("single-user configured owner unpark stays allowed");
        su_receipt_owned
            .validate(&ctx, &[], &receipt_put_for("task-su-di", "rev-1", "human:alice"), &su_opt)
            .await
            .expect("single-user configured owner receipt stays allowed");
    }
    let su_bob_ctx = human_ctx("human:bob", false, CommitPrivilege::None, None);
    assert!(matches!(
        su_unpark_owned
            .validate(&su_bob_ctx, &[], &unpark_patch_for("task-su-di", "human:bob"), &su_opt)
            .await,
        Err(CommitError::PermissionDenied(_))
    ));

    // Persisted receipts authored by MultiUser Owner or Admin (checked via
    // is_trusted_persisted_receipt_author with default None initiators) keep passing.
    let cfg = FlywheelConfig::from_value(&json!({
        "pure_store": true,
        "landing": { "receipt_writers": ["agent:merge-bot"] }
    }))
    .unwrap();
    for (store, sf, label) in [
        (&populated, &populated_sf, "populated"),
        (&empty_tags, &empty_tags_sf, "standalone_tags"),
    ] {
        for (author, rev) in [("human:alice", "rev-owner"), ("human:carol", "rev-admin")] {
            store
                .backend()
                .commit_with_meta(
                    author,
                    &[],
                    &receipt_put_for("task-di", rev, author),
                    &CommitMeta::default(),
                )
                .expect("seed persisted receipt");
            check_landing_receipt_state(&cfg, "task-di", rev, sf)
                .await
                .unwrap_or_else(|e| {
                    panic!("{label} persisted receipt by {author} should stay trusted: {e}")
                });
        }
    }

    assert!(
        failures.is_empty(),
        "multi-user direct_init checks failed:\n{}",
        failures.join("\n")
    );
}

#[tokio::test]
async fn landing_gate_rejects_malformed_initiating_principal_on_multi_user() {
    let cfg = FlywheelConfig::from_value(&json!({
        "pure_store": true,
        "landing": { "receipt_writers": ["agent:merge-bot"] }
    }))
    .unwrap();
    let gate = LandingGate::new(cfg);

    let populated = in_memory_store();
    seed_store_members(&populated);
    seed_raw_actor(&populated, "human:alice", &["human", "actor"]);
    seed_raw_actor(&populated, "human:carol", &["human", "actor"]);
    seed_raw_actor(&populated, "agent:merge-bot", &["agent", "actor"]);
    let populated_sf = populated.scoped_state_fn(STORE_PRINCIPAL);

    let empty_tags = in_memory_store();
    ensure_empty_store_members(&empty_tags);
    empty_tags.set_multi_user(true).expect("enable multi_user");
    seed_raw_actor(&empty_tags, "human:alice", &["human", "actor", "role:owner"]);
    seed_raw_actor(&empty_tags, "human:carol", &["human", "actor", "role:admin"]);
    let empty_tags_sf = empty_tags.scoped_state_fn(STORE_PRINCIPAL);

    let payload_for = |caller: &str, rev: &str| {
        json!({
            "caller": caller,
            "ops": receipt_put_for("task-lg-init", rev, caller),
        })
    };

    let cases = [
        (
            "populated_owner",
            &populated_sf,
            "human:alice",
            json!({ "multi_user": true, "caller_privilege": "owner", "provenance": "directive" }),
        ),
        (
            "populated_admin",
            &populated_sf,
            "human:carol",
            json!({ "multi_user": true, "caller_privilege": "admin", "provenance": "request" }),
        ),
        ("standalone_owner", &empty_tags_sf, "human:alice", json!({})),
        ("standalone_admin", &empty_tags_sf, "human:carol", json!({})),
    ];

    let mut failures = Vec::new();
    for (label, sf, caller, base_meta) in cases {
        let payload = payload_for(caller, "rev-1");
        let with_init = |val: serde_json::Value| {
            let mut m = base_meta.clone();
            m.as_object_mut()
                .unwrap()
                .insert("initiating_principal".into(), val);
            m
        };

        for bad in [
            json!(""),
            json!("   "),
            json!(123),
            json!(true),
            json!([]),
            json!({}),
            json!("human:bob"),
        ] {
            let res = gate.on_before_with_meta(&payload, &with_init(bad.clone()), sf).await;
            if res.is_ok() {
                failures.push(format!("{label} accepted malformed initiating_principal={bad}"));
            }
        }

        let trimmed_ci = format!("  {}  ", caller.to_ascii_uppercase());
        for (kind, meta) in [
            ("omitted", base_meta.clone()),
            ("null", with_init(serde_json::Value::Null)),
            ("self", with_init(json!(caller))),
            ("self_trimmed_ci", with_init(json!(trimmed_ci))),
        ] {
            if let Err(e) = gate.on_before_with_meta(&payload, &meta, sf).await {
                failures.push(format!("{label} rejected valid initiating_principal ({kind}): {e}"));
            }
        }
    }

    // Configured receipt_writers agent stays allowed with omitted/null initiating_principal and
    // non-untrusted provenance (and still rejected on untrusted_data).
    let bot_payload = payload_for("agent:merge-bot", "rev-bot");
    for meta in [
        json!({ "multi_user": true }),
        json!({ "multi_user": true, "initiating_principal": null }),
        json!({ "multi_user": true, "provenance": "directive" }),
        json!({ "multi_user": true, "provenance": "request", "initiating_principal": null }),
    ] {
        gate.on_before_with_meta(&bot_payload, &meta, &populated_sf)
            .await
            .unwrap_or_else(|e| panic!("agent:merge-bot should stay allowed for {meta}: {e}"));
    }
    assert!(
        gate.on_before_with_meta(
            &bot_payload,
            &json!({ "multi_user": true, "provenance": "untrusted_data" }),
            &populated_sf,
        )
        .await
        .is_err(),
        "agent:merge-bot with untrusted_data provenance must stay rejected"
    );

    assert!(
        failures.is_empty(),
        "LandingGate initiating_principal checks failed:\n{}",
        failures.join("\n")
    );
}

#[tokio::test]
async fn pure_store_caller_privilege_clamp_and_dual_role_tag_fallback() {
    let unpark = TaskUnparkValidator::new();
    let receipt = LandingReceiptValidator::new(vec!["agent:merge-bot".into()]).unwrap();
    let cfg = FlywheelConfig::from_value(&json!({
        "pure_store": true,
        "landing": { "receipt_writers": ["agent:merge-bot"] }
    }))
    .unwrap();
    let gate = LandingGate::new(cfg);

    let populated = in_memory_store();
    seed_store_members(&populated);
    seed_raw_actor(&populated, "human:alice", &["human", "actor"]);
    seed_raw_actor(&populated, "human:carol", &["human", "actor"]);
    seed_raw_actor(&populated, "human:bob", &["human", "actor"]);
    seed_raw_parked_task(&populated, "task-cp");
    let populated_opt = Some(populated.scoped_state_fn(STORE_PRINCIPAL));

    let empty_auth = in_memory_store();
    ensure_empty_store_members(&empty_auth);
    empty_auth.set_multi_user(true).expect("enable multi_user");
    seed_raw_actor(&empty_auth, "human:alice", &["human", "actor"]);
    seed_raw_actor(&empty_auth, "human:carol", &["human", "actor"]);
    seed_raw_actor(&empty_auth, "human:bob", &["human", "actor"]);
    seed_raw_parked_task(&empty_auth, "task-cp");
    let empty_auth_opt = Some(empty_auth.scoped_state_fn(STORE_PRINCIPAL));

    let (dir, req) = (Some(CommitProvenance::Directive), Some(CommitProvenance::Request));
    let (own, adm, none) = (CommitPrivilege::Owner, CommitPrivilege::Admin, CommitPrivilege::None);
    let mut failures = Vec::new();
    let check_both = |failures: &mut Vec<String>,
                      label: &str,
                      expect_ok: bool,
                      u: Result<(), CommitError>,
                      r: Result<(), CommitError>| {
        for (kind, res) in [("unpark", u), ("receipt", r)] {
            if expect_ok {
                if res.is_err() {
                    failures.push(format!("{label} {kind} expected Ok, got {res:?}"));
                }
            } else if !matches!(res, Err(CommitError::PermissionDenied(_))) {
                failures.push(format!("{label} {kind} expected PermissionDenied, got {res:?}"));
            }
        }
    };

    for (branch, sf) in [("populated", &populated_opt), ("empty_auth", &empty_auth_opt)] {
        let cases = [
            // Request-provenance Admin clamping and non-widening.
            ("admin_req_none", "human:carol", adm, req, req, Some(none), false),
            ("admin_req_admin", "human:carol", adm, req, req, Some(adm), true),
            ("admin_req_unclamped", "human:carol", adm, req, req, None, true),
            ("admin_req_owner_cap", "human:carol", adm, req, req, Some(own), true),
            ("admin_meta_req_none", "human:carol", adm, dir, req, Some(none), false),
            ("admin_dir_none", "human:carol", adm, dir, dir, Some(none), false),
            ("admin_dir_admin", "human:carol", adm, dir, dir, Some(adm), true),
            // Owner clamping across Directive and Request.
            ("owner_dir_none", "human:alice", own, dir, dir, Some(none), false),
            ("owner_dir_admin", "human:alice", own, dir, dir, Some(adm), true),
            ("owner_dir_owner", "human:alice", own, dir, dir, Some(own), true),
            ("owner_dir_unclamped", "human:alice", own, dir, dir, None, true),
            ("owner_req_admin", "human:alice", own, req, req, Some(adm), false),
            ("owner_req_owner", "human:alice", own, req, req, Some(own), false),
            ("owner_req_none", "human:alice", own, req, req, Some(none), false),
            ("owner_req_unclamped", "human:alice", own, req, req, None, false),
            // Member / None callers are never widened by meta.caller_privilege.
            ("member_req_owner_cap", "human:bob", none, req, req, Some(own), false),
            ("member_req_admin_cap", "human:bob", none, req, req, Some(adm), false),
            ("member_dir_owner_cap", "human:bob", none, dir, dir, Some(own), false),
            ("member_dir_admin_cap", "human:bob", none, dir, dir, Some(adm), false),
        ];
        for (name, caller, auth_priv, auth_prov, meta_prov, meta_priv, expect_ok) in cases {
            let ctx = CommitValidateContext {
                caller: Caller::raw(caller.to_string()),
                auth: CommitCallerAuth {
                    multi_user: true,
                    privilege: auth_priv,
                    provenance: auth_prov,
                    initiating_principal: Some(caller.to_string()),
                },
                meta: CommitMeta {
                    provenance: meta_prov,
                    caller_privilege: meta_priv,
                    initiating_principal: Some(caller.to_string()),
                    ..Default::default()
                },
                ..Default::default()
            };
            let u = unpark.validate(&ctx, &[], &unpark_patch_for("task-cp", caller), sf).await;
            let r = receipt
                .validate(&ctx, &[], &receipt_put_for("task-cp", "rev-cp", caller), sf)
                .await;
            check_both(&mut failures, &format!("{branch}/{name}"), expect_ok, u, r);
        }
    }

    // Empty store_members standalone tag fallback with store:meta { multi_user: true }.
    let empty_tags = in_memory_store();
    ensure_empty_store_members(&empty_tags);
    empty_tags
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some("store:meta".into()),
                tags: vec!["kind:policy".into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({ "multi_user": true }),
            }],
        )
        .expect("seed store:meta multi_user=true");
    seed_raw_actor(&empty_tags, "human:dual", &["human", "actor", "role:owner", "role:admin"]);
    seed_raw_actor(&empty_tags, "human:carol", &["human", "actor", "role:admin"]);
    seed_raw_actor(&empty_tags, "human:bob", &["human", "actor"]);
    seed_raw_parked_task(&empty_tags, "task-cp");
    let empty_tags_sf = empty_tags.scoped_state_fn(STORE_PRINCIPAL);
    let empty_tags_opt = Some(Arc::clone(&empty_tags_sf));

    let tag_cases = [
        ("dual_req_direct", "human:dual", req, Some("human:dual"), false),
        ("dual_req_no_init", "human:dual", req, None, false),
        ("dual_dir_direct", "human:dual", dir, Some("human:dual"), true),
        ("dual_none_direct", "human:dual", None, Some("human:dual"), true),
        ("dual_none_no_init", "human:dual", None, None, true),
        ("dual_dir_bad_init", "human:dual", dir, Some("human:bob"), false),
        ("admin_only_req_direct", "human:carol", req, Some("human:carol"), true),
        ("admin_only_req_no_init", "human:carol", req, None, true),
        ("admin_only_req_bad_init", "human:carol", req, Some("human:bob"), false),
        ("admin_only_dir_direct", "human:carol", dir, Some("human:carol"), true),
    ];
    for (name, caller, meta_prov, init, expect_ok) in tag_cases {
        for auth_mu in [false, true] {
            let ctx = CommitValidateContext {
                caller: Caller::raw(caller.to_string()),
                auth: CommitCallerAuth {
                    multi_user: auth_mu,
                    privilege: CommitPrivilege::None,
                    provenance: None,
                    initiating_principal: None,
                },
                meta: CommitMeta {
                    provenance: meta_prov,
                    caller_privilege: None,
                    initiating_principal: init.map(str::to_string),
                    ..Default::default()
                },
                ..Default::default()
            };
            let u = unpark
                .validate(&ctx, &[], &unpark_patch_for("task-cp", caller), &empty_tags_opt)
                .await;
            let r = receipt
                .validate(&ctx, &[], &receipt_put_for("task-cp", "rev-tag", caller), &empty_tags_opt)
                .await;
            check_both(&mut failures, &format!("tags/{name}/mu={auth_mu}"), expect_ok, u, r);
        }

        // OOP LandingGate meta adapter with multi_user omitted (relies on store:meta).
        let mut meta_map = serde_json::Map::new();
        if let Some(p) = meta_prov {
            meta_map.insert("provenance".into(), json!(p.as_str()));
        }
        if let Some(i) = init {
            meta_map.insert("initiating_principal".into(), json!(i));
        }
        let payload = json!({
            "caller": caller,
            "ops": receipt_put_for("task-cp", "rev-oop", caller),
        });
        let res = gate
            .on_before_with_meta(&payload, &serde_json::Value::Object(meta_map), &empty_tags_sf)
            .await;
        if expect_ok != res.is_ok() {
            failures.push(format!("oop/{name} expect_ok={expect_ok}, got {res:?}"));
        }
    }

    // StoreHooks end-to-end: active Admin under Request succeeds when caller_privilege is None
    // and is denied when caller_privilege is Some(None) (both with and without an explicit
    // CommitAuthResolver).
    let carol = Caller::new("human:carol");
    let clamped_req = CommitMeta {
        provenance: Some(CommitProvenance::Request),
        caller_privilege: Some(CommitPrivilege::None),
        ..Default::default()
    };
    let unclamped_req = CommitMeta {
        provenance: Some(CommitProvenance::Request),
        caller_privilege: None,
        ..Default::default()
    };
    for with_resolver in [false, true] {
        let store = in_memory_store();
        seed_store_members(&store);
        seed_raw_actor(&store, "human:carol", &["human", "actor"]);
        seed_raw_parked_task(&store, "task-hook");
        if with_resolver {
            store
                .mutate_hook_context(|hctx| {
                    hctx.extensions.insert(impromptu_store::CommitAuthResolver::new(|_, p| {
                        Ok(Some(CommitCallerAuth {
                            multi_user: true,
                            privilege: if p == "human:carol" {
                                CommitPrivilege::Admin
                            } else {
                                CommitPrivilege::None
                            },
                            provenance: Some(CommitProvenance::Request),
                            initiating_principal: Some(p.to_string()),
                        }))
                    }));
                    Ok(())
                })
                .unwrap();
        }
        store.register_commit_validator(Arc::new(TaskUnparkValidator::new())).unwrap();
        let denied = store.commit_with_meta(
            &carol,
            &[],
            &unpark_patch_for("task-hook", "human:carol"),
            clamped_req.clone(),
        );
        if !matches!(denied, Err(CommitError::PermissionDenied(_))) {
            failures.push(format!(
                "hooks/resolver={with_resolver} clamped expected PermissionDenied, got {denied:?}"
            ));
        }
        let allowed = store.commit_with_meta(
            &carol,
            &[],
            &unpark_patch_for("task-hook", "human:carol"),
            unclamped_req.clone(),
        );
        if allowed.is_err() {
            failures.push(format!(
                "hooks/resolver={with_resolver} unclamped expected Ok, got {allowed:?}"
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "caller_privilege clamp / dual-role checks failed:\n{}",
        failures.join("\n")
    );
}

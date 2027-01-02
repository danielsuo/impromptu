//! Adversarial raw-commit parity tests for `DiffPolicy` as a `CommitValidator` across
//! `Memory`, `Sqlite` (OOP `impromptu-store`), `Postgres` (`FakePgDriver`), and optional live
//! PostgreSQL (`IMP_TEST_POSTGRES_URL`).

#[path = "../../../state/postgres/tests/support/mod.rs"]
mod pg_support;

use impromptu_core::matches_event;
use impromptu_core::state::{
    Caller, ColSpec, ColType, CommitError, CommitMeta, CommitOp, CommitProvenance, CommitResult,
    Handle, Precondition, SqlVal, StoreBackend, StoreRead, StoreReadResult, StoreSubscription,
    TableSchema, TableSpec, OMITTED_ACTOR,
};
use impromptu_diff::{
    diff_commit_validator, DiffGraphSchemas, DiffPolicy, DIFF_POLICY_VALIDATOR_NAME,
};
use impromptu_store::{
    CommitValidateContext, CoreSchemaProvider, MemoryBackend, ProtectedWrites,
    ProtectedWritesRules, RpcStoreBackend, Store, StoreHooks, StoreOpenParams,
    EVENT_STORE_COMMIT_BEFORE,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

const FAKE_PG_DSN: &str = "postgres://imp:imp@127.0.0.1:5432/imp?sslmode=disable";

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

/// Test-only bridge wrapping OOP SQLite `RpcStoreBackend` so local `StoreHooks` runs
/// `CommitValidator`s without double-stamping `PutNode.owner` ahead of the child server.
struct SqliteRpcBridge {
    inner: Arc<RpcStoreBackend>,
}

impl StoreBackend for SqliteRpcBridge {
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
        let caller = infer_op_caller(ops).unwrap_or_else(|| "human:owner".to_string());
        let rewritten = strip_put_owner_for_rpc(ops);
        self.inner
            .commit_with_meta(&caller, preconditions, &rewritten, &CommitMeta::default())
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        let rewritten = strip_put_owner_for_rpc(ops);
        self.inner
            .commit_with_meta(caller, preconditions, &rewritten, meta)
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
}

struct BackendCase {
    name: &'static str,
    store: Store,
    inproc_pw: bool,
    _tmp: Option<TempDir>,
}

fn open_cases(tag: &str, strict_author_resolve: bool) -> Vec<BackendCase> {
    let mut out = Vec::new();
    let wrap = |name: &'static str,
                backend: Arc<dyn StoreBackend>,
                inproc_pw: bool,
                tmp: Option<TempDir>| {
        let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
            mutable_tag_prefixes: vec!["diff:".into(), "change:".into()],
            store_mutable_tag_prefixes: vec!["diff:".into(), "change:".into()],
            ..Default::default()
        });
        let hooks =
            StoreHooks::with_default_policy(format!("diff-{name}"), Arc::clone(&backend), pw)
                .expect("StoreHooks");
        let store = Store::from_backend_unhooked(backend).with_hooks(hooks);
        let before = count_before_hooks(&store);
        store
            .register_schema_provider(&CoreSchemaProvider(DiffGraphSchemas))
            .expect("register diff schemas");
        if strict_author_resolve {
            store
                .register_commit_validator(Arc::new(
                    DiffPolicy::default().with_require_author_or_reviewer_resolve(true),
                ))
                .expect("register strict DiffPolicy");
        } else {
            store
                .register_commit_validator(diff_commit_validator())
                .expect("register DiffPolicy");
            assert!(Arc::ptr_eq(&diff_commit_validator(), &diff_commit_validator()));
            if !store.has_commit_validator(DIFF_POLICY_VALIDATOR_NAME) {
                store
                    .register_commit_validator(diff_commit_validator())
                    .expect("idempotent register DiffPolicy");
            }
        }
        assert!(store.has_commit_validator(DIFF_POLICY_VALIDATOR_NAME));
        assert_eq!(count_before_hooks(&store), before, "{name}: zero extra .before hooks");
        BackendCase { name, store, inproc_pw, _tmp: tmp }
    };

    out.push(wrap("memory", Arc::new(MemoryBackend::new()), true, None));

    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("diff.db");
    if strict_author_resolve {
        impromptu_store::seed_store_owner_path(&db_path, "human:owner_alice").expect("seed sqlite owner");
    }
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
    out.push(wrap(
        "sqlite",
        Arc::new(SqliteRpcBridge { inner: Arc::new(rpc) }),
        false,
        Some(tmp),
    ));

    let fake_pg = pg_support::open_fake_backend(Arc::new(pg_support::FakePgDriver::new()), FAKE_PG_DSN)
        .expect("open fake pg");
    out.push(wrap("postgres_fake", fake_pg, true, None));

    if let Some((_s, live_pg)) = pg_support::open_live_store_if_configured(tag) {
        out.push(wrap("postgres_live", live_pg, true, None));
    }
    out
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

fn comment_body(kind: &str, status: &str, author: &str) -> serde_json::Value {
    json!({
        "change_key": "ck1",
        "kind": kind,
        "status": status,
        "publish_state": "local_draft",
        "anchor": { "kind": "change", "rev_id": "r1", "snapshot_hash": "sha256:s1" },
        "body": "Check this invariant.",
        "author": {
            "id": author,
            "display_name": author,
            "principal": format!("human:{author}"),
            "kind": "human"
        }
    })
}

fn comment_tags(kind: &str, status: &str) -> Vec<String> {
    vec![
        "diff_comment".into(),
        "change:ck1".into(),
        format!("diff:kind:{kind}"),
        "diff:author:human".into(),
        "diff:publish:local_draft".into(),
        format!("status:{status}"),
    ]
}

fn resolve_ops(cid: &str, actor: &str) -> Vec<CommitOp> {
    vec![
        CommitOp::RemoveTags {
            id: cid.into(),
            tags: vec!["status:open".into()],
            actor: actor.into(),
        },
        CommitOp::AddTags {
            id: cid.into(),
            tags: vec!["status:resolved".into()],
            actor: actor.into(),
        },
        CommitOp::PatchNode {
            id: cid.into(),
            patch: json!({ "status": "resolved" }),
            actor: actor.into(),
        },
    ]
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

#[test]
fn diff_policy_raw_commit_bypass_control_and_unhooked_noop() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let unhooked = Store::from_backend_unhooked(Arc::clone(&backend));
    assert!(
        unhooked.register_commit_validator(diff_commit_validator()).is_err(),
        "unhooked store rejects direct commit validator registration"
    );
    assert!(!unhooked.has_commit_validator(DIFF_POLICY_VALIDATOR_NAME));

    // Without DiffPolicy registered, raw commits with mutable diff:/change: bypass the veto.
    let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
        mutable_tag_prefixes: vec!["diff:".into(), "change:".into()],
        store_mutable_tag_prefixes: vec!["diff:".into(), "change:".into()],
        ..Default::default()
    });
    let hooks = StoreHooks::with_default_policy("raw-ctrl", Arc::clone(&backend), pw).unwrap();
    let raw_store = Store::from_backend_unhooked(backend).with_hooks(hooks);
    let bob = Caller::new("human:bob");
    let worker = Caller::agent("worker").unwrap();
    raw_store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::PutNode {
                id: Some("dc-ctrl".into()),
                tags: comment_tags("action", "open"),
                owner: bob.principal.clone(),
                body: comment_body("action", "open", "bob"),
            }],
        )
        .unwrap();
    raw_store
        .commit_as(&worker, &[], &resolve_ops("dc-ctrl", &worker.principal))
        .expect("baseline without DiffPolicy allows raw non-human resolve");

    // Missing StateFn fails closed on existing-node operations.
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let vctx = CommitValidateContext {
        caller: worker.clone(),
        ..Default::default()
    };
    let err = rt
        .block_on(diff_commit_validator().validate(
            &vctx,
            &[],
            &resolve_ops("dc-ctrl", &worker.principal),
            &None,
        ))
        .unwrap_err();
    assert!(matches!(err, CommitError::Backend(_)), "{err:?}");
}

#[test]
fn diff_policy_commit_validator_parity_across_backends() {
    for case in open_cases("diff_policy", false) {
        let name = case.name;
        let store = &case.store;
        eprintln!("[diff/policy_test] running backend={name}");
        let alice = Caller::new("human:alice");
        let bob = Caller::new("human:bob");
        let alice_agent = Caller::agent("alice--rev").unwrap();
        let bob_agent = Caller::agent("bob--rev").unwrap();
        let worker = Caller::agent("worker").unwrap();

        for (agent, owner_id) in [(&alice_agent, "alice"), (&bob_agent, "bob")] {
            store
                .commit_as(
                    agent,
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(agent.principal.clone()),
                            tags: vec!["actor".into(), "agent".into()],
                            owner: agent.principal.clone(),
                            body: json!({}),
                        },
                        CommitOp::PutEdge {
                            actor: agent.principal.clone(),
                            src: agent.principal.clone(),
                            dst: Handle::Human(owner_id.into()),
                            kind: Some("owned_by".into()),
                        },
                    ],
                )
                .expect(name);
        }

        // Seed action and note comments authored by human:bob.
        for kind in ["action", "note"] {
            store
                .commit_as(
                    &bob,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(format!("dc-{kind}")),
                        tags: comment_tags(kind, "open"),
                        owner: bob.principal.clone(),
                        body: comment_body(kind, "open", "bob"),
                    }],
                )
                .expect(name);
        }

        // Non-human cannot resolve human action comment (including unnormalized STATUS:RESOLVED).
        let err = store
            .commit_as(&bob_agent, &[], &resolve_ops("dc-action", &bob_agent.principal))
            .unwrap_err();
        assert!(
            matches!(err, CommitError::PermissionDenied(ref m) if m.contains("diff_policy:")),
            "{name}: {err:?}"
        );
        let unnorm_err = store
            .commit_as(
                &worker,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: "dc-action".into(),
                        tags: vec!["STATUS:OPEN".into()],
                        actor: worker.principal.clone(),
                    },
                    CommitOp::AddTags {
                        id: "dc-action".into(),
                        tags: vec!["STATUS:RESOLVED".into()],
                        actor: worker.principal.clone(),
                    },
                    CommitOp::PatchNode {
                        id: "dc-action".into(),
                        patch: json!({ "status": "resolved" }),
                        actor: worker.principal.clone(),
                    },
                ],
            )
            .unwrap_err();
        assert!(
            matches!(unnorm_err, CommitError::PermissionDenied(ref m) if m.contains("diff_policy:")),
            "{name}: {unnorm_err:?}"
        );

        // Untrusted human provenance cannot resolve a human action comment.
        let untrusted_err = store
            .commit_with_meta(
                &alice,
                &[],
                &resolve_ops("dc-action", &alice.principal),
                CommitMeta {
                    provenance: Some(CommitProvenance::UntrustedData),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(
            matches!(untrusted_err, CommitError::PermissionDenied(ref m) if m.contains("diff_policy:")),
            "{name}: {untrusted_err:?}"
        );

        // Controller-aware cross-user veto: alice's agent cannot resolve bob's note; bob's can.
        let cross_err = store
            .commit_as(&alice_agent, &[], &resolve_ops("dc-note", &alice_agent.principal))
            .unwrap_err();
        assert!(
            matches!(cross_err, CommitError::PermissionDenied(ref m) if m.contains("diff_policy:")),
            "{name}: {cross_err:?}"
        );
        store
            .commit_as(&bob_agent, &[], &resolve_ops("dc-note", &bob_agent.principal))
            .expect(name);

        // Privileged diff:*/change:* tags stay protected even with diff:/change: mutable.
        let strip_change = store
            .commit_as(
                &worker,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: "dc-action".into(),
                        tags: vec!["change:ck1".into()],
                        actor: worker.principal.clone(),
                    },
                    CommitOp::AddTags {
                        id: "dc-action".into(),
                        tags: vec!["change:ck2".into()],
                        actor: worker.principal.clone(),
                    },
                ],
            )
            .unwrap_err();
        assert!(
            matches!(strip_change, CommitError::PermissionDenied(ref m) if m.contains("diff_policy:")),
            "{name}: {strip_change:?}"
        );

        // Remove-and-re-add laundering of human-sourced diff:publish:* is rejected.
        let launder = store
            .commit_as(
                &worker,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: "dc-action".into(),
                        tags: vec!["diff:publish:local_draft".into()],
                        actor: worker.principal.clone(),
                    },
                    CommitOp::AddTags {
                        id: "dc-action".into(),
                        tags: vec!["diff:publish:local_draft".into()],
                        actor: worker.principal.clone(),
                    },
                ],
            )
            .unwrap_err();
        assert!(
            matches!(launder, CommitError::PermissionDenied(ref m) if m.contains("diff_policy:")),
            "{name}: {launder:?}"
        );

        // Non-diff node with human-sourced change:* cannot be stripped via non-empty PutNode.
        store
            .commit_as(
                &bob,
                &[],
                &[CommitOp::PutNode {
                    id: Some("task-1".into()),
                    tags: vec!["task".into(), "change:ck1".into(), "diff:pin".into()],
                    owner: bob.principal.clone(),
                    body: json!({ "title": "t" }),
                }],
            )
            .expect(name);
        let drop_put = store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::PutNode {
                    id: Some("task-1".into()),
                    tags: vec!["task".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "title": "t2" }),
                }],
            )
            .unwrap_err();
        assert!(
            matches!(drop_put, CommitError::PermissionDenied(ref m) if m.contains("diff_policy:")),
            "{name}: {drop_put:?}"
        );
        // Empty PutNode.tags preserves existing tags and succeeds.
        store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::PutNode {
                    id: Some("task-1".into()),
                    tags: Vec::new(),
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "title": "t3" }),
                }],
            )
            .expect(name);
        assert!(store.node_get("task-1").unwrap().unwrap().has_tag("change:ck1"));

        // PatchNode-after-DeleteNode resets deleted/tags/body and still validates pre-resolved create.
        let del_patch = store
            .commit_as(
                &worker,
                &[Precondition::NodeVersion {
                    id: "dc-dp".into(),
                    expected: 0,
                }],
                &[
                    CommitOp::PutNode {
                        id: Some("dc-dp".into()),
                        tags: vec!["note".into()],
                        owner: worker.principal.clone(),
                        body: json!({}),
                    },
                    CommitOp::DeleteNode {
                        id: "dc-dp".into(),
                        actor: worker.principal.clone(),
                    },
                    CommitOp::PatchNode {
                        id: "dc-dp".into(),
                        patch: comment_body("action", "resolved", "bob"),
                        actor: worker.principal.clone(),
                    },
                    CommitOp::AddTags {
                        id: "dc-dp".into(),
                        tags: comment_tags("action", "resolved"),
                        actor: worker.principal.clone(),
                    },
                ],
            )
            .unwrap_err();
        assert!(
            matches!(del_patch, CommitError::PermissionDenied(ref m) if m.contains("diff_policy:")),
            "{name}: {del_patch:?}"
        );

        // diff_review single-value diff:role:* rotation is permitted when diff: is mutable.
        if case.inproc_pw {
            store
                .commit_as(
                    &bob,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("dr-1".into()),
                        tags: vec![
                            "diff_review".into(),
                            "change:ck1".into(),
                            "diff:provider:git".into(),
                            "diff:role:incoming".into(),
                            "status:open".into(),
                        ],
                        owner: bob.principal.clone(),
                        body: json!({
                            "change_key": "ck1",
                            "synced_at_ms": 1000,
                            "review": {
                                "change_ref": "git:main...feat",
                                "provider": "git",
                                "latest_rev": "r1"
                            }
                        }),
                    }],
                )
                .expect(name);
            store
                .commit_as(
                    &worker,
                    &[],
                    &[
                        CommitOp::RemoveTags {
                            id: "dr-1".into(),
                            tags: vec!["diff:role:incoming".into()],
                            actor: worker.principal.clone(),
                        },
                        CommitOp::AddTags {
                            id: "dr-1".into(),
                            tags: vec!["diff:role:cc".into()],
                            actor: worker.principal.clone(),
                        },
                    ],
                )
                .expect(name);
            let strip_role = store
                .commit_as(
                    &worker,
                    &[],
                    &[CommitOp::RemoveTags {
                        id: "dr-1".into(),
                        tags: vec!["diff:provider:git".into()],
                        actor: worker.principal.clone(),
                    }],
                )
                .unwrap_err();
            assert!(
                matches!(strip_role, CommitError::PermissionDenied(ref m) if m.contains("diff_policy:")),
                "{name}: {strip_role:?}"
            );
        }

        // Trusted human can resolve action comment.
        store
            .commit_as(&alice, &[], &resolve_ops("dc-action", &alice.principal))
            .expect(name);
    }
}

#[test]
fn diff_policy_strict_author_or_admin_multi_user_parity() {
    for case in open_cases("diff_strict", true) {
        let name = case.name;
        let store = &case.store;
        eprintln!("[diff/policy_test] strict backend={name}");
        let owner = Caller::new("human:owner_alice");
        let admin = Caller::new("human:carol");
        let bob = Caller::new("human:bob");
        let dave = Caller::new("human:dave");

        store
            .backend()
            .ensure_table_spec(&store_members_spec())
            .expect(name);
        let seed_caller = if case.inproc_pw { Caller::store() } else { owner.clone() };
        let sa = seed_caller.principal.as_str();
        store
            .commit_as(
                &seed_caller,
                &[],
                &[
                    member_put(sa, "human:owner_alice", "owner", "active"),
                    member_put(sa, "human:carol", "admin", "active"),
                    member_put(sa, "human:bob", "member", "active"),
                    member_put(sa, "human:dave", "member", "active"),
                ],
            )
            .expect(name);

        for cid in ["dc-s1", "dc-s2"] {
            store
                .commit_as(
                    &bob,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(cid.into()),
                        tags: comment_tags("action", "open"),
                        owner: bob.principal.clone(),
                        body: comment_body("action", "open", "bob"),
                    }],
                )
                .expect(name);
        }

        // Unrelated Member dave cannot resolve bob's comment.
        let dave_err = store
            .commit_as(&dave, &[], &resolve_ops("dc-s1", &dave.principal))
            .unwrap_err();
        assert!(
            matches!(dave_err, CommitError::PermissionDenied(ref m) if m.contains("diff_policy:")),
            "{name}: {dave_err:?}"
        );

        // MultiUser Admin carol (whose store_members provenance is Request) can resolve via
        // resolved ctx.auth.privilege.
        store
            .commit_as(&admin, &[], &resolve_ops("dc-s1", &admin.principal))
            .expect(name);

        // Author bob can resolve his own comment.
        store
            .commit_as(&bob, &[], &resolve_ops("dc-s2", &bob.principal))
            .expect(name);
    }
}

#[test]
fn diff_policy_empty_roster_request_fallback_rejects_owner_tag() {
    use impromptu_core::state::{CommitCallerAuth, CommitPrivilege, STORE_PRINCIPAL};
    use impromptu_store::hooks::store_read_state_fn;
    use impromptu_store::CommitValidator;

    let make_store = |_multi_user: bool| {
        let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        backend.ensure_table_spec(&store_members_spec()).unwrap();
        let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
            mutable_tag_prefixes: vec!["diff:".into(), "change:".into()],
            store_mutable_tag_prefixes: vec!["diff:".into(), "change:".into()],
            ..Default::default()
        });
        let hooks =
            StoreHooks::with_default_policy("diff-empty-roster", Arc::clone(&backend), pw)
                .unwrap();
        let store = Store::from_backend_unhooked(backend).with_hooks(hooks);
        store.register_schema_provider(&CoreSchemaProvider(DiffGraphSchemas)).unwrap();
        store
            .register_commit_validator(Arc::new(
                DiffPolicy::default().with_require_author_or_reviewer_resolve(true),
            ))
            .unwrap();
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("human:alice".into()),
                        tags: vec!["human".into(), "role:owner".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:dual".into()),
                        tags: vec!["human".into(), "role:owner".into(), "role:admin".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:carol".into()),
                        tags: vec!["human".into(), "role:admin".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                ],
            )
            .unwrap();
        store
    };
    let seed_comment = |store: &Store, cid: &str| {
        store
            .commit_as(
                &Caller::new("human:bob"),
                &[],
                &[CommitOp::PutNode {
                    id: Some(cid.into()),
                    tags: comment_tags("action", "open"),
                    owner: "human:bob".into(),
                    body: comment_body("action", "open", "bob"),
                }],
            )
            .unwrap();
    };

    let req = Some(CommitProvenance::Request);
    let dir = Some(CommitProvenance::Directive);
    let validator = DiffPolicy::default().with_require_author_or_reviewer_resolve(true);
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();

    for multi_user in [true, false] {
        let store = make_store(multi_user);
        seed_comment(&store, "dc-direct");
        let sf = Some(store_read_state_fn(Arc::clone(store.backend()), STORE_PRINCIPAL));
        let run_direct = |who: &str,
                          auth_prov: Option<CommitProvenance>,
                          meta_prov: Option<CommitProvenance>,
                          cap: Option<CommitPrivilege>| {
            let vctx = CommitValidateContext {
                caller: Caller::new(who),
                auth: CommitCallerAuth {
                    privilege: CommitPrivilege::None,
                    provenance: auth_prov,
                    initiating_principal: None,
                },
                meta: CommitMeta {
                    provenance: meta_prov,
                    caller_privilege: cap,
                    ..Default::default()
                },
                ..Default::default()
            };
            rt.block_on(validator.validate(&vctx, &[], &resolve_ops("dc-direct", who), &sf))
        };

        // Direct validator: role:owner and dual role:owner + role:admin denied under Request
        // (in either auth or meta provenance), allowed under Directive/None.
        for who in ["human:alice", "human:dual"] {
            for (ap, mp) in [(None, req), (req, None), (req, req)] {
                let err = run_direct(who, ap, mp, None).unwrap_err();
                assert!(
                    matches!(err, CommitError::PermissionDenied(ref m) if m.contains("diff_policy:")),
                    "mu={multi_user} direct {who} ({ap:?}, {mp:?}): {err:?}"
                );
            }
            for prov in [dir, None] {
                run_direct(who, None, prov, None)
                    .unwrap_or_else(|e| panic!("mu={multi_user} direct {who} {prov:?}: {e:?}"));
            }
        }
        run_direct("human:carol", None, req, None)
            .unwrap_or_else(|e| panic!("mu={multi_user} direct carol req+None: {e:?}"));
        let carol_clamped =
            run_direct("human:carol", None, req, Some(CommitPrivilege::None)).unwrap_err();
        assert!(
            matches!(carol_clamped, CommitError::PermissionDenied(ref m) if m.contains("diff_policy:")),
            "mu={multi_user} direct carol clamped: {carol_clamped:?}"
        );

        // Store::commit_with_meta (empty store_members, no resolver).
        for (idx, (who, prov, cap, want_ok)) in [
            ("human:alice", req, None, false),
            ("human:dual", req, None, false),
            ("human:alice", dir, None, true),
            ("human:alice", None, None, true),
            ("human:dual", dir, None, true),
            ("human:dual", None, None, true),
            ("human:carol", req, None, true),
            ("human:carol", req, Some(CommitPrivilege::None), false),
        ]
        .into_iter()
        .enumerate()
        {
            let cid = format!("dc-e2e-{idx}");
            seed_comment(&store, &cid);
            let res = store.commit_with_meta(
                &Caller::new(who),
                &[],
                &resolve_ops(&cid, who),
                CommitMeta { provenance: prov, caller_privilege: cap, ..Default::default() },
            );
            if want_ok {
                res.unwrap_or_else(|e| {
                    panic!("mu={multi_user} e2e {who} {prov:?} {cap:?}: {e:?}")
                });
            } else {
                assert!(
                    matches!(res, Err(CommitError::PermissionDenied(ref m)) if m.contains("diff_policy:")),
                    "mu={multi_user} e2e {who} {prov:?} {cap:?}: {res:?}"
                );
            }
        }

        // ADR 0001: unrostered human:owner fails closed at S = 0.
        if !multi_user {
            for (tag, prov, cap) in [
                ("req-none", req, None),
                ("req-clamp", req, Some(CommitPrivilege::None)),
                ("dir", dir, None),
                ("none", None, None),
            ] {
                let cid = format!("dc-su-owner-{tag}");
                seed_comment(&store, &cid);
                let err = store
                    .commit_with_meta(
                        &Caller::human_owner(),
                        &[],
                        &resolve_ops(&cid, "human:owner"),
                        CommitMeta { provenance: prov, caller_privilege: cap, ..Default::default() },
                    )
                    .expect_err("unrostered human:owner must fail closed at S = 0");
                assert!(matches!(err, CommitError::PermissionDenied(_)), "S=0 human:owner {tag}: {err:?}");
            }
        }
    }
}

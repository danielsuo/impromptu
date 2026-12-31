//! Adversarial raw-commit parity tests for `ViewsPolicy` as a `CommitValidator` and
//! `views_protected_writes_rules()` across `Memory`, `Sqlite` (OOP `impromptu-store`),
//! `Postgres` (`FakePgDriver`), and optional live PostgreSQL (`IMP_TEST_POSTGRES_URL`).

#[path = "../../../state/postgres/tests/support/mod.rs"]
mod pg_support;

use impromptu_core::matches_event;
use impromptu_core::state::{
    Caller, CommitError, CommitMeta, CommitOp, CommitProvenance, CommitResult, Handle,
    Precondition, StoreBackend, StoreRead, StoreReadResult, StoreSubscription, TableSchema,
    TableSpec, OMITTED_ACTOR,
};
use impromptu_store::{
    CommitValidateContext, CoreSchemaProvider, MemoryBackend, ProtectedWrites, RpcStoreBackend,
    Store, StoreHooks, StoreOpenParams, EVENT_STORE_COMMIT_BEFORE,
};
use impromptu_views::{
    views_commit_validator, ViewsSchemaProvider,
    views_protected_writes_rules, DataOwnershipSpec, SharedSourceKind, SharedSourceRef, SizeSlot,
    ViewBrowserTrust, ViewClassSaveReq, ViewOrigin, ViewParadigm, ViewTrustRing, ViewsConfig,
    ViewsEngine, NODE_KIND_VIEW_CLASS, TAG_PREFIX_VIEW, TAG_PREFIX_VIEW_ORPHANED,
    VIEWS_POLICY_VALIDATOR_NAME,
};
use serde_json::json;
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
    store: Arc<Store>,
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

fn open_cases(tag: &str) -> Vec<BackendCase> {
    let mut out = Vec::new();
    let wrap = |name: &'static str,
                backend: Arc<dyn StoreBackend>,
                supports_store_caller: bool,
                tmp: Option<TempDir>| {
        let pw = ProtectedWrites::default().with_rules(views_protected_writes_rules());
        let hooks =
            StoreHooks::with_default_policy(format!("views-{name}"), Arc::clone(&backend), pw)
                .expect("StoreHooks");
        let store = Arc::new(Store::from_backend_unhooked(backend).with_hooks(hooks));
        let before = count_before_hooks(&store);
        store
            .update_protected_writes(|pw| pw.extend_rules(views_protected_writes_rules()))
            .expect("extend views protected writes rules");
        store
            .register_schema_provider(&CoreSchemaProvider(ViewsSchemaProvider))
            .expect("register views schemas");
        store
            .register_commit_validator(views_commit_validator())
            .expect("register ViewsPolicy");
        if !store.has_commit_validator(VIEWS_POLICY_VALIDATOR_NAME) {
            store
                .register_commit_validator(views_commit_validator())
                .expect("idempotent register ViewsPolicy");
        }
        assert!(store.has_commit_validator(VIEWS_POLICY_VALIDATOR_NAME));
        assert_eq!(count_before_hooks(&store), before, "{name}: zero extra .before hooks");
        BackendCase { name, store, supports_store_caller, _tmp: tmp }
    };

    out.push(wrap("memory", Arc::new(MemoryBackend::new()), true, None));

    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("views.db");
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

fn save_req(slug: &str, tainted: bool) -> ViewClassSaveReq {
    ViewClassSaveReq {
        store: None,
        slug: slug.into(),
        title: format!("View {slug}"),
        description: Some("Task count".into()),
        icon: Some("eye".into()),
        origin: Some(ViewOrigin::User),
        plugin: None,
        paradigm: Some(ViewParadigm::ImpViewV1),
        spec: json!({
            "v": 1,
            "id": slug,
            "title": format!("View {slug}"),
            "layout": "stack",
            "sources": {
                "tasks": { "read": { "Nodes": { "tags": ["task"], "limit": 20 } } }
            },
            "atoms": [{
                "kind": "metric_chip",
                "source": "tasks",
                "agg": "count",
                "label": "Tasks",
                "unit": "tasks",
                "explain": "Count of task nodes.",
                "empty_label": "No tasks"
            }]
        }),
        params_schema: None,
        param_migrations: None,
        capabilities: None,
        data_ownership: Some(DataOwnershipSpec {
            shared_reads: vec![SharedSourceRef {
                kind: SharedSourceKind::Nodes,
                tags: Some(vec!["task".into()]),
                table: None,
                edge_kind: None,
                path: None,
                endpoint: None,
                store_id: None,
                description: None,
            }],
            owned_data: None,
            ephemeral_keys: None,
        }),
        federated_store_badge: None,
        supported_surfaces: None,
        default_size_slot: Some(SizeSlot::Md),
        tainted: Some(tainted),
        deprecated: None,
        approve_widening: None,
        summary: None,
        expected_version: None,
    }
}

#[test]
fn views_protected_writes_rules_and_raw_bypass_control() {
    let rules = views_protected_writes_rules();
    assert!(rules.mutable_tag_prefixes.is_empty());
    assert_eq!(
        rules.store_mutable_tag_prefixes,
        vec![
            TAG_PREFIX_VIEW.to_string(),
            TAG_PREFIX_VIEW_ORPHANED.to_string(),
        ]
    );

    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let unhooked = Store::from_backend_unhooked(Arc::clone(&backend));
    assert!(!unhooked.hooks().is_some_and(|h| h.has_schema_registry()));
    assert!(!unhooked.has_commit_validator(VIEWS_POLICY_VALIDATOR_NAME));

    // Without ViewsPolicy registered, raw PatchNode clears tainted on a view_class.
    let raw_store = Arc::new(Store::from_backend(backend));
    raw_store
        .update_protected_writes(|pw| pw.extend_rules(views_protected_writes_rules()))
        .unwrap();
    raw_store
        .register_schema_provider(&CoreSchemaProvider(ViewsSchemaProvider))
        .unwrap();
    let eng = ViewsEngine::new(raw_store.clone());
    let human = Caller::new("human:alice");
    let agent = Caller::agent("worker").unwrap();
    let saved = eng
        .class_save(&human, &ViewsConfig::default(), None, &save_req("ctrl_v", true))
        .unwrap();
    raw_store
        .commit_as(
            &agent,
            &[],
            &[CommitOp::PatchNode {
                id: saved.record.class.id.clone(),
                patch: json!({ "tainted": false }),
                actor: agent.principal.clone(),
            }],
        )
        .expect("baseline without ViewsPolicy allows raw tainted clear");

    // Missing StateFn fails closed on existing-node operations.
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let err = rt
        .block_on(views_commit_validator().validate(
            &CommitValidateContext {
                caller: agent.clone(),
                ..Default::default()
            },
            &[],
            &[CommitOp::PatchNode {
                id: saved.record.class.id,
                patch: json!({ "tainted": false }),
                actor: agent.principal,
            }],
            &None,
        ))
        .unwrap_err();
    assert!(matches!(err, CommitError::Backend(_)), "{err:?}");
}

#[test]
fn views_policy_commit_validator_parity_across_backends() {
    for case in open_cases("views_policy") {
        let name = case.name;
        let store = &case.store;
        eprintln!("[views/policy_test] running backend={name}");
        let eng = ViewsEngine::new(store.clone());
        let human = Caller::new("human:alice");
        let agent = Caller::agent("worker").unwrap();

        let saved = eng
            .class_save(&human, &ViewsConfig::default(), None, &save_req("ops_card", true))
            .expect(name);
        let cid = saved.record.class.id.clone();

        // Raw PatchNode cannot escalate ring, trust, granted_manifest, clear tainted, or trash/delete.
        let mut widened = saved.record.class.granted_manifest.clone();
        widened.writes.get_or_insert_with(Vec::new).push("task".into());
        for (label, patch) in [
            ("ring", json!({ "ring": ViewTrustRing::Ring1a, "trust": ViewBrowserTrust::FirstParty })),
            ("trust", json!({ "trust": ViewBrowserTrust::FirstParty })),
            ("tainted", json!({ "tainted": false })),
            ("granted_manifest", json!({ "granted_manifest": widened })),
        ] {
            let err = store
                .commit_as(
                    &agent,
                    &[],
                    &[CommitOp::PatchNode {
                        id: cid.clone(),
                        patch,
                        actor: agent.principal.clone(),
                    }],
                )
                .unwrap_err();
            assert!(
                matches!(err, CommitError::PermissionDenied(ref m) if m.contains("views_policy:")),
                "{name}/{label}: {err:?}"
            );
        }

        // Non-human cannot transition view_class to trashed or delete even its own view_class.
        let trash_err = store
            .commit_as(
                &agent,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: cid.clone(),
                        tags: vec!["status:active".into()],
                        actor: agent.principal.clone(),
                    },
                    CommitOp::AddTags {
                        id: cid.clone(),
                        tags: vec!["status:trashed".into()],
                        actor: agent.principal.clone(),
                    },
                    CommitOp::PatchNode {
                        id: cid.clone(),
                        patch: json!({ "lifecycle": "trashed" }),
                        actor: agent.principal.clone(),
                    },
                ],
            )
            .unwrap_err();
        assert!(
            matches!(trash_err, CommitError::PermissionDenied(ref m) if m.contains("views_policy:")),
            "{name}: {trash_err:?}"
        );

        let own = eng
            .class_save(&agent, &ViewsConfig::default(), None, &save_req("agent_card", false))
            .expect(name);
        let del_err = store
            .commit_as(
                &agent,
                &[],
                &[CommitOp::DeleteNode {
                    id: own.record.class.id.clone(),
                    actor: agent.principal.clone(),
                }],
            )
            .unwrap_err();
        assert!(
            matches!(del_err, CommitError::PermissionDenied(ref m) if m.contains("views_policy:")),
            "{name}: {del_err:?}"
        );

        // Empty PutNode.tags preserves view_class tags and still blocks escalation.
        let mut esc_body = saved.record.class.clone();
        esc_body.ring = ViewTrustRing::Ring1a;
        esc_body.trust = ViewBrowserTrust::FirstParty;
        let empty_put_err = store
            .commit_as(
                &agent,
                &[],
                &[CommitOp::PutNode {
                    id: Some(cid.clone()),
                    tags: Vec::new(),
                    owner: OMITTED_ACTOR.into(),
                    body: serde_json::to_value(&esc_body).unwrap(),
                }],
            )
            .unwrap_err();
        assert!(
            matches!(empty_put_err, CommitError::PermissionDenied(ref m) if m.contains("views_policy:")),
            "{name}: {empty_put_err:?}"
        );

        // Untrusted human provenance cannot escalate or clear tainted.
        let untrusted_err = store
            .commit_with_meta(
                &human,
                &[],
                &[CommitOp::PatchNode {
                    id: cid.clone(),
                    patch: json!({ "tainted": false }),
                    actor: human.principal.clone(),
                }],
                CommitMeta {
                    provenance: Some(CommitProvenance::UntrustedData),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(
            matches!(untrusted_err, CommitError::PermissionDenied(ref m) if m.contains("views_policy:")),
            "{name}: {untrusted_err:?}"
        );

        // Fresh create via unnormalized VIEW_CLASS tag and PatchNode-after-DeleteNode cannot
        // self-escalate to Ring1a / FirstParty.
        let mut fresh_esc = esc_body.clone();
        fresh_esc.id = "view_class:forged".into();
        fresh_esc.slug = "forged".into();
        let dp_err = store
            .commit_as(
                &agent,
                &[Precondition::NodeVersion {
                    id: "view_class:forged".into(),
                    expected: 0,
                }],
                &[
                    CommitOp::PutNode {
                        id: Some("view_class:forged".into()),
                        tags: vec!["note".into()],
                        owner: agent.principal.clone(),
                        body: json!({}),
                    },
                    CommitOp::DeleteNode {
                        id: "view_class:forged".into(),
                        actor: agent.principal.clone(),
                    },
                    CommitOp::PatchNode {
                        id: "view_class:forged".into(),
                        patch: serde_json::to_value(&fresh_esc).unwrap(),
                        actor: agent.principal.clone(),
                    },
                    CommitOp::AddTags {
                        id: "view_class:forged".into(),
                        tags: vec![
                            NODE_KIND_VIEW_CLASS.to_ascii_uppercase(),
                            "STATUS:ACTIVE".into(),
                        ],
                        actor: agent.principal.clone(),
                    },
                ],
            )
            .unwrap_err();
        assert!(
            matches!(dp_err, CommitError::PermissionDenied(ref m) if m.contains("views_policy:")),
            "{name}: {dp_err:?}"
        );

        // Non-views edges remain permitted when ViewsPolicy runs inside ProtectedWrites.
        store
            .commit_as(
                &human,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("note-1".into()),
                        tags: vec![
                            "note".into(),
                            "view:class:ops_card".into(),
                            "view_data_orphaned:ops_card".into(),
                        ],
                        owner: human.principal.clone(),
                        body: json!({ "text": "hi" }),
                    },
                    CommitOp::PutEdge {
                        actor: human.principal.clone(),
                        src: "note-1".into(),
                        dst: Handle::Human("alice".into()),
                        kind: Some("mentions".into()),
                    },
                ],
            )
            .expect(name);

        // agent:* cannot strip human-sourced view: or view_data_orphaned: tags.
        for tag in ["view:class:ops_card", "view_data_orphaned:ops_card"] {
            let err = store
                .commit_as(
                    &agent,
                    &[],
                    &[CommitOp::RemoveTags {
                        id: "note-1".into(),
                        tags: vec![tag.into()],
                        actor: agent.principal.clone(),
                    }],
                )
                .unwrap_err();
            assert!(matches!(err, CommitError::PermissionDenied(_)), "{name}/{tag}: {err:?}");
        }

        // store CAN clear human-sourced view: and view_data_orphaned: via store_mutable_tag_prefixes.
        if case.supports_store_caller {
            store
                .commit_as(
                    &Caller::store(),
                    &[],
                    &[CommitOp::RemoveTags {
                        id: "note-1".into(),
                        tags: vec![
                            "view:class:ops_card".into(),
                            "view_data_orphaned:ops_card".into(),
                        ],
                        actor: "store".into(),
                    }],
                )
                .expect(name);
            let n = store.node_get("note-1").unwrap().unwrap();
            assert!(!n.has_tag("view:class:ops_card"));
            assert!(!n.has_tag("view_data_orphaned:ops_card"));
        }
    }
}

#[test]
fn view_class_promoted_from_create_preserve_immutable_and_deleted_recreate() {
    use impromptu_core::state::TypedNode;
    use impromptu_views::{ViewCapabilityManifest, ViewClassBody};

    let human = Caller::new("human:alice");
    let agent = Caller::agent("worker").unwrap();
    let cfg = ViewsConfig::default();
    let uri = "imp-store://0123456789abcdef0123456789abcdef/node/vc_ops_prom@v2";
    let other_uri = "imp-store://fedcba9876543210fedcba9876543210/node/vc_ops_prom@v9";

    for case in open_cases("promoted_from") {
        let name = case.name;
        let store = &case.store;
        let eng = ViewsEngine::new(store.clone());

        // Seed a template view_class via ViewsEngine (unpromoted: promoted_from omitted in JSON).
        let tpl = eng
            .class_save(&human, &cfg, None, &save_req("tpl_prom", false))
            .unwrap_or_else(|e| panic!("{name}: seed template: {e}"));
        let tpl_node = store.node_get(&tpl.record.class.id).unwrap().unwrap();
        assert!(
            tpl_node.body.get("promoted_from").is_none(),
            "{name}: unpromoted view_class must omit promoted_from"
        );

        // Retroactively adding promoted_from to an existing unpromoted class fails even for human.
        let add_err = store
            .commit_as(
                &human,
                &[],
                &[CommitOp::PatchNode {
                    id: tpl.record.class.id.clone(),
                    patch: json!({ "promoted_from": uri }),
                    actor: human.principal.clone(),
                }],
            )
            .expect_err("retroactive promoted_from must fail");
        assert!(add_err.to_string().contains("promoted_from"), "{name}: {add_err}");

        // Empty promoted_from on create fails NonEmptyString schema validation.
        let mut bad_body = tpl_node.body.clone();
        bad_body["id"] = json!("vc_ops_prom");
        bad_body["slug"] = json!("ops_prom");
        bad_body["promoted_from"] = json!("");
        let empty_err = store
            .commit_as(
                &agent,
                &[Precondition::NodeVersion { id: "vc_ops_prom".into(), expected: 0 }],
                &[CommitOp::PutNode {
                    id: Some("vc_ops_prom".into()),
                    tags: vec![
                        NODE_KIND_VIEW_CLASS.into(),
                        "status:active".into(),
                        "view:slug:ops_prom".into(),
                    ],
                    owner: agent.principal.clone(),
                    body: bad_body,
                }],
            )
            .expect_err("empty promoted_from must fail");
        assert!(empty_err.to_string().contains("promoted_from"), "{name}: {empty_err}");

        // Fresh create with promoted_from (sandboxed, non-human caller, clamped manifest) succeeds
        // and round-trips through ViewClassBody::from_node.
        let mut prom_body = tpl_node.body.clone();
        prom_body["id"] = json!("vc_ops_prom");
        prom_body["slug"] = json!("ops_prom");
        prom_body["ring"] = json!("ring3a");
        prom_body["trust"] = json!("sandboxed");
        prom_body["tainted"] = json!(false);
        prom_body["capabilities"] = json!({ "capabilities": ["ui.read"] });
        prom_body["granted_manifest"] = json!({ "capabilities": ["ui.read"] });
        prom_body["promoted_from"] = json!(uri);
        store
            .commit_as(
                &agent,
                &[Precondition::NodeVersion { id: "vc_ops_prom".into(), expected: 0 }],
                &[CommitOp::PutNode {
                    id: Some("vc_ops_prom".into()),
                    tags: vec![
                        NODE_KIND_VIEW_CLASS.into(),
                        "status:active".into(),
                        "view:slug:ops_prom".into(),
                    ],
                    owner: agent.principal.clone(),
                    body: prom_body,
                }],
            )
            .unwrap_or_else(|e| panic!("{name}: create promoted view_class: {e}"));
        let created = store.node_get("vc_ops_prom").unwrap().unwrap();
        let parsed = ViewClassBody::from_node(&created)
            .unwrap_or_else(|e| panic!("{name}: deserialize promoted view_class: {e}"));
        assert_eq!(parsed.id, "vc_ops_prom");
        assert_eq!(created.body["promoted_from"], json!(uri));

        // Normal update via ViewsEngine::class_save preserves promoted_from.
        let mut upd = save_req("ops_prom", false);
        upd.title = "Updated Promoted View".into();
        let saved_upd = eng
            .class_save(&human, &cfg, None, &upd)
            .unwrap_or_else(|e| panic!("{name}: update promoted view_class: {e}"));
        assert_eq!(saved_upd.record.class.title, "Updated Promoted View");
        let after_upd = store.node_get("vc_ops_prom").unwrap().unwrap();
        assert_eq!(after_upd.body["promoted_from"], json!(uri), "{name}: preserved on save");

        // Staged capability-widening update also preserves promoted_from.
        let mut stage_req = save_req("ops_prom", false);
        stage_req.title = "Staged Promoted View".into();
        stage_req.capabilities = Some(ViewCapabilityManifest {
            capabilities: vec!["ui.read".into(), "state.write:notes".into()],
            ..Default::default()
        });
        let staged = eng
            .class_save(&agent, &cfg, None, &stage_req)
            .unwrap_or_else(|e| panic!("{name}: stage promoted view_class: {e}"));
        assert!(staged.staged_for_approval, "{name}: expected staged widening");
        let after_stage = store.node_get("vc_ops_prom").unwrap().unwrap();
        assert_eq!(after_stage.body["promoted_from"], json!(uri), "{name}: preserved on stage");

        // Mutating or clearing promoted_from fails for agent, human, and store (privileged).
        let mut callers = vec![agent.clone(), human.clone()];
        if case.supports_store_caller {
            callers.push(Caller::store());
        }
        for caller in &callers {
            for patch_val in [json!(other_uri), json!(null)] {
                let err = store
                    .commit_as(
                        caller,
                        &[],
                        &[CommitOp::PatchNode {
                            id: "vc_ops_prom".into(),
                            patch: json!({ "promoted_from": patch_val }),
                            actor: caller.principal.clone(),
                        }],
                    )
                    .expect_err("promoted_from mutation must fail");
                assert!(
                    err.to_string().contains("promoted_from"),
                    "{name}/{}/{patch_val}: {err}",
                    caller.principal
                );
            }
        }

        // Transitioning to deleted (preserving promoted_from) then clean v1 recreate resets it.
        let mut del_body = after_stage.body.clone();
        del_body["lifecycle"] = json!("deleted");
        store
            .commit_as(
                &human,
                &[],
                &[CommitOp::PutNode {
                    id: Some("vc_ops_prom".into()),
                    tags: vec![NODE_KIND_VIEW_CLASS.into(), "status:deleted".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: del_body,
                }],
            )
            .unwrap_or_else(|e| panic!("{name}: mark deleted: {e}"));
        let recreated = eng
            .class_save(&human, &cfg, None, &save_req("ops_prom", false))
            .unwrap_or_else(|e| panic!("{name}: deleted_recreate: {e}"));
        assert_eq!(recreated.record.class.class_version, 1);
        let after_recreate = store.node_get("vc_ops_prom").unwrap().unwrap();
        assert!(
            after_recreate.body.get("promoted_from").is_none(),
            "{name}: deleted_recreate must reset promoted_from"
        );
    }
}

#[test]
fn view_overlay_presents_policy_crud_and_validator_fail_closed() {
    use impromptu_views::validate::{
        validate_view_spec, Collector, FORBIDDEN_OVERLAY_KEYS, FORBIDDEN_OVERLAY_TAGS,
        FORBIDDEN_OVERLAY_TAG_NAMESPACES,
    };
    use impromptu_views::{
        view_overlay_node_id, ViewOverlayDeleteReq, ViewOverlayDisplay, ViewOverlayListReq,
        ViewOverlaySaveReq, EDGE_KIND_PRESENTS, NODE_KIND_VIEW_OVERLAY,
    };

    let manifest = include_str!("../plugin.toml");
    assert!(manifest.contains("\"presents\""), "plugin.toml must declare presents in owns_edges");

    let human = Caller::new("human:alice");
    let cfg = ViewsConfig::default();

    for case in open_cases("view_overlay_presents") {
        let name = case.name;
        let store = &case.store;
        let eng = ViewsEngine::new(store.clone());

        let cls = eng
            .class_save(&human, &cfg, None, &save_req("ov_board", false))
            .unwrap_or_else(|e| panic!("{name}: class_save: {e}"));
        let vid = cls.record.class.id.clone();

        // Seed canonical task (v1 -> v2), scoped task, and private cos.draft.
        store
            .commit_as(
                &human,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("task-1005".into()),
                        tags: vec!["task".into(), "status:in_progress".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "title": "Canonical title", "status": "in_progress" }),
                    },
                    CommitOp::PutNode {
                        id: Some("task-scoped".into()),
                        tags: vec!["task".into(), "scope_id:alpha".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "title": "Scoped", "scope_id": "alpha" }),
                    },
                    CommitOp::PutNode {
                        id: Some("cos:draft:alpha:d1".into()),
                        tags: vec!["cos.draft".into(), "scope_id:alpha".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "preview_summary": "Secret draft" }),
                    },
                ],
            )
            .unwrap_or_else(|e| panic!("{name}: seed: {e}"));
        store
            .commit_as(
                &human,
                &[Precondition::NodeVersion { id: "task-1005".into(), expected: 1 }],
                &[CommitOp::PatchNode {
                    id: "task-1005".into(),
                    actor: OMITTED_ACTOR.into(),
                    patch: json!({ "summary": "v2" }),
                }],
            )
            .unwrap_or_else(|e| panic!("{name}: bump task: {e}"));

        // source_rev != canonical.version rejected (both stale < and skewed >).
        for bad_rev in [1_u64, 3_u64] {
            let err = eng.overlay_save(
                &human,
                &ViewOverlaySaveReq {
                    store: None,
                    view_id: vid.clone(),
                    instance_id: None,
                    target_ref: "task-1005".into(),
                    source_rev: bad_rev,
                    display: ViewOverlayDisplay {
                        title_override: Some("Friendly".into()),
                        ..Default::default()
                    },
                    generated_by: Some("agent:lead".into()),
                    expected_version: None,
                },
            );
            assert!(err.is_err(), "{name}: source_rev={bad_rev} must be rejected");
        }

        // Valid overlay_save writes view_overlay node + presents edge.
        let saved = eng
            .overlay_save(
                &human,
                &ViewOverlaySaveReq {
                    store: None,
                    view_id: vid.clone(),
                    instance_id: None,
                    target_ref: "task-1005".into(),
                    source_rev: 2,
                    display: ViewOverlayDisplay {
                        title_override: Some("Friendly title".into()),
                        summary: Some("Short summary".into()),
                        bullets: Some(vec!["Point A".into()]),
                        group_key: Some("today".into()),
                        sort_rank: Some(1),
                        visual: None,
                    },
                    generated_by: Some("agent:lead".into()),
                    expected_version: None,
                },
            )
            .unwrap_or_else(|e| panic!("{name}: overlay_save: {e}"));
        let expected_id = view_overlay_node_id(&vid, None, "task-1005");
        assert_eq!(saved.item.overlay.id, expected_id);
        assert!(saved.created);
        let listed = eng
            .overlay_list(&ViewOverlayListReq {
                store: None,
                view_id: vid.clone(),
                instance_id: None,
                target_ref: None,
                include_orphaned: None,
                limit: None,
            })
            .unwrap_or_else(|e| panic!("{name}: overlay_list: {e}"));
        assert_eq!(listed.overlays.len(), 1);
        let edges = store.edge_list_kind(Some(&expected_id), None, Some(EDGE_KIND_PRESENTS)).unwrap();
        assert_eq!(edges.len(), 1, "{name}: expected 1 presents edge");

        let base_body = store.node_get(&expected_id).unwrap().unwrap().body;
        let base_tags = vec![
            NODE_KIND_VIEW_OVERLAY.to_string(),
            format!("view:class:{vid}"),
            "status:active".to_string(),
        ];

        // Reject missing Precondition::NodeVersion on canonical target.
        let no_cas = store.commit_as(
            &human,
            &[],
            &[CommitOp::PutNode {
                id: Some(expected_id.clone()),
                tags: base_tags.clone(),
                owner: OMITTED_ACTOR.into(),
                body: base_body.clone(),
            }],
        );
        assert!(no_cas.is_err(), "{name}: missing target NodeVersion CAS must fail");

        // Reject every forbidden key: top-level, nested inside display, and via PatchNode.
        for key in FORBIDDEN_OVERLAY_KEYS {
            let mut top = base_body.clone();
            top[key] = json!("done");
            assert!(
                store
                    .commit_as(
                        &human,
                        &[Precondition::NodeVersion { id: "task-1005".into(), expected: 2 }],
                        &[CommitOp::PutNode {
                            id: Some(expected_id.clone()),
                            tags: base_tags.clone(),
                            owner: OMITTED_ACTOR.into(),
                            body: top,
                        }],
                    )
                    .is_err(),
                "{name}: top-level forbidden key '{key}' must be rejected"
            );

            let mut nested = base_body.clone();
            nested["display"][key] = json!("done");
            assert!(
                store
                    .commit_as(
                        &human,
                        &[Precondition::NodeVersion { id: "task-1005".into(), expected: 2 }],
                        &[CommitOp::PutNode {
                            id: Some(expected_id.clone()),
                            tags: base_tags.clone(),
                            owner: OMITTED_ACTOR.into(),
                            body: nested,
                        }],
                    )
                    .is_err(),
                "{name}: nested display.{key} must be rejected"
            );

            assert!(
                store
                    .commit_as(
                        &human,
                        &[Precondition::NodeVersion { id: "task-1005".into(), expected: 2 }],
                        &[CommitOp::PatchNode {
                            id: expected_id.clone(),
                            actor: OMITTED_ACTOR.into(),
                            patch: json!({ "display": { (*key): "done" } }),
                        }],
                    )
                    .is_err(),
                "{name}: PatchNode injecting display.{key} must be rejected"
            );
        }

        // Reject every forbidden tag on PutNode and AddTags.
        let mut bad_tags: Vec<String> = FORBIDDEN_OVERLAY_TAGS.iter().map(|s| (*s).to_string()).collect();
        for ns in FORBIDDEN_OVERLAY_TAG_NAMESPACES {
            bad_tags.push(format!("{ns}:x"));
        }
        bad_tags.push("cos.draft".into());
        bad_tags.push("status:done".into());
        for bt in &bad_tags {
            let mut tags = base_tags.clone();
            tags.push(bt.clone());
            assert!(
                store
                    .commit_as(
                        &human,
                        &[Precondition::NodeVersion { id: "task-1005".into(), expected: 2 }],
                        &[CommitOp::PutNode {
                            id: Some(expected_id.clone()),
                            tags,
                            owner: OMITTED_ACTOR.into(),
                            body: base_body.clone(),
                        }],
                    )
                    .is_err(),
                "{name}: PutNode forbidden tag '{bt}' must be rejected"
            );
            assert!(
                store
                    .commit_as(
                        &human,
                        &[],
                        &[CommitOp::AddTags {
                            id: expected_id.clone(),
                            actor: OMITTED_ACTOR.into(),
                            tags: vec![bt.clone()],
                        }],
                    )
                    .is_err(),
                "{name}: AddTags forbidden tag '{bt}' must be rejected"
            );
        }

        // Reject view_overlay -> view_overlay chains.
        let chain_err = eng.overlay_save(
            &human,
            &ViewOverlaySaveReq {
                store: None,
                view_id: vid.clone(),
                instance_id: None,
                target_ref: expected_id.clone(),
                source_rev: 1,
                display: ViewOverlayDisplay { title_override: Some("Chain".into()), ..Default::default() },
                generated_by: None,
                expected_version: None,
            },
        );
        assert!(chain_err.is_err(), "{name}: overlay->overlay chain must be rejected");
        assert!(
            store
                .commit_as(
                    &human,
                    &[],
                    &[CommitOp::PutEdge {
                        actor: OMITTED_ACTOR.into(),
                        src: expected_id.clone(),
                        dst: Handle::Node(expected_id.clone()),
                        kind: Some(EDGE_KIND_PRESENTS.into()),
                    }],
                )
                .is_err(),
            "{name}: presents edge to view_overlay must be rejected"
        );

        // Reject standalone presents edge from non-overlay src, missing src, or diverging dst.
        for (bad_src, bad_dst, label) in [
            ("task-1005", "task-scoped", "non-overlay src"),
            ("view_overlay:missing", "task-1005", "missing src"),
            (expected_id.as_str(), "task-scoped", "dst diverging from body.ref"),
        ] {
            assert!(
                store
                    .commit_as(
                        &human,
                        &[],
                        &[CommitOp::PutEdge {
                            actor: OMITTED_ACTOR.into(),
                            src: bad_src.into(),
                            dst: Handle::Node(bad_dst.into()),
                            kind: Some(EDGE_KIND_PRESENTS.into()),
                        }],
                    )
                    .is_err(),
                "{name}: presents edge ({label}) must be rejected"
            );
        }

        // Reject shared persisted overlay over sender_and_assignee_only cos.draft and paired inbox nodes.
        store
            .commit_as(
                &human,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("inb-draft-ref".into()),
                        tags: vec!["inbox".into(), "status:pending".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "target_ref": "node:cos:draft:alpha:d1" }),
                    },
                    CommitOp::PutNode {
                        id: Some("inb-draft-id".into()),
                        tags: vec!["inbox".into(), "status:pending".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "draft_id": "cos:draft:alpha:d1" }),
                    },
                    CommitOp::PutNode {
                        id: Some("inb-draft-meta-id".into()),
                        tags: vec!["inbox".into(), "status:pending".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "metadata": { "draft_id": "node:cos:draft:alpha:d1" } }),
                    },
                    CommitOp::PutNode {
                        id: Some("inb-draft-meta-kind".into()),
                        tags: vec!["inbox".into(), "status:pending".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "metadata": { "subject_kind": "cos.draft" } }),
                    },
                ],
            )
            .unwrap_or_else(|e| panic!("{name}: seed draft-linked inbox: {e}"));
        for restricted_id in [
            "cos:draft:alpha:d1",
            "inb-draft-ref",
            "inb-draft-id",
            "inb-draft-meta-id",
            "inb-draft-meta-kind",
        ] {
            let draft_err = eng.overlay_save(
                &human,
                &ViewOverlaySaveReq {
                    store: None,
                    view_id: vid.clone(),
                    instance_id: None,
                    target_ref: restricted_id.into(),
                    source_rev: 1,
                    display: ViewOverlayDisplay { title_override: Some("Leak".into()), ..Default::default() },
                    generated_by: None,
                    expected_version: None,
                },
            );
            assert!(draft_err.is_err(), "{name}: {restricted_id} overlay must be rejected");
        }

        // Reject scope_id mismatch on raw PutNode.
        let scoped_id = view_overlay_node_id(&vid, None, "task-scoped");
        let mut scoped_body = base_body.clone();
        scoped_body["id"] = json!(scoped_id);
        scoped_body["ref"] = json!("task-scoped");
        scoped_body["source_rev"] = json!(1);
        let mut wrong_scope_tags = base_tags.clone();
        wrong_scope_tags.push("scope_id:beta".into());
        assert!(
            store
                .commit_as(
                    &human,
                    &[Precondition::NodeVersion { id: "task-scoped".into(), expected: 1 }],
                    &[CommitOp::PutNode {
                        id: Some(scoped_id),
                        tags: wrong_scope_tags,
                        owner: OMITTED_ACTOR.into(),
                        body: scoped_body,
                    }],
                )
                .is_err(),
            "{name}: mismatched scope_id overlay must be rejected"
        );

        // Delete removes overlay cleanly.
        eng.overlay_delete(
            &human,
            &ViewOverlayDeleteReq {
                store: None,
                view_id: vid.clone(),
                overlay_id: expected_id.clone(),
                expected_version: Some(1),
            },
        )
        .unwrap_or_else(|e| panic!("{name}: overlay_delete: {e}"));
    }

    // ViewSpec validator parity for presents + binding.
    let valid = json!({
        "v": 1,
        "id": "ov_board",
        "title": "Overlay Board",
        "layout": "stack",
        "capabilities": [
            "ui.read",
            "state.read:task",
            "state.read:view_overlay",
            "state.read:view:class:ov_board",
            "state.read:status:active",
            "plugin.action:task.snooze"
        ],
        "sources": {
            "tasks": { "capability": "state.read:task", "read": { "Nodes": { "tags": ["task"], "limit": 50 } } },
            "overlays": {
                "capability": "state.read:view_overlay",
                "read": { "Nodes": { "tags": ["view_overlay", "view:class:ov_board", "status:active"], "limit": 50 } }
            }
        },
        "presents": {
            "source": "tasks",
            "view_id": "ov_board",
            "overlay_source": "overlays",
            "items": [{ "ref": "task-1", "source_rev": 2, "display": { "title_override": "Clean" } }]
        },
        "actions": {
            "snooze": {
                "label": "Snooze",
                "door": "two_way",
                "capability": "plugin.action:task.snooze",
                "binding": {
                    "target_ref": "$row.id",
                    "verb": "task.snooze",
                    "params": { "snoozed_until_ms": null },
                    "expected_rev": "$row.version"
                }
            }
        },
        "atoms": [{
            "kind": "list",
            "id": "rows",
            "source": "tasks",
            "row_key": "$row.id",
            "primary": "$overlay.display.title_override",
            "empty_label": "Empty"
        }]
    });
    let mut col = Collector::default();
    validate_view_spec(&valid, "$", false, &mut col);
    assert!(col.errors.is_empty(), "valid presents ViewSpec failed: {:?}", col.errors);

    let mut tcol = Collector::default();
    validate_view_spec(&valid, "$", true, &mut tcol);
    assert!(!tcol.errors.is_empty(), "tainted ViewSpec must reject mutating binding");

    for key in FORBIDDEN_OVERLAY_KEYS {
        let mut bad = valid.clone();
        bad["presents"]["items"][0]["display"][key] = json!("x");
        let mut c = Collector::default();
        validate_view_spec(&bad, "$", false, &mut c);
        assert!(!c.errors.is_empty(), "validator must reject presents display.{key}");
    }
    let mut both = valid.clone();
    both["actions"]["snooze"]["target"] = json!("rpc:tasks:snooze");
    let mut bc = Collector::default();
    validate_view_spec(&both, "$", false, &mut bc);
    assert!(!bc.errors.is_empty(), "binding + target must be mutually exclusive");

    let mut bad_tgt = valid.clone();
    bad_tgt["actions"]["snooze"]["binding"]["target_ref"] = json!("view_overlay:ov_board:abc");
    let mut tc = Collector::default();
    validate_view_spec(&bad_tgt, "$", false, &mut tc);
    assert!(!tc.errors.is_empty(), "binding.target_ref must reject view_overlay:*");
}

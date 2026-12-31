//! Adversarial `InboxResponseValidator` and idempotent `InboxReviewResolver` parity tests across
//! `Memory`, `Sqlite` (via `impromptu-store`), and `Postgres` (hermetic `FakePgDriver` + optional
//! live `IMP_TEST_POSTGRES_URL`).

#[path = "../../../state/postgres/tests/support/mod.rs"]
mod pg_support;

use std::collections::BTreeMap;
use std::sync::Arc;

#[path = "support/bin.rs"]
mod test_bin;
use test_bin::resolve_bare_plugin_exe;
use impromptu_core::{Context, Event, Input, Plugin};
use impromptu_services::blobs::{blob_node_id, BLOB_REF_TAG};
use impromptu_services::inbox::{
    resolve_decision_inbox_node_scoped, resolve_input_inbox_node_scoped, InboxResponderScope,
};
use impromptu_services::rbac::build_commit_auth_resolver;
use impromptu_services::{
    ensure_store_members_table, plan_task_linked_review_inbox_after_commit, upsert_channel_acl,
    upsert_store_member, ChannelAcl, InboxItemKind, InboxItemStatus, InboxNode,
    InboxResponseValidator, InboxReviewResolver, PrincipalRole, Rbac, RbacConfig, StoreMember,
    StoreMemberRole, StoreMemberStatus, TenancyMode, TrustedContext, DECISION_RESOLVED_EVENT,
    EDGE_KIND_INBOX_FOR, INBOX_NODE_KIND, INBOX_RESPONSE_VALIDATOR_NAME,
    INBOX_REVIEW_RESOLVER_NAME, INPUT_RESPONDED_EVENT, MAX_INBOX_MEDIA_ATTACHMENTS,
    REVIEW_RESPONDED_EVENT, TOOL_ACCESS_RESOLVED_EVENT,
};
use impromptu_store::{
    in_memory_store, Caller, CommitCallerAuth, CommitError, CommitMeta, CommitOp, CommitPrivilege,
    CommitProvenance, CommitResult, CommitValidateContext, CommitValidator, Handle, NodePutReq,
    Precondition, RpcStoreOpener, Store, StoreAfterCommit, StoreBackend, StoreEvent, StoreOpener,
    StoreRead, StoreReadResult, StoreSubscription, StoreTarget, TableSchema, TableSpec,
    EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_APPLY, EVENT_STORE_COMMIT_BEFORE, OMITTED_ACTOR,
    STORE_PRINCIPAL,
};
use impromptu_core::agent::Part;
use serde_json::json;

struct BackendHarness {
    label: &'static str,
    store: Store,
    remote_sqlite: bool,
    _tmp: Option<tempfile::TempDir>,
}

/// Restores `OMITTED_ACTOR` on live-node `PutNode` updates (forwarding the stamped caller via
/// `commit_as_caller`) when local `StoreHooks` runs `InboxResponseValidator` ahead of OOP
/// `impromptu-store` + `impromptu-rbac`, avoiding double-stamping `PutNode.owner` while keeping
/// `impromptu_store_sqlite` private to `state/store` and `imp`.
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
    let rbac_bin = std::env::var_os("CARGO_BIN_EXE_impromptu-rbac")
        .map(std::path::PathBuf::from)
        .or_else(|| resolve_bare_plugin_exe("impromptu-rbac"))
        .expect("resolve impromptu-rbac binary");
    let bundle_dir = tmp.path().join("rbac_bundle");
    std::fs::create_dir_all(&bundle_dir).expect("create rbac bundle dir");
    let manifest_txt = include_str!("../plugin.toml").replace(
        "cmd = [\"impromptu-rbac\"]",
        &format!("cmd = [\"{}\"]", rbac_bin.display()),
    );
    let bundle_manifest = bundle_dir.join("plugin.toml");
    std::fs::write(&bundle_manifest, manifest_txt).expect("write rbac manifest");
    let cfg_path = tmp.path().join("oop_rbac.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.rbac]\nenabled = true\ngrant_manifest = true\n",
            bundle_manifest.display()
        ),
    )
    .expect("write sqlite config");
    let db_path = tmp.path().join(format!("{tag}.db"));
    let raw = RpcStoreOpener::from_config_path(Some(&cfg_path))
        .expect("sqlite opener")
        .open(&StoreTarget::Sqlite(db_path))
        .expect("open sqlite store via impromptu-store + impromptu-rbac");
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
        remote_sqlite: false,
        _tmp: None,
    }];
    let (sqlite_store, tmp) = open_sqlite_store(tag);
    out.push(BackendHarness {
        label: "sqlite",
        store: sqlite_store,
        remote_sqlite: true,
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
        remote_sqlite: false,
        _tmp: None,
    });
    if let Some((live_store, _)) = pg_support::open_live_store_if_configured(tag) {
        out.push(BackendHarness {
            label: "postgres_live",
            store: live_store,
            remote_sqlite: false,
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

fn put_pending_inbox(
    store: &Store,
    caller: &Caller,
    id: &str,
    inbox: InboxNode,
) -> impromptu_store::Node {
    let tags = impromptu_services::canonical_inbox_tags(
        &[INBOX_NODE_KIND.into()],
        InboxItemStatus::Pending,
        inbox.attention_reason,
    )
    .unwrap();
    store
        .node_put(
            caller,
            NodePutReq {
                id: Some(id.into()),
                tags,
                body: serde_json::to_value(inbox).unwrap(),
                expected_version: None,
            },
        )
        .unwrap()
}

fn run_inbox_parity(label: &str, store: &Store, remote_sqlite: bool) {
    let rbac = Rbac::new(RbacConfig::default());
    store
        .mutate_hook_context(|hctx| {
            if remote_sqlite {
                // OOP impromptu-rbac runs server-side on impromptu-store so its
                // state:store:rbac.store_members_epoch overlay commits as STORE_PRINCIPAL.
                hctx.extensions.insert(build_commit_auth_resolver(None));
                Ok(())
            } else {
                Plugin::register(&rbac, hctx)
            }
        })
        .unwrap();
    let before_count = count_before_hooks(store);
    store
        .register_commit_validator(Arc::new(InboxResponseValidator::default()))
        .unwrap();
    if !remote_sqlite {
        store
            .mutate_hook_context(|hctx| Plugin::register(&InboxReviewResolver, hctx))
            .unwrap();
    }
    assert_eq!(
        count_before_hooks(store),
        before_count,
        "[{label}] InboxResponseValidator & InboxReviewResolver must add 0 store.commit.before hooks"
    );
    assert!(store
        .commit_validator_names()
        .iter()
        .any(|n| n == INBOX_RESPONSE_VALIDATOR_NAME));
    assert_eq!(Plugin::name(&InboxReviewResolver), INBOX_REVIEW_RESOLVER_NAME);

    // Seed MultiUser store_members (silent: false).
    ensure_store_members_table(store).unwrap();
    let now = store.now_ms();
    let alice = Caller::new("human:alice");
    let carol = Caller::new("human:carol");
    let bob = Caller::new("human:bob");
    let dave = Caller::new("human:dave");
    let worker = Caller::new("agent:w1");
    let alice_tctx = TrustedContext::for_turn(
        "human:alice",
        "human:alice",
        None,
        false,
        TenancyMode::multi_user(
            ["human:alice"],
            BTreeMap::from([
                ("human:carol".into(), PrincipalRole::Admin),
                ("human:bob".into(), PrincipalRole::Member),
                ("human:dave".into(), PrincipalRole::Guest),
            ]),
        ),
    );
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("human:alice".into()),
                tags: vec!["human".into(), "actor".into(), "role:owner".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap_or_else(|e| panic!("[{label}] bootstrap human:alice: {e}"));
    for (p, role) in [
        ("human:alice", StoreMemberRole::Owner),
        ("human:carol", StoreMemberRole::Admin),
        ("human:bob", StoreMemberRole::Member),
        ("human:dave", StoreMemberRole::Guest),
    ] {
        upsert_store_member(
            store,
            &alice_tctx,
            StoreMember::new(p, role, StoreMemberStatus::Active, now),
            None,
            now,
        )
        .unwrap();
    }

    // Seed blobs: valid image/png, disallowed text/plain, owner_only, and ACL-restricted image/png.
    upsert_channel_acl(
        store,
        &alice_tctx,
        ChannelAcl::new(
            "secret-media",
            vec![PrincipalRole::Owner],
            vec![PrincipalRole::Owner],
            vec![],
            vec![],
            false,
        ),
        now,
    )
    .unwrap();
    let sha_png = "1".repeat(64);
    let sha_txt = "2".repeat(64);
    let sha_oo = "3".repeat(64);
    let sha_sec = "4".repeat(64);
    for (sha, mime, extra_tags) in [
        (&sha_png, "image/png", vec![]),
        (&sha_txt, "text/plain", vec![]),
        (&sha_oo, "image/png", vec!["visibility:owner_only".to_string()]),
        (&sha_sec, "image/png", vec!["channel:secret-media".to_string()]),
    ] {
        let mut tags = vec![BLOB_REF_TAG.to_string()];
        tags.extend(extra_tags);
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some(blob_node_id(sha)),
                    tags,
                    body: json!({
                        "id": sha,
                        "mime_type": mime,
                        "path": format!("blobs/{sha}"),
                        "size_bytes": 16,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    // 1. input_request: JSON Schema, accept_media, blob MIME spoofing, cap=16, target scoping,
    //    prompt tampering, and standalone input.responded event spoofing.
    let inp_node = put_pending_inbox(
        store,
        &worker,
        "inbox-inp-1",
        InboxNode::pending(InboxItemKind::InputRequest)
            .with_field("prompt", json!("Pick count"))
            .with_field("input_schema", json!({ "type": "integer", "minimum": 1 }))
            .with_field("accept_media", json!(["image/*"]))
            .with_field("target_handles", json!(["human:bob"])),
    );

    let raw_respond = |caller: &Caller, resp: serde_json::Value, extra: Option<(&str, serde_json::Value)>| {
        let mut body = inp_node.body.clone();
        body["status"] = json!("responded");
        body["response"] = resp;
        if let Some((k, v)) = extra {
            body[k] = v;
        }
        store.commit_as(
            caller,
            &[Precondition::NodeVersion {
                id: inp_node.id.clone(),
                expected: inp_node.version,
            }],
            &[CommitOp::PutNode {
                id: Some(inp_node.id.clone()),
                tags: vec![INBOX_NODE_KIND.into(), "status:responded".into()],
                owner: inp_node.owner.clone(),
                body,
            }],
        )
    };

    // Agent, Guest, untargeted Admin, and Owner without overridden_target are rejected.
    assert!(matches!(
        raw_respond(&worker, json!({ "value": 3 }), None),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(matches!(
        raw_respond(&dave, json!({ "value": 3 }), None),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(matches!(
        raw_respond(&carol, json!({ "value": 3 }), None),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(matches!(
        raw_respond(&alice, json!({ "value": 3 }), None),
        Err(CommitError::PermissionDenied(_))
    ));
    // Owner with Request provenance is demoted to None (cannot override target).
    {
        let mut body = inp_node.body.clone();
        body["status"] = json!("responded");
        body["response"] = json!({ "value": 3 });
        body["overridden_target"] = json!("human:bob");
        let res = store.commit_with_meta(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some(inp_node.id.clone()),
                tags: vec![INBOX_NODE_KIND.into(), "status:responded".into()],
                owner: inp_node.owner.clone(),
                body,
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Request),
                ..Default::default()
            },
        );
        assert!(matches!(res, Err(CommitError::PermissionDenied(_))), "[{label}] {res:?}");
    }

    // Schema mismatch, prompt tampering, bad MIME, spoofed blob MIME, owner_only blob, >16 parts.
    assert!(raw_respond(&bob, json!({ "value": "not-an-int" }), None).is_err());
    assert!(raw_respond(
        &bob,
        json!({ "value": "bypass" }),
        Some(("input_schema", json!({ "type": "string" }))),
    )
    .is_err());
    assert!(raw_respond(
        &bob,
        json!({
            "value": 2,
            "parts": [Part::InlineData { mime_type: "application/pdf".into(), data_base64: "AA==".into() }]
        }),
        None,
    )
    .is_err());
    assert!(raw_respond(
        &bob,
        json!({
            "value": 2,
            "parts": [Part::FileUri { mime_type: "image/png".into(), uri: format!("/api/v1/blobs/{sha_txt}") }]
        }),
        None,
    )
    .is_err());
    assert!(raw_respond(
        &bob,
        json!({
            "value": 2,
            "parts": [Part::FileUri { mime_type: "image/png".into(), uri: format!("/api/blobs/{sha_oo}") }]
        }),
        None,
    )
    .is_err());
    assert!(matches!(
        raw_respond(
            &bob,
            json!({
                "value": 2,
                "parts": [Part::FileUri { mime_type: "image/png".into(), uri: format!("/api/blobs/{sha_sec}") }]
            }),
            None,
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    let too_many: Vec<Part> = (0..=MAX_INBOX_MEDIA_ATTACHMENTS)
        .map(|_| Part::InlineData {
            mime_type: "image/png".into(),
            data_base64: "AA==".into(),
        })
        .collect();
    assert!(raw_respond(&bob, json!({ "value": 2, "parts": too_many }), None).is_err());

    // Standalone spoofed input.responded event (including split target/node_id) is rejected.
    assert!(store
        .commit_as(
            &carol,
            &[],
            &[CommitOp::EmitEvent {
                kind: INPUT_RESPONDED_EVENT.into(),
                actor: carol.principal.clone(),
                target: "nonexistent".into(),
                payload: json!({ "request_id": "inbox-inp-1", "response": { "value": 5 } }),
            }],
        )
        .is_err());
    assert!(store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::EmitEvent {
                kind: INPUT_RESPONDED_EVENT.into(),
                actor: bob.principal.clone(),
                target: "inbox-inp-1".into(),
                payload: json!({ "response": { "value": "bad" } }),
            }],
        )
        .is_err());

    // Valid targeted response with verified image/png blob succeeds; second response is rejected.
    resolve_input_inbox_node_scoped(
        store,
        &bob,
        &inp_node,
        false,
        json!({
            "value": 7,
            "parts": [Part::FileUri { mime_type: "image/png".into(), uri: format!("/api/blobs/{sha_png}") }]
        }),
        InboxResponderScope::default(),
    )
    .unwrap_or_else(|e| panic!("[{label}] valid bob response: {e}"));
    assert!(store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::PatchNode {
                id: "inbox-inp-1".into(),
                patch: json!({ "response": { "value": 9 } }),
                actor: bob.principal.clone(),
            }],
        )
        .is_err());

    // Prompt without accept_media rejects any media attachment.
    let no_media = put_pending_inbox(
        store,
        &worker,
        "inbox-inp-nomedia",
        InboxNode::pending(InboxItemKind::InputRequest).with_field("prompt", json!("Text only")),
    );
    assert!(resolve_input_inbox_node_scoped(
        store,
        &bob,
        &no_media,
        false,
        json!({
            "value": "hi",
            "parts": [Part::InlineData { mime_type: "image/png".into(), data_base64: "AA==".into() }]
        }),
        InboxResponderScope::default(),
    )
    .is_err());

    // 2. decision_request: choice validation + Owner audited override.
    let dec = put_pending_inbox(
        store,
        &worker,
        "inbox-dec-1",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("decision_kind", json!("choice"))
            .with_field("options", json!(["ship", "hold"]))
            .with_field("target_handles", json!(["human:bob"])),
    );
    let mut bad_dec = dec.body.clone();
    bad_dec["status"] = json!("responded");
    bad_dec["answer"] = json!("yolo");
    assert!(store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::PutNode {
                id: Some(dec.id.clone()),
                tags: vec![INBOX_NODE_KIND.into(), "status:responded".into()],
                owner: dec.owner.clone(),
                body: bad_dec,
            }],
        )
        .is_err());
    let tenancy = TenancyMode::multi_user(["human:alice"], BTreeMap::new());
    let resolved_dec = resolve_decision_inbox_node_scoped(
        store,
        &alice,
        "inbox-dec-1",
        Some("ship"),
        false,
        InboxResponderScope {
            tenancy: Some(&tenancy),
            override_target: true,
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("[{label}] owner override decision: {e}"));
    assert_eq!(resolved_dec.body["overridden_target"], json!("human:bob"));

    // 3. tool_access_request: M0.3 controller scoping, Admin under Request provenance (and
    //    explicit caller_privilege=None clamp), plus requester-owned expired cleanup.
    let team_aod = put_pending_inbox(
        store,
        &worker,
        "inbox-aod-team",
        InboxNode::pending(InboxItemKind::ToolAccessRequest)
            .with_field("principal", json!("agent:w1")),
    );
    let mut deny_body = team_aod.body.clone();
    deny_body["status"] = json!("denied");
    deny_body["decision"] = json!("deny");
    let deny_op = CommitOp::PutNode {
        id: Some(team_aod.id.clone()),
        tags: vec![INBOX_NODE_KIND.into(), "status:denied".into()],
        owner: team_aod.owner.clone(),
        body: deny_body,
    };
    // Member denied; Admin explicitly downgraded to None denied; Admin (Request prov) allowed.
    assert!(matches!(
        store.commit_as(&bob, &[], std::slice::from_ref(&deny_op)),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(matches!(
        store.commit_with_meta(
            &carol,
            &[],
            std::slice::from_ref(&deny_op),
            CommitMeta {
                caller_privilege: Some(CommitPrivilege::None),
                ..Default::default()
            },
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    store
        .commit_as(&carol, &[], &[deny_op])
        .unwrap_or_else(|e| panic!("[{label}] Admin must resolve team tool_access_request: {e}"));

    let bob_agent = Caller::new("agent:bob--w1");
    store
        .commit_as(
            &bob,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:bob--w1".into()),
                    tags: vec!["agent".into(), "actor".into()],
                    owner: "human:bob".into(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    actor: "human:bob".into(),
                    src: "agent:bob--w1".into(),
                    dst: Handle::Human("bob".into()),
                    kind: Some(impromptu_store::policy::EDGE_KIND_OWNED_BY.into()),
                },
            ],
        )
        .unwrap_or_else(|e| panic!("[{label}] register agent:bob--w1: {e}"));
    let owned_aod = put_pending_inbox(
        store,
        &bob_agent,
        "inbox-aod-owned",
        InboxNode::pending(InboxItemKind::ToolAccessRequest)
            .with_field("principal", json!("agent:bob--w1")),
    );
    let mut approve_body = owned_aod.body.clone();
    approve_body["status"] = json!("approved");
    approve_body["decision"] = json!("allow_once");
    assert!(
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some(owned_aod.id.clone()),
                    tags: vec![INBOX_NODE_KIND.into(), "status:approved".into()],
                    owner: owned_aod.owner.clone(),
                    body: approve_body,
                }],
            )
            .is_err(),
        "[{label}] Owner must not approve bob's host-local tool_access_request"
    );
    // Requester-owned clean expired cleanup succeeds (while forging grant_id fails).
    let mut forged_exp = owned_aod.body.clone();
    forged_exp["status"] = json!("expired");
    forged_exp["decision"] = json!("expired");
    forged_exp["grant_id"] = json!("grant-evil");
    assert!(store
        .commit_as(
            &bob_agent,
            &[],
            &[CommitOp::PutNode {
                id: Some(owned_aod.id.clone()),
                tags: vec![INBOX_NODE_KIND.into(), "status:expired".into()],
                owner: owned_aod.owner.clone(),
                body: forged_exp,
            }],
        )
        .is_err());
    let mut clean_exp = owned_aod.body.clone();
    clean_exp["status"] = json!("expired");
    clean_exp["decision"] = json!("expired");
    clean_exp["grant_kind"] = serde_json::Value::Null;
    clean_exp["one_shot"] = serde_json::Value::Null;
    clean_exp["grant_id"] = serde_json::Value::Null;
    clean_exp["expires_at"] = serde_json::Value::Null;
    store
        .commit_as(
            &bob_agent,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(owned_aod.id.clone()),
                    tags: vec![INBOX_NODE_KIND.into(), "status:expired".into()],
                    owner: owned_aod.owner.clone(),
                    body: clean_exp.clone(),
                },
                CommitOp::EmitEvent {
                    kind: TOOL_ACCESS_RESOLVED_EVENT.into(),
                    actor: bob_agent.principal.clone(),
                    target: owned_aod.id.clone(),
                    payload: clean_exp,
                },
            ],
        )
        .unwrap_or_else(|e| panic!("[{label}] requester clean expiry: {e}"));

    // 3b. Two-step domain-tag (`knowledge`/`task`/`goal`) exemption, `inbox_*` prefix,
    //     `PutNode`/`DeleteNode`/`PatchNode` resurrection, flat-body post-resolution patch, and
    //     two-step `awaits` edge retargeting bypasses are all rejected.
    let us_inp = put_pending_inbox(
        store,
        &worker,
        "inbox_input1",
        InboxNode::pending(InboxItemKind::InputRequest)
            .with_field("input_schema", json!({ "type": "integer" }))
            .with_field("target_handles", json!(["human:alice"])),
    );
    let us_aod = put_pending_inbox(
        store,
        &bob_agent,
        "inbox_aod1",
        InboxNode::pending(InboxItemKind::ToolAccessRequest)
            .with_field("principal", json!("agent:bob--w1")),
    );
    for (nid, actor) in [
        ("inbox_input1", &worker),
        ("inbox_input1", &bob),
        ("inbox_aod1", &bob_agent),
        ("inbox_aod1", &alice),
    ] {
        for tag in ["knowledge", "goal", "task", "KNOWLEDGE", "-knowledge-"] {
            assert!(
                store
                    .commit_as(
                        actor,
                        &[],
                        &[CommitOp::AddTags {
                            id: nid.into(),
                            tags: vec![tag.into()],
                            actor: actor.principal.clone(),
                        }],
                    )
                    .is_err(),
                "[{label}] AddTags([{tag}]) on {nid} by {} must fail",
                actor.principal
            );
        }
    }
    // PutNode adding `knowledge` with unchanged body/status also fails.
    assert!(store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some(us_inp.id.clone()),
                tags: vec![
                    INBOX_NODE_KIND.into(),
                    "knowledge".into(),
                    "status:pending".into(),
                    "attention:decision".into(),
                ],
                owner: us_inp.owner.clone(),
                body: us_inp.body.clone(),
            }],
        )
        .is_err());
    // Follow-up PatchNode / EmitEvent on inbox_input1 and inbox_aod1 stay blocked.
    assert!(store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PatchNode {
                id: "inbox_input1".into(),
                patch: json!({ "status": "responded", "response": { "value": 1 } }),
                actor: worker.principal.clone(),
            }],
        )
        .is_err());
    assert!(store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::EmitEvent {
                kind: INPUT_RESPONDED_EVENT.into(),
                actor: worker.principal.clone(),
                target: "inbox_input1".into(),
                payload: json!({ "response": { "value": 1 } }),
            }],
        )
        .is_err());
    assert!(store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::EmitEvent {
                kind: TOOL_ACCESS_RESOLVED_EVENT.into(),
                actor: alice.principal.clone(),
                target: us_aod.id.clone(),
                payload: json!({ "status": "approved", "decision": "allow_once", "grant_id": "g1" }),
            }],
        )
        .is_err());
    // Pre-exempted creation with `["inbox", "knowledge"]` + guarded inbox_kind is rejected, while
    // a legacy topic-tagged knowledge node without inbox_kind (even `kind: "decision"`) succeeds.
    assert!(store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox_input_pre".into()),
                tags: vec![INBOX_NODE_KIND.into(), "knowledge".into(), "status:pending".into()],
                owner: worker.principal.clone(),
                body: json!({ "inbox_kind": "input_request", "status": "pending" }),
            }],
        )
        .is_err());
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("kn-inbox-adr".into()),
                tags: vec!["knowledge".into(), INBOX_NODE_KIND.into()],
                owner: worker.principal.clone(),
                body: json!({ "kind": "decision", "title": "Inbox ADR" }),
            }],
        )
        .unwrap_or_else(|e| panic!("[{label}] topic-tagged knowledge node without inbox_kind: {e}"));
    // Non-human cannot emit resolution events even targeting a non-inbox node.
    assert!(matches!(
        store.commit_as(
            &worker,
            &[],
            &[CommitOp::EmitEvent {
                kind: INPUT_RESPONDED_EVENT.into(),
                actor: worker.principal.clone(),
                target: "kn-inbox-adr".into(),
                payload: json!({ "value": "spoof" }),
            }],
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    // [PutNode, DeleteNode, PatchNode, AddTags] on expected: 0 cannot skip validation.
    assert!(store
        .commit_as(
            &worker,
            &[Precondition::NodeVersion {
                id: "inbox_resurrect".into(),
                expected: 0,
            }],
            &[
                CommitOp::PutNode {
                    id: Some("inbox_resurrect".into()),
                    tags: vec![INBOX_NODE_KIND.into(), "status:pending".into()],
                    owner: worker.principal.clone(),
                    body: json!({ "inbox_kind": "input_request", "status": "pending" }),
                },
                CommitOp::DeleteNode {
                    id: "inbox_resurrect".into(),
                    actor: worker.principal.clone(),
                },
                CommitOp::PatchNode {
                    id: "inbox_resurrect".into(),
                    patch: json!({
                        "inbox_kind": "input_request",
                        "status": "responded",
                        "response": { "value": "forged" },
                    }),
                    actor: worker.principal.clone(),
                },
                CommitOp::AddTags {
                    id: "inbox_resurrect".into(),
                    tags: vec![INBOX_NODE_KIND.into(), "status:responded".into()],
                    actor: worker.principal.clone(),
                },
            ],
        )
        .is_err());
    // Flat-body resolved input_request cannot have `value` patched post-resolution.
    let mut flat_body = us_inp.body.clone();
    flat_body["status"] = json!("responded");
    flat_body["value"] = json!(11);
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some(us_inp.id.clone()),
                tags: vec![INBOX_NODE_KIND.into(), "status:responded".into()],
                owner: us_inp.owner.clone(),
                body: flat_body,
            }],
        )
        .unwrap_or_else(|e| panic!("[{label}] flat-body resolve: {e}"));
    assert!(store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PatchNode {
                id: us_inp.id.clone(),
                patch: json!({ "value": 99 }),
                actor: alice.principal.clone(),
            }],
        )
        .is_err());

    // Creation-batch initial `awaits` edge is allowed; subsequent PutEdge/DeleteEdge on a pending
    // InputRequest/DecisionRequest is restricted to STORE_PRINCIPAL or Store Owner.
    let awaits_dec_body = serde_json::to_value(
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("decision_kind", json!("choice"))
            .with_field("options", json!(["yes", "no"])),
    )
    .unwrap();
    store
        .commit_as(
            &worker,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("inbox_decision1".into()),
                    tags: vec![
                        INBOX_NODE_KIND.into(),
                        "status:pending".into(),
                        "attention:decision".into(),
                    ],
                    owner: worker.principal.clone(),
                    body: awaits_dec_body.clone(),
                },
                CommitOp::PutEdge {
                    actor: worker.principal.clone(),
                    src: "inbox_decision1".into(),
                    dst: Handle::Human("alice".into()),
                    kind: Some("awaits".into()),
                },
            ],
        )
        .unwrap_or_else(|e| panic!("[{label}] creation-batch awaits edge: {e}"));
    for non_owner in [&worker, &bob, &carol] {
        for edge_op in [
            CommitOp::PutEdge {
                actor: non_owner.principal.clone(),
                src: "inbox_decision1".into(),
                dst: Handle::Human("bob".into()),
                kind: Some("awaits".into()),
            },
            CommitOp::DeleteEdge {
                actor: non_owner.principal.clone(),
                src: "inbox_decision1".into(),
                dst: Handle::Human("alice".into()),
                kind: Some("awaits".into()),
            },
            CommitOp::DeleteEdge {
                actor: non_owner.principal.clone(),
                src: "inbox_decision1".into(),
                dst: Handle::Human("alice".into()),
                kind: None,
            },
        ] {
            let res = store.commit_as(non_owner, &[], &[edge_op]);
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(_))),
                "[{label}] {} must not mutate awaits edge on pending inbox_decision1: {res:?}",
                non_owner.principal
            );
        }
    }
    // Untargeted bob still cannot resolve inbox_decision1; Owner can retarget awaits, then bob can.
    let mut bob_dec_body = awaits_dec_body;
    bob_dec_body["status"] = json!("responded");
    bob_dec_body["answer"] = json!("yes");
    let bob_dec_op = CommitOp::PutNode {
        id: Some("inbox_decision1".into()),
        tags: vec![INBOX_NODE_KIND.into(), "status:responded".into()],
        owner: worker.principal.clone(),
        body: bob_dec_body,
    };
    assert!(matches!(
        store.commit_as(&bob, &[], std::slice::from_ref(&bob_dec_op)),
        Err(CommitError::PermissionDenied(_))
    ));
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutEdge {
                actor: alice.principal.clone(),
                src: "inbox_decision1".into(),
                dst: Handle::Human("bob".into()),
                kind: Some("awaits".into()),
            }],
        )
        .unwrap_or_else(|e| panic!("[{label}] Owner may add awaits edge: {e}"));
    store
        .commit_as(&bob, &[], &[bob_dec_op])
        .unwrap_or_else(|e| panic!("[{label}] bob resolves after Owner retarget: {e}"));

    // 4. InboxReviewResolver .after subscriber: resolves ONLY pending review_request cards when a
    //    human task.reviewed exits in_review; leaves decision_request (e.g. computer-use approval)
    //    untouched; skips agent reviews and still-in_review tasks; idempotent on replay.
    store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("task-r1".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                body: json!({ "title": "Review me", "status": "in_review" }),
                expected_version: None,
            },
        )
        .unwrap();
    put_pending_inbox(
        store,
        &worker,
        "inbox-rev-edge",
        InboxNode::pending(InboxItemKind::ReviewRequest).with_field("title", json!("Edge review")),
    );
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutEdge {
                actor: worker.principal.clone(),
                src: "inbox-rev-edge".into(),
                dst: Handle::Node("task-r1".into()),
                kind: Some(EDGE_KIND_INBOX_FOR.into()),
            }],
        )
        .unwrap();
    put_pending_inbox(
        store,
        &worker,
        "inbox-rev-body",
        InboxNode::pending(InboxItemKind::ReviewRequest).with_field("task_id", json!("task-r1")),
    );
    put_pending_inbox(
        store,
        &worker,
        "inbox-cu-dec",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("task_id", json!("task-r1"))
            .with_field("trigger", json!("host_session_open"))
            .with_field("options", json!(["approve", "deny"])),
    );
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutEdge {
                actor: worker.principal.clone(),
                src: "inbox-cu-dec".into(),
                dst: Handle::Node("task-r1".into()),
                kind: Some(EDGE_KIND_INBOX_FOR.into()),
            }],
        )
        .unwrap();

    // Distributed backends drain store.commit.after asynchronously via the leased leader tailer;
    // wait on the live tailer (replay = false) only when is_distributed() so local backends stay
    // verified as synchronous.
    let wait_distributed_after = |target_seq: u64| {
        if !store.backend().is_distributed() {
            return;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let cursor = store.backend().after_cursor().unwrap();
            if cursor >= target_seq {
                return;
            }
            if std::time::Instant::now() >= deadline {
                let hooks = store.hooks().unwrap();
                panic!(
                    "[{label}] timed out waiting for distributed after_cursor >= {target_seq} \
                     (cursor={cursor}, token={:?}, errors={:?})",
                    hooks.after_loop_fencing_token(),
                    hooks.after_errors(),
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };

    // Still in_review -> no resolution.
    let in_review_res = store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::EmitEvent {
                kind: "task.reviewed".into(),
                actor: alice.principal.clone(),
                target: "task-r1".into(),
                payload: json!({
                    "task_id": "task-r1",
                    "verdict": "approve",
                    "prev_status": "in_review",
                    "status": "in_review",
                }),
            }],
        )
        .unwrap();
    wait_distributed_after(in_review_res.head_seq);
    assert!(store.node_get("inbox-rev-edge").unwrap().unwrap().has_tag("status:pending"));

    // Move task to approved with an agent review -> still no resolution.
    let agent_rev_res = store
        .commit_as(
            &worker,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-r1".into()),
                    tags: vec!["task".into(), "status:approved".into()],
                    owner: worker.principal.clone(),
                    body: json!({ "title": "Review me", "status": "approved" }),
                },
                CommitOp::EmitEvent {
                    kind: "task.reviewed".into(),
                    actor: worker.principal.clone(),
                    target: "task-r1".into(),
                    payload: json!({
                        "task_id": "task-r1",
                        "verdict": "approve",
                        "prev_status": "in_review",
                        "status": "approved",
                    }),
                },
            ],
        )
        .unwrap();
    wait_distributed_after(agent_rev_res.head_seq);
    assert!(store.node_get("inbox-rev-edge").unwrap().unwrap().has_tag("status:pending"));

    // Replay/provenance checks before resolving.
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let sf = store.scoped_state_fn("store");
    let mk_rev_ev = |actor: &str, prov: Option<serde_json::Value>| {
        let mut pl = json!({
            "task_id": "task-r1",
            "verdict": "approve",
            "prev_status": "in_review",
            "status": "approved",
            "comment": "lgtm",
        });
        if let Some(p) = prov {
            pl["provenance"] = p;
        }
        serde_json::to_value(StoreEvent {
            seq: 99,
            kind: "task.reviewed".into(),
            actor: actor.into(),
            target: "task-r1".into(),
            payload: pl,
            created_at: 5_000,
            client_op_id: None,
        })
        .unwrap()
    };
    rt.block_on(async {
        // untrusted_data or malformed provenance in meta or payload -> skipped.
        for (actor, ev_prov, meta) in [
            ("human:alice", None, json!({ "provenance": "untrusted_data" })),
            ("human:alice", None, json!({ "provenance": "bogus" })),
            ("human:alice", None, json!({ "provenance": 42 })),
            ("human:alice", Some(json!("untrusted_data")), json!({})),
            ("human:alice", Some(json!("bogus")), json!({ "provenance": "directive" })),
            // Absent provenance (replay) falls back to table:store_members?pk=<actor> + ?limit=1.
            ("human:dave", None, json!({})),
            ("human:mallory", None, json!({})),
            ("human:owner", None, json!({})),
        ] {
            let planned =
                plan_task_linked_review_inbox_after_commit(&mk_rev_ev(actor, ev_prov), &meta, &sf)
                    .await
                    .unwrap();
            assert!(
                planned.is_empty(),
                "[{label}] expected skip for {actor} meta={meta}, got {planned:?}"
            );
        }
        // Active Member on replay (no provenance) plans both review_request cards (not decision).
        let planned =
            plan_task_linked_review_inbox_after_commit(&mk_rev_ev("human:bob", None), &json!({}), &sf)
                .await
                .unwrap();
        assert_eq!(planned.len(), 2, "[{label}] expected 2 review_request commits");
    });

    // Real human task.reviewed triggers InboxReviewResolver end-to-end.
    let rev_res = store
        .commit_as(
            &carol,
            &[],
            &[CommitOp::EmitEvent {
                kind: "task.reviewed".into(),
                actor: carol.principal.clone(),
                target: "task-r1".into(),
                payload: json!({
                    "task_id": "task-r1",
                    "verdict": "approve",
                    "prev_status": "in_review",
                    "status": "approved",
                    "comment": "looks good",
                }),
            }],
        )
        .unwrap();
    if remote_sqlite {
        // External RPC clients cannot submit Caller::store() StoreAfterCommit ops to OOP
        // impromptu-store (S1b mounts InboxReviewResolver server-side), so invoke the registered
        // subscriber against the real committed SQLite event + StateFn, assert STORE_PRINCIPAL
        // emission, and apply its CAS-guarded resolution ops as the reviewing human.
        let mut actx = Context::default();
        Plugin::register(&InboxReviewResolver, &mut actx).unwrap();
        assert!(!actx
            .funcs
            .iter()
            .any(|f| f.on.iter().any(|t| t == EVENT_STORE_COMMIT_BEFORE)));
        let resolver_fn = actx
            .funcs
            .iter()
            .find(|f| f.name == INBOX_REVIEW_RESOLVER_NAME)
            .unwrap()
            .clone();
        let rev_ev = rev_res
            .events
            .iter()
            .find(|e| e.kind == "task.reviewed")
            .expect("committed task.reviewed event");
        let out = rt
            .block_on(resolver_fn.invoke(
                Input::new(
                    INBOX_REVIEW_RESOLVER_NAME,
                    Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(rev_ev).unwrap()),
                    1,
                ),
                Some(sf.clone()),
            ))
            .unwrap();
        assert_eq!(out.emit.len(), 2, "[{label}] expected 2 StoreAfterCommit emits");
        for em in out.emit {
            assert_eq!(em.kind, EVENT_STORE_COMMIT_APPLY);
            let mut sac: StoreAfterCommit = serde_json::from_value(em.payload).unwrap();
            for op in &mut sac.ops {
                if let CommitOp::EmitEvent { actor, .. } = op {
                    assert_eq!(actor, STORE_PRINCIPAL);
                    *actor = carol.principal.clone();
                }
            }
            store.commit_as(&carol, &sac.preconditions, &sac.ops).unwrap();
        }
    } else {
        wait_distributed_after(rev_res.head_seq);
    }
    for id in ["inbox-rev-edge", "inbox-rev-body"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(n.has_tag("status:resolved"), "[{label}] {id} tags={:?}", n.tags);
        assert!(!n.has_tag("attention:review"), "[{label}] {id} tags={:?}", n.tags);
        assert_eq!(n.body["resolved_by"], json!("human:carol"));
        assert_eq!(n.body["verdict"], json!("approve"));
    }
    let cu = store.node_get("inbox-cu-dec").unwrap().unwrap();
    assert!(
        cu.has_tag("status:pending"),
        "[{label}] decision_request / computer-use card must NEVER be resolved indirectly"
    );
    let evs = store.events_since(0, Some(500)).unwrap();
    assert_eq!(
        evs.iter().filter(|e| e.kind == REVIEW_RESPONDED_EVENT).count(),
        2,
        "[{label}] expected 2 review.responded events"
    );

    // Replay after resolution is a clean no-op.
    rt.block_on(async {
        let planned = plan_task_linked_review_inbox_after_commit(
            &mk_rev_ev("human:carol", None),
            &json!({}),
            &sf,
        )
        .await
        .unwrap();
        assert!(planned.is_empty(), "[{label}] replay must be idempotent no-op");
    });
}

#[test]
fn inbox_validator_and_review_resolver_parity_across_backends() {
    for h in open_parity_backends("s0b2_inbox") {
        eprintln!("[inbox_policy_test] running backend={}", h.label);
        run_inbox_parity(h.label, &h.store, h.remote_sqlite);
    }
}

#[test]
fn single_user_inbox_strict_first_retry_allows_human_owner_and_human_sourced_attention() {
    let store = in_memory_store();
    store
        .update_protected_writes(|pw| {
            pw.store_mutable_tag_prefixes.push("attention:".into());
        })
        .unwrap();
    store
        .register_commit_validator(Arc::new(InboxResponseValidator::default()))
        .unwrap();
    store
        .mutate_hook_context(|hctx| Plugin::register(&InboxReviewResolver, hctx))
        .unwrap();
    let owner = Caller::new("human:owner");
    let inp = put_pending_inbox(
        &store,
        &Caller::new("agent:w1"),
        "inbox-su-1",
        InboxNode::pending(InboxItemKind::InputRequest)
            .with_field("input_schema", json!({ "type": "boolean" })),
    );
    resolve_input_inbox_node_scoped(
        &store,
        &owner,
        &inp,
        false,
        json!({ "value": true }),
        InboxResponderScope::default(),
    )
    .expect("SingleUser human:owner succeeds via strict-first retry");

    // Human-created review_request clears human-sourced attention:review when store_mutable.
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("task-su".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: json!({ "status": "approved" }),
                expected_version: None,
            },
        )
        .unwrap();
    put_pending_inbox(
        &store,
        &owner,
        "inbox-su-rev",
        InboxNode::pending(InboxItemKind::ReviewRequest).with_field("task_id", json!("task-su")),
    );
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::EmitEvent {
                kind: "task.reviewed".into(),
                actor: owner.principal.clone(),
                target: "task-su".into(),
                payload: json!({ "task_id": "task-su", "verdict": "approve", "status": "approved" }),
            }],
        )
        .unwrap();
    let rev = store.node_get("inbox-su-rev").unwrap().unwrap();
    assert!(rev.has_tag("status:resolved") && !rev.has_tag("attention:review"));

    // Human decision.resolved audit event on a task stays allowed; agent emission is rejected.
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::EmitEvent {
                kind: DECISION_RESOLVED_EVENT.into(),
                actor: owner.principal.clone(),
                target: "task-su".into(),
                payload: json!({ "node_id": "task-su", "overridden_target": "human:bob" }),
            }],
        )
        .expect("human decision.resolved audit event on task");
    assert!(matches!(
        store.commit_as(
            &Caller::new("agent:w1"),
            &[],
            &[CommitOp::EmitEvent {
                kind: DECISION_RESOLVED_EVENT.into(),
                actor: "agent:w1".into(),
                target: "task-su".into(),
                payload: json!({ "node_id": "task-su" }),
            }],
        ),
        Err(CommitError::PermissionDenied(_))
    ));
}

#[test]
fn preseeded_knowledge_tagged_inbox_and_missing_state_or_provenance_fail_closed() {
    let store = in_memory_store();
    let worker = Caller::new("agent:w1");
    // Seed a pre-existing `["inbox", "knowledge"]` node BEFORE attaching InboxResponseValidator.
    store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("inbox_input_legacy_kn".into()),
                tags: vec![INBOX_NODE_KIND.into(), "knowledge".into(), "status:pending".into()],
                body: json!({
                    "inbox_kind": "input_request",
                    "status": "pending",
                    "input_schema": { "type": "integer" },
                    "target_handles": ["human:alice"],
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .register_commit_validator(Arc::new(InboxResponseValidator::default()))
        .unwrap();
    // Agent cannot patch, strip inbox_kind, or emit input.responded on the pre-seeded node.
    assert!(store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PatchNode {
                id: "inbox_input_legacy_kn".into(),
                patch: json!({ "status": "responded", "response": { "value": 1 } }),
                actor: worker.principal.clone(),
            }],
        )
        .is_err());
    assert!(store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PatchNode {
                id: "inbox_input_legacy_kn".into(),
                patch: json!({ "inbox_kind": null }),
                actor: worker.principal.clone(),
            }],
        )
        .is_err());
    assert!(matches!(
        store.commit_as(
            &worker,
            &[],
            &[CommitOp::EmitEvent {
                kind: INPUT_RESPONDED_EVENT.into(),
                actor: worker.principal.clone(),
                target: "inbox_input_legacy_kn".into(),
                payload: json!({ "response": { "value": 1 } }),
            }],
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    // Untargeted human cannot resolve it either.
    assert!(matches!(
        store.commit_as(
            &Caller::new("human:bob"),
            &[],
            &[CommitOp::EmitEvent {
                kind: INPUT_RESPONDED_EVENT.into(),
                actor: "human:bob".into(),
                target: "inbox_input_legacy_kn".into(),
                payload: json!({ "response": { "value": 1 } }),
            }],
        ),
        Err(CommitError::PermissionDenied(_))
    ));

    // `inbox_*` PatchNode fails closed with state: None, and MultiUser without resolver/provenance
    // denies non-owner/non-admin humans when store_members is empty and tenancy is None.
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let v = InboxResponseValidator::default();
    let no_state_ctx = CommitValidateContext {
        caller: worker.clone(),
        ..Default::default()
    };
    assert!(rt
        .block_on(v.validate(
            &no_state_ctx,
            &[],
            &[CommitOp::PatchNode {
                id: "inbox_input_legacy_kn".into(),
                patch: json!({ "status": "responded" }),
                actor: worker.principal.clone(),
            }],
            &None,
        ))
        .is_err());
    let mu_no_prov_ctx = CommitValidateContext {
        caller: Caller::new("human:alice"),
        auth: CommitCallerAuth {
            multi_user: true,
            privilege: CommitPrivilege::None,
            provenance: None,
            initiating_principal: None,
        },
        ..Default::default()
    };
    let sf = Some(store.scoped_state_fn("human:alice"));
    assert!(matches!(
        rt.block_on(v.validate(
            &mu_no_prov_ctx,
            &[],
            &[CommitOp::EmitEvent {
                kind: INPUT_RESPONDED_EVENT.into(),
                actor: "human:alice".into(),
                target: "inbox_input_legacy_kn".into(),
                payload: json!({ "response": { "value": 1 } }),
            }],
            &sf,
        )),
        Err(CommitError::PermissionDenied(_))
    ));
}

#[test]
fn multi_user_inbox_responder_prefers_store_members_and_rejects_non_members() {
    use impromptu_services::inbox::{
        check_inbox_target_responder, create_decision_inbox_node, resolve_decision_inbox_node,
        DecisionInboxReq, DecisionPromptKind,
    };
    use impromptu_store::PERMISSION_DENIED_PREFIX;

    let mk_dec = |store: &Store, handles: Vec<&str>| {
        let (id, _) = create_decision_inbox_node(
            store,
            DecisionInboxReq {
                decision_kind: DecisionPromptKind::Choice,
                question: "Proceed?".into(),
                title: None,
                context: None,
                options: vec!["yes".into(), "no".into()],
                requested_by: "agent:w1".into(),
                target_handles: handles.into_iter().map(str::to_string).collect(),
                subject: None,
                metadata: None,
            },
        )
        .unwrap();
        store.node_get(&id).unwrap().unwrap()
    };

    // 1. Populated store_members WITHOUT store:meta; human:alice has NO role:owner node,
    //    while demoted/suspended/revoked users retain stale role:owner actor nodes.
    let store = in_memory_store();
    let now = store.now_ms();
    let alice = Caller::human("alice").unwrap();
    store
        .commit_as(
            &alice,
            &[],
            &["human:bob", "human:susp", "human:rev", "human:owner"]
                .into_iter()
                .map(|id| CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                })
                .collect::<Vec<_>>(),
        )
        .unwrap();
    let alice_ctx = TrustedContext::for_turn(
        "human:alice",
        "human:alice",
        None,
        false,
        TenancyMode::multi_user(["human:alice"], BTreeMap::new()),
    );
    for (p, role, status) in [
        ("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active),
        ("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active),
        ("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active),
        ("human:dave", StoreMemberRole::Guest, StoreMemberStatus::Active),
        ("human:susp", StoreMemberRole::Owner, StoreMemberStatus::Suspended),
        ("human:rev", StoreMemberRole::Owner, StoreMemberStatus::Revoked),
    ] {
        upsert_store_member(
            &store,
            &alice_ctx,
            StoreMember::new(p, role, status, now),
            None,
            now,
        )
        .unwrap();
    }

    let owner_card = mk_dec(&store, vec!["role:owner", "agent:w1"]);
    let admin_card = mk_dec(&store, vec!["role:admin"]);
    let human_card = mk_dec(&store, vec!["role:human", "agent:w1"]);
    let empty_card = mk_dec(&store, vec![]);
    let bob_card = mk_dec(&store, vec!["human:bob"]);

    let stale_su = TenancyMode::single_user("human:owner");
    let stale_mu = TenancyMode::multi_user(
        ["human:bob", "human:susp", "human:rev", "human:owner", "human:eve"],
        BTreeMap::from([("human:dave".into(), PrincipalRole::Member)]),
    );
    for tenancy in [None, Some(&stale_su), Some(&stale_mu)] {
        let sc = |ovr: bool| InboxResponderScope {
            wait_targets: &[],
            tenancy,
            override_target: ovr,
        };
        assert_eq!(
            check_inbox_target_responder(&store, &owner_card, &alice, sc(false)).unwrap(),
            None
        );
        assert_eq!(
            check_inbox_target_responder(&store, &admin_card, &alice, sc(false)).unwrap(),
            None
        );
        assert_eq!(
            check_inbox_target_responder(&store, &bob_card, &alice, sc(true)).unwrap(),
            Some("human:bob".into())
        );

        let carol = Caller::human("carol").unwrap();
        assert_eq!(
            check_inbox_target_responder(&store, &admin_card, &carol, sc(false)).unwrap(),
            None
        );
        assert!(check_inbox_target_responder(&store, &owner_card, &carol, sc(true))
            .unwrap_err()
            .starts_with(PERMISSION_DENIED_PREFIX));

        // Demoted Member with stale role:owner node is denied on role:owner and override_target.
        let bob = Caller::human("bob").unwrap();
        assert_eq!(
            check_inbox_target_responder(&store, &human_card, &bob, sc(false)).unwrap(),
            None
        );
        assert_eq!(
            check_inbox_target_responder(&store, &empty_card, &bob, sc(false)).unwrap(),
            None
        );
        assert!(check_inbox_target_responder(&store, &owner_card, &bob, sc(true))
            .unwrap_err()
            .starts_with(PERMISSION_DENIED_PREFIX));
        assert!(check_inbox_target_responder(&store, &admin_card, &bob, sc(true))
            .unwrap_err()
            .starts_with(PERMISSION_DENIED_PREFIX));

        // Suspended, revoked, Guest, unlisted, and human:owner are denied even on
        // role:human, empty-target, and explicitly self-targeted cards.
        for bad in ["human:susp", "human:rev", "human:dave", "human:eve", "human:owner"] {
            let caller = Caller::new(bad);
            let self_card = mk_dec(&store, vec![bad]);
            for card in [&owner_card, &human_card, &empty_card, &self_card] {
                let err = check_inbox_target_responder(&store, card, &caller, sc(true))
                    .expect_err(&format!("{bad} must be denied on {}", card.id));
                assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{bad}: {err}");
            }
        }
    }

    // 2. SingleUser parity: non-default human:alice stays allowed on targeted/role:human items
    //    even when caller passes default SingleUser("human:owner") scope.
    let su_store = in_memory_store();
    let su_alice_card = mk_dec(&su_store, vec!["human:alice"]);
    let su_open_card = mk_dec(&su_store, vec!["role:human"]);
    let su_owner_card = mk_dec(&su_store, vec!["role:owner"]);
    let su_scope = InboxResponderScope {
        tenancy: Some(&stale_su),
        ..Default::default()
    };
    assert_eq!(
        check_inbox_target_responder(&su_store, &su_alice_card, &alice, su_scope).unwrap(),
        None
    );
    assert_eq!(
        check_inbox_target_responder(&su_store, &su_open_card, &alice, su_scope).unwrap(),
        None
    );
    assert_eq!(
        check_inbox_target_responder(
            &su_store,
            &su_owner_card,
            &Caller::human("owner").unwrap(),
            InboxResponderScope::default(),
        )
        .unwrap(),
        None
    );
    // Static MultiUser listing human:owner still never treats human:owner as active owner/member.
    let err = check_inbox_target_responder(
        &su_store,
        &su_open_card,
        &Caller::human("owner").unwrap(),
        InboxResponderScope {
            tenancy: Some(&stale_mu),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");

    // 3. Empty store_members + store:meta multi_user fallback (matches rbac/members.rs).
    let meta_store = in_memory_store();
    meta_store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("human:alice".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:carol".into()),
                    tags: vec!["actor".into(), "human".into(), "role:admin".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:bob".into()),
                    tags: vec!["actor".into(), "human".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:guest".into()),
                    tags: vec!["actor".into(), "human".into(), "role:guest".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:owner".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:dis".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into(), "disabled".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:susp".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into(), "status:suspended".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:rev".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into(), "role:revoked".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:deny".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into(), "rbac:denied".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("store:meta".into()),
                    tags: vec!["kind:policy".into()],
                    owner: "human:alice".into(),
                    body: json!({ "profile": "shared" }),
                },
            ],
        )
        .unwrap();
    let m_owner = mk_dec(&meta_store, vec!["role:owner"]);
    let m_admin = mk_dec(&meta_store, vec!["role:admin"]);
    let m_open = mk_dec(&meta_store, vec![]);
    let m_bob = mk_dec(&meta_store, vec!["human:bob"]);
    for tenancy in [None, Some(&stale_su)] {
        let sc = InboxResponderScope { tenancy, ..Default::default() };
        assert_eq!(check_inbox_target_responder(&meta_store, &m_owner, &alice, sc).unwrap(), None);
        assert_eq!(
            check_inbox_target_responder(&meta_store, &m_admin, &Caller::human("carol").unwrap(), sc)
                .unwrap(),
            None
        );
        assert!(check_inbox_target_responder(
            &meta_store,
            &m_owner,
            &Caller::human("carol").unwrap(),
            sc
        )
        .is_err());
        assert!(check_inbox_target_responder(
            &meta_store,
            &m_owner,
            &Caller::human("bob").unwrap(),
            sc
        )
        .is_err());
        for bad in [
            "human:owner",
            "human:guest",
            "human:dis",
            "human:susp",
            "human:rev",
            "human:deny",
        ] {
            let err = check_inbox_target_responder(&meta_store, &m_open, &Caller::new(bad), sc)
                .expect_err(&format!("{bad} must be denied on empty-roster MultiUser"));
            assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{bad}: {err}");
        }
    }
    resolve_decision_inbox_node(&meta_store, &Caller::human("bob").unwrap(), &m_bob.id, Some("yes"), false)
        .expect("targeted non-revoked human resolves ordinary decision when no roster is supplied");
}

#[test]
fn multi_user_computer_approval_requires_owner_in_resolver_and_raw_commits() {
    use impromptu_services::computer_approval::{
        create_computer_approval_inbox_node, ComputerApprovalReq, TRIGGER_HOST_OPEN,
        TRIGGER_SAFETY_DECISION,
    };
    use impromptu_services::inbox::{
        check_inbox_target_responder, create_decision_inbox_node, resolve_decision_inbox_node,
        DecisionInboxReq, DecisionPromptKind,
    };

    let assert_no_leak = |msg: &str| {
        for bad in [
            "computer-use",
            "approval",
            "/respond",
            TRIGGER_HOST_OPEN,
            TRIGGER_SAFETY_DECISION,
        ] {
            assert!(!msg.contains(bad), "leaked {bad:?} in {msg}");
        }
    };

    let store = in_memory_store();
    let now = store.now_ms();
    let alice = Caller::human("alice").unwrap();
    let dana = Caller::human("dana").unwrap();
    let carol = Caller::human("carol").unwrap();
    let bob = Caller::human("bob").unwrap();
    let dave = Caller::human("dave").unwrap();
    let worker = Caller::agent("w1").unwrap();
    let alice_ctx = TrustedContext::for_turn(
        "human:alice",
        "human:alice",
        None,
        false,
        TenancyMode::multi_user(["human:alice"], BTreeMap::new()),
    );
    for (p, role) in [
        ("human:alice", StoreMemberRole::Owner),
        ("human:dana", StoreMemberRole::Owner),
        ("human:carol", StoreMemberRole::Admin),
        ("human:bob", StoreMemberRole::Member),
        ("human:dave", StoreMemberRole::Guest),
    ] {
        upsert_store_member(
            &store,
            &alice_ctx,
            StoreMember::new(p, role, StoreMemberStatus::Active, now),
            None,
            now,
        )
        .unwrap();
    }
    store
        .register_commit_validator(Arc::new(InboxResponseValidator::default()))
        .unwrap();

    // Canonical card uses ["role:owner", "agent:w1"] and resolves cleanly for Owner (no override).
    let (canon_id, _, _) = create_computer_approval_inbox_node(
        &store,
        "agent:w1",
        &ComputerApprovalReq {
            trigger: TRIGGER_HOST_OPEN.into(),
            principal: "agent:w1".into(),
            session_id: None,
            tool: "computer_host_open".into(),
            args: json!({ "scope": "window", "allowed_apps": ["com.example.editor"] }),
            explanation: None,
            challenge_nonce: "0123456789abcdef0123456789abcdef".into(),
            action_digest_sha256: None,
            expires_at_ms: now + 60_000,
        },
    )
    .unwrap();
    assert_eq!(
        store.node_get(&canon_id).unwrap().unwrap().body["handles"],
        json!(["role:owner", "agent:w1"])
    );

    // Legacy cards (role:human, omitted handles, padded trigger, legacy kind: "decision").
    let mk_legacy = |trigger: &str, handles: Vec<&str>| {
        create_decision_inbox_node(
            &store,
            DecisionInboxReq {
                decision_kind: DecisionPromptKind::Choice,
                question: "Confirm?".into(),
                title: None,
                context: None,
                options: vec!["approve".into(), "deny".into()],
                requested_by: "agent:w1".into(),
                target_handles: handles.into_iter().map(str::to_string).collect(),
                subject: None,
                metadata: Some(json!({ "trigger": trigger })),
            },
        )
        .unwrap()
        .0
    };
    let legacy_human = mk_legacy(TRIGGER_HOST_OPEN, vec!["role:human", "agent:w1"]);
    let legacy_empty = mk_legacy(TRIGGER_SAFETY_DECISION, vec![]);
    let legacy_padded = mk_legacy("  host_session_open \t", vec!["role:human", "human:bob"]);
    let non_prefix_id = "custom-cu-card";
    store
        .node_put(
            &worker,
            NodePutReq {
                id: Some(non_prefix_id.into()),
                tags: vec![INBOX_NODE_KIND.into(), "status:pending".into(), "attention:decision".into()],
                body: json!({
                    "kind": "decision",
                    "status": "pending",
                    "decision_kind": "choice",
                    "options": ["approve", "deny"],
                    "metadata": { "trigger": TRIGGER_SAFETY_DECISION },
                }),
                expected_version: None,
            },
        )
        .unwrap();

    for cid in [&canon_id, &legacy_human, &legacy_empty, &legacy_padded, &non_prefix_id.to_string()] {
        let cur = store.node_get(cid).unwrap().unwrap();
        for bad in [&carol, &bob, &dave, &Caller::human("owner").unwrap()] {
            let err = resolve_decision_inbox_node(&store, bad, cid, Some("approve"), false)
                .expect_err(&format!("{} must not resolve {cid}", bad.principal));
            assert_no_leak(&err);

            // Raw PutNode resolution blocked.
            let mut next_body = cur.body.clone();
            next_body["status"] = json!("responded");
            next_body["answer"] = json!("approve");
            let put_err = store
                .commit_as(
                    bad,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(cid.clone()),
                        tags: vec![INBOX_NODE_KIND.into(), "status:responded".into()],
                        owner: cur.owner.clone(),
                        body: next_body,
                    }],
                )
                .expect_err(&format!("{} raw PutNode must fail on {cid}", bad.principal));
            assert!(matches!(put_err, CommitError::PermissionDenied(_)), "{put_err}");
            assert_no_leak(&put_err.to_string());

            // Raw EmitEvent(decision.resolved) blocked.
            let ev_err = store
                .commit_as(
                    bad,
                    &[],
                    &[CommitOp::EmitEvent {
                        kind: DECISION_RESOLVED_EVENT.into(),
                        actor: bad.principal.clone(),
                        target: cid.clone(),
                        payload: json!({ "answer": "approve", "cancelled": false }),
                    }],
                )
                .expect_err(&format!("{} raw EmitEvent must fail on {cid}", bad.principal));
            assert!(matches!(ev_err, CommitError::PermissionDenied(_)), "{ev_err}");
            assert_no_leak(&ev_err.to_string());
        }
    }

    // Member cannot strip metadata.trigger via PatchNode (even on a non-inbox_* ID)
    // or inject metadata.trigger into an ordinary decision_request.
    assert!(store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::PatchNode {
                id: non_prefix_id.into(),
                patch: json!({ "metadata": null }),
                actor: bob.principal.clone(),
            }],
        )
        .is_err());
    let ord_id = "custom-ord-dec";
    put_pending_inbox(
        &store,
        &worker,
        ord_id,
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("decision_kind", json!("choice"))
            .with_field("options", json!(["approve", "deny"])),
    );
    assert!(store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::PatchNode {
                id: ord_id.into(),
                patch: json!({ "metadata": { "trigger": TRIGGER_HOST_OPEN } }),
                actor: bob.principal.clone(),
            }],
        )
        .is_err());

    // Target-list check stays ordered BEFORE the Owner-only check (non-leaking).
    let targeted_id = mk_legacy(TRIGGER_HOST_OPEN, vec!["human:alice"]);
    let targeted = store.node_get(&targeted_id).unwrap().unwrap();
    for (caller, ovr) in [(&bob, false), (&bob, true), (&carol, false), (&dana, false)] {
        let err = check_inbox_target_responder(
            &store,
            &targeted,
            caller,
            InboxResponderScope { override_target: ovr, ..Default::default() },
        )
        .unwrap_err();
        assert!(err.contains("not a listed target"), "{}: {err}", caller.principal);
        assert_no_leak(&err);
    }

    // Owner clamped to Request provenance cannot resolve a computer approval card.
    let req_store = store.clone().with_commit_meta(CommitMeta {
        provenance: Some(CommitProvenance::Request),
        ..Default::default()
    });
    assert!(resolve_decision_inbox_node(&req_store, &alice, &canon_id, Some("approve"), false).is_err());

    // Active Owner resolves canonical card at v2 with closed 18 keys (no overridden_target)
    // and provenance == "directive".
    let before = store.head_seq().unwrap();
    let resolved =
        resolve_decision_inbox_node(&store, &alice, &canon_id, Some("approve"), false).unwrap();
    assert_eq!(resolved.version, 2);
    assert!(resolved.body.get("overridden_target").is_none());
    assert_eq!(resolved.body.as_object().unwrap().len(), 18);
    let evs = store.events_since(before, Some(20)).unwrap();
    let res_ev = evs
        .iter()
        .find(|e| e.kind == DECISION_RESOLVED_EVENT && e.target == canon_id)
        .unwrap();
    assert_eq!(res_ev.payload.get("provenance"), Some(&json!("directive")));

    // Non-Owner human and Guest-owned agent cannot raw-create pending/pre-resolved CU cards.
    for (caller, status) in [(&bob, "pending"), (&carol, "responded"), (&Caller::agent("dave--bot").unwrap(), "pending")] {
        let mut body = json!({
            "inbox_kind": "decision_request",
            "status": status,
            "decision_kind": "choice",
            "options": ["approve", "deny"],
            "metadata": { "trigger": TRIGGER_HOST_OPEN },
        });
        if status == "responded" {
            body["answer"] = json!("approve");
        }
        let err = store
            .commit_as(
                caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some(format!("inbox-raw-{}-{status}", caller.principal.replace(':', "-"))),
                    tags: vec![INBOX_NODE_KIND.into(), format!("status:{status}")],
                    owner: caller.principal.clone(),
                    body,
                }],
            )
            .expect_err(&format!("{} raw create {status} must fail", caller.principal));
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{err}");
    }

    // Ordinary input_request carrying metadata.trigger is NOT a decision_request; Member resolves it.
    let inp = put_pending_inbox(
        &store,
        &worker,
        "inbox-inp-trigger-note",
        InboxNode::pending(InboxItemKind::InputRequest)
            .with_field("metadata", json!({ "trigger": TRIGGER_HOST_OPEN })),
    );
    resolve_input_inbox_node_scoped(
        &store,
        &bob,
        &inp,
        false,
        json!({ "value": "ok", "text": "ok" }),
        InboxResponderScope::default(),
    )
    .expect("Member resolves ordinary input_request");

    // Empty-roster store:meta multi_user: InboxResponseValidator consults is_multi_user_state
    // for non-human callers (ctx.auth.multi_user == false), blocks human:owner & disabled owner,
    // and stamps provenance == "directive" when active role:owner resolves a CU card.
    let meta_store = in_memory_store();
    let mnow = meta_store.now_ms();
    meta_store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("human:alice".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:owner".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:dis".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into(), "disabled".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("agent:rev".into()),
                    tags: vec!["actor".into(), "agent".into(), "status:suspended".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("store:meta".into()),
                    tags: vec!["kind:policy".into()],
                    owner: "human:alice".into(),
                    body: json!({ "tenancy": "multi_user" }),
                },
            ],
        )
        .unwrap();
    meta_store
        .register_commit_validator(Arc::new(InboxResponseValidator::default()))
        .unwrap();
    let (m_cu_id, _, _) = create_computer_approval_inbox_node(
        &meta_store,
        "agent:w1",
        &ComputerApprovalReq {
            trigger: TRIGGER_SAFETY_DECISION.into(),
            principal: "agent:w1".into(),
            session_id: Some("cs-1".into()),
            tool: "computer_act".into(),
            args: json!({ "action": "click", "x": 1.0, "y": 2.0 }),
            explanation: None,
            challenge_nonce: "fedcba9876543210fedcba9876543210".into(),
            action_digest_sha256: None,
            expires_at_ms: mnow + 60_000,
        },
    )
    .unwrap();
    for bad in ["human:owner", "human:dis"] {
        assert!(matches!(
            meta_store.commit_as(
                &Caller::new(bad),
                &[],
                &[CommitOp::EmitEvent {
                    kind: DECISION_RESOLVED_EVENT.into(),
                    actor: bad.into(),
                    target: m_cu_id.clone(),
                    payload: json!({ "answer": "approve", "cancelled": false }),
                }],
            ),
            Err(CommitError::PermissionDenied(_))
        ));
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let v = InboxResponseValidator::default();
    let rev_ctx = CommitValidateContext {
        caller: Caller::agent("rev").unwrap(),
        auth: CommitCallerAuth { multi_user: false, ..Default::default() },
        ..Default::default()
    };
    let rev_sf = Some(meta_store.scoped_state_fn("agent:rev"));
    assert!(matches!(
        rt.block_on(v.validate(
            &rev_ctx,
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox-rev-cu".into()),
                tags: vec![INBOX_NODE_KIND.into(), "status:pending".into()],
                owner: "agent:rev".into(),
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "metadata": { "trigger": TRIGGER_HOST_OPEN },
                }),
            }],
            &rev_sf,
        )),
        Err(CommitError::PermissionDenied(_))
    ));
    let m_before = meta_store.head_seq().unwrap();
    resolve_decision_inbox_node(&meta_store, &alice, &m_cu_id, Some("approve"), false).unwrap();
    let m_ev = meta_store
        .events_since(m_before, Some(20))
        .unwrap()
        .into_iter()
        .find(|e| e.kind == DECISION_RESOLVED_EVENT && e.target == m_cu_id)
        .unwrap();
    assert_eq!(m_ev.payload.get("provenance"), Some(&json!("directive")));

    // Status-tag normalization on anonymous PutNode { id: None } and from_status_tags.
    assert_eq!(
        InboxItemStatus::from_status_tags(&["  STATUS:RESPONDED ".into()]).unwrap(),
        Some(InboxItemStatus::Responded)
    );
    assert!(InboxItemStatus::from_status_tags(&["status:pending".into(), "STATUS:DENIED".into()]).is_err());
    assert!(matches!(
        store.commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: None,
                tags: vec!["INBOX".into(), "STATUS:RESPONDED".into()],
                owner: worker.principal.clone(),
                body: json!({ "inbox_kind": "input_request", "response": { "value": "x" } }),
            }],
        ),
        Err(CommitError::PermissionDenied(_))
    ));
}

#[test]
fn inbox_review_resolver_enforces_downward_only_provenance_and_revocation() {
    use impromptu_core::StateFn;
    use serde_json::Value;

    let seed_review_card = |store: &Store, seed_caller: &Caller| {
        store
            .node_put(
                seed_caller,
                NodePutReq {
                    id: Some("task-rev-1".into()),
                    tags: vec!["task".into(), "status:approved".into()],
                    body: json!({ "status": "approved" }),
                    expected_version: None,
                },
            )
            .unwrap();
        put_pending_inbox(
            store,
            seed_caller,
            "inbox-rev-1",
            InboxNode::pending(InboxItemKind::ReviewRequest)
                .with_field("task_id", json!("task-rev-1")),
        );
    };
    let mk_rev_ev = |actor: &str, prov: Option<Value>| {
        let mut pl = json!({
            "task_id": "task-rev-1",
            "verdict": "approve",
            "prev_status": "in_review",
            "status": "approved",
        });
        if let Some(p) = prov {
            pl["provenance"] = p;
        }
        serde_json::to_value(StoreEvent {
            seq: 10,
            kind: "task.reviewed".into(),
            actor: actor.into(),
            target: "task-rev-1".into(),
            payload: pl,
            created_at: 1_000,
            client_op_id: None,
        })
        .unwrap()
    };
    let override_sf = |base: &StateFn, key: String, resp: Result<Option<Value>, String>| -> StateFn {
        let inner = Arc::clone(base);
        Arc::new(move |k: String| {
            if k == key {
                let out = resp.clone();
                return Box::pin(async move { out });
            }
            inner(k)
        })
    };
    let spoof_cases = [
        (None, json!({})),
        (Some(json!("directive")), json!({})),
        (Some(json!("request")), json!({})),
        (None, json!({ "provenance": "directive" })),
        (Some(json!("directive")), json!({ "provenance": "directive" })),
    ];
    let revoked_tags = [
        "status:suspended",
        "role:revoked",
        "rbac:denied",
        "disabled",
        "  STATUS:SUSPENDED ",
        " Role:Revoked\t",
        " RBAC:DENIED ",
        " Disabled ",
    ];

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

    // 1. Populated store_members (without store:meta).
    let store = in_memory_store();
    let sc = Caller::store();
    seed_review_card(&store, &sc);
    ensure_store_members_table(&store).unwrap();
    let now = store.now_ms();
    for (p, role, status) in [
        ("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active),
        ("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active),
        ("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active),
        ("human:dave", StoreMemberRole::Guest, StoreMemberStatus::Active),
        ("human:susp", StoreMemberRole::Member, StoreMemberStatus::Suspended),
        ("human:rev", StoreMemberRole::Admin, StoreMemberStatus::Revoked),
        ("human:owner", StoreMemberRole::Owner, StoreMemberStatus::Active),
        ("human:OWNER", StoreMemberRole::Owner, StoreMemberStatus::Active),
        ("human:Mixed", StoreMemberRole::Member, StoreMemberStatus::Active),
    ] {
        let op = CommitOp::table_put(
            STORE_PRINCIPAL,
            &StoreMember::new(p, role, status, now),
            false,
        )
        .unwrap();
        store.backend().commit(&[], &[op]).unwrap();
    }
    let sf = store.scoped_state_fn(STORE_PRINCIPAL);
    rt.block_on(async {
        for bad in [
            "human:dave",
            "human:susp",
            "human:rev",
            "human:mallory",
            "human:owner",
            "human:OWNER",
        ] {
            for (ev_p, meta) in &spoof_cases {
                let planned = plan_task_linked_review_inbox_after_commit(
                    &mk_rev_ev(bad, ev_p.clone()),
                    meta,
                    &sf,
                )
                .await
                .unwrap();
                assert!(
                    planned.is_empty(),
                    "populated roster must skip {bad} with ev={ev_p:?} meta={meta}"
                );
            }
        }
        // All 4 revoked tags (canonical and padded/mixed-case), deleted: true, and lowercase alias.
        for tag in revoked_tags {
            let bad_sf = override_sf(
                &sf,
                "node:human:bob".into(),
                Ok(Some(json!({ "id": "human:bob", "tags": ["actor", "human", tag] }))),
            );
            for (ev_p, meta) in &spoof_cases {
                let planned = plan_task_linked_review_inbox_after_commit(
                    &mk_rev_ev("human:bob", ev_p.clone()),
                    meta,
                    &bad_sf,
                )
                .await
                .unwrap();
                assert!(planned.is_empty(), "revoked tag {tag:?} must skip bob");
            }
        }
        let del_sf = override_sf(
            &sf,
            "node:human:alice".into(),
            Ok(Some(json!({ "id": "human:alice", "tags": ["role:owner"], "deleted": true }))),
        );
        let alias_rev_sf = override_sf(
            &sf,
            "node:human:mixed".into(),
            Ok(Some(json!({ "id": "human:mixed", "tags": [" ROLE:REVOKED "] }))),
        );
        let alias_del_sf = override_sf(
            &sf,
            "node:human:mixed".into(),
            Ok(Some(json!({ "id": "human:mixed", "tags": [], "deleted": true }))),
        );
        for (actor, test_sf, label) in [
            ("human:alice", &del_sf, "deleted"),
            ("human:Mixed", &alias_rev_sf, "lowercase alias revoked"),
            ("human:Mixed", &alias_del_sf, "lowercase alias deleted"),
        ] {
            let planned = plan_task_linked_review_inbox_after_commit(
                &mk_rev_ev(actor, Some(json!("directive"))),
                &json!({ "provenance": "directive" }),
                test_sf,
            )
            .await
            .unwrap();
            assert!(planned.is_empty(), "{label} must skip {actor}");
        }
        // Non-object actor node (exact and alias) and StateFn read errors return Err.
        for (actor, key, resp, label) in [
            ("human:bob", "node:human:bob", Ok(Some(json!("not-obj"))), "non-object string"),
            ("human:bob", "node:human:bob", Ok(Some(json!(["bad"]))), "non-object array"),
            ("human:Mixed", "node:human:mixed", Ok(Some(json!(42))), "alias non-object"),
            ("human:bob", "node:human:bob", Err("boom node".into()), "node read err"),
            ("human:Mixed", "node:human:mixed", Err("boom alias".into()), "alias read err"),
        ] {
            let bad_sf = override_sf(&sf, key.into(), resp);
            assert!(
                plan_task_linked_review_inbox_after_commit(
                    &mk_rev_ev(actor, Some(json!("directive"))),
                    &json!({ "provenance": "directive" }),
                    &bad_sf,
                )
                .await
                .is_err(),
                "{label} must return Err"
            );
        }
        // Corrupt store_members role/status (including on human:owner and suspended+bad role) -> Err.
        for (actor, role, status) in [
            ("human:owner", "bogus", "active"),
            ("human:owner", "owner", "zombie"),
            ("human:owner", "bogus", "suspended"),
            ("human:bob", "bogus", "active"),
            ("human:bob", "member", "zombie"),
            ("human:bob", "bogus", "suspended"),
        ] {
            let key = format!("table:store_members?pk={}", actor.replace(':', "%3A"));
            let row = json!({
                "principal": actor,
                "role": role,
                "status": status,
                "joined_at_ms": 1,
                "updated_at_ms": 1,
            });
            let bad_sf = override_sf(&sf, key, Ok(Some(row)));
            assert!(
                plan_task_linked_review_inbox_after_commit(
                    &mk_rev_ev(actor, Some(json!("directive"))),
                    &json!({ "provenance": "directive" }),
                    &bad_sf,
                )
                .await
                .is_err(),
                "corrupt row {actor} role={role} status={status} must return Err"
            );
        }
        // Active Owner, Admin, Member still resolve pending review_request cards (unless untrusted).
        for good in ["human:alice", "human:carol", "human:bob"] {
            let planned = plan_task_linked_review_inbox_after_commit(
                &mk_rev_ev(good, Some(json!("request"))),
                &json!({}),
                &sf,
            )
            .await
            .unwrap();
            assert_eq!(planned.len(), 1, "active {good} must resolve");
            let untrusted = plan_task_linked_review_inbox_after_commit(
                &mk_rev_ev(good, Some(json!("untrusted_data"))),
                &json!({ "provenance": "directive" }),
                &sf,
            )
            .await
            .unwrap();
            assert!(untrusted.is_empty(), "untrusted {good} must stay skipped");
        }
    });

    // 2. store:meta-only MultiUser (empty/absent store_members).
    let meta_store = in_memory_store();
    seed_review_card(&meta_store, &sc);
    meta_store
        .commit_as(
            &sc,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("store:meta".into()),
                    tags: vec!["kind:policy".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "profile": "shared" }),
                },
                CommitOp::PutNode {
                    id: Some("human:guest".into()),
                    tags: vec!["actor".into(), "human".into(), "role:guest".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:guestmem".into()),
                    tags: vec!["actor".into(), "role:guest".into(), "role:member".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:admg".into()),
                    tags: vec!["actor".into(), "role:admin".into(), "role:guest".into()],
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
                    id: Some("human:owner".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();
    let msf = meta_store.scoped_state_fn(STORE_PRINCIPAL);
    rt.block_on(async {
        for bad in ["human:owner", "human:OWNER", "human:guest", "human:Guest", "human:guestmem"] {
            for (ev_p, meta) in &spoof_cases {
                let planned = plan_task_linked_review_inbox_after_commit(
                    &mk_rev_ev(bad, ev_p.clone()),
                    meta,
                    &msf,
                )
                .await
                .unwrap();
                assert!(
                    planned.is_empty(),
                    "store:meta-only MultiUser must skip {bad} with ev={ev_p:?} meta={meta}"
                );
            }
        }
        let padded_guest_sf = override_sf(
            &msf,
            "node:human:bob".into(),
            Ok(Some(json!({ "id": "human:bob", "tags": [" ROLE:GUEST "] }))),
        );
        assert!(plan_task_linked_review_inbox_after_commit(
            &mk_rev_ev("human:bob", Some(json!("directive"))),
            &json!({}),
            &padded_guest_sf,
        )
        .await
        .unwrap()
        .is_empty());
        for good in ["human:bob", "human:admg"] {
            let planned = plan_task_linked_review_inbox_after_commit(
                &mk_rev_ev(good, None),
                &json!({}),
                &msf,
            )
            .await
            .unwrap();
            assert_eq!(planned.len(), 1, "store:meta-only active {good} must resolve");
        }
    });

    // 3. SingleUser human:owner (absent actor node) still resolves; revoked actor node skips.
    let su_store = in_memory_store();
    seed_review_card(&su_store, &sc);
    let susf = su_store.scoped_state_fn(STORE_PRINCIPAL);
    rt.block_on(async {
        let planned = plan_task_linked_review_inbox_after_commit(
            &mk_rev_ev("human:owner", None),
            &json!({}),
            &susf,
        )
        .await
        .unwrap();
        assert_eq!(planned.len(), 1, "SingleUser human:owner with absent node must resolve");
        let rev_su = override_sf(
            &susf,
            "node:human:owner".into(),
            Ok(Some(json!({ "id": "human:owner", "tags": [" disabled "] }))),
        );
        assert!(plan_task_linked_review_inbox_after_commit(
            &mk_rev_ev("human:owner", Some(json!("directive"))),
            &json!({}),
            &rev_su,
        )
        .await
        .unwrap()
        .is_empty());
    });
}

#[test]
fn inbox_validator_checks_candidate_approvers_and_decision_quorum_excludes_guest_and_default_owner()
{
    use impromptu_services::inbox::resolve_decision_inbox_node;

    // 1. check_tool_access_approver_state rejects callers outside candidate_approvers and
    //    approval_policy.approvers (both on raw PutNode and resolution event).
    let store = in_memory_store();
    let sc = Caller::store();
    ensure_store_members_table(&store).unwrap();
    let now = store.now_ms();
    for (p, role) in [
        ("human:alice", StoreMemberRole::Owner),
        ("human:bob", StoreMemberRole::Admin),
        ("human:dave", StoreMemberRole::Admin),
        ("human:guest", StoreMemberRole::Guest),
        ("human:owner", StoreMemberRole::Owner),
        ("human:OWNER", StoreMemberRole::Owner),
    ] {
        let op = CommitOp::table_put(
            STORE_PRINCIPAL,
            &StoreMember::new(p, role, StoreMemberStatus::Active, now),
            false,
        )
        .unwrap();
        store.backend().commit(&[], &[op]).unwrap();
    }
    let cases = [
        (
            "inbox:cand-top",
            InboxNode::pending(InboxItemKind::ToolAccessRequest)
                .with_field("principal", json!("agent:team"))
                .with_field("candidate_approvers", json!(["human:alice", "human:bob"])),
        ),
        (
            "inbox:cand-nested",
            InboxNode::pending(InboxItemKind::ToolAccessRequest)
                .with_field("principal", json!("agent:team"))
                .with_field(
                    "approval_policy",
                    json!({ "rule": "first", "approvers": ["human:alice", "human:bob"] }),
                ),
        ),
    ];
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let validator = InboxResponseValidator::default();
    let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));
    for (id, inbox) in cases {
        let node = put_pending_inbox(&store, &sc, id, inbox);
        let mut deny_body = node.body.clone();
        deny_body["status"] = json!("denied");
        deny_body["decision"] = json!("deny");
        let dave_ctx = CommitValidateContext {
            caller: Caller::new("human:dave"),
            auth: CommitCallerAuth {
                privilege: CommitPrivilege::Admin,
                provenance: Some(CommitProvenance::Request),
                multi_user: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let put_op = CommitOp::PutNode {
            id: Some(id.into()),
            tags: vec![INBOX_NODE_KIND.into(), "status:denied".into()],
            owner: node.owner.clone(),
            body: deny_body,
        };
        let ev_op = CommitOp::EmitEvent {
            kind: TOOL_ACCESS_RESOLVED_EVENT.into(),
            actor: "human:dave".into(),
            target: id.into(),
            payload: json!({ "inbox_node_id": id, "decision": "deny", "status": "denied" }),
        };
        for op in [&put_op, &ev_op] {
            let res = rt.block_on(validator.validate(&dave_ctx, &[], std::slice::from_ref(op), &sf));
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(_))),
                "unlisted admin dave must be rejected on {id}, got {res:?}"
            );
        }
        let bob_ctx = CommitValidateContext {
            caller: Caller::new("human:bob"),
            auth: dave_ctx.auth,
            ..Default::default()
        };
        rt.block_on(validator.validate(&bob_ctx, &[], &[put_op], &sf))
            .unwrap_or_else(|e| panic!("listed admin bob may deny {id}: {e}"));
    }

    // 2. min_approver_role: "guest" excludes active Guest and human:owner/human:OWNER from
    //    effective_eligible, and blocks Guest and human:owner/human:OWNER from voting.
    put_pending_inbox(
        &store,
        &sc,
        "inbox:dec-guest",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("decision_kind", json!("choice"))
            .with_field("options", json!(["approve", "reject"]))
            .with_field(
                "approval_policy",
                json!({ "rule": "everyone", "min_approver_role": "guest" }),
            ),
    );
    for bad in ["human:guest", "human:owner", "human:OWNER"] {
        assert!(
            resolve_decision_inbox_node(&store, &Caller::new(bad), "inbox:dec-guest", Some("approve"), false)
                .is_err(),
            "{bad} must not vote on decision quorum"
        );
    }
    let after_alice = resolve_decision_inbox_node(
        &store,
        &Caller::new("human:alice"),
        "inbox:dec-guest",
        Some("approve"),
        false,
    )
    .expect("alice votes on decision quorum");
    assert_eq!(
        after_alice.body["eligible_count"], 3,
        "only alice, bob, dave are eligible (not guest, human:owner, or human:OWNER)"
    );
    assert_eq!(after_alice.body["required_approvals"], 3);

    // 3. Explicit candidate_approvers: ["human:owner", "human:alice"] drops human:owner on MultiUser.
    put_pending_inbox(
        &store,
        &sc,
        "inbox:dec-explicit",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("decision_kind", json!("choice"))
            .with_field("options", json!(["approve", "reject"]))
            .with_field(
                "approval_policy",
                json!({
                    "rule": "everyone",
                    "min_approver_role": "owner",
                    "candidate_approvers": ["human:owner", "human:alice"]
                }),
            ),
    );
    let resolved = resolve_decision_inbox_node(
        &store,
        &Caller::new("human:alice"),
        "inbox:dec-explicit",
        Some("approve"),
        false,
    )
    .expect("alice alone satisfies everyone once human:owner is dropped");
    assert_eq!(resolved.body["eligible_count"], 1);
    assert_eq!(resolved.body["status"], "resolved");
}

struct DecisionProbeBackend {
    inner: Arc<dyn StoreBackend>,
    nodes: std::sync::Mutex<BTreeMap<String, impromptu_store::Node>>,
    member_reads: std::sync::atomic::AtomicUsize,
}

impl DecisionProbeBackend {
    fn new(inner: Arc<dyn StoreBackend>) -> Self {
        Self {
            inner,
            nodes: std::sync::Mutex::new(BTreeMap::new()),
            member_reads: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn set_node(&self, node: impromptu_store::Node) {
        self.nodes.lock().unwrap().insert(node.id.clone(), node);
    }

    fn member_reads(&self) -> usize {
        self.member_reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn reset_member_reads(&self) {
        self.member_reads.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

impl StoreBackend for DecisionProbeBackend {
    fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(s)
    }
    fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(s)
    }
    fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
        if let StoreRead::Node { ref id } = q {
            if let Some(n) = self.nodes.lock().unwrap().get(id).cloned() {
                return Ok(StoreReadResult::Node(Some(n)));
            }
        }
        self.inner.read(q)
    }
    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        if spec.name == impromptu_services::rbac::STORE_MEMBERS_TABLE {
            self.member_reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        self.inner.try_read_table_spec(spec, req)
    }
    fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
        self.inner.commit(pre, ops)
    }
    fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(h)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }
}

fn canonical_decision_sha(body: &serde_json::Value) -> String {
    const STRIP: &[&str] = &[
        "inbox_kind",
        "status",
        "attention_reason",
        "blocked_kind",
        "approvals",
        "approved_by_list",
        "approval_count",
        "rejections",
        "reject_count",
        "eligible_count",
        "required_approvals",
        "verdict",
        "decision",
        "answer",
        "response",
        "resolved_by",
        "resolved_at",
        "rejection_reason",
        "overridden_target",
    ];
    let mut copy = body.clone();
    if let Some(obj) = copy.as_object_mut() {
        for k in STRIP {
            obj.remove(*k);
        }
    }
    impromptu_core::state::sha256_hex_json(&copy)
}

fn make_decision_vote_op(
    inbox_id: &str,
    voter: &str,
    verdict: impromptu_store::policy::ApprovalVerdict,
    op: &str,
    params_sha: &str,
) -> CommitOp {
    use impromptu_store::policy::{approval_vote_node_id, ApprovalVoteBody};
    CommitOp::PutNode {
        id: Some(approval_vote_node_id(inbox_id, voter)),
        tags: vec!["approval_vote".into(), verdict.tag_str().into()],
        owner: voter.to_string(),
        body: serde_json::to_value(ApprovalVoteBody {
            approval_id: inbox_id.to_string(),
            voter: voter.to_string(),
            verdict,
            op: op.to_string(),
            params_sha256: params_sha.to_string(),
            voted_at_ms: 1_000,
        })
        .unwrap(),
    }
}

fn seed_roster_member(store: &Store, principal: &str, role: StoreMemberRole, status: StoreMemberStatus) {
    let op = CommitOp::table_put(
        STORE_PRINCIPAL,
        &StoreMember::new(principal, role, status, store.now_ms()),
        false,
    )
    .unwrap();
    store.backend().commit(&[], &[op]).unwrap();
}

#[test]
fn decision_quorum_multi_vote_completes_on_hooked_store_and_validates_params_and_answers() {
    use impromptu_services::inbox::resolve_decision_inbox_node;
    use impromptu_store::policy::approval_vote_node_id;

    let store = in_memory_store();
    ensure_store_members_table(&store).unwrap();
    seed_roster_member(&store, "human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active);
    seed_roster_member(&store, "human:bob", StoreMemberRole::Admin, StoreMemberStatus::Active);
    seed_roster_member(&store, "human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active);
    let rbac = Rbac::new(RbacConfig { enabled: true, ..Default::default() });
    store.mutate_hook_context(|hctx| Plugin::register(&rbac, hctx)).unwrap();
    store.register_commit_validator(Arc::new(InboxResponseValidator::default())).unwrap();

    let alice = Caller::new("human:alice");
    let bob = Caller::new("human:bob");
    let carol = Caller::new("human:carol");
    let sc = Caller::store();

    // 1. 3-voter everyone (legacy body omitting inbox_kind/attention_reason/blocked_kind,
    //    params_sha256, and top-level required_approvals): vote 1 Pending -> vote 2 Pending ->
    //    vote 3 Resolved.
    store
        .backend()
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox:dec-ev3".into()),
                tags: vec![INBOX_NODE_KIND.into(), "status:pending".into()],
                owner: "agent:team".into(),
                body: json!({
                    "kind": "decision_request",
                    "prompt": "Ship release?",
                    "decision_kind": "choice",
                    "options": ["yes", "no"],
                    "approval_policy": { "rule": "everyone", "min_approver_role": "admin" },
                }),
            }],
        )
        .unwrap();

    // Invalid Approve answers (wrong option, blank, None) fail before writing vote:*.
    for bad_ans in [Some("maybe"), Some("   "), None] {
        let err = resolve_decision_inbox_node(&store, &alice, "inbox:dec-ev3", bad_ans, false)
            .expect_err(&format!("invalid answer {bad_ans:?} must fail"));
        assert!(
            err.contains("answer"),
            "expected answer validation error for {bad_ans:?}, got: {err}"
        );
        assert!(
            store
                .node_get(&approval_vote_node_id("inbox:dec-ev3", "human:alice"))
                .unwrap()
                .is_none(),
            "invalid answer {bad_ans:?} must not write vote:*"
        );
    }

    let v1 = resolve_decision_inbox_node(&store, &alice, "inbox:dec-ev3", Some("yes"), false)
        .expect("vote 1/3");
    assert_eq!(v1.body["status"], "pending");
    assert_eq!(v1.body["approval_count"], 1);
    assert_eq!(v1.body["required_approvals"], 3);
    assert_eq!(v1.body["eligible_count"], 3);
    assert!(v1.body.get("params_sha256").is_none());

    let v2 = resolve_decision_inbox_node(&store, &bob, "inbox:dec-ev3", Some("yes"), false)
        .expect("vote 2/3");
    assert_eq!(v2.body["status"], "pending");
    assert_eq!(v2.body["approval_count"], 2);
    assert_eq!(v2.body["required_approvals"], 3);
    assert!(v2.body.get("params_sha256").is_none());

    let before_v3 = store.head_seq().unwrap();
    let v3 = resolve_decision_inbox_node(&store, &carol, "inbox:dec-ev3", Some(" yes "), false)
        .expect("vote 3/3");
    assert_eq!(v3.body["status"], "resolved");
    assert_eq!(v3.body["approval_count"], 3);
    assert_eq!(v3.body["required_approvals"], 3);
    assert_eq!(v3.body["answer"], "yes");
    assert!(v3.body.get("params_sha256").is_none());
    let ev3 = store
        .events_since(before_v3, Some(20))
        .unwrap()
        .into_iter()
        .find(|e| e.kind == DECISION_RESOLVED_EVENT && e.target == "inbox:dec-ev3")
        .expect("terminal DECISION_RESOLVED_EVENT");
    assert_eq!(ev3.payload["status"], "resolved");
    assert_eq!(ev3.payload["verdict"], "approve");
    assert_eq!(ev3.payload["cancelled"], false);
    assert_eq!(ev3.payload["answer"], "yes");
    assert_eq!(ev3.payload["response"]["value"], "yes");
    assert_eq!(ev3.payload["response"]["text"], "yes");
    assert_eq!(ev3.payload["response"]["verdict"], "approve");

    // 2. 2-of-3 quorum and majority without params_sha256 or top-level required_approvals.
    for (id, pol) in [
        (
            "inbox:dec-q23",
            json!({ "rule": "quorum", "quorum_count": 2, "min_approver_role": "admin" }),
        ),
        (
            "inbox:dec-m23",
            json!({ "rule": "majority", "min_approver_role": "admin" }),
        ),
    ] {
        put_pending_inbox(
            &store,
            &sc,
            id,
            InboxNode::pending(InboxItemKind::DecisionRequest)
                .with_field("prompt", json!("Enable feature?"))
                .with_field("decision_kind", json!("choice"))
                .with_field("options", json!(["yes", "no"]))
                .with_field("approval_policy", pol),
        );
        let a = resolve_decision_inbox_node(&store, &alice, id, Some("yes"), false).unwrap();
        assert_eq!(a.body["status"], "pending");
        assert_eq!(a.body["required_approvals"], 2);
        assert!(a.body.get("params_sha256").is_none());
        let b = resolve_decision_inbox_node(&store, &bob, id, Some("yes"), false).unwrap();
        assert_eq!(b.body["status"], "resolved");
        assert_eq!(b.body["approval_count"], 2);
        assert!(b.body.get("params_sha256").is_none());
    }

    // 3. Explicit policy.op and policy.params_sha256 are preserved verbatim on vote:*.
    let explicit_sha = "b".repeat(64);
    put_pending_inbox(
        &store,
        &sc,
        "inbox:dec-explicit-sha",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Run upgrade"))
            .with_field(
                "approval_policy",
                json!({
                    "rule": "first",
                    "op": "upgrade.apply",
                    "params_sha256": explicit_sha,
                }),
            ),
    );
    let exp_done = resolve_decision_inbox_node(
        &store,
        &alice,
        "inbox:dec-explicit-sha",
        Some("approve"),
        false,
    )
    .unwrap();
    assert_eq!(exp_done.body["status"], "resolved");
    let exp_vote = store
        .node_get(&approval_vote_node_id("inbox:dec-explicit-sha", "human:alice"))
        .unwrap()
        .unwrap();
    assert_eq!(exp_vote.body["op"], "upgrade.apply");
    assert_eq!(exp_vote.body["params_sha256"], explicit_sha);

    // 4. Early Reject (answer="reject" and cancelled=true) -> Denied even with options ["yes", "no"].
    for (id, ans, cancelled, want_ans) in [
        ("inbox:dec-rej-ans", Some("reject"), false, "reject"),
        ("inbox:dec-rej-cancel", None, true, "reject"),
        ("inbox:dec-rej-cancel-yes", Some("yes"), true, "reject"),
    ] {
        put_pending_inbox(
            &store,
            &sc,
            id,
            InboxNode::pending(InboxItemKind::DecisionRequest)
                .with_field("prompt", json!("Rotate key?"))
                .with_field("decision_kind", json!("choice"))
                .with_field("options", json!(["yes", "no"]))
                .with_field(
                    "approval_policy",
                    json!({ "rule": "everyone", "min_approver_role": "admin" }),
                ),
        );
        let p = resolve_decision_inbox_node(&store, &alice, id, Some("yes"), false).unwrap();
        assert_eq!(p.body["status"], "pending");
        let before = store.head_seq().unwrap();
        let d = resolve_decision_inbox_node(&store, &bob, id, ans, cancelled)
            .unwrap_or_else(|e| panic!("{id} early reject must pass: {e}"));
        assert_eq!(d.body["status"], "denied");
        assert_eq!(d.body["verdict"], "reject");
        assert_eq!(d.body["answer"], want_ans);
        assert_eq!(d.body["reject_count"], 1);
        assert!(d.body.get("params_sha256").is_none());
        let ev = store
            .events_since(before, Some(20))
            .unwrap()
            .into_iter()
            .find(|e| e.kind == DECISION_RESOLVED_EVENT && e.target == id)
            .expect("denied DECISION_RESOLVED_EVENT");
        assert_eq!(ev.payload["status"], "denied");
        assert_eq!(ev.payload["verdict"], "reject");
        assert_eq!(ev.payload["cancelled"], cancelled);
        assert_eq!(ev.payload["answer"], want_ans);
        assert_eq!(ev.payload["response"]["verdict"], "reject");
    }

    // 5. Mutating prompt between vote 1 and vote 2 fails with params_sha256 mismatch.
    put_pending_inbox(
        &store,
        &sc,
        "inbox:dec-mutate",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Deploy v1"))
            .with_field("decision_kind", json!("choice"))
            .with_field("options", json!(["yes", "no"]))
            .with_field(
                "approval_policy",
                json!({ "rule": "majority", "min_approver_role": "admin" }),
            ),
    );
    resolve_decision_inbox_node(&store, &alice, "inbox:dec-mutate", Some("yes"), false).unwrap();
    store
        .backend()
        .commit(
            &[],
            &[CommitOp::PatchNode {
                id: "inbox:dec-mutate".into(),
                patch: json!({ "prompt": "Delete database" }),
                actor: STORE_PRINCIPAL.into(),
            }],
        )
        .unwrap();
    let err = resolve_decision_inbox_node(&store, &bob, "inbox:dec-mutate", Some("yes"), false)
        .expect_err("mutated prompt must fail vote 2");
    assert!(err.contains("params_sha256"), "expected params_sha256 mismatch, got: {err}");
}

#[test]
fn decision_quorum_static_tenancy_mixed_case_revocation_override_meta_and_fast_path() {
    use impromptu_services::computer_approval::TRIGGER_SAFETY_DECISION;
    use impromptu_services::inbox::resolve_decision_inbox_node;

    // 1. Empty-roster static MultiUser Store: enforces scope.tenancy roles/eligibility and
    //    controller veto (including has_command_id && !explicit_or_multi), plus overridden_target.
    let tenancy = TenancyMode::multi_user(
        ["human:alice"],
        BTreeMap::from([
            ("human:bob".into(), PrincipalRole::Admin),
            ("human:carol".into(), PrincipalRole::Member),
        ]),
    );
    let store = in_memory_store();
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(tenancy.clone()),
        ..Default::default()
    });
    store.mutate_hook_context(|hctx| Plugin::register(&rbac, hctx)).unwrap();
    store
        .register_commit_validator(Arc::new(InboxResponseValidator::new(Some(tenancy.clone()))))
        .unwrap();
    let sc = Caller::store();
    let alice = Caller::new("human:alice");
    let bob = Caller::new("human:bob");
    let carol = Caller::new("human:carol");
    let scope = InboxResponderScope {
        tenancy: Some(&tenancy),
        ..Default::default()
    };

    // Default min_approver_role is Owner: Admin bob and Member carol rejected; Owner alice passes.
    put_pending_inbox(
        &store,
        &sc,
        "inbox:st-owner",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Owner only"))
            .with_field("approval_policy", json!({ "rule": "first" })),
    );
    for bad in [&bob, &carol] {
        let err =
            resolve_decision_inbox_node_scoped(&store, bad, "inbox:st-owner", Some("ok"), false, scope)
                .expect_err(&format!(
                    "{} must not satisfy default Owner min_approver_role",
                    bad.principal
                ));
        assert!(err.contains("permission denied"), "{}: {err}", bad.principal);
    }
    let before_st = store.head_seq().unwrap();
    let ok = resolve_decision_inbox_node_scoped(&store, &alice, "inbox:st-owner", Some("ok"), false, scope)
        .expect("static Owner resolves");
    assert_eq!(ok.body["status"], "resolved");
    let st_ev = store
        .events_since(before_st, Some(20))
        .unwrap()
        .into_iter()
        .find(|e| e.kind == DECISION_RESOLVED_EVENT && e.target == "inbox:st-owner")
        .unwrap();
    assert_eq!(st_ev.payload.get("provenance"), Some(&json!("directive")));

    // Static MultiUser without Rbac auth resolver still enforces scope.tenancy and stamps
    // CommitMeta via caller_commit_meta_for_tenancy (and allows Admin on min_approver_role=admin).
    let bare_static = in_memory_store();
    bare_static
        .register_commit_validator(Arc::new(InboxResponseValidator::new(Some(tenancy.clone()))))
        .unwrap();
    put_pending_inbox(
        &bare_static,
        &sc,
        "inbox:st-admin",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Admin quorum"))
            .with_field(
                "approval_policy",
                json!({ "rule": "everyone", "min_approver_role": "admin" }),
            ),
    );
    assert!(
        resolve_decision_inbox_node_scoped(&bare_static, &carol, "inbox:st-admin", Some("ok"), false, scope)
            .is_err(),
        "Member carol must be rejected on admin quorum"
    );
    let sa1 = resolve_decision_inbox_node_scoped(
        &bare_static,
        &alice,
        "inbox:st-admin",
        Some("ok"),
        false,
        scope,
    )
    .unwrap();
    assert_eq!(sa1.body["status"], "pending");
    assert_eq!(sa1.body["eligible_count"], 2);
    let before_sa2 = bare_static.head_seq().unwrap();
    let sa2 = resolve_decision_inbox_node_scoped(
        &bare_static,
        &bob,
        "inbox:st-admin",
        Some("ok"),
        false,
        scope,
    )
    .unwrap();
    assert_eq!(sa2.body["status"], "resolved");
    let sa2_ev = bare_static
        .events_since(before_sa2, Some(20))
        .unwrap()
        .into_iter()
        .find(|e| e.kind == DECISION_RESOLVED_EVENT && e.target == "inbox:st-admin")
        .unwrap();
    assert_eq!(sa2_ev.payload.get("provenance"), Some(&json!("request")));

    // Controller veto on has_command_id && !explicit_or_multi under static MultiUser.
    put_pending_inbox(
        &store,
        &sc,
        "inbox:st-cmd",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Approve command"))
            .with_field("command_id", json!("cmd:42"))
            .with_field("principal", json!("agent:alice--w")),
    );
    let veto_err = resolve_decision_inbox_node_scoped(
        &store,
        &alice,
        "inbox:st-cmd",
        Some("approve"),
        false,
        scope,
    )
    .expect_err("controller must not self-approve has_command_id decision");
    assert!(veto_err.contains("self-approve"), "{veto_err}");
    let cmd_ok = resolve_decision_inbox_node_scoped(
        &store,
        &bob,
        "inbox:st-cmd",
        Some("approve"),
        false,
        scope,
    )
    .expect("non-controller resolves has_command_id decision");
    assert_eq!(cmd_ok.body["status"], "responded");

    // Owner override preserves overridden_target on body (pending & terminal) and terminal event.
    let ovr_scope = InboxResponderScope {
        tenancy: Some(&tenancy),
        override_target: true,
        ..Default::default()
    };
    put_pending_inbox(
        &store,
        &sc,
        "inbox:st-ovr-1",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Targeted override first"))
            .with_field("target_handles", json!(["human:bob"]))
            .with_field(
                "approval_policy",
                json!({ "rule": "everyone", "min_approver_role": "admin" }),
            ),
    );
    let ov1 = resolve_decision_inbox_node_scoped(
        &store,
        &alice,
        "inbox:st-ovr-1",
        Some("approve"),
        false,
        ovr_scope,
    )
    .expect("Owner override on pending vote 1");
    assert_eq!(ov1.body["status"], "pending");
    assert_eq!(ov1.body["overridden_target"], "human:bob");
    let ov2 = resolve_decision_inbox_node_scoped(
        &store,
        &bob,
        "inbox:st-ovr-1",
        Some("approve"),
        false,
        scope,
    )
    .expect("target bob completes vote 2 after overridden_target inserted");
    assert_eq!(ov2.body["status"], "resolved");
    assert_eq!(ov2.body["overridden_target"], "human:bob");

    put_pending_inbox(
        &store,
        &sc,
        "inbox:st-ovr-term",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Targeted override terminal"))
            .with_field("target_handles", json!(["human:bob"]))
            .with_field(
                "approval_policy",
                json!({ "rule": "everyone", "min_approver_role": "admin" }),
            ),
    );
    resolve_decision_inbox_node_scoped(&store, &bob, "inbox:st-ovr-term", Some("approve"), false, scope)
        .unwrap();
    let before_ovr = store.head_seq().unwrap();
    let ov_term = resolve_decision_inbox_node_scoped(
        &store,
        &alice,
        "inbox:st-ovr-term",
        Some("approve"),
        false,
        ovr_scope,
    )
    .expect("Owner override on terminal vote");
    assert_eq!(ov_term.body["status"], "resolved");
    assert_eq!(ov_term.body["overridden_target"], "human:bob");
    let ov_ev = store
        .events_since(before_ovr, Some(20))
        .unwrap()
        .into_iter()
        .find(|e| e.kind == DECISION_RESOLVED_EVENT && e.target == "inbox:st-ovr-term")
        .unwrap();
    assert_eq!(ov_ev.payload["overridden_target"], "human:bob");

    // 2. Mixed-case human:Alice whose node:human:Alice is revoked (exact, unnormalized CI, or
    //    deleted) is rejected directly by resolve_decision_inbox_node_scoped (unhooked so
    //    ProtectedWrites owner equality cannot mask the revocation check).
    let mixed_tenancy = TenancyMode::multi_user(["human:Alice"], BTreeMap::new());
    let mixed_scope = InboxResponderScope {
        tenancy: Some(&mixed_tenancy),
        ..Default::default()
    };
    for (idx, (tags, deleted)) in [
        (vec!["role:revoked".to_string()], false),
        (vec![" ROLE:REVOKED ".to_string()], false),
        (vec![" STATUS:SUSPENDED ".to_string()], false),
        (vec![], true),
    ]
    .into_iter()
    .enumerate()
    {
        let base = in_memory_store();
        let probe = Arc::new(DecisionProbeBackend::new(Arc::clone(base.backend())));
        let ustore = Store::from_backend_unhooked(Arc::clone(&probe) as Arc<dyn StoreBackend>);
        let id = format!("inbox:mixed-{idx}");
        put_pending_inbox(
            &ustore,
            &sc,
            &id,
            InboxNode::pending(InboxItemKind::DecisionRequest)
                .with_field("prompt", json!("Mixed case check"))
                .with_field(
                    "approval_policy",
                    json!({ "rule": "first", "candidate_approvers": ["human:alice"] }),
                ),
        );
        probe.set_node(impromptu_store::Node {
            id: "human:Alice".into(),
            tags: tags.clone(),
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted,
        });
        let err = resolve_decision_inbox_node_scoped(
            &ustore,
            &Caller::new("human:Alice"),
            &id,
            Some("approve"),
            false,
            mixed_scope,
        )
        .expect_err(&format!("revoked human:Alice tags={tags:?} deleted={deleted} must fail"));
        assert!(
            err.contains("revoked") || err.contains("lacks active role"),
            "unexpected error for tags={tags:?} deleted={deleted}: {err}"
        );
    }

    // 3. store:meta-only MultiUser computer approval with explicit approval_policy stamps
    //    Directive CommitMeta for active role:owner without a CommitAuthResolver.
    let meta_store = in_memory_store();
    let mnow = meta_store.now_ms();
    meta_store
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
                    id: Some("store:meta".into()),
                    tags: vec!["kind:policy".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "tenancy": "multi_user" }),
                },
            ],
        )
        .unwrap();
    meta_store
        .register_commit_validator(Arc::new(InboxResponseValidator::default()))
        .unwrap();
    put_pending_inbox(
        &meta_store,
        &sc,
        "inbox:meta-cu-q",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("decision_kind", json!("choice"))
            .with_field("options", json!(["approve", "deny"]))
            .with_field(
                "metadata",
                json!({ "trigger": TRIGGER_SAFETY_DECISION, "expires_at_ms": mnow + 60_000 }),
            )
            .with_field(
                "approval_policy",
                json!({ "rule": "first", "candidate_approvers": ["human:alice"] }),
            ),
    );
    let before_cu = meta_store.head_seq().unwrap();
    let cu_done =
        resolve_decision_inbox_node(&meta_store, &alice, "inbox:meta-cu-q", Some("approve"), false)
            .expect("store:meta-only Owner resolves quorum computer approval");
    assert_eq!(cu_done.body["status"], "resolved");
    let cu_ev = meta_store
        .events_since(before_cu, Some(20))
        .unwrap()
        .into_iter()
        .find(|e| e.kind == DECISION_RESOLVED_EVENT && e.target == "inbox:meta-cu-q")
        .unwrap();
    assert_eq!(cu_ev.payload.get("provenance"), Some(&json!("directive")));

    // 4. SingleUser / ordinary !explicit_or_multi && !has_command_id fast-path: 0 extra
    //    store_members reads inside resolve_decision_quorum_vote (only the single read from
    //    check_inbox_target_responder).
    let su_base = in_memory_store();
    let su_probe = Arc::new(DecisionProbeBackend::new(Arc::clone(su_base.backend())));
    let su_store = Store::from_backend_unhooked(Arc::clone(&su_probe) as Arc<dyn StoreBackend>);
    put_pending_inbox(
        &su_store,
        &sc,
        "inbox:su-ord",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Ordinary question"))
            .with_field("decision_kind", json!("choice"))
            .with_field("options", json!(["yes", "no"])),
    );
    su_probe.reset_member_reads();
    let ord = resolve_decision_inbox_node(
        &su_store,
        &Caller::new("human:owner"),
        "inbox:su-ord",
        Some("yes"),
        false,
    )
    .expect("ordinary SingleUser decision resolves");
    assert_eq!(ord.body["status"], "responded");
    assert_eq!(
        su_probe.member_reads(),
        1,
        "resolve_decision_quorum_vote must add 0 extra store_members reads on ordinary decisions"
    );
}

#[test]
fn decision_raw_commit_quorum_events_required_approvals_patch_and_new_node_guards() {
    use impromptu_core::StateFn;
    use impromptu_services::inbox::resolve_decision_inbox_node;
    use impromptu_services::rbac::STORE_MEMBERS_TABLE;
    use impromptu_store::policy::{ApprovalVerdict, EDGE_KIND_OWNED_BY};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let base = in_memory_store();
    let probe = Arc::new(DecisionProbeBackend::new(Arc::clone(base.backend())));
    let store = Store::from_backend(Arc::clone(&probe) as Arc<dyn StoreBackend>);
    ensure_store_members_table(&store).unwrap();
    seed_roster_member(&store, "human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active);
    seed_roster_member(&store, "human:bob", StoreMemberRole::Admin, StoreMemberStatus::Active);
    seed_roster_member(&store, "human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active);
    seed_roster_member(&store, "human:mem", StoreMemberRole::Member, StoreMemberStatus::Active);
    seed_roster_member(&store, "human:rev", StoreMemberRole::Owner, StoreMemberStatus::Revoked);

    let rbac = Rbac::new(RbacConfig { enabled: true, ..Default::default() });
    store.mutate_hook_context(|hctx| Plugin::register(&rbac, hctx)).unwrap();
    store.register_commit_validator(Arc::new(InboxResponseValidator::default())).unwrap();

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let validator = InboxResponseValidator::default();
    let base_sf = store.scoped_state_fn(STORE_PRINCIPAL);
    let roster_scans = Arc::new(AtomicUsize::new(0));
    let scans_ref = Arc::clone(&roster_scans);
    let scan_prefix = format!("table:{STORE_MEMBERS_TABLE}?limit=");
    let probe_one = format!("table:{STORE_MEMBERS_TABLE}?limit=1");
    let sf: Option<StateFn> = Some(Arc::new(move |key: String| {
        if key.starts_with(&scan_prefix) && key != probe_one {
            scans_ref.fetch_add(1, Ordering::SeqCst);
        }
        base_sf(key)
    }));

    let mk_ctx = |who: &str, priv_tier: CommitPrivilege, prov: CommitProvenance| {
        CommitValidateContext {
            caller: Caller::new(who),
            auth: CommitCallerAuth {
                privilege: priv_tier,
                provenance: Some(prov),
                multi_user: true,
                ..Default::default()
            },
            ..Default::default()
        }
    };
    let alice_ctx = mk_ctx("human:alice", CommitPrivilege::Owner, CommitProvenance::Directive);
    let bob_ctx = mk_ctx("human:bob", CommitPrivilege::Admin, CommitProvenance::Request);
    let carol_ctx = mk_ctx("human:carol", CommitPrivilege::Admin, CommitProvenance::Request);
    let mem_ctx = mk_ctx("human:mem", CommitPrivilege::None, CommitProvenance::Request);
    let rev_ctx = mk_ctx("human:rev", CommitPrivilege::Owner, CommitProvenance::Directive);
    let worker_ctx = CommitValidateContext {
        caller: Caller::new("agent:team"),
        ..Default::default()
    };
    let sc = Caller::store();
    let worker = Caller::new("agent:team");

    // 1. EC3: 2-of-2 candidate-scoped DecisionRequest (alice, bob; carol unlisted, mem under-role).
    let d1 = put_pending_inbox(
        &store,
        &worker,
        "inbox:raw-d1",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Approve change"))
            .with_field("decision_kind", json!("choice"))
            .with_field("options", json!(["yes", "no"]))
            .with_field(
                "approval_policy",
                json!({
                    "rule": "quorum",
                    "quorum_count": 2,
                    "min_approver_role": "admin",
                    "candidate_approvers": ["human:alice", "human:bob", "human:mem"],
                }),
            ),
    );
    let d1_sha = canonical_decision_sha(&d1.body);

    // Unlisted (carol), under-role (mem), and inactive (rev) rejected even on Cancelled.
    for bad_ctx in [&carol_ctx, &mem_ctx, &rev_ctx] {
        let mut cb = d1.body.clone();
        cb["status"] = json!("cancelled");
        let res = rt.block_on(validator.validate(
            bad_ctx,
            &[],
            &[CommitOp::PutNode {
                id: Some(d1.id.clone()),
                tags: vec![INBOX_NODE_KIND.into(), "status:cancelled".into()],
                owner: d1.owner.clone(),
                body: cb,
            }],
            &sf,
        ));
        assert!(
            matches!(res, Err(CommitError::PermissionDenied(_))),
            "{} must be denied on Cancelled, got {res:?}",
            bad_ctx.caller.principal
        );
    }

    // Default min_approver_role is Owner on DecisionRequest (Admin bob rejected even on Cancelled).
    let d_def = put_pending_inbox(
        &store,
        &sc,
        "inbox:raw-def-owner",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Default owner"))
            .with_field("approval_policy", json!({ "rule": "first" })),
    );
    let mut def_cancel = d_def.body.clone();
    def_cancel["status"] = json!("cancelled");
    assert!(matches!(
        rt.block_on(validator.validate(
            &bob_ctx,
            &[],
            &[CommitOp::PutNode {
                id: Some(d_def.id.clone()),
                tags: vec![INBOX_NODE_KIND.into(), "status:cancelled".into()],
                owner: d_def.owner.clone(),
                body: def_cancel,
            }],
            &sf,
        )),
        Err(CommitError::PermissionDenied(_))
    ));

    // Controller self-approval rejected on explicit_or_multi and has_command_id && !explicit_or_multi.
    for (id, extra) in [
        (
            "inbox:raw-ctrl-pol",
            json!({
                "approval_policy": {
                    "rule": "first",
                    "min_approver_role": "admin",
                    "proposed_controller": "human:alice",
                }
            }),
        ),
        (
            "inbox:raw-ctrl-cmd",
            json!({ "command_id": "cmd:99", "principal": "agent:alice--w" }),
        ),
    ] {
        let mut ib = InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Ctrl check"));
        for (k, v) in extra.as_object().unwrap() {
            ib = ib.with_field(k.clone(), v.clone());
        }
        let n = put_pending_inbox(&store, &sc, id, ib);
        let mut nb = n.body.clone();
        nb["status"] = json!("responded");
        nb["answer"] = json!("approve");
        let res = rt.block_on(validator.validate(
            &alice_ctx,
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec![INBOX_NODE_KIND.into(), "status:responded".into()],
                owner: n.owner.clone(),
                body: nb,
            }],
            &sf,
        ));
        assert!(matches!(res, Err(CommitError::PermissionDenied(_))), "{id}: {res:?}");
    }

    // Raw Resolved/Approved/Responded with 0 votes, below quorum (1/2), missing/mismatched vote:*,
    // Denied without Rejected tally, and Dropped/Consumed are all rejected.
    let alice_vote = make_decision_vote_op(
        &d1.id,
        "human:alice",
        ApprovalVerdict::Approve,
        "decision.resolve",
        &d1_sha,
    );
    let alice_bad_sha_vote = make_decision_vote_op(
        &d1.id,
        "human:alice",
        ApprovalVerdict::Approve,
        "decision.resolve",
        &"0".repeat(64),
    );
    for st in ["resolved", "approved", "responded", "denied", "dropped", "consumed"] {
        let mut b = d1.body.clone();
        b["status"] = json!(st);
        b["answer"] = json!("yes");
        let op = CommitOp::PutNode {
            id: Some(d1.id.clone()),
            tags: vec![INBOX_NODE_KIND.into(), format!("status:{st}")],
            owner: d1.owner.clone(),
            body: b.clone(),
        };
        assert!(
            rt.block_on(validator.validate(&alice_ctx, &[], &[op], &sf)).is_err(),
            "0-vote status={st} must fail"
        );
        b["approved_by_list"] = json!(["human:alice"]);
        b["approval_count"] = json!(1);
        let op1 = CommitOp::PutNode {
            id: Some(d1.id.clone()),
            tags: vec![INBOX_NODE_KIND.into(), format!("status:{st}")],
            owner: d1.owner.clone(),
            body: b,
        };
        assert!(
            rt.block_on(validator.validate(&alice_ctx, &[], &[alice_vote.clone(), op1], &sf))
                .is_err(),
            "1/2-vote status={st} must fail"
        );
    }
    // Single Reject on 2-of-3 eligible is still Pending, so Denied is rejected.
    let alice_rej_vote = make_decision_vote_op(
        &d1.id,
        "human:alice",
        ApprovalVerdict::Reject,
        "decision.resolve",
        &d1_sha,
    );
    let mut premature_deny = d1.body.clone();
    premature_deny["status"] = json!("denied");
    premature_deny["rejections"] = json!(["human:alice"]);
    premature_deny["reject_count"] = json!(1);
    assert!(rt
        .block_on(validator.validate(
            &alice_ctx,
            &[],
            &[
                alice_rej_vote,
                CommitOp::PutNode {
                    id: Some(d1.id.clone()),
                    tags: vec![INBOX_NODE_KIND.into(), "status:denied".into()],
                    owner: d1.owner.clone(),
                    body: premature_deny,
                },
            ],
            &sf,
        ))
        .is_err());

    // Forged Pending tallies, mismatched counts, and mismatched vote params_sha256 rejected.
    for patch in [
        json!({ "approved_by_list": ["human:alice"] }),
        json!({ "approvals": ["human:alice"] }),
        json!({ "rejections": ["human:alice"] }),
        json!({ "approval_count": 1 }),
        json!({ "reject_count": 1 }),
        json!({ "eligible_count": 99 }),
        json!({ "rejection_reason": "forged" }),
    ] {
        let op = CommitOp::PatchNode {
            id: d1.id.clone(),
            patch: patch.clone(),
            actor: "human:alice".into(),
        };
        assert!(
            rt.block_on(validator.validate(&alice_ctx, &[], &[op], &sf)).is_err(),
            "forged pending patch {patch} must fail"
        );
    }
    assert!(rt
        .block_on(validator.validate(
            &alice_ctx,
            &[],
            &[
                alice_bad_sha_vote,
                CommitOp::PatchNode {
                    id: d1.id.clone(),
                    patch: json!({ "approved_by_list": ["human:alice"], "approval_count": 1 }),
                    actor: "human:alice".into(),
                },
            ],
            &sf,
        ))
        .is_err());
    assert!(rt
        .block_on(validator.validate(
            &alice_ctx,
            &[],
            &[
                alice_vote,
                CommitOp::PatchNode {
                    id: d1.id.clone(),
                    patch: json!({ "approved_by_list": ["human:alice"], "approval_count": 2 }),
                    actor: "human:alice".into(),
                },
            ],
            &sf,
        ))
        .is_err());

    // Cast alice's real vote 1, then verify dropping prior vote-backed entry is rejected, and
    // Dropped/Consumed is still rejected even with full 2/2 quorum.
    let d1_v1 = resolve_decision_inbox_node(
        &store,
        &Caller::new("human:alice"),
        &d1.id,
        Some("yes"),
        false,
    )
    .unwrap();
    assert_eq!(d1_v1.body["status"], "pending");
    let bob_vote = make_decision_vote_op(
        &d1.id,
        "human:bob",
        ApprovalVerdict::Approve,
        "decision.resolve",
        &d1_sha,
    );
    assert!(rt
        .block_on(validator.validate(
            &bob_ctx,
            &[],
            &[
                bob_vote.clone(),
                CommitOp::PatchNode {
                    id: d1.id.clone(),
                    patch: json!({ "approved_by_list": ["human:bob"], "approval_count": 1 }),
                    actor: "human:bob".into(),
                },
            ],
            &sf,
        ))
        .is_err());
    assert!(rt
        .block_on(validator.validate(
            &bob_ctx,
            &[],
            &[CommitOp::PatchNode {
                id: d1.id.clone(),
                patch: json!({ "approved_by_list": null, "approval_count": 0 }),
                actor: "human:bob".into(),
            }],
            &sf,
        ))
        .is_err());
    for bad_st in ["dropped", "consumed"] {
        let mut b = d1_v1.body.clone();
        b["status"] = json!(bad_st);
        b["approved_by_list"] = json!(["human:alice", "human:bob"]);
        b["approval_count"] = json!(2);
        b["answer"] = json!("yes");
        assert!(rt
            .block_on(validator.validate(
                &bob_ctx,
                &[],
                &[
                    bob_vote.clone(),
                    CommitOp::PutNode {
                        id: Some(d1.id.clone()),
                        tags: vec![INBOX_NODE_KIND.into(), format!("status:{bad_st}")],
                        owner: d1.owner.clone(),
                        body: b,
                    },
                ],
                &sf,
            ))
            .is_err());
    }

    // Dropping a prior vote-backed rejection entry is also rejected.
    let d_rej = put_pending_inbox(
        &store,
        &worker,
        "inbox:raw-drop-rej",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Keep rejection"))
            .with_field(
                "approval_policy",
                json!({
                    "rule": "quorum",
                    "quorum_count": 2,
                    "min_approver_role": "admin",
                    "candidate_approvers": ["human:alice", "human:bob", "human:carol"],
                }),
            ),
    );
    let d_rej_v1 = resolve_decision_inbox_node(
        &store,
        &Caller::new("human:alice"),
        &d_rej.id,
        Some("reject"),
        false,
    )
    .unwrap();
    assert_eq!(d_rej_v1.body["status"], "pending");
    assert_eq!(d_rej_v1.body["rejections"], json!(["human:alice"]));
    assert!(rt
        .block_on(validator.validate(
            &bob_ctx,
            &[],
            &[CommitOp::PatchNode {
                id: d_rej.id.clone(),
                patch: json!({ "rejections": [], "reject_count": 0 }),
                actor: "human:bob".into(),
            }],
            &sf,
        ))
        .is_err());

    // Standalone and mismatched DECISION_RESOLVED_EVENT (incl. cancelled: true while Pending).
    for ev_payload in [
        json!({ "node_id": d1.id, "status": "resolved", "answer": "yes", "cancelled": false }),
        json!({ "node_id": d1.id, "status": "cancelled", "cancelled": true }),
        json!({ "node_id": d1.id, "cancelled": true }),
    ] {
        assert!(
            rt.block_on(validator.validate(
                &bob_ctx,
                &[],
                &[CommitOp::EmitEvent {
                    kind: DECISION_RESOLVED_EVENT.into(),
                    actor: "human:bob".into(),
                    target: d1.id.clone(),
                    payload: ev_payload.clone(),
                }],
                &sf,
            ))
            .is_err(),
            "standalone event {ev_payload} must fail"
        );
    }
    // Paired with a Pending staged update (cancelled: true) still fails.
    assert!(rt
        .block_on(validator.validate(
            &bob_ctx,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(d1.id.clone()),
                    tags: d1_v1.tags.clone(),
                    owner: d1_v1.owner.clone(),
                    body: d1_v1.body.clone(),
                },
                CommitOp::EmitEvent {
                    kind: DECISION_RESOLVED_EVENT.into(),
                    actor: "human:bob".into(),
                    target: d1.id.clone(),
                    payload: json!({ "node_id": d1.id, "status": "cancelled", "cancelled": true }),
                },
            ],
            &sf,
        ))
        .is_err());
    // Paired with a valid Resolved staged update, mismatched status/cancelled/answer fails.
    let mut d1_done = d1_v1.body.clone();
    d1_done["status"] = json!("resolved");
    d1_done["verdict"] = json!("approve");
    d1_done["approved_by_list"] = json!(["human:alice", "human:bob"]);
    d1_done["approval_count"] = json!(2);
    d1_done["answer"] = json!("yes");
    let done_put = CommitOp::PutNode {
        id: Some(d1.id.clone()),
        tags: vec![INBOX_NODE_KIND.into(), "status:resolved".into()],
        owner: d1.owner.clone(),
        body: d1_done,
    };
    for bad_ev in [
        json!({ "node_id": d1.id, "status": "denied", "answer": "yes", "cancelled": false }),
        json!({ "node_id": d1.id, "status": "resolved", "cancelled": true }),
        json!({ "node_id": d1.id, "answer": "yes", "cancelled": false }),
        json!({ "node_id": d1.id, "status": "resolved", "answer": "no", "cancelled": false }),
        json!({ "node_id": d1.id, "status": "resolved", "verdict": "reject", "answer": "yes", "cancelled": false }),
    ] {
        assert!(
            rt.block_on(validator.validate(
                &bob_ctx,
                &[],
                &[
                    bob_vote.clone(),
                    done_put.clone(),
                    CommitOp::EmitEvent {
                        kind: DECISION_RESOLVED_EVENT.into(),
                        actor: "human:bob".into(),
                        target: d1.id.clone(),
                        payload: bad_ev.clone(),
                    },
                ],
                &sf,
            ))
            .is_err(),
            "mismatched event {bad_ev} must fail"
        );
    }
    // Standalone DECISION_RESOLVED_EVENT on has_command_id && !explicit_or_multi fails, while
    // ordinary !explicit_or_multi && !has_command_id stays allowed.
    assert!(rt
        .block_on(validator.validate(
            &bob_ctx,
            &[],
            &[CommitOp::EmitEvent {
                kind: DECISION_RESOLVED_EVENT.into(),
                actor: "human:bob".into(),
                target: "inbox:raw-ctrl-cmd".into(),
                payload: json!({ "node_id": "inbox:raw-ctrl-cmd", "status": "responded", "answer": "approve" }),
            }],
            &sf,
        ))
        .is_err());
    let d_ord = put_pending_inbox(
        &store,
        &worker,
        "inbox:raw-ord",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("decision_kind", json!("choice"))
            .with_field("options", json!(["yes", "no"])),
    );
    roster_scans.store(0, Ordering::SeqCst);
    rt.block_on(validator.validate(
        &alice_ctx,
        &[],
        &[CommitOp::EmitEvent {
            kind: DECISION_RESOLVED_EVENT.into(),
            actor: "human:alice".into(),
            target: d_ord.id.clone(),
            payload: json!({ "node_id": d_ord.id, "answer": "yes", "cancelled": false }),
        }],
        &sf,
    ))
    .expect("standalone event on ordinary decision remains allowed");
    assert_eq!(roster_scans.load(Ordering::SeqCst), 0);

    // 2. EC3: required_approvals tampering vs allowed exact u64 on DecisionRequest.
    let d_ev = put_pending_inbox(
        &store,
        &worker,
        "inbox:raw-req-ev",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Everyone req"))
            .with_field(
                "approval_policy",
                json!({ "rule": "everyone", "min_approver_role": "admin" }),
            ),
    );
    for bad in [json!(1), json!(99), json!("3"), json!(3.0), serde_json::Value::Null] {
        let mut b = d_ev.body.clone();
        b["required_approvals"] = bad.clone();
        assert!(
            rt.block_on(validator.validate(
                &alice_ctx,
                &[],
                &[CommitOp::PutNode {
                    id: Some(d_ev.id.clone()),
                    tags: d_ev.tags.clone(),
                    owner: d_ev.owner.clone(),
                    body: b,
                }],
                &sf,
            ))
            .is_err(),
            "required_approvals={bad} must fail"
        );
    }
    // Exact 3 allowed when prev was absent; rejected on Cancelled/Expired and agent clean_close.
    rt.block_on(validator.validate(
        &alice_ctx,
        &[],
        &[CommitOp::PatchNode {
            id: d_ev.id.clone(),
            patch: json!({ "required_approvals": 3 }),
            actor: "human:alice".into(),
        }],
        &sf,
    ))
    .expect("exact required_approvals=3 allowed when prev absent");
    for st in ["cancelled", "expired"] {
        let mut b = d_ev.body.clone();
        b["status"] = json!(st);
        b["required_approvals"] = json!(3);
        let op = CommitOp::PutNode {
            id: Some(d_ev.id.clone()),
            tags: vec![INBOX_NODE_KIND.into(), format!("status:{st}")],
            owner: d_ev.owner.clone(),
            body: b,
        };
        assert!(rt.block_on(validator.validate(&alice_ctx, &[], std::slice::from_ref(&op), &sf)).is_err());
        assert!(rt.block_on(validator.validate(&worker_ctx, &[], &[op], &sf)).is_err());
    }
    // !explicit_or_multi insertion rejected; Quorum 2 -> 1 rejected.
    assert!(rt
        .block_on(validator.validate(
            &alice_ctx,
            &[],
            &[CommitOp::PatchNode {
                id: d_ord.id.clone(),
                patch: json!({ "required_approvals": 1, "answer": "yes" }),
                actor: "human:alice".into(),
            }],
            &sf,
        ))
        .is_err());
    assert!(rt
        .block_on(validator.validate(
            &alice_ctx,
            &[],
            &[CommitOp::PatchNode {
                id: d1.id.clone(),
                patch: json!({ "required_approvals": 1 }),
                actor: "human:alice".into(),
            }],
            &sf,
        ))
        .is_err());
    // Everyone roster shift 3 -> 4 allows required_approvals 3 -> 4 (and rejects 2 or 5).
    resolve_decision_inbox_node(&store, &Caller::new("human:alice"), &d_ev.id, Some("ok"), false)
        .unwrap();
    seed_roster_member(&store, "human:dave", StoreMemberRole::Admin, StoreMemberStatus::Active);
    for bad_req in [2, 5] {
        assert!(rt
            .block_on(validator.validate(
                &bob_ctx,
                &[],
                &[CommitOp::PatchNode {
                    id: d_ev.id.clone(),
                    patch: json!({ "required_approvals": bad_req }),
                    actor: "human:bob".into(),
                }],
                &sf,
            ))
            .is_err());
    }
    let ev_after =
        resolve_decision_inbox_node(&store, &Caller::new("human:bob"), &d_ev.id, Some("ok"), false)
            .expect("everyone roster shift 3 -> 4 updates required_approvals");
    assert_eq!(ev_after.body["required_approvals"], 4);

    // 3. EC4: Non-inbox* PatchNode on appr:1 & agent clean_close tally immutability.
    let appr = put_pending_inbox(
        &store,
        &worker,
        "appr:1",
        InboxNode::pending(InboxItemKind::DecisionRequest)
            .with_field("prompt", json!("Non-prefix approval"))
            .with_field(
                "approval_policy",
                json!({ "rule": "everyone", "min_approver_role": "admin" }),
            ),
    );
    let patch_cases = [
        ("approval_policy", json!({ "rule": "first" })),
        ("rule", json!("first")),
        ("quorum_count", json!(1)),
        ("min_approver_role", json!("member")),
        ("candidate_approvers", json!(["human:alice"])),
        ("proposed_by", json!("agent:other")),
        ("proposed_controller", json!("human:bob")),
        ("op", json!("other.op")),
        ("params_sha256", json!("c".repeat(64))),
        ("command_id", json!("cmd:evil")),
        ("rejections", json!(["human:alice"])),
        ("reject_count", json!(1)),
        ("eligible_count", json!(99)),
        ("rejection_reason", json!("forged")),
    ];
    for (field, val) in &patch_cases {
        for (label, ctx) in [("agent", &worker_ctx), ("human", &alice_ctx)] {
            let op = CommitOp::PatchNode {
                id: "appr:1".into(),
                patch: json!({ *field: val }),
                actor: ctx.caller.principal.clone(),
            };
            assert!(
                rt.block_on(validator.validate(ctx, &[], &[op], &sf)).is_err(),
                "{label} PatchNode on appr:1 changing {field} must be rejected"
            );
        }
    }
    for st in ["cancelled", "expired"] {
        for (field, val) in [
            ("approvals", json!(["human:alice"])),
            ("approved_by_list", json!(["human:alice"])),
            ("approval_count", json!(1)),
            ("rejections", json!(["human:alice"])),
            ("reject_count", json!(1)),
            ("eligible_count", json!(4)),
            ("rejection_reason", json!("nope")),
            ("required_approvals", json!(4)),
        ] {
            let mut b = appr.body.clone();
            b["status"] = json!(st);
            b[field] = val;
            assert!(
                matches!(
                    rt.block_on(validator.validate(
                        &worker_ctx,
                        &[],
                        &[CommitOp::PutNode {
                            id: Some("appr:1".into()),
                            tags: vec![INBOX_NODE_KIND.into(), format!("status:{st}")],
                            owner: appr.owner.clone(),
                            body: b,
                        }],
                        &sf,
                    )),
                    Err(CommitError::PermissionDenied(_))
                ),
                "agent clean_close ({st}) mutating {field} must be denied"
            );
        }
        // Clean close without mutating tally fields still succeeds.
        let mut clean = appr.body.clone();
        clean["status"] = json!(st);
        rt.block_on(validator.validate(
            &worker_ctx,
            &[],
            &[CommitOp::PutNode {
                id: Some("appr:1".into()),
                tags: vec![INBOX_NODE_KIND.into(), format!("status:{st}")],
                owner: appr.owner.clone(),
                body: clean,
            }],
            &sf,
        ))
        .unwrap_or_else(|e| panic!("agent clean_close ({st}) without tally mutation: {e}"));
    }

    // 4. EC5: validate_new_inbox_node on initially-terminal explicit_or_multi DecisionRequest.
    let mk_new_dec = |status: &str, rule_json: serde_json::Value, extra: serde_json::Value| {
        let mut b = json!({
            "inbox_kind": "decision_request",
            "status": status,
            "prompt": "New decision",
            "decision_kind": "choice",
            "options": ["yes", "no"],
            "approval_policy": rule_json,
        });
        for (k, v) in extra.as_object().unwrap() {
            b[k] = v.clone();
        }
        b
    };
    let first_pol = json!({
        "rule": "first",
        "min_approver_role": "admin",
        "candidate_approvers": ["human:alice", "human:bob"],
    });
    for st in ["resolved", "approved", "responded", "denied"] {
        let (verdict, extra) = if st == "denied" {
            (
                ApprovalVerdict::Reject,
                json!({ "rejections": ["human:alice"], "reject_count": 1, "answer": "reject" }),
            )
        } else {
            (
                ApprovalVerdict::Approve,
                json!({ "approved_by_list": ["human:alice"], "approval_count": 1, "answer": "yes" }),
            )
        };
        let body = mk_new_dec(st, first_pol.clone(), extra.clone());
        let sha = canonical_decision_sha(&body);
        let tags = vec![INBOX_NODE_KIND.into(), format!("status:{st}")];

        // id: None fails closed (even with a "<new>" vote).
        let anon_vote = make_decision_vote_op("<new>", "human:alice", verdict, "decision.resolve", &sha);
        assert!(
            rt.block_on(validator.validate(
                &alice_ctx,
                &[],
                &[
                    anon_vote,
                    CommitOp::PutNode {
                        id: None,
                        tags: tags.clone(),
                        owner: "human:alice".into(),
                        body: body.clone(),
                    },
                ],
                &sf,
            ))
            .is_err(),
            "anonymous new {st} DecisionRequest must fail"
        );

        // Missing vote:* fails closed.
        let nid_no = format!("inbox:new-dec-no-{st}");
        assert!(
            rt.block_on(validator.validate(
                &alice_ctx,
                &[],
                &[CommitOp::PutNode {
                    id: Some(nid_no),
                    tags: tags.clone(),
                    owner: "human:alice".into(),
                    body: body.clone(),
                }],
                &sf,
            ))
            .is_err(),
            "new {st} DecisionRequest without vote:* must fail"
        );

        // Insufficient quorum (1 of 2-of-3) fails closed.
        let q_pol = json!({
            "rule": "quorum",
            "quorum_count": 2,
            "min_approver_role": "admin",
            "candidate_approvers": ["human:alice", "human:bob", "human:carol"],
        });
        let q_body = mk_new_dec(st, q_pol, extra);
        let q_sha = canonical_decision_sha(&q_body);
        let nid_q = format!("inbox:new-dec-q-{st}");
        let q_vote = make_decision_vote_op(&nid_q, "human:alice", verdict, "decision.resolve", &q_sha);
        assert!(
            rt.block_on(validator.validate(
                &alice_ctx,
                &[],
                &[
                    q_vote,
                    CommitOp::PutNode {
                        id: Some(nid_q),
                        tags: tags.clone(),
                        owner: "human:alice".into(),
                        body: q_body,
                    },
                ],
                &sf,
            ))
            .is_err(),
            "new {st} DecisionRequest with 1/2 quorum must fail"
        );

        // Same-batch owned_by edge making caller the controller fails closed (via staged owner).
        let nid_ctrl = format!("inbox:new-dec-ctrl-{st}");
        let ctrl_vote =
            make_decision_vote_op(&nid_ctrl, "human:alice", verdict, "decision.resolve", &sha);
        let own_edge = CommitOp::PutEdge {
            actor: "human:alice".into(),
            src: "agent:dec-runner".into(),
            dst: Handle::Human("alice".into()),
            kind: Some(EDGE_KIND_OWNED_BY.into()),
        };
        assert!(
            matches!(
                rt.block_on(validator.validate(
                    &alice_ctx,
                    &[],
                    &[
                        own_edge,
                        ctrl_vote,
                        CommitOp::PutNode {
                            id: Some(nid_ctrl),
                            tags: tags.clone(),
                            owner: "agent:dec-runner".into(),
                            body: body.clone(),
                        },
                    ],
                    &sf,
                )),
                Err(CommitError::PermissionDenied(_))
            ),
            "new {st} DecisionRequest with same-batch owned_by controller must be denied"
        );

        // Explicit id with valid same-batch vote:* succeeds.
        let nid_ok = format!("inbox:new-dec-ok-{st}");
        let ok_vote =
            make_decision_vote_op(&nid_ok, "human:alice", verdict, "decision.resolve", &sha);
        rt.block_on(validator.validate(
            &alice_ctx,
            &[],
            &[
                ok_vote,
                CommitOp::PutNode {
                    id: Some(nid_ok),
                    tags: tags.clone(),
                    owner: "human:alice".into(),
                    body: body.clone(),
                },
            ],
            &sf,
        ))
        .unwrap_or_else(|e| panic!("new {st} DecisionRequest with valid same-batch vote: {e}"));

        // Explicit id with valid existing vote:* also succeeds.
        let nid_ex = format!("inbox:new-dec-ex-{st}");
        base.backend()
            .commit(
                &[],
                &[make_decision_vote_op(
                    &nid_ex,
                    "human:alice",
                    verdict,
                    "decision.resolve",
                    &sha,
                )],
            )
            .unwrap();
        rt.block_on(validator.validate(
            &alice_ctx,
            &[],
            &[CommitOp::PutNode {
                id: Some(nid_ex),
                tags,
                owner: OMITTED_ACTOR.into(),
                body,
            }],
            &sf,
        ))
        .unwrap_or_else(|e| panic!("new {st} DecisionRequest with valid existing vote: {e}"));
    }

    // New Cancelled explicit_or_multi DecisionRequest rejects unlisted caller and controller.
    let new_cancel = mk_new_dec("cancelled", first_pol, json!({ "principal": "agent:dec-runner" }));
    assert!(matches!(
        rt.block_on(validator.validate(
            &carol_ctx,
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox:new-dec-cancel-unlisted".into()),
                tags: vec![INBOX_NODE_KIND.into(), "status:cancelled".into()],
                owner: "human:carol".into(),
                body: new_cancel.clone(),
            }],
            &sf,
        )),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(matches!(
        rt.block_on(validator.validate(
            &alice_ctx,
            &[],
            &[
                CommitOp::PutEdge {
                    actor: "human:alice".into(),
                    src: "agent:dec-runner".into(),
                    dst: Handle::Human("alice".into()),
                    kind: Some(EDGE_KIND_OWNED_BY.into()),
                },
                CommitOp::PutNode {
                    id: Some("inbox:new-dec-cancel-ctrl".into()),
                    tags: vec![INBOX_NODE_KIND.into(), "status:cancelled".into()],
                    owner: "human:alice".into(),
                    body: new_cancel,
                },
            ],
            &sf,
        )),
        Err(CommitError::PermissionDenied(_))
    ));

    // Mixed-case caller alias revocation in InboxResponseValidator (human:Alice with revoked
    // lowercase node:human:alice).
    seed_roster_member(&store, "human:Alice", StoreMemberRole::Owner, StoreMemberStatus::Active);
    probe.set_node(impromptu_store::Node {
        id: "human:alice".into(),
        tags: vec![" ROLE:REVOKED ".into()],
        owner: STORE_PRINCIPAL.into(),
        body: json!({}),
        version: 1,
        updated_at: 1,
        deleted: false,
    });
    let mixed_ctx = mk_ctx("human:Alice", CommitPrivilege::Owner, CommitProvenance::Directive);
    let mut cb = d1_v1.body.clone();
    cb["status"] = json!("cancelled");
    assert!(matches!(
        rt.block_on(validator.validate(
            &mixed_ctx,
            &[],
            &[CommitOp::PutNode {
                id: Some(d1.id.clone()),
                tags: vec![INBOX_NODE_KIND.into(), "status:cancelled".into()],
                owner: d1.owner.clone(),
                body: cb,
            }],
            &sf,
        )),
        Err(CommitError::PermissionDenied(_))
    ));
}

fn seed_canonical_decision(store: &Store, target_handles: &[&str]) -> String {
    use impromptu_services::decision::{
        create_decision_node, DecisionCreateReq, DecisionDoor, DecisionOption, DecisionPacket,
    };
    use impromptu_services::inbox::DecisionPromptKind;

    let (id, _) = create_decision_node(
        store,
        DecisionCreateReq {
            decision_kind: DecisionPromptKind::Choice,
            packet: DecisionPacket {
                headline: "Choose rollout option?".into(),
                context: "Select whether to proceed with the staged rollout.".into(),
                if_ignored: None,
                evidence: Vec::new(),
                technical_details: None,
                options: vec![
                    DecisionOption {
                        id: "yes".into(),
                        label: "Proceed".into(),
                        summary: None,
                        tradeoff: None,
                        what_happens_next: None,
                        door: DecisionDoor::TwoWay,
                    },
                    DecisionOption {
                        id: "no".into(),
                        label: "Hold".into(),
                        summary: None,
                        tradeoff: None,
                        what_happens_next: None,
                        door: DecisionDoor::TwoWay,
                    },
                ],
                recommended_option_id: Some("yes".into()),
                recommendation_rationale: Some("Keeps the rollout reversible.".into()),
                snoozed_until_ms: None,
            },
            requested_by: "agent:lead".into(),
            target_handles: target_handles.iter().map(|s| (*s).to_string()).collect(),
            subject: None,
            thread_id: None,
            metadata: None,
        },
    )
    .unwrap();
    id
}

fn canonical_decision_answer_ops(
    id: &str,
    actor: &str,
    overridden_target: Option<&str>,
) -> Vec<CommitOp> {
    let mut patch = json!({
        "status": "responded",
        "decision_status": "answered",
        "chosen_option_id": "yes",
        "answer": "yes",
        "answered_at_ms": 1_700_000_000_000_i64,
        "answered_by": actor,
    });
    if let Some(ot) = overridden_target {
        patch["overridden_target"] = json!(ot);
    }
    vec![
        CommitOp::PatchNode {
            id: id.to_string(),
            patch,
            actor: actor.to_string(),
        },
        CommitOp::RemoveTags {
            id: id.to_string(),
            tags: vec!["status:pending".into()],
            actor: actor.to_string(),
        },
        CommitOp::AddTags {
            id: id.to_string(),
            tags: vec!["status:responded".into()],
            actor: actor.to_string(),
        },
    ]
}

fn canonical_decision_snooze_ops(id: &str, actor: &str) -> Vec<CommitOp> {
    vec![CommitOp::PatchNode {
        id: id.to_string(),
        patch: json!({ "decision_packet": { "snoozed_until_ms": 1_800_000_000_000_i64 } }),
        actor: actor.to_string(),
    }]
}

fn canonical_decision_awaits_ops(id: &str, actor: &str) -> Vec<CommitOp> {
    vec![CommitOp::PutEdge {
        src: id.to_string(),
        dst: Handle::Human("bob".into()),
        kind: Some("awaits".into()),
        actor: actor.to_string(),
    }]
}

fn seed_answered_canonical_decision(store: &Store, target_handles: &[&str]) -> String {
    let id = seed_canonical_decision(store, target_handles);
    store
        .commit_as(
            &Caller::store(),
            &[],
            &canonical_decision_answer_ops(&id, "human:alice", None),
        )
        .unwrap();
    id
}

fn seed_legacy_decision(store: &Store, id: &str, target_handles: &[&str]) -> String {
    let mut inbox = InboxNode::pending(InboxItemKind::DecisionRequest)
        .with_field("prompt", json!("Proceed?"))
        .with_field("decision_kind", json!("choice"))
        .with_field("options", json!(["yes", "no"]));
    if !target_handles.is_empty() {
        inbox = inbox.with_field("handles", json!(target_handles));
    }
    put_pending_inbox(store, &Caller::new("agent:lead"), id, inbox).id
}

fn legacy_decision_answer_ops(
    id: &str,
    actor: &str,
    overridden_target: Option<&str>,
) -> Vec<CommitOp> {
    let mut patch = json!({
        "status": "responded",
        "answer": "yes",
    });
    if let Some(ot) = overridden_target {
        patch["overridden_target"] = json!(ot);
    }
    vec![
        CommitOp::PatchNode {
            id: id.to_string(),
            patch,
            actor: actor.to_string(),
        },
        CommitOp::RemoveTags {
            id: id.to_string(),
            tags: vec!["status:pending".into()],
            actor: actor.to_string(),
        },
        CommitOp::AddTags {
            id: id.to_string(),
            tags: vec!["status:responded".into()],
            actor: actor.to_string(),
        },
    ]
}

fn seed_multi_user_meta(store: &Store) {
    store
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
        .unwrap();
}

type StateReadCounts = Arc<std::sync::Mutex<BTreeMap<String, usize>>>;

fn counting_override_state_fn(
    store: &Store,
    overrides: Vec<(&str, Result<Option<serde_json::Value>, String>)>,
) -> (Option<impromptu_core::StateFn>, StateReadCounts) {
    let base = store.scoped_state_fn(STORE_PRINCIPAL);
    let counts = Arc::new(std::sync::Mutex::new(BTreeMap::new()));
    let counts_ref = Arc::clone(&counts);
    let map: BTreeMap<String, Result<Option<serde_json::Value>, String>> =
        overrides.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    let sf: impromptu_core::StateFn = Arc::new(move |key: String| {
        *counts_ref.lock().unwrap().entry(key.clone()).or_insert(0) += 1;
        if let Some(resp) = map.get(&key) {
            let out = resp.clone();
            return Box::pin(async move { out });
        }
        base(key)
    });
    (Some(sf), counts)
}

fn actor_node_json(id: &str, tags: &[&str], deleted: bool) -> serde_json::Value {
    json!({
        "id": id,
        "tags": tags,
        "owner": STORE_PRINCIPAL,
        "body": {},
        "version": 1,
        "updated_at": 1,
        "deleted": deleted,
    })
}

fn human_auth_ctx(
    caller: &str,
    multi_user: bool,
    privilege: CommitPrivilege,
    provenance: Option<CommitProvenance>,
    initiators: (Option<&str>, Option<&str>),
    caller_privilege: Option<CommitPrivilege>,
) -> CommitValidateContext {
    let (meta_init, auth_init) = initiators;
    CommitValidateContext {
        caller: Caller::new(caller),
        auth: CommitCallerAuth {
            multi_user,
            privilege,
            provenance,
            initiating_principal: auth_init.map(str::to_string),
        },
        meta: CommitMeta {
            initiating_principal: meta_init.map(str::to_string),
            caller_privilege,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn inbox_human_authority_enforces_symmetric_direct_initiator_and_privilege_clamp() {
    use std::collections::BTreeSet;

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

    let roster_store = in_memory_store();
    ensure_store_members_table(&roster_store).unwrap();
    seed_roster_member(&roster_store, "human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active);
    seed_roster_member(&roster_store, "human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active);
    seed_roster_member(&roster_store, "human:dave", StoreMemberRole::Member, StoreMemberStatus::Active);

    let static_store = in_memory_store();
    let static_tenancy = TenancyMode::MultiUser {
        owners: BTreeSet::from(["human:alice".to_string()]),
        members: BTreeMap::from([
            ("human:carol".to_string(), PrincipalRole::Admin),
            ("human:dave".to_string(), PrincipalRole::Member),
        ]),
    };

    let meta_store = in_memory_store();
    seed_multi_user_meta(&meta_store);

    let branches: [(&str, &Store, Option<TenancyMode>, bool); 3] = [
        ("populated_roster", &roster_store, None, true),
        ("static_multi_user", &static_store, Some(static_tenancy), false),
        ("tenancy_none_mu", &meta_store, None, true),
    ];
    let bad_inits = ["human:bob", "agent:w1", "", "   "];

    for (branch, store, tenancy, auth_mu) in branches {
        let dec_owner = seed_canonical_decision(store, &["role:owner"]);
        let dec_admin = seed_canonical_decision(store, &["role:admin"]);
        let dec_dave = seed_canonical_decision(store, &["human:dave"]);
        let dec_human = seed_canonical_decision(store, &["role:human"]);
        let dec_answered = seed_answered_canonical_decision(store, &["role:owner"]);
        let leg_owner = seed_legacy_decision(store, "inbox:leg-owner", &["role:owner"]);
        let leg_admin = seed_legacy_decision(store, "inbox:leg-admin", &["role:admin"]);
        let leg_dave = seed_legacy_decision(store, "inbox:leg-dave", &["human:dave"]);
        let leg_human = seed_legacy_decision(store, "inbox:leg-human", &["role:human"]);

        let inbox_v = InboxResponseValidator::new(tenancy);
        let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));

        let owner_cases: [(&str, Vec<CommitOp>); 9] = [
            ("inbox/role:owner", legacy_decision_answer_ops(&leg_owner, "human:alice", None)),
            ("inbox/role:admin", legacy_decision_answer_ops(&leg_admin, "human:alice", None)),
            (
                "inbox/override",
                legacy_decision_answer_ops(&leg_dave, "human:alice", Some("human:dave")),
            ),
            ("dec/role:owner", canonical_decision_answer_ops(&dec_owner, "human:alice", None)),
            ("dec/role:admin", canonical_decision_answer_ops(&dec_admin, "human:alice", None)),
            (
                "dec/override",
                canonical_decision_answer_ops(&dec_dave, "human:alice", Some("human:dave")),
            ),
            ("dec/snooze_owner", canonical_decision_snooze_ops(&dec_owner, "human:alice")),
            (
                "dec/delete_owner",
                vec![CommitOp::DeleteNode { id: dec_owner.clone(), actor: "human:alice".into() }],
            ),
            ("dec/awaits_answered", canonical_decision_awaits_ops(&dec_answered, "human:alice")),
        ];

        for inits in [
            (None, None),
            (Some("human:alice"), None),
            (None, Some("human:alice")),
            (Some("human:alice"), Some("human:alice")),
            (Some("  human:alice  "), Some("alice")),
            (Some(" alice "), Some("human:alice")),
        ] {
            let ctx = human_auth_ctx(
                "human:alice",
                auth_mu,
                CommitPrivilege::Owner,
                Some(CommitProvenance::Directive),
                inits,
                None,
            );
            for (case, ops) in &owner_cases {
                let res = rt.block_on(inbox_v.validate(&ctx, &[], ops, &sf));
                assert!(
                    res.is_ok(),
                    "{branch} {case} owner direct {inits:?} must succeed, got {res:?}"
                );
            }
        }

        for bad in bad_inits {
            for inits in [
                (Some(bad), None),
                (None, Some(bad)),
                (Some(bad), Some(bad)),
                (Some("human:alice"), Some(bad)),
                (Some(bad), Some("human:alice")),
            ] {
                let ctx = human_auth_ctx(
                    "human:alice",
                    auth_mu,
                    CommitPrivilege::Owner,
                    Some(CommitProvenance::Directive),
                    inits,
                    None,
                );
                for (case, ops) in &owner_cases {
                    let res = rt.block_on(inbox_v.validate(&ctx, &[], ops, &sf));
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "{branch} {case} owner bad init {inits:?} must be denied, got {res:?}"
                    );
                }
            }
        }

        let admin_cases: [(&str, Vec<CommitOp>); 4] = [
            ("inbox/role:admin", legacy_decision_answer_ops(&leg_admin, "human:carol", None)),
            ("dec/role:admin", canonical_decision_answer_ops(&dec_admin, "human:carol", None)),
            ("dec/snooze_admin", canonical_decision_snooze_ops(&dec_admin, "human:carol")),
            (
                "dec/delete_admin",
                vec![CommitOp::DeleteNode { id: dec_admin.clone(), actor: "human:carol".into() }],
            ),
        ];

        for inits in [
            (None, None),
            (Some("human:carol"), None),
            (None, Some("human:carol")),
            (Some("human:carol"), Some("human:carol")),
            (Some("  human:carol "), Some("carol")),
            (Some(" carol "), Some("human:carol")),
        ] {
            let ctx = human_auth_ctx(
                "human:carol",
                auth_mu,
                CommitPrivilege::Admin,
                Some(CommitProvenance::Request),
                inits,
                None,
            );
            for (case, ops) in &admin_cases {
                let res = rt.block_on(inbox_v.validate(&ctx, &[], ops, &sf));
                assert!(
                    res.is_ok(),
                    "{branch} {case} admin direct {inits:?} must succeed, got {res:?}"
                );
            }
        }

        for bad in bad_inits {
            for inits in [
                (Some(bad), None),
                (None, Some(bad)),
                (Some(bad), Some(bad)),
                (Some("human:carol"), Some(bad)),
                (Some(bad), Some("human:carol")),
            ] {
                let ctx = human_auth_ctx(
                    "human:carol",
                    auth_mu,
                    CommitPrivilege::Admin,
                    Some(CommitProvenance::Request),
                    inits,
                    None,
                );
                for (case, ops) in &admin_cases {
                    let res = rt.block_on(inbox_v.validate(&ctx, &[], ops, &sf));
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "{branch} {case} admin bad init {inits:?} must be denied, got {res:?}"
                    );
                }
            }
        }

        let carol_owner_only: [(&str, Vec<CommitOp>); 5] = [
            ("inbox/role:owner", legacy_decision_answer_ops(&leg_owner, "human:carol", None)),
            (
                "inbox/override",
                legacy_decision_answer_ops(&leg_dave, "human:carol", Some("human:dave")),
            ),
            ("dec/role:owner", canonical_decision_answer_ops(&dec_owner, "human:carol", None)),
            (
                "dec/override",
                canonical_decision_answer_ops(&dec_dave, "human:carol", Some("human:dave")),
            ),
            ("dec/awaits_answered", canonical_decision_awaits_ops(&dec_answered, "human:carol")),
        ];
        let carol_member_cases: [(&str, Vec<CommitOp>); 2] = [
            ("inbox/role:human", legacy_decision_answer_ops(&leg_human, "human:carol", None)),
            ("dec/role:human", canonical_decision_answer_ops(&dec_human, "human:carol", None)),
        ];
        let dave_admin_cases: [(&str, Vec<CommitOp>); 2] = [
            ("inbox/role:admin", legacy_decision_answer_ops(&leg_admin, "human:dave", None)),
            ("dec/role:admin", canonical_decision_answer_ops(&dec_admin, "human:dave", None)),
        ];

        // Request-provenance Admin honors downward meta.caller_privilege across all MultiUser
        // branches: Some(None) drops a resolved non-guest to member authority, while Some(Admin),
        // None, and Some(Owner) keep Admin (with direct initiator) without widening to Owner.
        for (auth_prov, meta_prov) in [
            (Some(CommitProvenance::Request), None),
            (Some(CommitProvenance::Request), Some(CommitProvenance::Request)),
            (Some(CommitProvenance::Directive), Some(CommitProvenance::Request)),
        ] {
            let mut clamped_req_admin = human_auth_ctx(
                "human:carol",
                auth_mu,
                CommitPrivilege::Admin,
                auth_prov,
                (Some("human:carol"), Some("human:carol")),
                Some(CommitPrivilege::None),
            );
            clamped_req_admin.meta.provenance = meta_prov;
            for (case, ops) in &admin_cases {
                let res = rt.block_on(inbox_v.validate(&clamped_req_admin, &[], ops, &sf));
                assert!(
                    matches!(res, Err(CommitError::PermissionDenied(_))),
                    "{branch} {case} request admin ({auth_prov:?}/{meta_prov:?}) clamped to None must be denied, got {res:?}"
                );
            }
            for (case, ops) in &carol_owner_only {
                let res = rt.block_on(inbox_v.validate(&clamped_req_admin, &[], ops, &sf));
                assert!(
                    matches!(res, Err(CommitError::PermissionDenied(_))),
                    "{branch} {case} request admin ({auth_prov:?}/{meta_prov:?}) clamped to None must be denied owner op, got {res:?}"
                );
            }
            for (case, ops) in &carol_member_cases {
                let res = rt.block_on(inbox_v.validate(&clamped_req_admin, &[], ops, &sf));
                assert!(
                    res.is_ok(),
                    "{branch} {case} request admin ({auth_prov:?}/{meta_prov:?}) clamped to None must keep member access, got {res:?}"
                );
            }
            for cap in [Some(CommitPrivilege::Admin), None, Some(CommitPrivilege::Owner)] {
                let mut ctx = human_auth_ctx(
                    "human:carol",
                    auth_mu,
                    CommitPrivilege::Admin,
                    auth_prov,
                    (Some("human:carol"), Some("human:carol")),
                    cap,
                );
                ctx.meta.provenance = meta_prov;
                for (case, ops) in &admin_cases {
                    let res = rt.block_on(inbox_v.validate(&ctx, &[], ops, &sf));
                    assert!(
                        res.is_ok(),
                        "{branch} {case} request admin ({auth_prov:?}/{meta_prov:?}) cap={cap:?} must succeed, got {res:?}"
                    );
                }
                for (case, ops) in &carol_owner_only {
                    let res = rt.block_on(inbox_v.validate(&ctx, &[], ops, &sf));
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "{branch} {case} request admin ({auth_prov:?}/{meta_prov:?}) cap={cap:?} must not widen to owner, got {res:?}"
                    );
                }
            }
        }
        // Some(Owner) never widens Admin to Owner even under Directive, and never widens a
        // Member/None caller to Admin.
        let dir_admin_owner_cap = human_auth_ctx(
            "human:carol",
            auth_mu,
            CommitPrivilege::Admin,
            Some(CommitProvenance::Directive),
            (Some("human:carol"), Some("human:carol")),
            Some(CommitPrivilege::Owner),
        );
        for (case, ops) in &carol_owner_only {
            let res = rt.block_on(inbox_v.validate(&dir_admin_owner_cap, &[], ops, &sf));
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(_))),
                "{branch} {case} directive admin cap=Owner must not widen to owner, got {res:?}"
            );
        }
        for prov in [CommitProvenance::Request, CommitProvenance::Directive] {
            for cap in [Some(CommitPrivilege::Admin), Some(CommitPrivilege::Owner)] {
                let dave_ctx = human_auth_ctx(
                    "human:dave",
                    auth_mu,
                    CommitPrivilege::None,
                    Some(prov),
                    (Some("human:dave"), Some("human:dave")),
                    cap,
                );
                for (case, ops) in &dave_admin_cases {
                    let res = rt.block_on(inbox_v.validate(&dave_ctx, &[], ops, &sf));
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "{branch} {case} member {prov:?} cap={cap:?} must not widen to admin, got {res:?}"
                    );
                }
            }
        }
        // Owner + Directive + Some(Admin) stays clamped to Admin (p.min(cp)), while
        // Owner + Request + Some(Admin) stays denied.
        let owner_dir_admin = human_auth_ctx(
            "human:alice",
            auth_mu,
            CommitPrivilege::Owner,
            Some(CommitProvenance::Directive),
            (Some("human:alice"), Some("human:alice")),
            Some(CommitPrivilege::Admin),
        );
        for (case, ops) in [
            ("inbox/role:admin", legacy_decision_answer_ops(&leg_admin, "human:alice", None)),
            ("dec/role:admin", canonical_decision_answer_ops(&dec_admin, "human:alice", None)),
        ] {
            let res = rt.block_on(inbox_v.validate(&owner_dir_admin, &[], &ops, &sf));
            assert!(
                res.is_ok(),
                "{branch} {case} owner directive cap=Admin must stay allowed, got {res:?}"
            );
        }
        for (case, ops) in [
            ("inbox/role:owner", legacy_decision_answer_ops(&leg_owner, "human:alice", None)),
            ("dec/role:owner", canonical_decision_answer_ops(&dec_owner, "human:alice", None)),
        ] {
            let res = rt.block_on(inbox_v.validate(&owner_dir_admin, &[], &ops, &sf));
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(_))),
                "{branch} {case} owner directive cap=Admin must deny owner op, got {res:?}"
            );
        }
        let owner_req_admin = human_auth_ctx(
            "human:alice",
            auth_mu,
            CommitPrivilege::Owner,
            Some(CommitProvenance::Request),
            (Some("human:alice"), Some("human:alice")),
            Some(CommitPrivilege::Admin),
        );
        for (case, ops) in &owner_cases {
            let res = rt.block_on(inbox_v.validate(&owner_req_admin, &[], ops, &sf));
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(_))),
                "{branch} {case} owner request cap=Admin must be denied, got {res:?}"
            );
        }

        if branch == "tenancy_none_mu" {
            let clamped_owner = human_auth_ctx(
                "human:alice",
                true,
                CommitPrivilege::Owner,
                Some(CommitProvenance::Directive),
                (Some("human:alice"), Some("human:alice")),
                Some(CommitPrivilege::None),
            );
            for (case, ops) in &owner_cases {
                let res = rt.block_on(inbox_v.validate(&clamped_owner, &[], ops, &sf));
                assert!(
                    matches!(res, Err(CommitError::PermissionDenied(_))),
                    "tenancy_none_mu {case} owner clamped to None must be denied, got {res:?}"
                );
            }
            let clamped_admin_directive = human_auth_ctx(
                "human:carol",
                true,
                CommitPrivilege::Admin,
                Some(CommitProvenance::Directive),
                (Some("human:carol"), Some("human:carol")),
                Some(CommitPrivilege::None),
            );
            for (case, ops) in &admin_cases {
                let res = rt.block_on(inbox_v.validate(&clamped_admin_directive, &[], ops, &sf));
                assert!(
                    matches!(res, Err(CommitError::PermissionDenied(_))),
                    "tenancy_none_mu {case} non-request admin clamped to None must be denied, got {res:?}"
                );
            }
        }
    }
}

#[test]
fn inbox_store_hooks_request_admin_honors_caller_privilege_clamp() {
    use std::collections::BTreeSet;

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

    let roster_rbac = in_memory_store();
    ensure_store_members_table(&roster_rbac).unwrap();
    seed_roster_member(&roster_rbac, "human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active);
    seed_roster_member(&roster_rbac, "human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active);
    roster_rbac
        .mutate_hook_context(|hctx| Plugin::register(&Rbac::new(RbacConfig::default()), hctx))
        .unwrap();
    roster_rbac
        .register_commit_validator(Arc::new(InboxResponseValidator::default()))
        .unwrap();

    let static_no_resolver = in_memory_store();
    let static_tenancy = TenancyMode::MultiUser {
        owners: BTreeSet::from(["human:alice".to_string()]),
        members: BTreeMap::from([("human:carol".to_string(), PrincipalRole::Admin)]),
    };
    static_no_resolver
        .register_commit_validator(Arc::new(InboxResponseValidator::new(Some(static_tenancy))))
        .unwrap();

    for (label, store) in [
        ("populated_roster_rbac", &roster_rbac),
        ("static_multi_user_no_resolver", &static_no_resolver),
    ] {
        let dec_admin = seed_canonical_decision(store, &["role:admin"]);
        let dec_human = seed_canonical_decision(store, &["role:human"]);
        let leg_admin = seed_legacy_decision(store, "inbox:hook-leg-admin", &["role:admin"]);
        let dec_ops = canonical_decision_answer_ops(&dec_admin, "human:carol", None);
        let leg_ops = legacy_decision_answer_ops(&leg_admin, "human:carol", None);

        for (case, ops) in [("dec/role:admin", &dec_ops), ("inbox/role:admin", &leg_ops)] {
            let denied = store.commit_with_meta(&carol, &[], ops, clamped_req.clone());
            assert!(
                matches!(denied, Err(CommitError::PermissionDenied(_))),
                "{label} {case} Request + Some(None) must be denied, got {denied:?}"
            );
            store
                .commit_with_meta(&carol, &[], ops, unclamped_req.clone())
                .unwrap_or_else(|e| panic!("{label} {case} Request + None must succeed: {e}"));
        }
        store
            .commit_with_meta(
                &carol,
                &[],
                &canonical_decision_answer_ops(&dec_human, "human:carol", None),
                clamped_req.clone(),
            )
            .unwrap_or_else(|e| {
                panic!("{label} dec/role:human Request + Some(None) must keep member access: {e}")
            });
    }
}

#[test]
fn decision_validator_rejects_default_human_and_empty_roster_guest_on_multi_user() {
    use std::collections::BTreeSet;

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

    // Static MultiUser: human:owner and human:OWNER rejected with/without store:meta, 0 meta reads.
    for with_meta in [false, true] {
        let store = in_memory_store();
        if with_meta {
            seed_multi_user_meta(&store);
        }
        let dec_open = seed_canonical_decision(&store, &["role:human"]);
        let dec_answered = seed_answered_canonical_decision(&store, &["role:human"]);
        let static_configs = [
            (
                "in_owners",
                TenancyMode::MultiUser {
                    owners: BTreeSet::from(["human:owner".to_string(), "human:OWNER".to_string()]),
                    members: BTreeMap::new(),
                },
            ),
            (
                "in_members",
                TenancyMode::MultiUser {
                    owners: BTreeSet::from(["human:alice".to_string()]),
                    members: BTreeMap::from([
                        ("human:owner".to_string(), PrincipalRole::Admin),
                        ("human:OWNER".to_string(), PrincipalRole::Member),
                    ]),
                },
            ),
        ];
        for (cfg_label, tenancy) in static_configs {
            let inbox_v = InboxResponseValidator::new(Some(tenancy));
            for who in ["human:owner", "human:OWNER"] {
                let ctx = human_auth_ctx(
                    who,
                    false,
                    CommitPrivilege::Owner,
                    Some(CommitProvenance::Directive),
                    (Some(who), Some(who)),
                    None,
                );
                for (op_label, ops) in [
                    ("mutate", canonical_decision_answer_ops(&dec_open, who, None)),
                    ("snooze", canonical_decision_snooze_ops(&dec_open, who)),
                    ("delete", vec![CommitOp::DeleteNode { id: dec_open.clone(), actor: who.into() }]),
                    ("awaits_answered", canonical_decision_awaits_ops(&dec_answered, who)),
                ] {
                    let (sf, counts) = counting_override_state_fn(&store, Vec::new());
                    let res = rt.block_on(inbox_v.validate(&ctx, &[], &ops, &sf));
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "static {cfg_label} with_meta={with_meta} {who} {op_label} must be denied, got {res:?}"
                    );
                    assert_eq!(
                        counts.lock().unwrap().get("node:store:meta").copied().unwrap_or(0),
                        0,
                        "static {cfg_label} with_meta={with_meta} {who} {op_label} must do 0 store:meta reads"
                    );
                }
            }
        }
    }

    // tenancy: None + mu: human:owner and human:OWNER rejected even with Owner/Admin + Directive.
    let meta_store = in_memory_store();
    seed_multi_user_meta(&meta_store);
    let dec_open = seed_canonical_decision(&meta_store, &["role:human"]);
    let dec_admin = seed_canonical_decision(&meta_store, &["role:admin"]);
    let dec_answered = seed_answered_canonical_decision(&meta_store, &["role:human"]);
    let none_v = InboxResponseValidator::new(None);
    let meta_sf = Some(meta_store.scoped_state_fn(STORE_PRINCIPAL));
    for auth_mu in [false, true] {
        for who in ["human:owner", "human:OWNER"] {
            for priv_tier in [CommitPrivilege::Owner, CommitPrivilege::Admin, CommitPrivilege::None] {
                let ctx = human_auth_ctx(
                    who,
                    auth_mu,
                    priv_tier,
                    Some(CommitProvenance::Directive),
                    (Some(who), Some(who)),
                    None,
                );
                for (op_label, ops) in [
                    ("mutate", canonical_decision_answer_ops(&dec_open, who, None)),
                    ("snooze", canonical_decision_snooze_ops(&dec_open, who)),
                    ("delete", vec![CommitOp::DeleteNode { id: dec_open.clone(), actor: who.into() }]),
                    ("awaits_answered", canonical_decision_awaits_ops(&dec_answered, who)),
                ] {
                    let res = rt.block_on(none_v.validate(&ctx, &[], &ops, &meta_sf));
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "none+mu(auth={auth_mu}) {who} {priv_tier:?} {op_label} must be denied, got {res:?}"
                    );
                }
            }
        }
    }

    // Empty-roster tenancy: None + mu: CI " ROLE:GUEST " on exact or lowercase alias node (incl.
    // alongside role:member) is rejected for Request + None on mutation, snooze, and delete.
    for (caller, node_key, tags) in [
        ("human:eve", "node:human:eve", &["actor", " ROLE:GUEST "][..]),
        ("human:eve", "node:human:eve", &["actor", "role:member", " ROLE:GUEST "][..]),
        ("human:Eve", "node:human:eve", &["actor", " ROLE:GUEST "][..]),
        ("human:Eve", "node:human:eve", &["actor", "role:member", " ROLE:GUEST "][..]),
    ] {
        let (sf, _) = counting_override_state_fn(
            &meta_store,
            vec![(node_key, Ok(Some(actor_node_json("human:eve", tags, false))))],
        );
        let ctx = human_auth_ctx(
            caller,
            true,
            CommitPrivilege::None,
            Some(CommitProvenance::Request),
            (Some(caller), Some(caller)),
            None,
        );
        for (op_label, ops) in [
            ("mutate", canonical_decision_answer_ops(&dec_open, caller, None)),
            ("snooze", canonical_decision_snooze_ops(&dec_open, caller)),
            ("delete", vec![CommitOp::DeleteNode { id: dec_open.clone(), actor: caller.into() }]),
        ] {
            let res = rt.block_on(none_v.validate(&ctx, &[], &ops, &sf));
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(_))),
                "guest {caller} ({node_key} {tags:?}) {op_label} must be denied, got {res:?}"
            );
        }
    }

    // Admin + role:guest with privilege = Admin and direct initiator stays allowed.
    let (admin_guest_sf, _) = counting_override_state_fn(
        &meta_store,
        vec![(
            "node:human:carol",
            Ok(Some(actor_node_json("human:carol", &["role:admin", " ROLE:GUEST "], false))),
        )],
    );
    let admin_guest_ctx = human_auth_ctx(
        "human:carol",
        true,
        CommitPrivilege::Admin,
        Some(CommitProvenance::Request),
        (Some("human:carol"), Some("human:carol")),
        None,
    );
    for (op_label, ops) in [
        ("mutate", canonical_decision_answer_ops(&dec_admin, "human:carol", None)),
        ("snooze", canonical_decision_snooze_ops(&dec_admin, "human:carol")),
        ("delete", vec![CommitOp::DeleteNode { id: dec_admin.clone(), actor: "human:carol".into() }]),
    ] {
        let res = rt.block_on(none_v.validate(&admin_guest_ctx, &[], &ops, &admin_guest_sf));
        assert!(res.is_ok(), "direct Admin + role:guest {op_label} must stay allowed, got {res:?}");
    }

    // Static MultiUser listed Member carrying a stale role:guest actor tag is unaffected.
    let static_mem_v = InboxResponseValidator::new(Some(TenancyMode::MultiUser {
        owners: BTreeSet::from(["human:alice".to_string()]),
        members: BTreeMap::from([("human:eve".to_string(), PrincipalRole::Member)]),
    }));
    let (mem_guest_sf, _) = counting_override_state_fn(
        &meta_store,
        vec![(
            "node:human:eve",
            Ok(Some(actor_node_json("human:eve", &[" ROLE:GUEST "], false))),
        )],
    );
    let mem_ctx = human_auth_ctx(
        "human:eve",
        true,
        CommitPrivilege::None,
        Some(CommitProvenance::Request),
        (Some("human:eve"), Some("human:eve")),
        None,
    );
    for (op_label, ops) in [
        ("mutate", canonical_decision_answer_ops(&dec_open, "human:eve", None)),
        ("snooze", canonical_decision_snooze_ops(&dec_open, "human:eve")),
        ("delete", vec![CommitOp::DeleteNode { id: dec_open.clone(), actor: "human:eve".into() }]),
    ] {
        let res = rt.block_on(static_mem_v.validate(&mem_ctx, &[], &ops, &mem_guest_sf));
        assert!(
            res.is_ok(),
            "static MultiUser listed Member {op_label} must stay allowed, got {res:?}"
        );
    }
}

#[test]
fn inbox_human_authority_checks_actor_revocation_deleted_alias_and_single_read() {
    use std::collections::BTreeSet;

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let store = in_memory_store();
    let dec_open = seed_canonical_decision(&store, &["role:human"]);
    let dec_answered = seed_answered_canonical_decision(&store, &["role:human"]);
    let leg_open = seed_legacy_decision(&store, "inbox:leg-actor-open", &["role:human"]);
    let tenancy = Some(TenancyMode::MultiUser {
        owners: BTreeSet::from(["human:alice".to_string(), "human:Alice".to_string()]),
        members: BTreeMap::new(),
    });
    let inbox_v = InboxResponseValidator::new(tenancy);

    let blocked_cases = [
        (
            "alias_revoked",
            "human:Alice",
            actor_node_json("human:alice", &[" ROLE:REVOKED "], false),
        ),
        (
            "alias_deleted",
            "human:Alice",
            actor_node_json("human:alice", &["role:owner"], true),
        ),
        (
            "exact_deleted",
            "human:alice",
            actor_node_json("human:alice", &["role:owner"], true),
        ),
    ];
    for (label, caller, node_val) in blocked_cases {
        let (sf, _) =
            counting_override_state_fn(&store, vec![("node:human:alice", Ok(Some(node_val)))]);
        let ctx = human_auth_ctx(
            caller,
            true,
            CommitPrivilege::Owner,
            Some(CommitProvenance::Directive),
            (Some(caller), Some(caller)),
            None,
        );
        let checks = [
            ("dec/mutate", canonical_decision_answer_ops(&dec_open, caller, None)),
            ("dec/snooze", canonical_decision_snooze_ops(&dec_open, caller)),
            (
                "dec/delete",
                vec![CommitOp::DeleteNode { id: dec_open.clone(), actor: caller.into() }],
            ),
            ("dec/awaits_answered", canonical_decision_awaits_ops(&dec_answered, caller)),
            ("inbox/mutate", legacy_decision_answer_ops(&leg_open, caller, None)),
        ];
        for (op_label, ops) in checks {
            let res = rt.block_on(inbox_v.validate(&ctx, &[], &ops, &sf));
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(_))),
                "{label} {op_label} must return PermissionDenied, got {res:?}"
            );
        }
    }

    let backend_cases = [
        ("exact_non_object_str", "human:alice", Ok(Some(json!("not-an-object")))),
        ("exact_non_object_arr", "human:alice", Ok(Some(json!(["role:owner"])))),
        ("alias_non_object", "human:Alice", Ok(Some(json!(42)))),
        ("exact_state_err", "human:alice", Err("actor read boom".to_string())),
        ("alias_state_err", "human:Alice", Err("alias read boom".to_string())),
    ];
    for (label, caller, resp) in backend_cases {
        let (sf, _) = counting_override_state_fn(&store, vec![("node:human:alice", resp)]);
        let ctx = human_auth_ctx(
            caller,
            true,
            CommitPrivilege::Owner,
            Some(CommitProvenance::Directive),
            (Some(caller), Some(caller)),
            None,
        );
        let checks = [
            ("dec/mutate", canonical_decision_answer_ops(&dec_open, caller, None)),
            ("dec/snooze", canonical_decision_snooze_ops(&dec_open, caller)),
            (
                "dec/delete",
                vec![CommitOp::DeleteNode { id: dec_open.clone(), actor: caller.into() }],
            ),
            ("dec/awaits_answered", canonical_decision_awaits_ops(&dec_answered, caller)),
            ("inbox/mutate", legacy_decision_answer_ops(&leg_open, caller, None)),
        ];
        for (op_label, ops) in checks {
            let res = rt.block_on(inbox_v.validate(&ctx, &[], &ops, &sf));
            assert!(
                matches!(res, Err(CommitError::Backend(_))),
                "{label} {op_label} must return CommitError::Backend, got {res:?}"
            );
        }
    }

    // Lowercase caller performs 1 node:human:alice read per resolve_inbox_human_authority call
    // (no duplicate alias read), while mixed-case human:Alice adds 1 lowercase alias read per call.
    // Canonical snooze and delete skip validate_inbox_commit_ops authority checks and invoke
    // resolve_inbox_human_authority once; canonical answer invokes resolve_guarded_human_authority
    // (1 resolve + 1 wrapper read) plus decision::validate_decision_commit_ops (1 resolve) = 3.
    let active_alice = actor_node_json("human:alice", &["actor", "human"], false);
    for (caller, expect_exact_and_alias) in [
        ("human:alice", [("snooze", 1, 0), ("delete", 1, 0), ("answer", 3, 0)]),
        ("human:Alice", [("snooze", 1, 1), ("delete", 1, 1), ("answer", 3, 2)]),
    ] {
        let ctx = human_auth_ctx(
            caller,
            true,
            CommitPrivilege::Owner,
            Some(CommitProvenance::Directive),
            (Some(caller), Some(caller)),
            None,
        );
        for (op_label, want_exact, want_alias) in expect_exact_and_alias {
            let ops = match op_label {
                "snooze" => canonical_decision_snooze_ops(&dec_open, caller),
                "delete" => {
                    vec![CommitOp::DeleteNode { id: dec_open.clone(), actor: caller.into() }]
                }
                _ => canonical_decision_answer_ops(&dec_open, caller, None),
            };
            let (sf, counts) = counting_override_state_fn(
                &store,
                vec![("node:human:alice", Ok(Some(active_alice.clone())))],
            );
            rt.block_on(inbox_v.validate(&ctx, &[], &ops, &sf))
                .unwrap_or_else(|e| panic!("active {caller} {op_label} must succeed: {e:?}"));
            let snap = counts.lock().unwrap();
            let exact_key = format!("node:{caller}");
            assert_eq!(
                snap.get(&exact_key).copied().unwrap_or(0),
                want_exact,
                "{caller} {op_label} exact actor-node reads ({exact_key})"
            );
            let alias_reads = if caller == "human:alice" {
                snap.get("node:human:Alice").copied().unwrap_or(0)
            } else {
                snap.get("node:human:alice").copied().unwrap_or(0)
            };
            assert_eq!(alias_reads, want_alias, "{caller} {op_label} alias actor-node reads");
        }
    }
}

#[test]
fn single_user_tenancy_denies_on_multi_user_and_preserves_strict_first_retry() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let su_alice = Some(TenancyMode::single_user("human:alice"));
    let inbox_v = InboxResponseValidator::new(su_alice.clone());

    for (label, meta_mu, auth_mu, expect_zero_meta_reads) in [
        ("meta_only", true, false, false),
        ("auth_only", false, true, true),
        ("both", true, true, true),
    ] {
        let store = in_memory_store();
        if meta_mu {
            seed_multi_user_meta(&store);
        }
        let targets: [(&str, &[&str]); 3] = [
            ("role_human", &["role:human"]),
            ("empty", &[]),
            ("self", &["human:alice"]),
        ];
        for (t_label, handles) in targets {
            let dec_id = seed_canonical_decision(&store, handles);
            let dec_answered = seed_answered_canonical_decision(&store, handles);
            let leg_id = seed_legacy_decision(&store, &format!("inbox:su-{t_label}"), handles);
            let ctx = human_auth_ctx(
                "human:alice",
                auth_mu,
                CommitPrivilege::Owner,
                Some(CommitProvenance::Directive),
                (Some("human:alice"), Some("human:alice")),
                None,
            );
            let checks = [
                ("dec/mutate", canonical_decision_answer_ops(&dec_id, "human:alice", None)),
                ("dec/snooze", canonical_decision_snooze_ops(&dec_id, "human:alice")),
                (
                    "dec/delete",
                    vec![CommitOp::DeleteNode { id: dec_id.clone(), actor: "human:alice".into() }],
                ),
                (
                    "dec/awaits_answered",
                    canonical_decision_awaits_ops(&dec_answered, "human:alice"),
                ),
                ("inbox/mutate", legacy_decision_answer_ops(&leg_id, "human:alice", None)),
            ];
            for (op_label, ops) in checks {
                let (sf, counts) = counting_override_state_fn(&store, Vec::new());
                let res = rt.block_on(inbox_v.validate(&ctx, &[], &ops, &sf));
                assert!(
                    matches!(res, Err(CommitError::PermissionDenied(_))),
                    "SingleUser {label} {t_label} {op_label} must be denied, got {res:?}"
                );
                if expect_zero_meta_reads {
                    assert_eq!(
                        counts.lock().unwrap().get("node:store:meta").copied().unwrap_or(0),
                        0,
                        "SingleUser {label} {t_label} {op_label} must do 0 store:meta reads"
                    );
                }
            }
        }
    }

    // store:meta read error fails closed with CommitError::Backend when auth.multi_user is false.
    let err_store = in_memory_store();
    let err_dec = seed_canonical_decision(&err_store, &["role:human"]);
    let err_leg = seed_legacy_decision(&err_store, "inbox:su-meta-err", &["role:human"]);
    let (err_sf, _) = counting_override_state_fn(
        &err_store,
        vec![("node:store:meta", Err("meta read boom".to_string()))],
    );
    let err_ctx = human_auth_ctx(
        "human:alice",
        false,
        CommitPrivilege::None,
        None,
        (None, None),
        None,
    );
    let err_checks = [
        ("dec/mutate", canonical_decision_answer_ops(&err_dec, "human:alice", None)),
        ("dec/snooze", canonical_decision_snooze_ops(&err_dec, "human:alice")),
        (
            "dec/delete",
            vec![CommitOp::DeleteNode { id: err_dec.clone(), actor: "human:alice".into() }],
        ),
        ("inbox/mutate", legacy_decision_answer_ops(&err_leg, "human:alice", None)),
    ];
    for (op_label, ops) in err_checks {
        let res = rt.block_on(inbox_v.validate(&err_ctx, &[], &ops, &err_sf));
        assert!(
            matches!(res, Err(CommitError::Backend(_))),
            "SingleUser store:meta Err on {op_label} must return Backend, got {res:?}"
        );
    }

    // Real !multi_user SingleUser stores still succeed via ProtectedWrites strict-first retry.
    for (label, who, tenancy) in [
        ("su_alice", "human:alice", su_alice),
        ("none_owner", "human:owner", None),
        ("su_owner", "human:owner", Some(TenancyMode::single_user("human:owner"))),
    ] {
        let store = in_memory_store();
        store
            .register_commit_validator(Arc::new(InboxResponseValidator::new(tenancy)))
            .unwrap();
        let caller = Caller::new(who);
        let dec_ans = seed_canonical_decision(&store, &["role:owner"]);
        let dec_del = seed_canonical_decision(&store, &["role:human"]);
        store
            .commit_as(&caller, &[], &canonical_decision_snooze_ops(&dec_ans, who))
            .unwrap_or_else(|e| panic!("{label} snooze retry failed: {e}"));
        store
            .commit_as(&caller, &[], &canonical_decision_answer_ops(&dec_ans, who, None))
            .unwrap_or_else(|e| panic!("{label} answer retry failed: {e}"));
        store
            .commit_as(&caller, &[], &canonical_decision_awaits_ops(&dec_ans, who))
            .unwrap_or_else(|e| panic!("{label} answered awaits retry failed: {e}"));
        store
            .commit_as(
                &caller,
                &[],
                &[CommitOp::DeleteNode { id: dec_del, actor: who.into() }],
            )
            .unwrap_or_else(|e| panic!("{label} delete retry failed: {e}"));
        let leg_id = seed_legacy_decision(&store, "inbox:su-retry-leg", &[]);
        store
            .commit_as(&caller, &[], &legacy_decision_answer_ops(&leg_id, who, None))
            .unwrap_or_else(|e| panic!("{label} legacy answer retry failed: {e}"));
    }
}

#[test]
fn v1_decision_supersede_snooze_bounds_and_policy_grant_two_step() {
    use impromptu_services::decision::{
        apply_decision_mutation, create_decision_node, decide_decision_with_policy_grant,
        resolve_policy_grant_decision, snooze_decision_node, DecisionChoice, DecisionCreateReq,
        DecisionDoor, DecisionMutation, DecisionMutationOpts, DecisionOption, DecisionPacket,
        MAX_DECISION_SNOOZE_HORIZON_MS,
    };
    use impromptu_services::inbox::DecisionPromptKind;
    use impromptu_services::{
        has_matching_protected_root_grant, is_matching_protected_root_wait_target,
        PolicyGrantSpec, ProtectedRoot, EDGE_KIND_RESOLVES, EDGE_KIND_SUPERSEDED_BY,
        INBOX_SUBJECT_NODE_KINDS, PROTECTED_ROOT_APPROVALS_NODE_ID,
    };
    use impromptu_store::{NodeKind, NodeSchema, ProtectedWrites};

    assert!(INBOX_SUBJECT_NODE_KINDS.contains(&"flywheel_binding"));
    assert!(INBOX_SUBJECT_NODE_KINDS.contains(&"cos.commitment"));
    assert!(is_matching_protected_root_wait_target(
        "external:core-root-grant",
        &[ProtectedRoot::Core],
        None,
    ));
    assert!(!is_matching_protected_root_wait_target(
        "external:ci-green",
        &[ProtectedRoot::Core],
        None,
    ));
    // P1-5: explicit_wait_target can only narrow within the protected-root grant label grammar.
    assert!(!is_matching_protected_root_wait_target(
        "external:ci",
        &[ProtectedRoot::Core],
        Some("external:ci"),
    ));
    assert!(!is_matching_protected_root_wait_target(
        "external:imp-root-grant",
        &[ProtectedRoot::Core],
        Some("external:imp-root-grant"),
    ));
    assert!(
        PolicyGrantSpec {
            task_id: "task-pg-1".into(),
            origin_message_id: "msg-owner-1".into(),
            roots: vec![ProtectedRoot::Core],
            reason: None,
            option_id: None,
            wait_target: Some("external:ci".into()),
        }
        .validate()
        .is_err()
    );

    let store = in_memory_store();
    store.install_hook_plugin(&ProtectedWrites::default()).unwrap();
    store.register_graph_schemas(impromptu_services::register_services_graph_schemas).unwrap();
    for kind in [
        "task",
        "message",
        "policy",
        "actor",
        "flywheel_binding",
        "cos.draft",
        "cos.commitment",
    ] {
        if store.graph_schema_registry().node_schema(kind).is_none() {
            store.register_node_schema(NodeSchema::new(NodeKind::new(kind).unwrap())).unwrap();
        }
    }
    store.set_enforce_registered_schemas(true).unwrap();

    let tenancy = TenancyMode::multi_user(
        ["human:alice"],
        BTreeMap::from([("human:bob".into(), PrincipalRole::Admin)]),
    );
    store
        .register_commit_validator(Arc::new(InboxResponseValidator::new(Some(tenancy.clone()))))
        .unwrap();
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some("human:alice".into()),
                tags: vec!["actor".into(), "role:owner".into()],
                owner: "human:alice".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    ensure_store_members_table(&store).unwrap();
    let alice_tctx =
        TrustedContext::for_turn("human:alice", "human:alice", None, false, tenancy.clone());
    for (p, role) in [
        ("human:alice", StoreMemberRole::Owner),
        ("human:bob", StoreMemberRole::Admin),
    ] {
        upsert_store_member(
            &store,
            &alice_tctx,
            StoreMember::new(p, role, StoreMemberStatus::Active, 1_000),
            None,
            1_000,
        )
        .unwrap();
    }

    let alice = Caller::new("human:alice");
    let bob = Caller::new("human:bob");
    let lead = Caller::new("agent:lead");
    let scope = InboxResponderScope {
        tenancy: Some(&tenancy),
        ..Default::default()
    };

    // 1. Snooze 365-day bounds + clear to null, and Supersede writes `superseded_by` edge.
    let d1 = seed_canonical_decision(&store, &["role:owner"]);
    let d2 = seed_canonical_decision(&store, &["role:owner"]);
    let now_ms = store.now_ms();
    assert!(
        snooze_decision_node(
            &store,
            &alice,
            &d1,
            Some(0),
            DecisionMutationOpts { expected_version: None, scope },
        )
        .is_err()
    );
    assert!(
        snooze_decision_node(
            &store,
            &alice,
            &d1,
            Some(now_ms + MAX_DECISION_SNOOZE_HORIZON_MS + 60_000),
            DecisionMutationOpts { expected_version: None, scope },
        )
        .is_err()
    );
    let snoozed = snooze_decision_node(
        &store,
        &alice,
        &d1,
        Some(now_ms + 3_600_000),
        DecisionMutationOpts { expected_version: None, scope },
    )
    .expect("valid snooze");
    assert_eq!(
        impromptu_services::decision_snoozed_until_ms(&snoozed.body),
        Some(now_ms + 3_600_000)
    );
    let cleared = snooze_decision_node(
        &store,
        &alice,
        &d1,
        None,
        DecisionMutationOpts { expected_version: Some(snoozed.version), scope },
    )
    .expect("clear snooze");
    assert_eq!(impromptu_services::decision_snoozed_until_ms(&cleared.body), None);

    let sup = apply_decision_mutation(
        &store,
        &alice,
        &d1,
        DecisionMutation::Supersede {
            reason: Some("replaced by newer revision".into()),
            replacement_id: Some(d2.clone()),
        },
        DecisionMutationOpts { expected_version: Some(cleared.version), scope },
    )
    .expect("supersede");
    assert_eq!(sup.body["decision_status"], "superseded");
    assert_eq!(sup.body["status"], "cancelled");
    assert_eq!(
        store
            .edge_list_kind(
                Some(&d1),
                Some(&Handle::Node(d2.clone()).as_str()),
                Some(EDGE_KIND_SUPERSEDED_BY),
            )
            .unwrap()
            .len(),
        1
    );

    // 2. Two-step RBAC-preserving `policy_grant` (Oracle 4).
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("human:alice".into()),
                    tags: vec!["actor".into(), "role:owner".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("task-pg-1".into()),
                    tags: vec!["task".into(), "status:blocked".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "Core tweak",
                        "status": "blocked",
                        "origin_message_id": "msg-owner-1",
                    }),
                },
                CommitOp::PutNode {
                    id: Some("task-pg-agent".into()),
                    tags: vec!["task".into(), "status:blocked".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "Agent-origin core tweak",
                        "status": "blocked",
                        "origin_message_id": "msg-agent-1",
                    }),
                },
                CommitOp::PutNode {
                    id: Some("task-pg-ext".into()),
                    tags: vec!["task".into(), "status:blocked".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "External-origin core tweak",
                        "status": "blocked",
                        "origin_message_id": "msg-ext-1",
                    }),
                },
                CommitOp::PutNode {
                    id: Some("msg-owner-1".into()),
                    tags: vec!["message".into()],
                    owner: "human:alice".into(),
                    body: json!({ "body": "Approved core change for task-pg-1" }),
                },
                CommitOp::PutNode {
                    id: Some("msg-agent-1".into()),
                    tags: vec!["message".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "Please approve core" }),
                },
                CommitOp::PutNode {
                    id: Some("msg-ext-1".into()),
                    tags: vec!["message".into(), "origin:external_store".into()],
                    owner: "human:alice".into(),
                    body: json!({ "body": "Mirrored external message" }),
                },
            ],
        )
        .unwrap();

    let mk_grant_dec = |task_id: &str, origin_msg: &str| -> (String, PolicyGrantSpec) {
        let spec = PolicyGrantSpec {
            task_id: task_id.into(),
            origin_message_id: origin_msg.into(),
            roots: vec![ProtectedRoot::Core],
            reason: Some("needed for V1".into()),
            option_id: Some("approve_core".into()),
            wait_target: Some("external:core-root-grant".into()),
        };
        let (id, _) = create_decision_node(
            &store,
            DecisionCreateReq {
                decision_kind: DecisionPromptKind::Choice,
                packet: DecisionPacket {
                    headline: "Approve core root edit?".into(),
                    context: "Requires owner protected-root approval.".into(),
                    if_ignored: None,
                    evidence: Vec::new(),
                    technical_details: None,
                    options: vec![
                        DecisionOption {
                            id: "approve_core".into(),
                            label: "Grant core approval".into(),
                            summary: None,
                            tradeoff: None,
                            what_happens_next: None,
                            door: DecisionDoor::OneWay,
                        },
                        DecisionOption {
                            id: "deny".into(),
                            label: "Deny".into(),
                            summary: None,
                            tradeoff: None,
                            what_happens_next: None,
                            door: DecisionDoor::TwoWay,
                        },
                    ],
                    recommended_option_id: None,
                    recommendation_rationale: None,
                    snoozed_until_ms: None,
                },
                requested_by: "agent:lead".into(),
                target_handles: vec!["role:owner".into()],
                subject: Some(Handle::Node(task_id.into())),
                thread_id: None,
                metadata: Some(json!({ "policy_grant": spec })),
            },
        )
        .unwrap();
        (id, spec)
    };

    // Agent-owned and external-origin messages fail closed, leaving inbox open.
    for (bad_task, bad_msg) in [
        ("task-pg-agent", "msg-agent-1"),
        ("task-pg-ext", "msg-ext-1"),
    ] {
        let (bad_id, _) = mk_grant_dec(bad_task, bad_msg);
        let err = decide_decision_with_policy_grant(
            &store,
            &alice,
            &bad_id,
            DecisionChoice::Option { option_id: "approve_core".into(), note: None },
            None,
            DecisionMutationOpts { expected_version: None, scope },
        )
        .unwrap_err();
        assert!(!err.is_empty());
        assert_eq!(store.node_get(&bad_id).unwrap().unwrap().body["decision_status"], "open");
        assert!(store.node_get(PROTECTED_ROOT_APPROVALS_NODE_ID).unwrap().is_none());
    }

    let (pg_id, pg_spec) = mk_grant_dec("task-pg-1", "msg-owner-1");
    let task_v0 = store.node_get("task-pg-1").unwrap().unwrap().version;
    let msg_v0 = store.node_get("msg-owner-1").unwrap().unwrap().version;
    let owner_v0 = store.node_get("human:alice").unwrap().unwrap().version;

    // Non-owner Admin (`human:bob`) and agent (`agent:lead`) abort cleanly, leaving inbox open.
    for non_owner in [&bob, &lead] {
        assert!(
            decide_decision_with_policy_grant(
                &store,
                non_owner,
                &pg_id,
                DecisionChoice::Option { option_id: "approve_core".into(), note: None },
                None,
                DecisionMutationOpts { expected_version: None, scope },
            )
            .is_err()
        );
        assert_eq!(store.node_get(&pg_id).unwrap().unwrap().body["decision_status"], "open");
        assert!(store.node_get(PROTECTED_ROOT_APPROVALS_NODE_ID).unwrap().is_none());
    }

    // Step 2 refuses before the grant exists.
    assert!(
        resolve_policy_grant_decision(
            &store,
            &alice,
            &pg_id,
            None,
            DecisionMutationOpts { expected_version: None, scope },
        )
        .is_err()
    );

    // Step 1: direct human Owner commits ApprovalGrant + answered without touching task/msg/owner.
    let answered = decide_decision_with_policy_grant(
        &store,
        &alice,
        &pg_id,
        DecisionChoice::Option { option_id: "approve_core".into(), note: None },
        None,
        DecisionMutationOpts { expected_version: None, scope },
    )
    .expect("owner policy_grant step 1");
    assert_eq!(answered.body["decision_status"], "answered");
    assert!(has_matching_protected_root_grant(&store, &pg_spec).unwrap());
    assert_eq!(store.node_get("task-pg-1").unwrap().unwrap().version, task_v0);
    assert_eq!(store.node_get("msg-owner-1").unwrap().unwrap().version, msg_v0);
    assert_eq!(store.node_get("human:alice").unwrap().unwrap().version, owner_v0);

    // Step 2: advances answered -> resolved + writes `resolves` edge, idempotent on replay.
    let resolved = resolve_policy_grant_decision(
        &store,
        &alice,
        &pg_id,
        None,
        DecisionMutationOpts { expected_version: Some(answered.version), scope },
    )
    .expect("policy_grant step 2");
    assert_eq!(resolved.body["decision_status"], "resolved");
    assert_eq!(
        store
            .edge_list_kind(
                Some(&pg_id),
                Some(&Handle::Node("task-pg-1".into()).as_str()),
                Some(EDGE_KIND_RESOLVES),
            )
            .unwrap()
            .len(),
        1
    );
    let replay = resolve_policy_grant_decision(
        &store,
        &alice,
        &pg_id,
        None,
        DecisionMutationOpts { expected_version: None, scope },
    )
    .expect("idempotent replay");
    assert_eq!(replay.version, resolved.version);

    // P1-2: agent cannot pre-fill `body.approval` on create or PatchNode of an open decision.
    let (open_id, _) = mk_grant_dec("task-pg-1", "msg-owner-1");
    let open_node = store.node_get(&open_id).unwrap().unwrap();
    let mut prefilled_body = open_node.body.clone();
    prefilled_body["approval"] = json!({
        "approval_ref": "approval:fake",
        "approved_by": "human:alice",
    });
    assert!(
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutNode {
                    id: Some("inbox_prefill_appr".into()),
                    tags: open_node.tags.clone(),
                    owner: "agent:lead".into(),
                    body: prefilled_body,
                }],
            )
            .is_err(),
        "agent must not pre-fill body.approval on open canonical decision"
    );
    assert!(
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PatchNode {
                    id: open_id.clone(),
                    patch: json!({
                        "approval": {
                            "approval_ref": "approval:fake",
                            "approved_by": "human:alice",
                        }
                    }),
                    actor: "agent:lead".into(),
                }],
            )
            .is_err(),
        "agent must not PatchNode body.approval onto open canonical decision"
    );

    // P2-3: `PatchNode { metadata: null }` on a non-`inbox*`-prefixed decision ID cannot strip
    // immutable `metadata.policy_grant`.
    store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::PutNode {
                id: Some("custom-dec-pg".into()),
                tags: open_node.tags.clone(),
                owner: "agent:lead".into(),
                body: open_node.body.clone(),
            }],
        )
        .unwrap();
    assert!(
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PatchNode {
                    id: "custom-dec-pg".into(),
                    patch: json!({ "metadata": null }),
                    actor: "agent:lead".into(),
                }],
            )
            .is_err(),
        "PatchNode metadata:null must not strip metadata.policy_grant"
    );
}

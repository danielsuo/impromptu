//! Adversarial `RbacReadAuthorizer` and `Rbac` `table:channel_acls` / `silent: true` /
//! `visibility:owner_only` / `service:*` / `blob_ref` parity tests across `Memory`, `Sqlite`
//! (via `impromptu-store`), and `Postgres` (hermetic `FakePgDriver` + optional live
//! `IMP_TEST_POSTGRES_URL`).

#[path = "../../../state/postgres/tests/support/mod.rs"]
mod pg_support;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[path = "support/bin.rs"]
mod test_bin;
use test_bin::resolve_bare_plugin_exe;
use impromptu_core::Plugin;
use impromptu_services::blobs::{blob_node_id, BLOB_REF_TAG};
use impromptu_services::policy::auto_mode::AUTO_MODE_AUDIT_TABLE;
use impromptu_services::{
    ensure_channel_acl_table, ensure_elevations_table, ensure_store_members_table,
    upsert_channel_acl, upsert_store_member, ChannelAcl, InboxItemKind, InboxNode, PrincipalRole,
    Rbac, RbacConfig, RbacReadAuthorizer, StoreMember, StoreMemberRole, StoreMemberStatus,
    StoreRoster, TrustedContext, CHANNEL_ACLS_TABLE, ELEVATIONS_TABLE, INBOX_NODE_KIND,
    RBAC_READ_AUTHORIZER_NAME, STORE_MEMBERS_TABLE,
};
use impromptu_store::policy::{EDGE_KIND_OWNED_BY, PERMISSION_DENIED_PREFIX, STORE_META_NODE_ID};
use impromptu_store::{
    in_memory_store, node_deleted_payload, Caller, CommitError, CommitOp, Handle, Node, NodePutReq,
    Precondition, ReadAuthContext, ReadAuthorizer, ReadAuthorizerHandle, RowData, RpcStoreOpener,
    SessionReadPolicy, SqlVal, Store, StoreBackend, StoreEvent, StoreOpener, StoreRead,
    StoreReadResult, StoreRecord, StoreTarget, TableQuery, TableSpec, OMITTED_ACTOR,
    STORE_PRINCIPAL,
};
use serde_json::json;

struct BackendHarness {
    label: &'static str,
    store: Store,
    _tmp: Option<tempfile::TempDir>,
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
    let store = RpcStoreOpener::from_config_path(Some(&cfg_path))
        .expect("sqlite opener")
        .open(&StoreTarget::Sqlite(db_path))
        .expect("open authoritative sqlite store via impromptu-store + impromptu-rbac");
    assert!(store.hooks().is_none(), "sqlite store runs authoritative server-side OOP rbac");
    (store, tmp)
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

fn is_permission_denied(err: &CommitError) -> bool {
    match err {
        CommitError::PermissionDenied(_) => true,
        CommitError::Vetoed { func, reason } => {
            func.contains("rbac") && reason.contains(PERMISSION_DENIED_PREFIX)
        }
        _ => false,
    }
}

fn ctx_for(principal: &str, _multi_user: bool) -> ReadAuthContext {
    ReadAuthContext {
        principal: principal.to_string(),
        is_human: principal.starts_with("human:"),
    }
}

fn policy_for(principal: &str, authz: &Arc<RbacReadAuthorizer>) -> SessionReadPolicy {
    SessionReadPolicy::Principal {
        bound: principal.to_string(),
        is_human: principal.starts_with("human:"),
        restricted_tables: BTreeSet::new(),
        // Keep static multi_user = false to prove dynamic resolution from store:meta/store_members.
        authorizer: Some(ReadAuthorizerHandle::new(
            Arc::clone(authz) as Arc<dyn ReadAuthorizer>
        )),
    }
}

fn make_event(seq: u64, kind: &str, target: &str, payload: serde_json::Value) -> StoreEvent {
    StoreEvent {
        seq,
        kind: kind.to_string(),
        actor: "human:alice".to_string(),
        target: target.to_string(),
        payload,
        created_at: 1_000 + seq as i64,
        client_op_id: None,
    }
}

fn run_read_auth_and_rbac_parity(label: &str, store: &Store) {
    let rbac = Rbac::new(RbacConfig::default());
    if store.hooks().is_some() {
        store
            .mutate_hook_context(|hctx| Plugin::register(&rbac, hctx))
            .unwrap_or_else(|e| panic!("[{label}] register rbac: {e}"));
    }
    let authz = Arc::new(rbac.read_authorizer());
    assert_eq!(authz.name(), RBAC_READ_AUTHORIZER_NAME);
    let backend: &dyn StoreBackend = store.backend().as_ref();
    let read = |req: StoreRead| backend.read(req);

    // 1. SingleUser probes succeed even when store_members/channel_acls/store:meta are absent.
    let agent_ctx = ctx_for("agent:lead", false);
    let owner_ctx = ctx_for("human:owner", false);
    assert!(
        authz.can_read_table(&agent_ctx, STORE_MEMBERS_TABLE, None).is_err(),
        "[{label}] uncached read: None must fail closed"
    );
    assert_eq!(
        authz.can_read_table(&agent_ctx, STORE_MEMBERS_TABLE, Some(&read)),
        Ok(true),
        "[{label}] SingleUser agent must probe absent store_members"
    );
    let agent_pol = policy_for("agent:lead", &authz);
    let probe = agent_pol
        .execute_try_read_table(
            backend,
            &TableSpec::from(&StoreMember::SCHEMA),
            StoreRead::TableQuery {
                table: STORE_MEMBERS_TABLE.into(),
                query: TableQuery::new().limit(1),
            },
        )
        .unwrap_or_else(|e| panic!("[{label}] execute_try_read_table: {e:?}"));
    assert!(probe.is_none(), "[{label}] absent store_members returns None");
    let meta_node = Node {
        id: STORE_META_NODE_ID.into(),
        tags: vec!["meta".into()],
        owner: STORE_PRINCIPAL.into(),
        body: json!({ "profile": "personal" }),
        version: 1,
        updated_at: 1,
        deleted: false,
    };
    assert_eq!(authz.can_read_node(&agent_ctx, &meta_node, Some(&read)), Ok(true));
    assert_eq!(authz.allows_owner_only(&owner_ctx, Some(&read)), Ok(false));
    assert_eq!(authz.allows_owner_only(&agent_ctx, Some(&read)), Ok(false));

    // Empty store_members stays SingleUser-readable for agent probes.
    ensure_store_members_table(store).unwrap();
    ensure_channel_acl_table(store).unwrap();
    ensure_elevations_table(store).unwrap();
    authz.invalidate_all();
    assert_eq!(
        authz.can_read_table(&agent_ctx, STORE_MEMBERS_TABLE, Some(&read)),
        Ok(true)
    );

    // 2. Seed MultiUser roster (all silent: false via upsert_store_member) and verify live flip.
    let now = store.now_ms();
    let alice = Caller::new("human:alice");
    let carol = Caller::new("human:carol");
    let bob = Caller::new("human:bob");
    let dave = Caller::new("human:dave");
    let eve = Caller::new("human:eve");
    let seed_tenancy = StoreRoster::new(
        ["human:alice"],
        BTreeMap::from([
            ("human:carol".into(), PrincipalRole::Admin),
            ("human:bob".into(), PrincipalRole::Member),
            ("human:dave".into(), PrincipalRole::Guest),
        ]),
    );
    let alice_tctx =
        TrustedContext::for_turn("human:alice", "human:alice", None, false, seed_tenancy);
    let bootstrap_caller = if store.backend().is_remote_rpc() {
        if let Some(p) = store.path() {
            impromptu_store::seed_store_owner_path(p, "human:alice").expect("seed sqlite alice");
        }
        Caller::new("human:alice")
    } else {
        Caller::store()
    };
    store
        .node_put(
            &bootstrap_caller,
            NodePutReq {
                id: Some("human:alice".into()),
                tags: vec!["human".into(), "actor".into(), "role:owner".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap_or_else(|e| panic!("[{label}] bootstrap human:alice: {e}"));
    for (p, role, status) in [
        ("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active),
        ("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active),
        ("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active),
        ("human:dave", StoreMemberRole::Guest, StoreMemberStatus::Active),
        ("human:eve", StoreMemberRole::Member, StoreMemberStatus::Suspended),
    ] {
        upsert_store_member(store, &alice_tctx, StoreMember::new(p, role, status, now), None, now)
            .unwrap_or_else(|e| panic!("[{label}] seed member {p}: {e}"));
    }
    // Cached SingleUser decision flips once bare `store_members:<pk>` event arrives (no `table:`).
    let mem_ev = make_event(
        10,
        "table.put",
        "store_members:human:alice",
        json!({ "table": "store_members", "pk": "human:alice" }),
    );
    assert!(authz.on_event(&mem_ev));
    assert!(authz.on_event(&mem_ev), "[{label}] duplicate on_event must stay true");

    // MultiUser store_members & store:meta readability (with static ctx.multi_user = false).
    for (who, want_members, want_owner_only) in [
        ("human:alice", true, true),
        ("human:carol", true, false),
        ("human:bob", true, false),
        ("agent:lead", true, false),
        ("agent:bob--helper", true, false),
        ("agent:eve--helper", false, false),
        ("agent:dave--helper", false, false),
        ("human:dave", false, false),
        ("human:eve", false, false),
        ("human:mallory", false, false),
        ("human:owner", false, false),
    ] {
        let c = ctx_for(who, false);
        assert_eq!(
            authz.can_read_table(&c, STORE_MEMBERS_TABLE, Some(&read)),
            Ok(want_members),
            "[{label}] store_members read for {who}"
        );
        assert_eq!(
            authz.allows_owner_only(&c, Some(&read)),
            Ok(want_owner_only),
            "[{label}] allows_owner_only for {who}"
        );
        assert_eq!(
            authz.can_read_node(&c, &meta_node, Some(&read)),
            Ok(true),
            "[{label}] store:meta stays readable for {who}"
        );
        let mut cache = HashMap::new();
        let vis = policy_for(who, &authz)
            .is_event_visible(backend, &mem_ev, &mut cache)
            .unwrap_or_else(|e| panic!("[{label}] mem_ev vis for {who}: {e:?}"));
        assert_eq!(vis, want_members, "[{label}] store_members live-flip event for {who}");
    }
    assert_eq!(
        authz.can_read_table(&ctx_for("human:alice", false), AUTO_MODE_AUDIT_TABLE, Some(&read)),
        Ok(true)
    );
    assert_eq!(
        authz.can_read_table(&ctx_for("human:carol", false), AUTO_MODE_AUDIT_TABLE, Some(&read)),
        Ok(false)
    );
    assert_eq!(
        authz.can_read_table(&ctx_for("human:dave", false), "message_reactions", Some(&read)),
        Ok(true)
    );

    // 3. Channel ACLs (including namespaced `imp::secret` needing percent-encoding in `?pk=`).
    upsert_channel_acl(
        store,
        &alice_tctx,
        ChannelAcl::new(
            "imp::secret",
            vec![PrincipalRole::Owner, PrincipalRole::Admin],
            vec![PrincipalRole::Owner, PrincipalRole::Admin],
            vec![],
            vec![],
            false,
        ),
        now,
    )
    .unwrap();
    upsert_channel_acl(
        store,
        &alice_tctx,
        ChannelAcl::new(
            "intake",
            vec![
                PrincipalRole::Owner,
                PrincipalRole::Admin,
                PrincipalRole::Member,
                PrincipalRole::Agent,
                PrincipalRole::Guest,
            ],
            vec![
                PrincipalRole::Owner,
                PrincipalRole::Admin,
                PrincipalRole::Member,
                PrincipalRole::Guest,
            ],
            vec![],
            vec![],
            false,
        ),
        now,
    )
    .unwrap();
    let secret_msg = store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("msg-sec-1".into()),
                tags: vec!["message".into(), "channel:imp::secret".into()],
                body: json!({ "body": "top secret", "channel": "imp::secret" }),
                expected_version: None,
            },
        )
        .unwrap();
    let intake_msg = store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("msg-in-1".into()),
                tags: vec!["message".into(), "channel:intake".into()],
                body: json!({ "body": "hello", "channel": "intake" }),
                expected_version: None,
            },
        )
        .unwrap();
    for (who, want_sec, want_in) in [
        ("human:alice", true, true),
        ("human:carol", true, true),
        ("human:bob", false, true),
        ("agent:lead", false, true),
        ("human:dave", false, true),
        ("human:eve", false, false),
        ("human:mallory", false, false),
    ] {
        let c = ctx_for(who, false);
        assert_eq!(
            authz.can_read_node(&c, &secret_msg, Some(&read)),
            Ok(want_sec),
            "[{label}] secret msg read for {who}"
        );
        assert_eq!(
            authz.can_read_node(&c, &intake_msg, Some(&read)),
            Ok(want_in),
            "[{label}] intake msg read for {who}"
        );
    }

    // Raw commit write parity on table:channel_acls (Admin allowed, Member/Agent denied).
    assert!(store
        .node_put(
            &carol,
            NodePutReq {
                id: Some("msg-sec-carol".into()),
                tags: vec!["message".into(), "channel:imp::secret".into()],
                body: json!({ "body": "ok", "channel": "imp::secret" }),
                expected_version: None,
            },
        )
        .is_ok());
    assert!(store
        .node_put(
            &bob,
            NodePutReq {
                id: Some("msg-sec-bob".into()),
                tags: vec!["message".into(), "channel:imp::secret".into()],
                body: json!({ "body": "no", "channel": "imp::secret" }),
                expected_version: None,
            },
        )
        .is_err());

    // 3b. Unnormalized channel tags / mixed-case body.channel cannot bypass table:channel_acls,
    //     while mixed-case ChannelAcl PKs still match and un-ACL'd spaced tags normalize cleanly.
    for (ch, roles) in [
        ("secret", vec![PrincipalRole::Owner]),
        ("my-secret", vec![PrincipalRole::Owner]),
        ("MixedOps", vec![PrincipalRole::Owner]),
    ] {
        upsert_channel_acl(
            store,
            &alice_tctx,
            ChannelAcl::new(ch, roles.clone(), roles, vec![], vec![], false),
            now,
        )
        .unwrap();
    }
    for (id, tags, body) in [
        ("msg-unnorm-1", vec!["message".into(), "channel:SECRET".into()], json!({ "body": "no" })),
        ("msg-unnorm-2", vec!["message".into(), "channel:my secret".into()], json!({ "body": "no" })),
        ("msg-unnorm-3", vec!["message".into(), "-channel:secret-".into()], json!({ "body": "no" })),
        ("msg-unnorm-4", vec!["message".into()], json!({ "body": "no", "channel": "SECRET" })),
        ("msg-unnorm-5", vec!["message".into()], json!({ "body": "no", "tags": ["channel:SECRET"] })),
        ("msg-unnorm-6", vec!["message".into()], json!({ "body": "no", "tags": ["channel:my secret"] })),
        ("msg-unnorm-7", vec!["message".into(), "channel:MixedOps".into()], json!({ "body": "no" })),
    ] {
        let res = store.commit_as(
            &bob,
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags,
                owner: bob.principal.clone(),
                body,
            }],
        );
        assert!(
            res.as_ref().err().is_some_and(is_permission_denied),
            "[{label}] unnormalized PutNode {id} must be denied: {res:?}"
        );
    }
    store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg-bob-plain".into()),
                tags: vec!["message".into(), "channel:my open".into()],
                owner: bob.principal.clone(),
                body: json!({ "body": "ok" }),
            }],
        )
        .unwrap_or_else(|e| panic!("[{label}] un-ACL'd spaced channel tag should succeed: {e}"));
    for bad_tag in ["channel:SECRET", "channel:my secret", "visibility:owner only", "-visibility:owner_only-"] {
        let res = store.commit_as(
            &bob,
            &[],
            &[CommitOp::AddTags {
                id: "msg-bob-plain".into(),
                tags: vec![bad_tag.into()],
                actor: bob.principal.clone(),
            }],
        );
        assert!(
            res.as_ref().err().is_some_and(is_permission_denied),
            "[{label}] unnormalized AddTags '{bad_tag}' must be denied: {res:?}"
        );
    }
    for (id, tags, body) in [
        ("msg-sec-upper-body", vec!["message".into()], json!({ "channel": "SECRET" })),
        ("msg-sec-upper-btag", vec!["message".into()], json!({ "tags": ["channel:SECRET"] })),
        ("msg-sec-space-btag", vec!["message".into()], json!({ "tags": ["channel:my secret"] })),
        ("service:sec-upper", vec!["service_descriptor".into()], json!({ "visibility_channels": ["SECRET"] })),
        ("channel:secret", vec!["channel".into()], json!({ "title": "Secret" })),
    ] {
        let n = store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some(id.into()),
                    tags,
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
        assert_eq!(
            authz.can_read_node(&ctx_for("human:alice", false), &n, Some(&read)),
            Ok(true),
            "[{label}] owner reads {id}"
        );
        assert_eq!(
            authz.can_read_node(&ctx_for("human:bob", false), &n, Some(&read)),
            Ok(false),
            "[{label}] member denied reading {id}"
        );
    }
    let upper_ch_ev = make_event(19, "message", "channel:SECRET", json!({ "body": "shh" }));
    assert_eq!(authz.can_read_event(&ctx_for("human:alice", false), &upper_ch_ev, &read), Ok(true));
    assert_eq!(authz.can_read_event(&ctx_for("human:bob", false), &upper_ch_ev, &read), Ok(false));
    let non_node_meta_ev = make_event(19, "message", STORE_META_NODE_ID, json!({ "channel": "secret" }));
    assert_eq!(
        authz.can_read_event(&ctx_for("human:bob", false), &non_node_meta_ev, &read),
        Ok(false),
        "[{label}] non-node event targeting store:meta must not bypass channel ACL"
    );

    // Revoke Carol from imp::secret and verify cache invalidation via bare `channel_acls:<pk>`.
    upsert_channel_acl(
        store,
        &alice_tctx,
        ChannelAcl::new(
            "imp::secret",
            vec![PrincipalRole::Owner],
            vec![PrincipalRole::Owner],
            vec![],
            vec!["human:carol".into()],
            true,
        ),
        now + 1,
    )
    .unwrap();
    assert_eq!(
        authz.can_read_node(&ctx_for("human:carol", false), &secret_msg, None),
        Ok(true),
        "[{label}] stale cached ACL served before on_event"
    );
    assert!(authz.on_event(&make_event(
        20,
        "table.put",
        "channel_acls:imp::secret",
        json!({}),
    )));
    assert_eq!(
        authz.can_read_node(&ctx_for("human:carol", false), &secret_msg, Some(&read)),
        Ok(false),
        "[{label}] revoked ACL takes effect after on_event"
    );

    // 4. silent: true on ACL tables is rejected even for store and Owner.
    for caller in [&Caller::store(), &alice, &carol] {
        for table in [CHANNEL_ACLS_TABLE, ELEVATIONS_TABLE, STORE_MEMBERS_TABLE] {
            let err = store
                .commit_as(
                    caller,
                    &[],
                    &[CommitOp::TableDelete {
                        table: table.into(),
                        pk: SqlVal::Text("nonexistent".into()),
                        actor: caller.principal.clone(),
                        silent: true,
                    }],
                )
                .expect_err(&format!("[{label}] silent delete on {table} by {}", caller.principal));
            assert!(
                is_permission_denied(&err),
                "[{label}] expected permission-denied error, got {err:?}"
            );
            if !caller.is_store() || store.hooks().is_some() {
                assert!(
                    err.to_string().contains("silent"),
                    "[{label}] expected silent-write rejection for {}/{table}, got {err:?}",
                    caller.principal
                );
            }
        }
    }

    // 5. visibility:owner_only reads, writes, and Precondition::NodeVersion probes are Owner-only.
    let owner_note = store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("note:owner-only".into()),
                tags: vec!["note".into(), "visibility:owner_only".into()],
                body: json!({ "secret": 42 }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(policy_for("human:alice", &authz)
        .is_node_visible_for_backend(backend, &owner_note)
        .unwrap());
    for non_owner in [&carol, &bob, &dave, &eve] {
        assert!(
            !policy_for(&non_owner.principal, &authz)
                .is_node_visible_for_backend(backend, &owner_note)
                .unwrap(),
            "[{label}] owner_only must be hidden from {}",
            non_owner.principal
        );
        let probe_res = store.commit_as(
            non_owner,
            &[Precondition::NodeVersion {
                id: "note:owner-only".into(),
                expected: 999,
            }],
            &[CommitOp::PutNode {
                id: Some(format!("msg-probe-{}", non_owner.principal.replace(':', "-"))),
                tags: vec!["message".into(), "channel:intake".into()],
                owner: non_owner.principal.clone(),
                body: json!({ "body": "probe", "channel": "intake" }),
            }],
        );
        assert!(
            probe_res.as_ref().err().is_some_and(is_permission_denied),
            "[{label}] probe by {} must be permission-denied (not 409), got {probe_res:?}",
            non_owner.principal
        );
    }
    let mallory_probe = store
        .commit_as(
            &Caller::new("human:mallory"),
            &[Precondition::NodeVersion {
                id: "note:owner-only".into(),
                expected: 999,
            }],
            &[CommitOp::PutNode {
                id: Some("msg-probe-mallory".into()),
                tags: vec!["message".into(), "channel:intake".into()],
                owner: "human:mallory".into(),
                body: json!({ "body": "probe", "channel": "intake" }),
            }],
        )
        .expect_err(&format!("[{label}] unlisted human probe must be denied"));
    assert!(is_permission_denied(&mallory_probe), "[{label}] {mallory_probe:?}");
    assert!(
        !mallory_probe.to_string().contains("cannot probe owner-only node"),
        "[{label}] unlisted human must not get Rbac owner-only probe oracle: {mallory_probe}"
    );
    for (id, tags, body) in [
        ("note:carol-oo", vec!["note".into(), "visibility:owner_only".into()], json!({ "x": 1 })),
        ("note:carol-oo-sp", vec!["note".into(), "visibility:owner only".into()], json!({ "x": 1 })),
        ("note:carol-oo-dash", vec!["note".into(), "-visibility:owner only-".into()], json!({ "x": 1 })),
        ("note:carol-oo-btag", vec!["note".into()], json!({ "tags": ["visibility:owner only"] })),
        ("note:carol-oo-bvis", vec!["note".into()], json!({ "visibility": "owner only" })),
    ] {
        let res = store.commit_as(
            &carol,
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags,
                owner: carol.principal.clone(),
                body,
            }],
        );
        assert!(
            res.as_ref().err().is_some_and(is_permission_denied),
            "[{label}] non-owner write {id} must be denied: {res:?}"
        );
    }

    // 6. service:* writes are Owner/Admin-only; M2.1 Owner-only tables & M0.2 pause preserved.
    assert!(store
        .node_put(
            &carol,
            NodePutReq {
                id: Some("service:speech".into()),
                tags: vec!["service_descriptor".into()],
                body: json!({ "slug": "speech", "visibility_channels": [] }),
                expected_version: None,
            },
        )
        .is_ok());
    assert!(store
        .node_put(
            &bob,
            NodePutReq {
                id: Some("service:rogue".into()),
                tags: vec!["service_descriptor".into()],
                body: json!({ "slug": "rogue" }),
                expected_version: None,
            },
        )
        .is_err());
    for tbl in ["plugins", "skill_paths", "oop_widgets", "oop_layouts"] {
        let res = store.commit_as(
            &carol,
            &[],
            &[CommitOp::TableDelete {
                table: tbl.into(),
                pk: SqlVal::Text("x".into()),
                actor: carol.principal.clone(),
                silent: false,
            }],
        );
        assert!(
            res.as_ref().err().is_some_and(is_permission_denied),
            "[{label}] Admin must stay denied on {tbl}: {res:?}"
        );
    }
    assert!(store
        .node_put(
            &carol,
            NodePutReq {
                id: Some("policy:swarm.task_dispatch.pause".into()),
                tags: vec!["kind:policy".into()],
                body: json!({ "paused": true }),
                expected_version: None,
            },
        )
        .is_ok());

    // 7. blob:<sha256> blob_ref visibility (channel, private, owner_only, malformed, missing).
    let sha_sec = "a".repeat(64);
    let sha_priv = "b".repeat(64);
    let sha_in = "c".repeat(64);
    let sha_oo = "d".repeat(64);
    let sha_untagged = "e".repeat(64);
    for (sha, owner, tags, body) in [
        (
            &sha_sec,
            &alice,
            vec![BLOB_REF_TAG.into(), "channel:imp::secret".into()],
            json!({ "id": sha_sec, "mime_type": "image/png", "path": format!("blobs/{sha_sec}"), "size_bytes": 10 }),
        ),
        (
            &sha_priv,
            &bob,
            vec![BLOB_REF_TAG.into(), "visibility:private".into()],
            json!({ "id": sha_priv, "mime_type": "text/plain", "path": format!("blobs/{sha_priv}"), "size_bytes": 10 }),
        ),
        (
            &sha_in,
            &alice,
            vec![BLOB_REF_TAG.into(), "channel:intake".into()],
            json!({ "id": sha_in, "mime_type": "image/png", "path": format!("blobs/{sha_in}"), "size_bytes": 10 }),
        ),
        (
            &sha_oo,
            &alice,
            vec![BLOB_REF_TAG.into(), "visibility:owner_only".into()],
            json!({ "id": sha_oo, "mime_type": "image/png", "path": format!("blobs/{sha_oo}"), "size_bytes": 10 }),
        ),
        (
            &sha_untagged,
            &alice,
            vec!["note".into()],
            json!({ "id": sha_untagged, "mime_type": "image/png" }),
        ),
    ] {
        store
            .node_put(
                owner,
                NodePutReq {
                    id: Some(blob_node_id(sha)),
                    tags,
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    }
    assert_eq!(authz.can_read_blob(&ctx_for("human:alice", false), &sha_sec, &read), Ok(true));
    assert_eq!(authz.can_read_blob(&ctx_for("human:carol", false), &sha_sec, &read), Ok(false));
    assert_eq!(authz.can_read_blob(&ctx_for("human:bob", false), &sha_priv, &read), Ok(true));
    assert_eq!(authz.can_read_blob(&ctx_for("human:alice", false), &sha_priv, &read), Ok(false));
    assert_eq!(
        authz.can_read_blob(&ctx_for("human:dave", false), &blob_node_id(&sha_in), &read),
        Ok(true)
    );
    assert_eq!(authz.can_read_blob(&ctx_for("human:alice", false), &sha_oo, &read), Ok(true));
    assert_eq!(authz.can_read_blob(&ctx_for("human:carol", false), &sha_oo, &read), Ok(false));
    assert_eq!(authz.can_read_blob(&ctx_for("human:alice", false), &sha_untagged, &read), Ok(false));
    assert_eq!(authz.can_read_blob(&ctx_for("human:alice", false), "not-a-sha", &read), Ok(false));
    assert_eq!(authz.can_read_blob(&ctx_for("human:alice", false), &"f".repeat(64), &read), Ok(false));

    // 8. Deleted-node events stay hidden for denied channels, owner_only, and foreign private.
    let del_sec = make_event(
        30,
        "node.deleted",
        "msg-gone-sec",
        node_deleted_payload(
            "msg-gone-sec",
            Some(2),
            &["message".into(), "channel:imp::secret".into()],
            "human:alice",
            &json!({ "channel": "imp::secret" }),
        ),
    );
    let del_priv = make_event(
        31,
        "node.deleted",
        "msg-gone-priv",
        node_deleted_payload(
            "msg-gone-priv",
            Some(2),
            &["note".into()],
            "human:bob",
            &json!({ "visibility": "private" }),
        ),
    );
    let del_oo = make_event(
        32,
        "node.deleted",
        "msg-gone-oo",
        node_deleted_payload(
            "msg-gone-oo",
            Some(2),
            &["note".into()],
            "human:alice",
            &json!({ "visibility": "owner_only" }),
        ),
    );
    let del_in = make_event(
        33,
        "node.deleted",
        "msg-gone-in",
        json!({
            "id": "msg-gone-in",
            "version": 2,
            "tags": ["message", "channel:intake"],
            "owner": "human:alice",
            "visibility": [],
            "channel": "intake",
        }),
    );
    let mut cache = HashMap::new();
    assert!(policy_for("human:alice", &authz).is_event_visible(backend, &del_sec, &mut cache).unwrap());
    assert!(!policy_for("human:bob", &authz).is_event_visible(backend, &del_sec, &mut HashMap::new()).unwrap());
    assert!(policy_for("human:bob", &authz).is_event_visible(backend, &del_priv, &mut HashMap::new()).unwrap());
    assert!(!policy_for("human:alice", &authz).is_event_visible(backend, &del_priv, &mut HashMap::new()).unwrap());
    assert!(policy_for("human:alice", &authz).is_event_visible(backend, &del_oo, &mut HashMap::new()).unwrap());
    assert!(!policy_for("human:carol", &authz).is_event_visible(backend, &del_oo, &mut HashMap::new()).unwrap());
    assert!(policy_for("human:dave", &authz).is_event_visible(backend, &del_in, &mut HashMap::new()).unwrap());

    // 9. Host-local tool_access_request controller scoping (owned_by + team runner).
    store
        .commit_as(
            &bob,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:bob--runner".into()),
                    tags: vec!["agent".into(), "actor".into()],
                    owner: "human:bob".into(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    actor: "human:bob".into(),
                    src: "agent:bob--runner".into(),
                    dst: Handle::Human("bob".into()),
                    kind: Some(EDGE_KIND_OWNED_BY.into()),
                },
            ],
        )
        .unwrap();
    let bob_aod_body = serde_json::to_value(
        InboxNode::pending(InboxItemKind::ToolAccessRequest)
            .with_field("principal", json!("agent:bob--runner")),
    )
    .unwrap();
    let bob_aod = store
        .node_put(
            &Caller::new("agent:bob--runner"),
            NodePutReq {
                id: Some("inbox-aod-bob".into()),
                tags: vec![INBOX_NODE_KIND.into(), "status:pending".into(), "attention:decision".into()],
                body: bob_aod_body,
                expected_version: None,
            },
        )
        .unwrap();
    let team_aod_body = serde_json::to_value(
        InboxNode::pending(InboxItemKind::ToolAccessRequest)
            .with_field("principal", json!("agent:team-ci")),
    )
    .unwrap();
    let team_aod = store
        .node_put(
            &Caller::new("agent:team-ci"),
            NodePutReq {
                id: Some("inbox-aod-team".into()),
                tags: vec![INBOX_NODE_KIND.into(), "status:pending".into(), "attention:decision".into()],
                body: team_aod_body,
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(authz.can_read_node(&ctx_for("human:bob", false), &bob_aod, Some(&read)), Ok(true));
    assert_eq!(authz.can_read_node(&ctx_for("human:alice", false), &bob_aod, Some(&read)), Ok(false));
    assert_eq!(authz.can_read_node(&ctx_for("human:carol", false), &bob_aod, Some(&read)), Ok(false));
    assert_eq!(authz.can_read_node(&ctx_for("human:alice", false), &team_aod, Some(&read)), Ok(true));
    assert_eq!(authz.can_read_node(&ctx_for("human:carol", false), &team_aod, Some(&read)), Ok(true));
    assert_eq!(authz.can_read_node(&ctx_for("human:bob", false), &team_aod, Some(&read)), Ok(false));

    // Foreign user-owned agents, team agents, `inbox_kind: null`, and `knowledge`-tagged AoD nodes
    // must all preserve MultiUser controller scoping.
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:alice--runner".into()),
                    tags: vec!["agent".into(), "actor".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    actor: "human:alice".into(),
                    src: "agent:alice--runner".into(),
                    dst: Handle::Human("alice".into()),
                    kind: Some(EDGE_KIND_OWNED_BY.into()),
                },
            ],
        )
        .unwrap();
    let alice_aod_body = serde_json::to_value(
        InboxNode::pending(InboxItemKind::ToolAccessRequest)
            .with_field("principal", json!("agent:alice--runner")),
    )
    .unwrap();
    let alice_aod = store
        .node_put(
            &Caller::new("agent:alice--runner"),
            NodePutReq {
                id: Some("inbox-aod-alice".into()),
                tags: vec![INBOX_NODE_KIND.into(), "status:pending".into(), "attention:decision".into()],
                body: alice_aod_body.clone(),
                expected_version: None,
            },
        )
        .unwrap();
    let alice_aod_null_kind = Node {
        id: "inbox_aod_alice_null".into(),
        tags: vec![INBOX_NODE_KIND.into(), "status:pending".into()],
        owner: "agent:alice--runner".into(),
        body: json!({
            "inbox_kind": null,
            "kind": "tool_access_request",
            "status": "pending",
            "principal": "agent:alice--runner",
        }),
        version: 1,
        updated_at: 1,
        deleted: false,
    };
    let alice_aod_knowledge = Node {
        id: "inbox_aod_alice_kn".into(),
        tags: vec![INBOX_NODE_KIND.into(), "knowledge".into(), "status:pending".into()],
        owner: "agent:alice--runner".into(),
        body: alice_aod_body,
        version: 1,
        updated_at: 1,
        deleted: false,
    };
    for node in [&alice_aod, &alice_aod_null_kind, &alice_aod_knowledge] {
        for (who, want) in [
            ("human:alice", true),
            ("agent:alice--runner", true),
            ("human:bob", false),
            ("human:carol", false),
            ("agent:bob--runner", false),
            ("agent:team-ci", false),
        ] {
            assert_eq!(
                authz.can_read_node(&ctx_for(who, false), node, Some(&read)),
                Ok(want),
                "[{label}] {who} reading {}",
                node.id
            );
        }
    }
    assert_eq!(
        authz.can_read_node(&ctx_for("agent:bob--runner", false), &bob_aod, Some(&read)),
        Ok(true)
    );
    assert_eq!(
        authz.can_read_node(&ctx_for("agent:bob--runner", false), &team_aod, Some(&read)),
        Ok(false)
    );
    assert_eq!(
        authz.can_read_node(&ctx_for("agent:alice--runner", false), &team_aod, Some(&read)),
        Ok(false)
    );
    assert_eq!(
        authz.can_read_node(&ctx_for("agent:team-ci", false), &team_aod, Some(&read)),
        Ok(true)
    );

    // Permission-backed canonical `decision:v1` nodes (`inbox_kind = "decision_request"` +
    // `blocked_kind = "tool_access_request"`) inherit the same MultiUser controller/team scoping,
    // while non-permission `input_request`-backed decisions remain readable to Members.
    let perm_dec_body = |principal: &str, blocked_kind: &str| {
        json!({
            "inbox_kind": "decision_request",
            "blocked_kind": blocked_kind,
            "status": "pending",
            "attention_reason": "decision",
            "decision_kind": "approval",
            "decision_status": "open",
            "principal": principal,
            "requested_by": principal,
            "decision_packet": {
                "headline": "Run shell command?",
                "context": "Agent requested permission to run a command.",
                "options": [
                    { "id": "allow_once", "label": "Allow once", "door": "one_way" },
                    { "id": "deny", "label": "Deny", "door": "two_way" }
                ]
            }
        })
    };
    let alice_perm_dec = store
        .node_put(
            &Caller::new("agent:alice--runner"),
            NodePutReq {
                id: Some("inbox-asess-alice-perm".into()),
                tags: vec![
                    INBOX_NODE_KIND.into(),
                    "decision:v1".into(),
                    "status:pending".into(),
                    "attention:decision".into(),
                ],
                body: perm_dec_body("agent:alice--runner", "tool_access_request"),
                expected_version: None,
            },
        )
        .unwrap();
    let alice_perm_dec_legacy_case = Node {
        id: "dec-alice-perm-legacy".into(),
        tags: vec![INBOX_NODE_KIND.into(), "decision:v1".into(), "status:pending".into()],
        owner: "agent:alice--runner".into(),
        body: json!({
            "inbox_kind": null,
            "kind": "decision",
            "blocked_kind": " TOOL_ACCESS_REQUEST ",
            "status": "pending",
            "principal": "agent:alice--runner",
        }),
        version: 1,
        updated_at: 1,
        deleted: false,
    };
    for node in [&alice_perm_dec, &alice_perm_dec_legacy_case] {
        for (who, want) in [
            ("human:alice", true),
            ("agent:alice--runner", true),
            ("human:bob", false),
            ("human:carol", false),
            ("agent:bob--runner", false),
            ("agent:team-ci", false),
        ] {
            assert_eq!(
                authz.can_read_node(&ctx_for(who, false), node, Some(&read)),
                Ok(want),
                "[{label}] {who} reading {}",
                node.id
            );
        }
    }
    let team_perm_dec = store
        .node_put(
            &Caller::new("agent:team-ci"),
            NodePutReq {
                id: Some("inbox-asess-team-perm".into()),
                tags: vec![
                    INBOX_NODE_KIND.into(),
                    "decision:v1".into(),
                    "status:pending".into(),
                    "attention:decision".into(),
                ],
                body: perm_dec_body("agent:team-ci", "tool_access_request"),
                expected_version: None,
            },
        )
        .unwrap();
    for (who, want) in [
        ("human:alice", true),
        ("human:carol", true),
        ("agent:team-ci", true),
        ("human:bob", false),
        ("agent:bob--runner", false),
        ("agent:alice--runner", false),
    ] {
        assert_eq!(
            authz.can_read_node(&ctx_for(who, false), &team_perm_dec, Some(&read)),
            Ok(want),
            "[{label}] {who} reading {}",
            team_perm_dec.id
        );
    }
    let team_input_dec = store
        .node_put(
            &Caller::new("agent:team-ci"),
            NodePutReq {
                id: Some("inbox-asess-team-input".into()),
                tags: vec![
                    INBOX_NODE_KIND.into(),
                    "decision:v1".into(),
                    "status:pending".into(),
                    "attention:decision".into(),
                ],
                body: perm_dec_body("agent:team-ci", "input_request"),
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(
        authz.can_read_node(&ctx_for("human:bob", false), &team_input_dec, Some(&read)),
        Ok(true),
        "[{label}] member should still read non-permission decision_request"
    );
}

#[test]
fn read_authorizer_and_rbac_parity_across_backends() {
    for h in open_parity_backends("s0b2_read_auth") {
        eprintln!("[read_authorizer_test] running backend={}", h.label);
        run_read_auth_and_rbac_parity(h.label, &h.store);
    }
}

#[test]
fn on_event_filters_heartbeats_preserves_idempotency_and_isolates_bucket_epochs() {
    let store = in_memory_store();
    store.seed_owner("human:owner").unwrap();
    let owner = Caller::new("human:owner");
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("agent:worker-1".into()),
                tags: vec!["agent".into(), "actor".into(), "role:worker".into()],
                body: json!({ "hb": 1 }),
                expected_version: None,
            },
        )
        .unwrap();
    let msg = store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("msg-1".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();
    let authz = RbacReadAuthorizer::new(RbacConfig::default());
    let backend = store.backend();

    // 1. Non-node events targeting human:*/agent:*/store:meta/channel_acl:*/elev:* are ignored.
    for kind in ["message", "wake.deliver", "trace.turn", "task.updated", "heartbeat"] {
        for target in [
            "agent:worker-1",
            "node:agent:worker-1",
            "human:alice",
            "store:meta",
            "channel_acl:main",
            "elev:el-1",
        ] {
            assert!(
                !authz.on_event(&make_event(1, kind, target, json!({}))),
                "{kind} on {target} must not trigger ACL invalidation"
            );
        }
    }
    // edge.* owned_by still invalidates; unrelated edge.* does not.
    assert!(authz.on_event(&make_event(
        2,
        "edge.put",
        "agent:worker-1",
        json!({ "kind": EDGE_KIND_OWNED_BY }),
    )));
    assert!(!authz.on_event(&make_event(
        3,
        "edge.put",
        "agent:worker-1",
        json!({ "kind": "replies_to" }),
    )));

    // 2. Table & node prefix variants (with/without `table:` and `node:`) invalidate idempotently.
    for (kind, target, payload) in [
        ("table.put", "channel_acls:main", json!({})),
        ("table.put", "table:channel_acls:main", json!({})),
        ("table.patch", "elevations:e1", json!({})),
        ("table.delete", "table:elevations:e1", json!({})),
        ("table.put", "store_members:human:alice", json!({})),
        ("table.put", "table:store_members:human:alice", json!({})),
        ("table.put", "other", json!({ "table": "channel_acls" })),
        ("table.put", "other", json!({ "table": "table:store_members" })),
        ("node.put", "store:meta", json!({})),
        ("node.put", "node:store:meta", json!({})),
        ("node.put", "channel_acl:main", json!({})),
        ("node.put", "node:channel_acl:main", json!({})),
        ("node.put", "elev:e1", json!({})),
        ("node.put", "node:elev:e1", json!({})),
    ] {
        let ev = make_event(4, kind, target, payload);
        assert!(authz.on_event(&ev), "first {kind} {target}");
        assert!(authz.on_event(&ev), "dup {kind} {target}");
    }

    // 3. Per-bucket epoch isolation: a concurrent principal invalidation during store_members,
    //    store:meta, and channel_acls reads must NOT discard those unrelated bucket fills.
    authz.invalidate_all();
    let members_reads = AtomicUsize::new(0);
    let meta_reads = AtomicUsize::new(0);
    let acl_reads = AtomicUsize::new(0);
    let w1_ctx = ctx_for("agent:worker-1", false);
    let interfering_read = |req: StoreRead| {
        match &req {
            StoreRead::TableQuery { table, .. } if table == STORE_MEMBERS_TABLE => {
                members_reads.fetch_add(1, Ordering::SeqCst);
                assert!(authz.on_event(&make_event(
                    5,
                    "node.deleted",
                    "agent:other-peer",
                    json!({ "id": "agent:other-peer", "version": 1, "tags": ["agent"], "visibility": [] }),
                )));
            }
            StoreRead::Node { id } if id == STORE_META_NODE_ID => {
                meta_reads.fetch_add(1, Ordering::SeqCst);
                assert!(authz.on_event(&make_event(
                    6,
                    "node.deleted",
                    "agent:other-peer-2",
                    json!({ "id": "agent:other-peer-2", "version": 1, "tags": ["agent"], "visibility": [] }),
                )));
            }
            StoreRead::TableGet { table, .. } if table == CHANNEL_ACLS_TABLE => {
                acl_reads.fetch_add(1, Ordering::SeqCst);
                assert!(authz.on_event(&make_event(
                    7,
                    "node.deleted",
                    "agent:other-peer-3",
                    json!({ "id": "agent:other-peer-3", "version": 1, "tags": ["agent"], "visibility": [] }),
                )));
            }
            _ => {}
        }
        backend.read(req)
    };
    assert_eq!(authz.can_read_node(&w1_ctx, &msg, Some(&interfering_read)), Ok(true));
    assert_eq!(members_reads.load(Ordering::SeqCst), 1);
    assert_eq!(meta_reads.load(Ordering::SeqCst), 0);
    assert_eq!(acl_reads.load(Ordering::SeqCst), 1);
    // All four buckets are now populated and answer with read: None!
    assert_eq!(authz.can_read_node(&w1_ctx, &msg, None), Ok(true));

    // 4. Cached principal heartbeat node.put and benign node.tags_{added,removed} return false
    //    and keep the cached principal intact (including duplicate delivery of same seq).
    let hb2 = make_event(
        10,
        "node.put",
        "agent:worker-1",
        json!({
            "id": "agent:worker-1",
            "tags": ["agent", "actor", "role:worker"],
            "owner": "human:owner",
            "version": 2,
            "body": { "hb": 2 },
        }),
    );
    assert!(!authz.on_event(&hb2));
    assert!(!authz.on_event(&hb2));
    assert_eq!(authz.can_read_node(&w1_ctx, &msg, None), Ok(true));

    let tag_add = make_event(
        11,
        "node.tags_added",
        "node:agent:worker-1",
        json!({
            "id": "agent:worker-1",
            "delta": ["status:busy"],
            "tags": ["agent", "actor", "role:worker", "status:busy"],
            "version": 3,
            "visibility": [],
        }),
    );
    assert!(!authz.on_event(&tag_add));
    assert!(!authz.on_event(&tag_add));
    let tag_rm = make_event(
        12,
        "node.tags_removed",
        "agent:worker-1",
        json!({
            "id": "agent:worker-1",
            "delta": ["status:busy"],
            "tags": ["agent", "actor", "role:worker"],
            "version": 4,
            "visibility": [],
        }),
    );
    assert!(!authz.on_event(&tag_rm));
    assert_eq!(authz.can_read_node(&w1_ctx, &msg, None), Ok(true));

    // 5. Real revocation flip invalidates, stays idempotent on duplicate seq, and guards against
    //    stale/out-of-order version replay (never downgrading observed watermark).
    let revoke = make_event(
        13,
        "node.put",
        "agent:worker-1",
        json!({
            "id": "agent:worker-1",
            "tags": ["agent", "actor", "role:worker", "status:suspended"],
            "owner": "human:owner",
            "version": 5,
            "body": { "hb": 5 },
        }),
    );
    assert!(authz.on_event(&revoke));
    assert!(authz.on_event(&revoke), "duplicate revoke seq must remain true");
    assert!(
        authz.can_read_node(&w1_ctx, &msg, None).is_err(),
        "revoked principal cache entry must be evicted"
    );
    // Stale v4 replay before v5 revocation fails closed (true) and does NOT overwrite v5=revoked.
    assert!(authz.on_event(&tag_rm));
    // Un-revoking at v6 is still detected as a change (true) because v4 did not downgrade v5.
    let unrevoke = make_event(
        14,
        "node.put",
        "agent:worker-1",
        json!({
            "id": "agent:worker-1",
            "tags": ["agent", "actor", "role:worker"],
            "owner": "human:owner",
            "version": 6,
            "body": { "hb": 6 },
        }),
    );
    assert!(authz.on_event(&unrevoke));
    assert!(authz.on_event(&unrevoke));
    // Subsequent heartbeat at v7 with unchanged tags skips invalidation again.
    let hb7 = make_event(
        15,
        "node.put",
        "agent:worker-1",
        json!({
            "id": "agent:worker-1",
            "tags": ["agent", "actor", "role:worker"],
            "version": 7,
        }),
    );
    assert!(!authz.on_event(&hb7));

    // Role flip on human:* via tags_added invalidates idempotently.
    let promote = make_event(
        16,
        "node.tags_added",
        "human:alice",
        json!({
            "id": "human:alice",
            "delta": ["role:admin"],
            "tags": ["human", "role:admin"],
            "version": 2,
            "visibility": [],
        }),
    );
    assert!(authz.on_event(&promote));
    assert!(authz.on_event(&promote));

    // 6. Uncached peer: first heartbeat seeds (idempotent true), repeated heartbeats return false;
    //    missing/malformed tags, missing version, and node.deleted fail closed (true).
    let peer_v1 = make_event(
        20,
        "node.put",
        "agent:peer-9",
        json!({ "id": "agent:peer-9", "tags": ["agent", "actor"], "version": 10 }),
    );
    assert!(authz.on_event(&peer_v1));
    assert!(authz.on_event(&peer_v1));
    let peer_v2 = make_event(
        21,
        "node.put",
        "agent:peer-9",
        json!({ "id": "agent:peer-9", "tags": ["agent", "actor"], "version": 11 }),
    );
    assert!(!authz.on_event(&peer_v2));
    assert!(!authz.on_event(&peer_v2));
    // Malformed tags / missing version / node.deleted fail closed.
    assert!(authz.on_event(&make_event(
        22,
        "node.put",
        "agent:peer-9",
        json!({ "id": "agent:peer-9", "tags": [123], "version": 12 }),
    )));
    assert!(authz.on_event(&make_event(
        23,
        "node.put",
        "agent:peer-9",
        json!({ "id": "agent:peer-9", "tags": ["agent"] }),
    )));
    assert!(authz.on_event(&make_event(
        24,
        "node.deleted",
        "agent:peer-9",
        json!({ "id": "agent:peer-9", "version": 13, "tags": ["agent"], "visibility": [] }),
    )));
    // First event after node.deleted fails closed (true), then steady heartbeat returns false.
    assert!(authz.on_event(&make_event(
        25,
        "node.put",
        "agent:peer-9",
        json!({ "id": "agent:peer-9", "tags": ["agent"], "version": 14 }),
    )));
    assert!(!authz.on_event(&make_event(
        26,
        "node.put",
        "agent:peer-9",
        json!({ "id": "agent:peer-9", "tags": ["agent"], "version": 15 }),
    )));

    // 7. Bounded eviction of observed_principals fails closed on evicted peer.
    let evicted = make_event(
        30,
        "node.put",
        "agent:0000-first",
        json!({ "id": "agent:0000-first", "tags": ["agent"], "version": 1 }),
    );
    assert!(authz.on_event(&evicted));
    for i in 0..4_200u64 {
        let id = format!("agent:z-{i:04}");
        let _ = authz.on_event(&make_event(
            100 + i,
            "node.put",
            &id,
            json!({ "id": id, "tags": ["agent"], "version": 1 }),
        ));
    }
    assert!(
        authz.on_event(&make_event(
            9_000,
            "node.put",
            "agent:0000-first",
            json!({ "id": "agent:0000-first", "tags": ["agent"], "version": 2 }),
        )),
        "evicted peer must fail closed on next event"
    );
}

#[test]
fn read_authorizer_handles_sqlite_introspected_acl_and_fails_closed_on_non_missing_errors() {
    let tenancy = StoreRoster::new(
        ["human:alice"],
        BTreeMap::from([("human:dave".into(), PrincipalRole::Guest)]),
    );
    let authz = RbacReadAuthorizer::new(RbacConfig {
        roster: Some(tenancy),
        ..RbacConfig::default()
    });
    let introspected_read = |req: StoreRead| match req {
        StoreRead::TableQuery { table, .. } if table == STORE_MEMBERS_TABLE => {
            Err("table 'store_members' is not registered".into())
        }
        StoreRead::Node { .. } => Ok(StoreReadResult::Node(None)),
        StoreRead::TableGet { table, .. } if table == CHANNEL_ACLS_TABLE => {
            Ok(StoreReadResult::TableRow(Some(RowData {
                columns: BTreeMap::from([
                    ("channel".into(), SqlVal::Text("intake".into())),
                    ("read_roles".into(), SqlVal::Text("[\"guest\"]".into())),
                    ("write_roles".into(), SqlVal::Text("[\"guest\"]".into())),
                    ("allow_principals".into(), SqlVal::Text("[]".into())),
                    ("deny_principals".into(), SqlVal::Text("[]".into())),
                    ("owner_only_write".into(), SqlVal::Int(0)),
                ]),
                version: Some(1),
                updated_at: Some(1),
            })))
        }
        other => Err(format!("unexpected read: {other:?}")),
    };
    let node = Node {
        id: "msg-in".into(),
        tags: vec!["message".into(), "channel:intake".into()],
        owner: "human:alice".into(),
        body: json!({ "channel": "intake" }),
        version: 1,
        updated_at: 1,
        deleted: false,
    };
    assert_eq!(
        authz.can_read_node(&ctx_for("human:dave", false), &node, Some(&introspected_read)),
        Ok(true)
    );

    // Non-missing-table backend error fails closed (Err).
    authz.invalidate_all();
    let failing_read = |_req: StoreRead| Err("connection reset by peer".into());
    assert!(authz
        .can_read_table(&ctx_for("human:alice", false), STORE_MEMBERS_TABLE, Some(&failing_read))
        .is_err());

    // Dynamic store:meta flip to multi_user demotes human:owner even with empty store_members.
    let meta_authz = RbacReadAuthorizer::new(RbacConfig::default());
    let mu_meta_read = |req: StoreRead| match req {
        StoreRead::TableQuery { .. } => Err("no such table: store_members".into()),
        StoreRead::Node { id } if id == STORE_META_NODE_ID => Ok(StoreReadResult::Node(Some(Node {
            id,
            tags: vec!["meta".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({ "profile": "shared" }),
            version: 1,
            updated_at: 1,
            deleted: false,
        }))),
        StoreRead::Node { .. } => Ok(StoreReadResult::Node(None)),
        other => Err(format!("unexpected: {other:?}")),
    };
    assert_eq!(
        meta_authz.allows_owner_only(&ctx_for("human:owner", false), Some(&mu_meta_read)),
        Ok(false)
    );
}

#[test]
fn demoted_guest_cannot_read_owned_policy_or_privileged_nodes_and_events() {
    let store = in_memory_store();
    store.seed_owner("human:alice").unwrap();
    ensure_store_members_table(&store).expect("ensure store_members");
    ensure_channel_acl_table(&store).expect("ensure channel_acls");
    let now = store.now_ms();
    let boot = StoreRoster::new(["human:alice", "human:carol"], BTreeMap::new());
    let alice_tctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, boot);
    for (principal, role) in [
        ("human:alice", StoreMemberRole::Owner),
        ("human:carol", StoreMemberRole::Owner),
    ] {
        upsert_store_member(
            &store,
            &alice_tctx,
            StoreMember::new(principal, role, StoreMemberStatus::Active, now),
            None,
            now,
        )
        .expect("seed member");
    }
    upsert_channel_acl(
        &store,
        &alice_tctx,
        ChannelAcl::new(
            "intake",
            vec![
                PrincipalRole::Owner,
                PrincipalRole::Admin,
                PrincipalRole::Member,
                PrincipalRole::Guest,
            ],
            vec![PrincipalRole::Owner, PrincipalRole::Guest],
            vec![],
            vec![],
            false,
        ),
        now,
    )
    .expect("seed intake ACL");

    let alice = Caller::new("human:alice");
    let carol = Caller::new("human:carol");
    let store_caller = Caller::store();

    // Seed store:meta (kind:policy, readable by Guest) and carol's own identity node.
    store
        .commit_as(
            &store_caller,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(STORE_META_NODE_ID.into()),
                    tags: vec!["kind:policy".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "profile": "shared", "multi_user": true }),
                },
                CommitOp::PutNode {
                    id: Some("human:carol".into()),
                    tags: vec!["kind:human".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "display_name": "Carol" }),
                },
            ],
        )
        .expect("seed meta and carol identity");

    let restricted_specs: &[(&str, &[&str], bool)] = &[
        ("policy:store.settings", &["kind:policy"], true),
        ("policy:elevations", &["kind:policy"], true),
        ("policy:swarm.task_dispatch.pause", &["kind:policy"], true),
        ("policy:intake-tagged", &["kind:policy", "channel:intake"], true),
        ("policy:intake-prefix-only", &["channel:intake"], true),
        ("rbac:cfg", &["kind:rbac_policy"], true),
        ("elev:1", &["kind:elevation"], true),
        ("channel_acl:sec", &["kind:channel_acl"], true),
        ("service:x", &["service_descriptor"], true),
        ("system:maintenance", &["state", "maintenance"], true),
        ("system:cloud_health", &["kind:system"], true),
        ("tool:y", &["tool"], true),
        ("agent:carol--bot", &["agent"], true),
        ("human:bob", &["kind:human"], true),
        ("custom-policy", &["kind:policy"], true),
        ("custom-rbac-policy", &["kind:rbac_policy"], true),
        ("custom-plugin-policy", &["kind:plugin_policy"], true),
        ("custom-policy-intake", &["kind:policy", "channel:intake"], true),
        // Foreign state:* and reserved non-meta store:* nodes are seeded via the store caller with
        // immutable owner human:carol.
        ("state:human:alice:note", &["state"], false),
        ("state:human:caroline:note", &["state"], false),
        ("state:store:cursor", &["state"], false),
        ("store:owner_pin", &["system", "auth:pin"], false),
        ("store:meta2", &["system"], false),
        ("store:", &["system"], false),
    ];
    for &(id, tags, as_carol) in restricted_specs {
        let caller = if as_carol { &carol } else { &store_caller };
        store
            .commit_as(
                caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    owner: "human:carol".into(),
                    body: json!({ "v": 1 }),
                }],
            )
            .unwrap_or_else(|e| panic!("seed {id}: {e}"));
    }

    // Alice updates policy:store.settings with OMITTED_ACTOR; node.owner stays human:carol.
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("policy:store.settings".into()),
                tags: vec!["kind:policy".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "display_name": "Updated by Alice" }),
            }],
        )
        .expect("alice updates policy:store.settings");
    let settings_node = store.node_get("policy:store.settings").unwrap().unwrap();
    assert_eq!(settings_node.owner, "human:carol");
    assert_eq!(settings_node.version, 2);

    // Seed carol's own readable nodes plus a Guest-readable intake message.
    store
        .commit_as(
            &carol,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("state:human:carol:ui.prefs".into()),
                    tags: vec!["state".into(), "visibility:self".into()],
                    owner: "human:carol".into(),
                    body: json!({ "theme": "warm-paper" }),
                },
                CommitOp::PutNode {
                    id: Some("note:carol-own".into()),
                    tags: vec!["note".into()],
                    owner: "human:carol".into(),
                    body: json!({ "text": "personal note" }),
                },
            ],
        )
        .expect("seed carol own nodes");
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg:intake-1".into()),
                tags: vec!["message".into(), "channel:intake".into()],
                owner: "human:alice".into(),
                body: json!({ "channel": "intake" }),
            }],
        )
        .expect("seed intake message");

    let backend = store.backend();
    let read = |req: StoreRead| backend.read(req);
    let authz = RbacReadAuthorizer::new(RbacConfig::default());
    let carol_ctx = ctx_for("human:carol", false);
    let alice_ctx = ctx_for("human:alice", false);

    // Pre-demotion: Carol reads policy:store.settings as Owner and after Owner -> Admin.
    assert_eq!(authz.can_read_node(&carol_ctx, &settings_node, Some(&read)), Ok(true));
    upsert_store_member(
        &store,
        &alice_tctx,
        StoreMember::new("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active, now),
        None,
        now + 1,
    )
    .expect("demote carol to Admin");
    assert!(authz.on_event(&make_event(
        1,
        "table.put",
        &format!("table:{STORE_MEMBERS_TABLE}:human:carol"),
        json!({ "table": STORE_MEMBERS_TABLE }),
    )));
    assert_eq!(authz.can_read_node(&carol_ctx, &settings_node, Some(&read)), Ok(true));

    // Demote Carol Admin -> Guest and invalidate cached members.
    upsert_store_member(
        &store,
        &alice_tctx,
        StoreMember::new("human:carol", StoreMemberRole::Guest, StoreMemberStatus::Active, now),
        None,
        now + 2,
    )
    .expect("demote carol to Guest");
    assert!(authz.on_event(&make_event(
        2,
        "table.put",
        &format!("table:{STORE_MEMBERS_TABLE}:human:carol"),
        json!({ "table": STORE_MEMBERS_TABLE }),
    )));

    let ev_by = |actor: &str, kind: &str, target: &str, payload: serde_json::Value| {
        let mut ev = make_event(10, kind, target, payload);
        ev.actor = actor.to_string();
        ev
    };

    for &(id, tags, _) in restricted_specs {
        let node = store.node_get(id).unwrap().unwrap();
        assert_eq!(node.owner, "human:carol", "owner for {id}");
        assert_eq!(
            authz.can_read_node(&carol_ctx, &node, Some(&read)),
            Ok(false),
            "demoted guest must not read node {id}"
        );
        let in_intake = tags.contains(&"channel:intake");
        let mut tagless = json!({ "id": id });
        if in_intake {
            tagless["channel"] = json!("intake");
        }
        let cases = [
            (
                "target+payload.owner",
                ev_by(
                    "human:alice",
                    "node.put",
                    id,
                    json!({ "id": id, "tags": tags, "owner": "human:carol" }),
                ),
            ),
            (
                "node:target+actor",
                ev_by(
                    "human:carol",
                    "node.put",
                    &format!("node:{id}"),
                    json!({ "id": id, "tags": tags }),
                ),
            ),
            (
                "empty-target+payload.owner",
                ev_by(
                    "human:alice",
                    "node.put",
                    "",
                    json!({ "id": id, "tags": tags, "owner": "human:carol" }),
                ),
            ),
            (
                "empty-target+actor",
                ev_by("human:carol", "node.put", "", json!({ "id": id, "tags": tags })),
            ),
            (
                "empty-target+tagless+actor",
                ev_by("human:carol", "node.put", "", tagless),
            ),
        ];
        for (case_label, ev) in cases {
            assert_eq!(
                authz.can_read_event(&carol_ctx, &ev, &read),
                Ok(false),
                "demoted guest must not read event {id} ({case_label})"
            );
        }
    }

    // Unnormalized policy tags, malformed own-state keys, and missing/deleted privileged events.
    for (id, tags) in [
        ("raw-pol-1", vec!["  KIND:Policy  ".to_string()]),
        ("raw-pol-2", vec![" Kind:Rbac_Policy ".to_string(), "channel:intake".to_string()]),
        ("raw-pol-3", vec!["KIND:PLUGIN_POLICY".to_string()]),
        ("state:human:carol:", vec!["state".to_string()]),
        ("state:human:carol", vec!["state".to_string()]),
    ] {
        let synthetic = Node {
            id: id.into(),
            tags: tags.clone(),
            owner: "human:carol".into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted: false,
        };
        assert_eq!(
            authz.can_read_node(&carol_ctx, &synthetic, Some(&read)),
            Ok(false),
            "synthetic node {id}"
        );
        let ev = ev_by(
            "human:alice",
            "node.deleted",
            "",
            json!({ "id": id, "tags": tags, "owner": "human:carol" }),
        );
        assert_eq!(
            authz.can_read_event(&carol_ctx, &ev, &read),
            Ok(false),
            "synthetic event {id}"
        );
    }
    for gone_id in [
        "policy:gone",
        "rbac:gone",
        "elev:gone",
        "channel_acl:gone",
        "service:gone",
        "system:gone",
        "tool:gone",
        "agent:gone",
        "human:gone",
        "state:human:alice:gone",
    ] {
        let ev = ev_by(
            "human:carol",
            "node.deleted",
            "",
            json!({ "id": gone_id, "owner": "human:carol" }),
        );
        assert_eq!(
            authz.can_read_event(&carol_ctx, &ev, &read),
            Ok(false),
            "missing/deleted event {gone_id}"
        );
    }
    assert_eq!(
        authz.can_read_event(
            &carol_ctx,
            &ev_by(
                "human:alice",
                "node.put",
                "channel:intake",
                json!({ "id": "policy:store.settings", "owner": "human:carol" }),
            ),
            &read,
        ),
        Ok(false),
        "policy payload.id on channel-targeted event must be denied"
    );
    assert_eq!(
        authz.can_read_event(
            &carol_ctx,
            &ev_by(
                "human:carol",
                "node.tags_removed",
                "gone-pol",
                json!({ "id": "gone-pol", "delta": ["kind:policy"], "tags": [] }),
            ),
            &read,
        ),
        Ok(false),
        "policy tag removal delta must be denied"
    );

    // Preserved Guest reads: own identity, own state:*, non-privileged owned node, intake, store:meta.
    for allowed_id in [
        "human:carol",
        "state:human:carol:ui.prefs",
        "note:carol-own",
        "msg:intake-1",
        STORE_META_NODE_ID,
    ] {
        let node = store.node_get(allowed_id).unwrap().unwrap();
        assert_eq!(
            authz.can_read_node(&carol_ctx, &node, Some(&read)),
            Ok(true),
            "guest must still read node {allowed_id}"
        );
    }
    for (label, ev) in [
        ("target human:carol", ev_by("human:alice", "node.put", "human:carol", json!({}))),
        (
            "target node:human:carol",
            ev_by("human:alice", "notify", "node:human:carol", json!({})),
        ),
        (
            "own ui.prefs target",
            ev_by(
                "human:carol",
                "node.put",
                "state:human:carol:ui.prefs",
                json!({
                    "id": "state:human:carol:ui.prefs",
                    "tags": ["state", "visibility:self"],
                    "owner": "human:carol"
                }),
            ),
        ),
        (
            "own ui.prefs empty target",
            ev_by(
                "human:alice",
                "node.put",
                "",
                json!({
                    "id": "state:human:carol:ui.prefs",
                    "tags": ["state", "visibility:self"],
                    "owner": "human:carol"
                }),
            ),
        ),
        (
            "own note payload.owner",
            ev_by(
                "human:alice",
                "node.put",
                "note:carol-own",
                json!({ "id": "note:carol-own", "tags": ["note"], "owner": "human:carol" }),
            ),
        ),
        (
            "own note actor",
            ev_by(
                "human:carol",
                "node.put",
                "",
                json!({ "id": "note:carol-own", "tags": ["note"] }),
            ),
        ),
        (
            "own deleted note",
            ev_by(
                "human:carol",
                "node.deleted",
                "note:carol-gone",
                json!({ "id": "note:carol-gone", "tags": ["note"], "owner": "human:carol" }),
            ),
        ),
        (
            "allowed table event",
            ev_by(
                "human:alice",
                "table.put",
                "table:message_reactions:1",
                json!({ "table": "message_reactions" }),
            ),
        ),
        (
            "store:meta node.put",
            ev_by(
                "human:alice",
                "node.put",
                STORE_META_NODE_ID,
                json!({ "id": STORE_META_NODE_ID, "tags": ["kind:policy"] }),
            ),
        ),
    ] {
        assert_eq!(
            authz.can_read_event(&carol_ctx, &ev, &read),
            Ok(true),
            "guest must still read event {label}"
        );
    }

    // Absent store:meta remains readable to Guest (can_read_target + node.* event), while absent
    // and present store:owner_pin targets stay denied to demoted Guest.
    let read_without_meta = |req: StoreRead| match req {
        StoreRead::Node { ref id } if id == STORE_META_NODE_ID => Ok(StoreReadResult::Node(None)),
        other => backend.read(other),
    };
    let no_meta_authz = RbacReadAuthorizer::new(RbacConfig::default());
    let carol_mu_ctx = ctx_for("human:carol", true);
    assert_eq!(
        authz.can_read_target(
            &carol_ctx,
            &StoreRead::Node { id: STORE_META_NODE_ID.into() },
            &read,
        ),
        Ok(true),
        "guest reads present store:meta target"
    );
    assert_eq!(
        no_meta_authz.can_read_target(
            &carol_mu_ctx,
            &StoreRead::Node { id: STORE_META_NODE_ID.into() },
            &read_without_meta,
        ),
        Ok(true),
        "guest reads absent store:meta target"
    );
    assert_eq!(
        no_meta_authz.can_read_event(
            &carol_mu_ctx,
            &ev_by("human:alice", "node.put", STORE_META_NODE_ID, json!({ "id": STORE_META_NODE_ID })),
            &read_without_meta,
        ),
        Ok(true),
        "guest reads absent store:meta node.* event"
    );
    for id in ["store:owner_pin", "store:absent", "store:meta2", "store:"] {
        assert_eq!(
            authz.can_read_target(&carol_ctx, &StoreRead::Node { id: id.into() }, &read),
            Ok(false),
            "demoted guest must not read target {id}"
        );
    }

    // Owner still reads policy:store.settings; Owner/Admin/Member/agent:* still read store:owner_pin.
    assert_eq!(authz.can_read_node(&alice_ctx, &settings_node, Some(&read)), Ok(true));
    for (principal, role) in [
        ("human:ada", StoreMemberRole::Admin),
        ("human:mike", StoreMemberRole::Member),
    ] {
        upsert_store_member(
            &store,
            &alice_tctx,
            StoreMember::new(principal, role, StoreMemberStatus::Active, now),
            None,
            now,
        )
        .expect("seed reader member");
    }
    let fresh_authz = RbacReadAuthorizer::new(RbacConfig::default());
    let pin_node = store.node_get("store:owner_pin").unwrap().unwrap();
    for who in ["human:alice", "human:ada", "human:mike", "agent:lead"] {
        let rctx = ctx_for(who, true);
        assert_eq!(fresh_authz.can_read_node(&rctx, &pin_node, Some(&read)), Ok(true), "{who} node");
        assert_eq!(
            fresh_authz.can_read_target(&rctx, &StoreRead::Node { id: "store:owner_pin".into() }, &read),
            Ok(true),
            "{who} target"
        );
    }
}

#[test]
fn disabled_rbac_read_authorizer_stays_monotonic_and_enabled_grants_guest_blob_ref() {
    use impromptu_core::rpc::RpcErrorCode;

    let pol = |who: &str, _multi_user: bool, authz: &Arc<RbacReadAuthorizer>| {
        SessionReadPolicy::Principal {
            bound: who.to_string(),
            is_human: who.starts_with("human:"),
            restricted_tables: BTreeSet::new(),
            authorizer: Some(ReadAuthorizerHandle::new(
                Arc::clone(authz) as Arc<dyn ReadAuthorizer>,
            )),
        }
    };
    let put_blob = |store: &Store, sha: &str, tags: Vec<String>| {
        store
            .node_put(
                &Caller::store(),
                NodePutReq {
                    id: Some(blob_node_id(sha)),
                    tags,
                    body: json!({
                        "id": sha,
                        "mime_type": "text/plain",
                        "path": format!("blobs/{sha}"),
                        "size_bytes": 4,
                    }),
                    expected_version: None,
                },
            )
            .unwrap()
    };
    let allowed_sibs = BTreeSet::from(["telemetry.db".to_string()]);
    let sha_in = "c".repeat(64);
    let sha_sec = "a".repeat(64);
    let sha_oo = "d".repeat(64);
    let sha_pub = "e".repeat(64);

    // 1. Populated store_members: disabled vs enabled RbacReadAuthorizer.
    let store = in_memory_store();
    store.seed_owner("human:alice").unwrap();
    ensure_store_members_table(&store).unwrap();
    ensure_channel_acl_table(&store).unwrap();
    let now = store.now_ms();
    let seed_tenancy = StoreRoster::new(
        ["human:alice"],
        BTreeMap::from([
            ("human:carol".into(), PrincipalRole::Admin),
            ("human:bob".into(), PrincipalRole::Member),
            ("human:dave".into(), PrincipalRole::Guest),
        ]),
    );
    let alice_tctx =
        TrustedContext::for_turn("human:alice", "human:alice", None, false, seed_tenancy.clone());
    for (p, role, status) in [
        ("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active),
        ("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active),
        ("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active),
        ("human:dave", StoreMemberRole::Guest, StoreMemberStatus::Active),
        ("human:eve", StoreMemberRole::Member, StoreMemberStatus::Suspended),
        ("human:frank", StoreMemberRole::Member, StoreMemberStatus::Revoked),
    ] {
        upsert_store_member(&store, &alice_tctx, StoreMember::new(p, role, status, now), None, now)
            .unwrap();
    }
    upsert_channel_acl(
        &store,
        &alice_tctx,
        ChannelAcl::new(
            "intake",
            vec![
                PrincipalRole::Owner,
                PrincipalRole::Admin,
                PrincipalRole::Member,
                PrincipalRole::Agent,
                PrincipalRole::Guest,
            ],
            vec![PrincipalRole::Owner],
            vec![],
            vec![],
            false,
        ),
        now,
    )
    .unwrap();
    upsert_channel_acl(
        &store,
        &alice_tctx,
        ChannelAcl::new(
            "imp::secret",
            vec![PrincipalRole::Owner, PrincipalRole::Admin],
            vec![PrincipalRole::Owner],
            vec![],
            vec![],
            false,
        ),
        now,
    )
    .unwrap();
    put_blob(&store, &sha_in, vec![BLOB_REF_TAG.into(), "channel:intake".into()]);
    put_blob(&store, &sha_sec, vec![BLOB_REF_TAG.into(), "channel:imp::secret".into()]);
    put_blob(&store, &sha_oo, vec![BLOB_REF_TAG.into(), "visibility:owner_only".into()]);
    let oo_node = store
        .node_put(
            &Caller::store(),
            NodePutReq {
                id: Some("oo-note".into()),
                tags: vec!["note".into(), "visibility:owner_only".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();

    let disabled = Arc::new(RbacReadAuthorizer::new(RbacConfig {
        enabled: false,
        ..RbacConfig::default()
    }));
    let enabled = Arc::new(RbacReadAuthorizer::new(RbacConfig::default()));
    assert_eq!(disabled.enforces_rbac(None), Ok(false));
    assert_eq!(enabled.enforces_rbac(None), Ok(true));
    let be = store.backend().as_ref();

    for static_mu in [false, true] {
        for who in ["human:carol", "human:bob", "human:dave", "human:eve", "human:frank", "human:mallory", "human:owner"] {
            assert!(
                !pol(who, static_mu, &disabled).is_node_visible_for_backend(be, &oo_node).unwrap(),
                "disabled/mu={static_mu}/{who} oo"
            );
            assert_eq!(
                pol(who, static_mu, &disabled)
                    .authorize_file_read_for_backend(be, &format!("blobs/{sha_oo}"), None)
                    .unwrap_err()
                    .code,
                RpcErrorCode::Forbidden.code()
            );
        }
        assert!(
            pol("human:alice", static_mu, &disabled).is_node_visible_for_backend(be, &oo_node).unwrap(),
            "disabled/mu={static_mu} active rostered owner oo"
        );
        assert!(pol("human:alice", static_mu, &enabled).is_node_visible_for_backend(be, &oo_node).unwrap());

        for who in ["human:dave", "human:eve", "human:frank", "human:mallory", "human:owner"] {
            let dp = pol(who, static_mu, &disabled);
            assert!(!dp.is_table_readable_for_backend(be, STORE_MEMBERS_TABLE).unwrap(), "disabled/{who} sm");
            assert_eq!(
                dp.authorize_file_read_for_backend(be, &format!("blobs/{sha_in}"), None)
                    .unwrap_err()
                    .code,
                RpcErrorCode::Forbidden.code(),
                "disabled/mu={static_mu}/{who} intake blob_ref"
            );
            if who != "human:dave" {
                assert_eq!(
                    pol(who, static_mu, &enabled)
                        .authorize_file_read_for_backend(be, &format!("blobs/{sha_in}"), None)
                        .unwrap_err()
                        .code,
                    RpcErrorCode::Forbidden.code(),
                    "enabled/mu={static_mu}/{who} intake blob_ref"
                );
            }
        }
        // Enabled RbacReadAuthorizer permits active Guest on guest-readable blob_ref only.
        let guest_en = pol("human:dave", static_mu, &enabled);
        assert!(guest_en.authorize_file_read_for_backend(be, &format!("blobs/{sha_in}"), None).is_ok());
        assert_eq!(
            guest_en.authorize_file_read_for_backend(be, &format!("blobs/{sha_sec}"), None).unwrap_err().code,
            RpcErrorCode::Forbidden.code()
        );
        // Member keeps access to intake blob_ref under both disabled and enabled.
        for a in [&disabled, &enabled] {
            assert!(pol("human:bob", static_mu, a)
                .authorize_file_read_for_backend(be, &format!("blobs/{sha_in}"), None)
                .is_ok());
            for who in ["human:bob", "human:dave", "agent:alice--w1", "agent:lead"] {
                for tbl in ["store_members", " STORE_MEMBERS "] {
                    assert_eq!(
                        pol(who, static_mu, a).authorize_ensure_table_for_backend(be, tbl).unwrap_err().code,
                        RpcErrorCode::Forbidden.code()
                    );
                }
            }
            for who in ["human:alice", "human:carol"] {
                assert!(pol(who, static_mu, a).authorize_ensure_table_for_backend(be, " STORE_MEMBERS ").is_ok());
            }
        }
    }

    // 2. Empty store_members: disabled stays monotonic; enabled static StoreRoster::MultiUser grants Owner.
    for (_set_meta, static_mu) in [(true, false), (false, true)] {
        let empty = in_memory_store();
        put_blob(&empty, &sha_pub, vec![BLOB_REF_TAG.into()]);
        let oo = empty
            .node_put(
                &Caller::store(),
                NodePutReq {
                    id: Some("oo".into()),
                    tags: vec!["note".into(), "visibility:owner_only".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
        for (id, tag) in [
            ("human:bob", "role:member"),
            ("human:dave", "role:guest"),
            ("human:untagged", "human"),
        ] {
            empty
                .node_put(
                    &Caller::store(),
                    NodePutReq {
                        id: Some(id.into()),
                        tags: vec![tag.into()],
                        body: json!({}),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        let ebe = empty.backend().as_ref();
        let dis = Arc::new(RbacReadAuthorizer::new(RbacConfig {
            enabled: false,
            roster: Some(seed_tenancy.clone()),
            ..RbacConfig::default()
        }));
        let en = Arc::new(RbacReadAuthorizer::new(RbacConfig {
            enabled: true,
            roster: Some(seed_tenancy.clone()),
            ..RbacConfig::default()
        }));
        for who in ["human:alice", "human:carol", "human:bob", "human:dave", "human:untagged"] {
            let dp = pol(who, static_mu, &dis);
            assert!(!dp.is_node_visible_for_backend(ebe, &oo).unwrap(), "empty/dis/{who} oo");
            assert_eq!(
                dp.authorize_open_sibling_for_backend(ebe, &allowed_sibs, "telemetry.db", None)
                    .unwrap_err()
                    .code,
                RpcErrorCode::Forbidden.code(),
                "empty/dis/{who} telemetry.db"
            );
        }
        for who in ["human:dave", "human:untagged"] {
            assert_eq!(
                pol(who, static_mu, &dis)
                    .authorize_file_read_for_backend(ebe, &format!("blobs/{sha_pub}"), None)
                    .unwrap_err()
                    .code,
                RpcErrorCode::Forbidden.code()
            );
        }
        assert!(!pol("human:alice", static_mu, &dis).is_table_readable(STORE_MEMBERS_TABLE));
        assert!(!pol("human:alice", static_mu, &dis).is_node_visible(&oo));

        // Active static StoreRoster::MultiUser grants Owner cleanly on empty store_members.
        let alice_en = pol("human:alice", static_mu, &en);
        assert!(alice_en.is_node_visible_for_backend(ebe, &oo).unwrap());
        assert!(alice_en.authorize_open_sibling_for_backend(ebe, &allowed_sibs, "telemetry.db", None).is_ok());
        assert!(alice_en.authorize_ensure_table_for_backend(ebe, STORE_MEMBERS_TABLE).is_ok());
        for who in ["human:carol", "human:bob", "human:dave"] {
            assert!(!pol(who, static_mu, &en).is_node_visible_for_backend(ebe, &oo).unwrap());
        }
        // Static-tenancy Admin without store_members row or role:admin tag stays fail-closed.
        let carol_en = pol("human:carol", static_mu, &en);
        assert_eq!(
            carol_en.authorize_ensure_table_for_backend(ebe, STORE_MEMBERS_TABLE).unwrap_err().code,
            RpcErrorCode::Forbidden.code()
        );
        empty
            .node_put(
                &Caller::store(),
                NodePutReq {
                    id: Some("human:carol".into()),
                    tags: vec!["role:admin".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
        en.invalidate_all();
        assert!(carol_en.authorize_ensure_table_for_backend(ebe, STORE_MEMBERS_TABLE).is_ok());
    }

    // 3. SingleUser parity & active-RBAC human:* heartbeat suppression via observe_event.
    let hb1 = make_event(
        100,
        "node.put",
        "node:human:alice",
        json!({ "id": "human:alice", "version": 1, "tags": ["human", "actor"], "body": { "hb": 1 } }),
    );
    let hb2 = make_event(
        101,
        "node.put",
        "node:human:alice",
        json!({ "id": "human:alice", "version": 2, "tags": ["human", "actor"], "body": { "hb": 2 } }),
    );
    assert!(pol("human:alice", false, &enabled).observe_event(&hb1));
    assert!(!pol("human:alice", false, &enabled).observe_event(&hb2));
    assert!(pol("human:alice", false, &disabled).observe_event(&hb1));
    assert!(pol("human:alice", false, &disabled).observe_event(&hb2));
    let su = in_memory_store();
    put_blob(&su, &sha_pub, vec![BLOB_REF_TAG.into()]);
    let su_oo = su
        .node_put(
            &Caller::store(),
            NodePutReq {
                id: Some("oo".into()),
                tags: vec!["note".into(), "visibility:owner_only".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    let su_dis = Arc::new(RbacReadAuthorizer::new(RbacConfig {
        enabled: false,
        ..RbacConfig::default()
    }));
    su.seed_owner("human:owner").unwrap();
    let su_en = Arc::new(RbacReadAuthorizer::new(RbacConfig::default()));
    for a in [&su_dis, &su_en] {
        assert!(pol("human:owner", false, a).is_node_visible_for_backend(su.backend().as_ref(), &su_oo).unwrap());
        for who in ["human:owner", "agent:lead"] {
            assert!(pol(who, false, a)
                .authorize_file_read_for_backend(su.backend().as_ref(), &format!("blobs/{sha_pub}"), None)
                .is_ok());
        }
    }
}

fn missing_table_authz_fixture() -> (RbacReadAuthorizer, Node, Node) {
    let tenancy = StoreRoster::new(
        ["human:alice"],
        BTreeMap::from([("human:dave".into(), PrincipalRole::Guest)]),
    );
    let authz = RbacReadAuthorizer::new(RbacConfig {
        roster: Some(tenancy),
        ..RbacConfig::default()
    });
    let msg = Node {
        id: "msg-in".into(),
        tags: vec!["message".into(), "channel:intake".into()],
        owner: "human:alice".into(),
        body: json!({ "channel": "intake" }),
        version: 1,
        updated_at: 1,
        deleted: false,
    };
    let legacy_acl = Node {
        id: "channel_acl:intake".into(),
        tags: vec!["kind:policy".into()],
        owner: "human:alice".into(),
        body: json!({ "read_roles": ["guest"] }),
        version: 1,
        updated_at: 1,
        deleted: false,
    };
    (authz, msg, legacy_acl)
}

const DENIED_MISSING_TABLE_PREFIXES: &[&str] = &[
    "permission denied: ",
    "Permission Denied: ",
    "PERMISSION DENIED: ",
    "rpc error: Permission Denied: ",
];

#[test]
fn read_authorizer_store_members_fails_closed_on_permission_denied_missing_table_errors() {
    let (authz, msg, legacy_acl) = missing_table_authz_fixture();
    let missing_suffixes = [
        "no such table: store_members",
        "table 'store_members' is not registered",
        "table not found: store_members",
        "table 'x' does not exist",
    ];

    for prefix in DENIED_MISSING_TABLE_PREFIXES {
        for suffix in missing_suffixes {
            let err_msg = format!("{prefix}{suffix}");
            authz.invalidate_all();
            let downstream_reads = AtomicUsize::new(0);
            let read = |req: StoreRead| match req {
                StoreRead::TableQuery { table, .. } if table == STORE_MEMBERS_TABLE => {
                    Err(err_msg.clone())
                }
                StoreRead::TableGet { .. } => {
                    downstream_reads.fetch_add(1, Ordering::SeqCst);
                    Ok(StoreReadResult::TableRow(None))
                }
                StoreRead::Node { id } if id.starts_with("channel_acl:") => {
                    downstream_reads.fetch_add(1, Ordering::SeqCst);
                    Ok(StoreReadResult::Node(Some(legacy_acl.clone())))
                }
                StoreRead::Node { .. } => Ok(StoreReadResult::Node(None)),
                other => Err(format!("unexpected read: {other:?}")),
            };
            assert_eq!(
                authz.can_read_node(&ctx_for("human:dave", false), &msg, Some(&read)),
                Err(err_msg.clone()),
                "store_members read must fail closed on {err_msg:?}"
            );
            assert_eq!(
                authz.can_read_table(
                    &ctx_for("human:alice", false),
                    STORE_MEMBERS_TABLE,
                    Some(&read),
                ),
                Err(err_msg.clone()),
                "store_members denial must not cache an empty roster for {err_msg:?}"
            );
            assert_eq!(downstream_reads.load(Ordering::SeqCst), 0);
            assert!(authz
                .can_read_table(&ctx_for("human:alice", false), STORE_MEMBERS_TABLE, None)
                .is_err());
        }
    }

    for suffix in missing_suffixes {
        authz.invalidate_all();
        let read = |req: StoreRead| match req {
            StoreRead::TableQuery { table, .. } if table == STORE_MEMBERS_TABLE => {
                Err(suffix.into())
            }
            StoreRead::TableGet { table, .. } if table == CHANNEL_ACLS_TABLE => {
                Ok(StoreReadResult::TableRow(None))
            }
            StoreRead::Node { id } if id == "channel_acl:intake" => {
                Ok(StoreReadResult::Node(Some(legacy_acl.clone())))
            }
            StoreRead::Node { .. } => Ok(StoreReadResult::Node(None)),
            other => Err(format!("unexpected read: {other:?}")),
        };
        assert_eq!(
            authz.can_read_node(&ctx_for("human:dave", false), &msg, Some(&read)),
            Ok(true),
            "genuine missing store_members error should treat roster as empty: {suffix:?}"
        );
    }

    let row_err = "row 'human:alice' in table 'store_members' does not exist";
    authz.invalidate_all();
    let row_read = |req: StoreRead| match req {
        StoreRead::TableQuery { table, .. } if table == STORE_MEMBERS_TABLE => Err(row_err.into()),
        other => Err(format!("unexpected read: {other:?}")),
    };
    assert_eq!(
        authz.can_read_node(&ctx_for("human:dave", false), &msg, Some(&row_read)),
        Err(row_err.to_string())
    );
}

#[test]
fn read_authorizer_channel_acls_fails_closed_on_permission_denied_without_legacy_fallback() {
    let (authz, msg, legacy_acl) = missing_table_authz_fixture();
    let mut mixed_msg = msg.clone();
    mixed_msg.tags = vec!["message".into(), "channel:Intake".into()];
    mixed_msg.body = json!({ "channel": "Intake" });
    let missing_suffixes = [
        "no such table: channel_acls",
        "table 'channel_acls' is not registered",
        "table not found: channel_acls",
        "table 'x' does not exist",
    ];

    for prefix in DENIED_MISSING_TABLE_PREFIXES {
        for suffix in missing_suffixes {
            let err_msg = format!("{prefix}{suffix}");
            for target in [&msg, &mixed_msg] {
                authz.invalidate_all();
                let legacy_reads = AtomicUsize::new(0);
                let acl_table_reads = AtomicUsize::new(0);
                let read = |req: StoreRead| match req {
                    StoreRead::TableQuery { table, .. } if table == STORE_MEMBERS_TABLE => {
                        Ok(StoreReadResult::TableRows(Vec::new()))
                    }
                    StoreRead::TableGet { table, .. } if table == CHANNEL_ACLS_TABLE => {
                        acl_table_reads.fetch_add(1, Ordering::SeqCst);
                        Err(err_msg.clone())
                    }
                    StoreRead::Node { id } if id.starts_with("channel_acl:") => {
                        legacy_reads.fetch_add(1, Ordering::SeqCst);
                        Ok(StoreReadResult::Node(Some(legacy_acl.clone())))
                    }
                    StoreRead::Node { .. } => Ok(StoreReadResult::Node(None)),
                    other => Err(format!("unexpected read: {other:?}")),
                };
                assert_eq!(
                    authz.can_read_node(&ctx_for("human:dave", false), target, Some(&read)),
                    Err(err_msg.clone()),
                    "channel_acls read must fail closed on {err_msg:?}"
                );
                assert_eq!(
                    legacy_reads.load(Ordering::SeqCst),
                    0,
                    "must not fall back to legacy channel_acl node on {err_msg:?}"
                );
                assert_eq!(
                    acl_table_reads.load(Ordering::SeqCst),
                    1,
                    "must not fall back to lowercase channel_acls lookup on {err_msg:?}"
                );
                assert!(authz
                    .can_read_node(&ctx_for("human:dave", false), target, None)
                    .is_err());
            }
        }
    }

    for suffix in missing_suffixes {
        authz.invalidate_all();
        let legacy_reads = AtomicUsize::new(0);
        let read = |req: StoreRead| match req {
            StoreRead::TableQuery { table, .. } if table == STORE_MEMBERS_TABLE => {
                Ok(StoreReadResult::TableRows(Vec::new()))
            }
            StoreRead::TableGet { table, .. } if table == CHANNEL_ACLS_TABLE => Err(suffix.into()),
            StoreRead::Node { id } if id == "channel_acl:intake" => {
                legacy_reads.fetch_add(1, Ordering::SeqCst);
                Ok(StoreReadResult::Node(Some(legacy_acl.clone())))
            }
            StoreRead::Node { .. } => Ok(StoreReadResult::Node(None)),
            other => Err(format!("unexpected read: {other:?}")),
        };
        assert_eq!(
            authz.can_read_node(&ctx_for("human:dave", false), &msg, Some(&read)),
            Ok(true),
            "genuine missing channel_acls error should fall back to legacy node: {suffix:?}"
        );
        assert_eq!(legacy_reads.load(Ordering::SeqCst), 1);
    }

    let row_err = "row 'intake' in table 'channel_acls' does not exist";
    authz.invalidate_all();
    let legacy_reads = AtomicUsize::new(0);
    let row_read = |req: StoreRead| match req {
        StoreRead::TableQuery { table, .. } if table == STORE_MEMBERS_TABLE => {
            Ok(StoreReadResult::TableRows(Vec::new()))
        }
        StoreRead::TableGet { table, .. } if table == CHANNEL_ACLS_TABLE => Err(row_err.into()),
        StoreRead::Node { id } if id.starts_with("channel_acl:") => {
            legacy_reads.fetch_add(1, Ordering::SeqCst);
            Ok(StoreReadResult::Node(Some(legacy_acl.clone())))
        }
        StoreRead::Node { .. } => Ok(StoreReadResult::Node(None)),
        other => Err(format!("unexpected read: {other:?}")),
    };
    assert_eq!(
        authz.can_read_node(&ctx_for("human:dave", false), &msg, Some(&row_read)),
        Err(row_err.to_string())
    );
    assert_eq!(legacy_reads.load(Ordering::SeqCst), 0);
}

#[test]
fn read_authorizer_ctx_multi_user_single_user_tenancy_denies_tagged_default_owner() {
    let mk_node = |id: &str, tags: Vec<&str>| Node {
        id: id.into(),
        tags: tags.into_iter().map(str::to_string).collect(),
        owner: STORE_PRINCIPAL.into(),
        body: json!({}),
        version: 1,
        updated_at: 1,
        deleted: false,
    };
    let msg = Node {
        id: "msg-general-1".into(),
        tags: vec!["message".into(), "channel:general".into()],
        owner: "human:dana".into(),
        body: json!({ "channel": "general" }),
        version: 1,
        updated_at: 1,
        deleted: false,
    };
    let mk_read = |owner_tag: &'static str| {
        move |req: StoreRead| match req {
            StoreRead::TableQuery { table, .. } if table == STORE_MEMBERS_TABLE => {
                Ok(StoreReadResult::TableRows(Vec::new()))
            }
            StoreRead::TableGet { table, .. } if table == CHANNEL_ACLS_TABLE => {
                Ok(StoreReadResult::TableRow(None))
            }
            StoreRead::Node { id } if id == "human:owner" || id == "human:OWNER" => {
                Ok(StoreReadResult::Node(Some(mk_node(&id, vec!["actor", "human", owner_tag]))))
            }
            StoreRead::Node { id } if id == "human:dana" => {
                Ok(StoreReadResult::Node(Some(mk_node(&id, vec!["actor", "human", "role:owner"]))))
            }
            StoreRead::Node { .. } => Ok(StoreReadResult::Node(None)),
            other => Err(format!("unexpected read: {other:?}")),
        }
    };

    for su_owner in ["human:owner", "owner", "human:OWNER"] {
        for tag in ["role:owner", "role:admin"] {
            let authz = RbacReadAuthorizer::new(RbacConfig {
                enabled: true,
                roster: Some(StoreRoster::solo(su_owner)),
                ..RbacConfig::default()
            });
            let read = mk_read(tag);
            for who in ["human:OWNER"] {
                let ctx = ctx_for(who, true);
                assert_eq!(
                    authz.allows_owner_only(&ctx, Some(&read)),
                    Ok(false),
                    "su={su_owner} tag={tag} {who} must not get owner_only"
                );
                assert_eq!(
                    authz.can_read_node(&ctx, &msg, Some(&read)),
                    Ok(false),
                    "su={su_owner} tag={tag} {who} must be denied as Unlisted on node"
                );
                for table in [STORE_MEMBERS_TABLE, AUTO_MODE_AUDIT_TABLE, "message_reactions"] {
                    assert_eq!(
                        authz.can_read_table(&ctx, table, Some(&read)),
                        Ok(false),
                        "su={su_owner} tag={tag} {who} must be denied as Unlisted on {table}"
                    );
                }
            }
            // Non-default role:owner human:dana stays unchanged under ctx.multi_user.
            let dana_ctx = ctx_for("human:dana", true);
            assert_eq!(authz.allows_owner_only(&dana_ctx, Some(&read)), Ok(false));
            assert_eq!(authz.can_read_node(&dana_ctx, &msg, Some(&read)), Ok(false));
            assert_eq!(authz.can_read_table(&dana_ctx, AUTO_MODE_AUDIT_TABLE, Some(&read)), Ok(false));

            // !ctx.multi_user SingleUser parity stays unchanged.
            if su_owner != "human:OWNER" {
                let owner_su = ctx_for("human:owner", false);
                assert_eq!(authz.allows_owner_only(&owner_su, Some(&read)), Ok(true));
                assert_eq!(authz.can_read_node(&owner_su, &msg, Some(&read)), Ok(true));
                assert_eq!(authz.can_read_node(&ctx_for("agent:owner--lead", false), &msg, Some(&read)), Ok(true));
            }
        }
    }

    // Legacy !meta_mu static MultiUser { owners: ["human:owner"] } remains unchanged.
    for tag in ["role:owner", "role:admin"] {
        let authz = RbacReadAuthorizer::new(RbacConfig {
            enabled: true,
            roster: Some(StoreRoster::new(["human:owner"], BTreeMap::new())),
            ..RbacConfig::default()
        });
        let read = mk_read(tag);
        let owner_ctx = ctx_for("human:owner", true);
        assert_eq!(authz.allows_owner_only(&owner_ctx, Some(&read)), Ok(true));
        assert_eq!(authz.can_read_node(&owner_ctx, &msg, Some(&read)), Ok(true));
        assert_eq!(authz.can_read_table(&owner_ctx, AUTO_MODE_AUDIT_TABLE, Some(&read)), Ok(true));
        let agent_ctx = ctx_for("agent:owner--lead", true);
        assert_eq!(authz.can_read_node(&agent_ctx, &msg, Some(&read)), Ok(true));
        assert_eq!(authz.can_read_table(&agent_ctx, STORE_MEMBERS_TABLE, Some(&read)), Ok(true));
    }
}

#[test]
fn rbac_read_authorizer_node_tag_entries_target_parity_and_blank_ids() {
    use std::cell::RefCell;

    let nte = |id: Option<&str>, tag: Option<&str>| StoreRead::NodeTagEntries {
        id: id.map(str::to_string),
        tag: tag.map(str::to_string),
        before_ts: None,
        before_id: None,
        limit: Some(25),
    };

    let store = in_memory_store();
    store.seed_owner("human:alice").unwrap();
    ensure_store_members_table(&store).expect("ensure store_members");
    ensure_channel_acl_table(&store).expect("ensure channel_acls");
    let now = store.now_ms();
    let boot = StoreRoster::new(["human:alice"], BTreeMap::new());
    let alice_tctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, boot);
    for (principal, role, status) in [
        ("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active),
        ("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active),
        ("human:dave", StoreMemberRole::Guest, StoreMemberStatus::Active),
        ("human:eve", StoreMemberRole::Member, StoreMemberStatus::Revoked),
    ] {
        upsert_store_member(
            &store,
            &alice_tctx,
            StoreMember::new(principal, role, status, now),
            None,
            now,
        )
        .expect("seed member");
    }
    upsert_channel_acl(
        &store,
        &alice_tctx,
        ChannelAcl::new(
            "intake",
            vec![
                PrincipalRole::Owner,
                PrincipalRole::Admin,
                PrincipalRole::Member,
                PrincipalRole::Guest,
            ],
            vec![PrincipalRole::Owner, PrincipalRole::Member, PrincipalRole::Guest],
            vec![],
            vec![],
            false,
        ),
        now,
    )
    .expect("seed intake ACL");
    upsert_channel_acl(
        &store,
        &alice_tctx,
        ChannelAcl::new(
            "exec",
            vec![PrincipalRole::Owner, PrincipalRole::Admin],
            vec![PrincipalRole::Owner],
            vec![],
            vec![],
            false,
        ),
        now,
    )
    .expect("seed exec ACL");

    store
        .commit_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(STORE_META_NODE_ID.into()),
                    tags: vec!["meta".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "multi_user": true }),
                },
                CommitOp::PutNode {
                    id: Some("policy:rbac".into()),
                    tags: vec!["policy".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "enabled": true }),
                },
                CommitOp::PutNode {
                    id: Some("msg:intake".into()),
                    tags: vec!["message".into(), "channel:intake".into()],
                    owner: "human:alice".into(),
                    body: json!({ "channel": "intake" }),
                },
                CommitOp::PutNode {
                    id: Some("msg:exec".into()),
                    tags: vec!["message".into(), "channel:exec".into()],
                    owner: "human:alice".into(),
                    body: json!({ "channel": "exec" }),
                },
                CommitOp::PutNode {
                    id: Some("system:maintenance".into()),
                    tags: vec!["state".into(), "maintenance".into()],
                    owner: "human:dave".into(),
                    body: json!({ "mode": "live" }),
                },
                CommitOp::PutNode {
                    id: Some("system:cloud_health".into()),
                    tags: vec!["kind:system".into()],
                    owner: "human:dave".into(),
                    body: json!({ "ok": true }),
                },
                CommitOp::PutNode {
                    id: Some("store:owner_pin".into()),
                    tags: vec!["system".into(), "auth:pin".into()],
                    owner: "human:dave".into(),
                    body: json!({ "owner_login": "dave@example.com" }),
                },
            ],
        )
        .expect("seed nodes");

    let authz = Arc::new(RbacReadAuthorizer::new(RbacConfig {
        enabled: true,
        ..RbacConfig::default()
    }));
    let backend: &dyn StoreBackend = store.backend().as_ref();
    let read = |req: StoreRead| backend.read(req);

    let cases: &[(&str, &str, bool)] = &[
        // Owner
        ("human:alice", "msg:intake", true),
        ("human:alice", "msg:exec", true),
        ("human:alice", "channel:exec", true),
        ("human:alice", "channel_acl:exec", true),
        ("human:alice", "system:maintenance", true),
        ("human:alice", "system:cloud_health", true),
        ("human:alice", "store:owner_pin", true),
        // Active Member
        ("human:bob", "msg:intake", true),
        ("human:bob", "channel:intake", true),
        ("human:bob", "system:maintenance", true),
        ("human:bob", "system:cloud_health", true),
        ("human:bob", "store:owner_pin", true),
        ("human:bob", "msg:exec", false),
        ("human:bob", "channel:exec", false),
        ("human:bob", "channel_acl:exec", false),
        ("human:bob", "bad id", false),
        ("human:bob", "bad\nid", false),
        // Active Guest
        ("human:dave", "msg:intake", true),
        ("human:dave", "human:dave", true),
        ("human:dave", "msg:exec", false),
        ("human:dave", "channel:exec", false),
        ("human:dave", "channel_acl:exec", false),
        ("human:dave", "policy:rbac", false),
        ("human:dave", "policy:absent", false),
        ("human:dave", "rbac:absent", false),
        ("human:dave", "elev:absent", false),
        ("human:dave", "service:absent", false),
        ("human:dave", "system:maintenance", false),
        ("human:dave", "system:cloud_health", false),
        ("human:dave", "system:absent", false),
        ("human:dave", "system:host_seal_key", false),
        ("human:dave", STORE_META_NODE_ID, true),
        ("human:dave", "store:owner_pin", false),
        ("human:dave", "store:absent", false),
        ("human:dave", "store:meta2", false),
        ("human:dave", "store:", false),
        ("human:dave", "tool:absent", false),
        ("human:dave", "agent:absent", false),
        ("human:dave", "human:alice", false),
        ("human:dave", "state:human:alice:prefs", false),
        ("human:dave", "bad id", false),
        // Revoked & Unlisted
        ("human:eve", "msg:intake", false),
        ("human:mallory", "msg:intake", false),
    ];

    for &(who, raw_id, want) in cases {
        let ctx = ctx_for(who, true);
        let forms = [
            raw_id.to_string(),
            format!(" {raw_id} "),
            format!("node:{raw_id}"),
        ];
        for form in &forms {
            let node_req = StoreRead::Node { id: form.clone() };
            let nte_req = nte(Some(form), None);
            let nte_tagged = nte(Some(form), Some("message"));
            let snap_req = StoreRead::Snapshot {
                reads: vec![nte(Some("msg:intake"), None), nte_req.clone()],
            };
            let node_res = authz.can_read_target(&ctx, &node_req, &read);
            assert_eq!(node_res, Ok(want), "{who} Node({form:?})");
            assert_eq!(
                authz.can_read_target(&ctx, &nte_req, &read),
                node_res,
                "{who} NodeTagEntries({form:?})"
            );
            assert_eq!(
                authz.can_read_target(&ctx, &nte_tagged, &read),
                node_res,
                "{who} tagged NodeTagEntries({form:?})"
            );
            assert_eq!(
                authz.can_read_target(&ctx, &snap_req, &read),
                Ok(want),
                "{who} Snapshot(NodeTagEntries({form:?}))"
            );
        }
    }

    // Team agent reads channel-less system:maintenance, system:cloud_health, and store:owner_pin (not in intake ACL).
    let lead_ctx = ctx_for("agent:lead", true);
    for sys_id in ["system:maintenance", "system:cloud_health", "store:owner_pin"] {
        assert_eq!(
            authz.can_read_target(&lead_ctx, &StoreRead::Node { id: sys_id.into() }, &read),
            Ok(true),
            "agent:lead Node({sys_id})"
        );
        assert_eq!(
            authz.can_read_target(&lead_ctx, &nte(Some(sys_id), None), &read),
            Ok(true),
            "agent:lead NodeTagEntries({sys_id})"
        );
    }

    // `Some("node:")` (and padded) is non-blank and strips to empty -> Ok(false),
    // and `StoreRead::Node { id: "" }` stays Ok(false).
    for who in ["human:alice", "human:bob", "human:dave"] {
        let ctx = ctx_for(who, true);
        for empty_prefixed in ["node:", " node: ", "node:   "] {
            assert_eq!(
                authz.can_read_target(&ctx, &nte(Some(empty_prefixed), None), &read),
                Ok(false),
                "{who} NodeTagEntries({empty_prefixed:?})"
            );
            assert_eq!(
                authz.can_read_target(
                    &ctx,
                    &StoreRead::Snapshot {
                        reads: vec![nte(Some(empty_prefixed), Some("message"))],
                    },
                    &read,
                ),
                Ok(false),
                "{who} Snapshot(NodeTagEntries({empty_prefixed:?}))"
            );
        }
        assert_eq!(
            authz.can_read_target(&ctx, &StoreRead::Node { id: String::new() }, &read),
            Ok(false),
            "{who} Node(\"\")"
        );
        assert_eq!(
            authz.can_read_target(&ctx, &StoreRead::Node { id: "   ".into() }, &read),
            Ok(false),
            "{who} Node(\"   \")"
        );
    }

    // Blank / None NodeTagEntries IDs stay unfiltered with 0 target-node lookups for active
    // Member/Guest, while Revoked/Unlisted remain Ok(false).
    for who in ["human:bob", "human:dave"] {
        let ctx = ctx_for(who, true);
        // Warm subject/member cache before counting reads.
        assert_eq!(authz.can_read_target(&ctx, &StoreRead::HeadSeq, &read), Ok(true));
        for blank in [None, Some(""), Some("   ")] {
            for tag in [None, Some("message")] {
                let node_reads = RefCell::new(Vec::new());
                let counting = |req: StoreRead| {
                    if let StoreRead::Node { ref id } = req {
                        node_reads.borrow_mut().push(id.clone());
                    }
                    backend.read(req)
                };
                assert_eq!(
                    authz.can_read_target(&ctx, &nte(blank, tag), &counting),
                    Ok(true),
                    "{who} blank={blank:?} tag={tag:?}"
                );
                assert!(
                    node_reads.borrow().is_empty(),
                    "{who} blank={blank:?} tag={tag:?} unexpected node reads: {:?}",
                    node_reads.borrow()
                );
            }
        }
    }
    for who in ["human:eve", "human:mallory"] {
        let ctx = ctx_for(who, true);
        for blank in [None, Some(""), Some("   ")] {
            for tag in [None, Some("message")] {
                assert_eq!(
                    authz.can_read_target(&ctx, &nte(blank, tag), &read),
                    Ok(false),
                    "{who} blank={blank:?} tag={tag:?}"
                );
            }
        }
    }

    // Backend read errors and unexpected StoreReadResult propagate Err fail-closed.
    let bob_ctx = ctx_for("human:bob", true);
    let err_read = |req: StoreRead| match &req {
        StoreRead::Node { id } if id == "msg:boom" => Err("injected io error".into()),
        _ => backend.read(req),
    };
    let err = authz
        .can_read_target(&bob_ctx, &nte(Some(" node:msg:boom "), None), &err_read)
        .expect_err("backend error must propagate");
    assert_eq!(err, "injected io error");

    let weird_read = |req: StoreRead| match &req {
        StoreRead::Node { id } if id == "msg:weird" => Ok(StoreReadResult::HeadSeq(7)),
        _ => backend.read(req),
    };
    let err = authz
        .can_read_target(&bob_ctx, &nte(Some("msg:weird"), Some("message")), &weird_read)
        .expect_err("unexpected variant must propagate");
    assert!(err.contains("unexpected node read result for 'msg:weird'"), "got: {err}");

    // Disabled RbacReadAuthorizer (enabled: false) stays unchanged.
    let disabled = RbacReadAuthorizer::new(RbacConfig {
        enabled: false,
        ..RbacConfig::default()
    });
    for who in ["human:bob", "human:dave", "human:eve", "human:mallory"] {
        let ctx = ctx_for(who, true);
        for id in [None, Some("   "), Some("msg:exec"), Some("policy:rbac"), Some("node:")] {
            assert_eq!(
                disabled.can_read_target(&ctx, &nte(id, None), &read),
                Ok(true),
                "disabled {who} id={id:?}"
            );
        }
    }
}

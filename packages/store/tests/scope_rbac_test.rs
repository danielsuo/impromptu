use impromptu_store::policy::{
    register_declarative_policy_pipeline, OPAQUE_PERMISSION_DENIED, POLICY_EDGE_RULES,
    POLICY_NODE_RULES, POLICY_RBAC, STORE_META_NODE_ID,
};
use impromptu_store::{
    ColSpec, ColType, CommitError, CommitOp, CommitProvenance, Handle, MemoryBackend, Precondition,
    SessionReadPolicy, Store, StoreRead, StoreReadResult, TableSpec, OMITTED_ACTOR,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

fn make_store() -> (Store, Arc<MemoryBackend>) {
    let mem = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(mem.clone());
    register_declarative_policy_pipeline(&store).expect("register pipeline");
    (store, mem)
}

fn setup_members_and_scope_tables(store: &Store) {
    store
        .ensure_table_spec(
            &TableSpec::new(
                "store_members",
                "principal",
                vec![
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("role", ColType::Text),
                    ColSpec::new("status", ColType::Text),
                ],
            )
            .with_versioned(true),
        )
        .expect("store_members");
    store
        .ensure_table_spec(
            &TableSpec::new(
                "scope_acls",
                "scope",
                vec![
                    ColSpec::new("scope", ColType::Text),
                    ColSpec::nullable("parent_scope_id", ColType::Text),
                    ColSpec::new("isolated", ColType::Bool),
                    ColSpec::new("read_roles", ColType::Json),
                    ColSpec::new("write_roles", ColType::Json),
                    ColSpec::nullable("member_roles", ColType::Json),
                    ColSpec::new("deny_principals", ColType::Json),
                    ColSpec::new("allow_principals", ColType::Json),
                    ColSpec::nullable("read_party", ColType::Json),
                    ColSpec::nullable("write_party", ColType::Json),
                ],
            )
            .with_versioned(true),
        )
        .expect("scope_acls");
}

fn commit_as(
    store: &Store,
    principal: &str,
    prov: CommitProvenance,
    pre: &[Precondition],
    ops: &[CommitOp],
) -> Result<(), CommitError> {
    let caller = if principal == "store" {
        impromptu_store::Caller::store()
    } else {
        impromptu_store::Caller::new(principal)
    };
    store
        .commit_with_meta(
            &caller,
            pre,
            ops,
            impromptu_store::CommitMeta {
                provenance: Some(prov),
                ..Default::default()
            },
        )
        .map(|_| ())
}

fn row_put(
    table: &str,
    pk: &str,
    cols: &[(&str, impromptu_store::SqlVal)],
) -> CommitOp {
    let mut values = BTreeMap::new();
    for (k, v) in cols {
        values.insert((*k).to_string(), v.clone());
    }
    CommitOp::TablePut {
        table: table.to_string(),
        pk: impromptu_store::SqlVal::Text(pk.to_string()),
        actor: OMITTED_ACTOR.into(),
        values,
        silent: false,
    }
}

#[test]
fn hierarchical_scope_upward_cap_guest_deny_and_isolation() {
    use impromptu_store::SqlVal::{Bool, Json, Text};
    let (store, mem) = make_store();
    setup_members_and_scope_tables(&store);

    // Carol=owner, Bob=admin, Alice=member, Dave=member, Gary=guest
    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[
            CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["meta".into()],
                owner: "store".into(),
                body: json!({ "multi_user": true }),
            },
            CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: json!({
                    "enabled": true,
                    "members_table": "store_members",
                    "scope_acl_table": "scope_acls",
                    "scope_tag_prefix": "scope:",
                    "scope_node_id_prefix": "scope:",
                    "enforce_scope_acls": true,
                    "scope_acl_manage_party": { "human": "admin", "agent": null },
                    "tenancy": { "mode": "single_user", "owner": "human:carol" }
                }),
            },
            row_put("store_members", "human:carol", &[("principal", Text("human:carol".into())), ("role", Text("owner".into())), ("status", Text("active".into()))]),
            row_put("store_members", "human:bob", &[("principal", Text("human:bob".into())), ("role", Text("admin".into())), ("status", Text("active".into()))]),
            row_put("store_members", "human:alice", &[("principal", Text("human:alice".into())), ("role", Text("member".into())), ("status", Text("active".into()))]),
            row_put("store_members", "human:dave", &[("principal", Text("human:dave".into())), ("role", Text("member".into())), ("status", Text("active".into()))]),
            row_put("store_members", "human:gary", &[("principal", Text("human:gary".into())), ("role", Text("guest".into())), ("status", Text("active".into()))]),
            // Parent scope `eng`: Alice is explicit Admin; Gary has guest read_roles on `eng`.
            row_put("scope_acls", "eng", &[
                ("scope", Text("eng".into())),
                ("parent_scope_id", impromptu_store::SqlVal::Null),
                ("isolated", Bool(false)),
                ("read_roles", Json(json!(["guest", "member", "admin"]))),
                ("write_roles", Json(json!(["admin"]))),
                ("member_roles", Json(json!({ "human:alice": "admin" }))),
                ("deny_principals", Json(json!([]))),
                ("allow_principals", Json(json!([]))),
            ]),
            // Child scope `sub` under `eng`: read_roles=["member","admin"], write_roles=["admin"].
            row_put("scope_acls", "sub", &[
                ("scope", Text("sub".into())),
                ("parent_scope_id", Text("eng".into())),
                ("isolated", Bool(false)),
                ("read_roles", Json(json!(["member", "admin"]))),
                ("write_roles", Json(json!(["admin"]))),
                ("member_roles", Json(json!({}))),
                ("deny_principals", Json(json!([]))),
                ("allow_principals", Json(json!([]))),
            ]),
            // Isolated child scope `secret-sub` under `eng`: opts out of parent inheritance.
            row_put("scope_acls", "secret-sub", &[
                ("scope", Text("secret-sub".into())),
                ("parent_scope_id", Text("eng".into())),
                ("isolated", Bool(true)),
                ("read_roles", Json(json!(["member", "admin"]))),
                ("write_roles", Json(json!(["admin"]))),
                ("member_roles", Json(json!({ "human:dave": "member" }))),
                ("deny_principals", Json(json!([]))),
                ("allow_principals", Json(json!([]))),
            ]),
            CommitOp::PutNode {
                id: Some("doc:sub-1".into()),
                tags: vec!["scope:sub".into()],
                owner: "human:carol".into(),
                body: json!({ "text": "sub item" }),
            },
            CommitOp::PutNode {
                id: Some("doc:secret-1".into()),
                tags: vec!["scope:secret-sub".into()],
                owner: "human:carol".into(),
                body: json!({ "text": "secret sub item" }),
            },
        ],
    )
    .expect("seed");

    let authz = store.policy_engine().unwrap().read_authorizer();
    let policy_for = |principal: &str| SessionReadPolicy::Principal {
        bound: principal.into(),
        is_human: true,
        restricted_tables: Default::default(),
        multi_user: true,
        authorizer: Some(impromptu_store::ReadAuthorizerHandle::new(authz.clone())),
    };

    // 1. Alice (Admin on `eng`) inherits `Member` (capped!) on `sub` -> can read `doc:sub-1`, CANNOT write `scope:sub`.
    assert!(policy_for("human:alice")
        .execute_read(mem.as_ref(), StoreRead::Node { id: "doc:sub-1".into() })
        .is_ok());
    let alice_write_sub = commit_as(
        &store,
        "human:alice",
        CommitProvenance::Request,
        &[],
        &[CommitOp::PutNode {
            id: Some("doc:sub-2".into()),
            tags: vec!["scope:sub".into()],
            owner: "human:alice".into(),
            body: json!({ "text": "nope" }),
        }],
    );
    assert!(matches!(alice_write_sub, Err(CommitError::PermissionDenied(_))));

    // 2. Global Admin `human:bob` is ALSO capped at `Member` on child `sub` (no inherited Admin) -> CANNOT mutate `scope_acls` for `sub`.
    let bob_acl_sub = commit_as(
        &store,
        "human:bob",
        CommitProvenance::Request,
        &[],
        &[row_put("scope_acls", "sub", &[
            ("scope", Text("sub".into())),
            ("parent_scope_id", Text("eng".into())),
            ("isolated", Bool(false)),
            ("read_roles", Json(json!(["member", "admin"]))),
            ("write_roles", Json(json!(["member", "admin"]))),
            ("member_roles", Json(json!({}))),
            ("deny_principals", Json(json!([]))),
            ("allow_principals", Json(json!([]))),
        ])],
    );
    assert!(matches!(bob_acl_sub, Err(CommitError::PermissionDenied(_))));

    // Owner Carol CAN mutate `scope_acls` for `sub` (and grant Bob explicit Admin on `sub`).
    commit_as(
        &store,
        "human:carol",
        CommitProvenance::Directive,
        &[],
        &[row_put("scope_acls", "sub", &[
            ("scope", Text("sub".into())),
            ("parent_scope_id", Text("eng".into())),
            ("isolated", Bool(false)),
            ("read_roles", Json(json!(["member", "admin"]))),
            ("write_roles", Json(json!(["admin"]))),
            ("member_roles", Json(json!({ "human:bob": "admin" }))),
            ("deny_principals", Json(json!([]))),
            ("allow_principals", Json(json!([]))),
        ])],
    )
    .expect("owner grant bob admin on sub");
    // Now Bob (explicit Admin on `sub`) CAN write `scope:sub`!
    commit_as(
        &store,
        "human:bob",
        CommitProvenance::Request,
        &[],
        &[CommitOp::PutNode {
            id: Some("doc:sub-2".into()),
            tags: vec!["scope:sub".into()],
            owner: "human:bob".into(),
            body: json!({ "text": "allowed" }),
        }],
    )
    .expect("explicit child admin can write");

    // 3. Guest Gary NEVER inherits onto `sub` even though `eng` allows guests!
    assert!(policy_for("human:gary")
        .execute_read(mem.as_ref(), StoreRead::Node { id: "doc:sub-1".into() })
        .is_err());

    // 4. Isolated `secret-sub`: Alice (parent admin) & Bob (global admin) are DENIED; Dave (explicit member) & Carol (owner) ALLOWED.
    assert!(policy_for("human:alice")
        .execute_read(mem.as_ref(), StoreRead::Node { id: "doc:secret-1".into() })
        .is_err());
    assert!(policy_for("human:bob")
        .execute_read(mem.as_ref(), StoreRead::Node { id: "doc:secret-1".into() })
        .is_err());
    assert!(policy_for("human:dave")
        .execute_read(mem.as_ref(), StoreRead::Node { id: "doc:secret-1".into() })
        .is_ok());
    assert!(policy_for("human:carol")
        .execute_read(mem.as_ref(), StoreRead::Node { id: "doc:secret-1".into() })
        .is_ok());
}

#[test]
fn party_thresholds_and_sender_assignee_isolation() {
    use impromptu_store::SqlVal::Text;
    let (store, mem) = make_store();
    setup_members_and_scope_tables(&store);

    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[
            CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["meta".into()],
                owner: "store".into(),
                body: json!({ "multi_user": true }),
            },
            CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: json!({
                    "enabled": true,
                    "members_table": "store_members",
                    "tenancy": { "mode": "single_user", "owner": "human:carol" },
                    "table_rules": {
                        "store_members": {
                            "write_party": { "human": "admin", "agent": null }
                        }
                    },
                    "node_kind_rules": {
                        "inbox": {
                            "sender_and_assignee_only": true,
                            "assignee_field": "target_agent",
                            "read_party": { "human": "member", "agent": "agent" },
                            "write_party": { "human": "guest", "agent": "agent" }
                        }
                    }
                }),
            },
            row_put("store_members", "human:carol", &[("principal", Text("human:carol".into())), ("role", Text("owner".into())), ("status", Text("active".into()))]),
            row_put("store_members", "human:bob", &[("principal", Text("human:bob".into())), ("role", Text("admin".into())), ("status", Text("active".into()))]),
            row_put("store_members", "human:alice", &[("principal", Text("human:alice".into())), ("role", Text("member".into())), ("status", Text("active".into()))]),
            CommitOp::PutNode {
                id: Some("inbox:1".into()),
                tags: vec!["inbox".into()],
                owner: "human:alice".into(),
                body: json!({ "target_agent": "agent:carol--w1", "prompt": "secret dm" }),
            },
        ],
    )
    .expect("seed");

    // Agent owned by Owner Carol is STILL blocked from `store_members` (`agent: null`).
    let agent_sm = commit_as(
        &store,
        "agent:carol--lead",
        CommitProvenance::Request,
        &[],
        &[row_put("store_members", "human:eve", &[("principal", Text("human:eve".into())), ("role", Text("member".into())), ("status", Text("active".into()))])],
    );
    assert!(matches!(agent_sm, Err(CommitError::PermissionDenied(_))));

    // Human Admin Bob IS allowed (`human: "admin"`).
    commit_as(
        &store,
        "human:bob",
        CommitProvenance::Request,
        &[],
        &[row_put("store_members", "human:eve", &[("principal", Text("human:eve".into())), ("role", Text("member".into())), ("status", Text("active".into()))])],
    )
    .expect("human admin allowed");

    // `inbox:1`: sender `human:alice` and assignee `agent:carol--w1` can read; `human:bob` (not sender/assignee) cannot!
    let authz = store.policy_engine().unwrap().read_authorizer();
    let policy_for = |principal: &str, is_human: bool| SessionReadPolicy::Principal {
        bound: principal.into(),
        is_human,
        restricted_tables: Default::default(),
        multi_user: true,
        authorizer: Some(impromptu_store::ReadAuthorizerHandle::new(authz.clone())),
    };
    assert!(policy_for("human:alice", true)
        .execute_read(mem.as_ref(), StoreRead::Node { id: "inbox:1".into() })
        .is_ok());
    assert!(policy_for("agent:carol--w1", false)
        .execute_read(mem.as_ref(), StoreRead::Node { id: "inbox:1".into() })
        .is_ok());
    assert!(policy_for("human:bob", true)
        .execute_read(mem.as_ref(), StoreRead::Node { id: "inbox:1".into() })
        .is_err());
}

#[test]
fn uniform_no_existence_oracle_on_reads_and_preconditions() {
    use impromptu_store::SqlVal::{Bool, Json, Text};
    let (store, mem) = make_store();
    setup_members_and_scope_tables(&store);

    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[
            CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["meta".into()],
                owner: "store".into(),
                body: json!({ "multi_user": true }),
            },
            CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: json!({
                    "enabled": true,
                    "members_table": "store_members",
                    "scope_acl_table": "scope_acls",
                    "scope_tag_prefix": "scope:",
                    "scope_node_id_prefix": "secret:",
                    "enforce_scope_acls": true,
                    "tenancy": { "mode": "single_user", "owner": "human:carol" }
                }),
            },
            row_put("store_members", "human:carol", &[("principal", Text("human:carol".into())), ("role", Text("owner".into())), ("status", Text("active".into()))]),
            row_put("store_members", "human:alice", &[("principal", Text("human:alice".into())), ("role", Text("member".into())), ("status", Text("active".into()))]),
            row_put("scope_acls", "vault", &[
                ("scope", Text("vault".into())),
                ("parent_scope_id", impromptu_store::SqlVal::Null),
                ("isolated", Bool(true)),
                ("read_roles", Json(json!(["owner"]))),
                ("write_roles", Json(json!(["owner"]))),
                ("member_roles", Json(json!({}))),
                ("deny_principals", Json(json!([]))),
                ("allow_principals", Json(json!([]))),
            ]),
            CommitOp::PutNode {
                id: Some("secret:vault".into()),
                tags: vec!["scope:vault".into()],
                owner: "human:carol".into(),
                body: json!({ "key": "top-secret" }),
            },
            CommitOp::PutNode {
                id: Some("priv:1".into()),
                tags: vec!["visibility:private".into()],
                owner: "human:carol".into(),
                body: json!({ "note": "carol private" }),
            },
        ],
    )
    .expect("seed");

    let authz = store.policy_engine().unwrap().read_authorizer();
    let alice_pol = SessionReadPolicy::Principal {
        bound: "human:alice".into(),
        is_human: true,
        restricted_tables: Default::default(),
        multi_user: true,
        authorizer: Some(impromptu_store::ReadAuthorizerHandle::new(authz)),
    };

    // 1. Present unauthorized `secret:vault` vs absent `secret:vault-nonexistent`: identical Forbidden error!
    let r_present = alice_pol
        .execute_read(mem.as_ref(), StoreRead::Node { id: "secret:vault".into() })
        .unwrap_err();
    let r_absent = alice_pol
        .execute_read(mem.as_ref(), StoreRead::Node { id: "secret:vault-missing".into() })
        .unwrap_err();
    let r_priv = alice_pol
        .execute_read(mem.as_ref(), StoreRead::Node { id: "priv:1".into() })
        .unwrap_err();
    assert_eq!(r_present.code, -32001);
    assert_eq!(r_absent.code, -32001);
    assert_eq!(r_priv.code, -32001);
    assert_eq!(r_present.message, OPAQUE_PERMISSION_DENIED);
    assert_eq!(r_absent.message, OPAQUE_PERMISSION_DENIED);
    assert_eq!(r_priv.message, OPAQUE_PERMISSION_DENIED);

    // 2. Authorized absent node `task:missing` still returns Ok(Node(None)).
    let r_open_absent = alice_pol
        .execute_read(mem.as_ref(), StoreRead::Node { id: "task:missing".into() })
        .expect("authorized absent node");
    assert!(matches!(r_open_absent, StoreReadResult::Node(None)));

    // 3. Commit preconditions probing `secret:vault` (wrong & right versions), `secret:vault-missing`, and `priv:1`:
    // ALL return CommitError::PermissionDenied(OPAQUE_PERMISSION_DENIED) — zero PreconditionFailed leak!
    for (id, ver) in [("secret:vault", 1), ("secret:vault", 99), ("secret:vault-missing", 1), ("priv:1", 99)] {
        let err = commit_as(
            &store,
            "human:alice",
            CommitProvenance::Request,
            &[Precondition::NodeVersion { id: id.into(), expected: ver }],
            &[],
        )
        .unwrap_err();
        assert_eq!(
            err,
            CommitError::PermissionDenied(OPAQUE_PERMISSION_DENIED.to_string()),
            "expected opaque PermissionDenied for ({id}, {ver}), got {err:?}"
        );
    }
}

#[test]
fn new_node_and_edge_policy_rules_enforced() {
    let (store, _mem) = make_store();
    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[
            CommitOp::PutNode {
                id: Some(POLICY_NODE_RULES.into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: json!({
                    "rules": [
                        {
                            "selector": {
                                "kinds": ["approval_doc"],
                                "require_tags": ["guarded"]
                            },
                            "human_only_tag_values": ["status:approved", "approval:"],
                            "monotonic_max_fields": ["approval_count"],
                            "max_body_bytes": 256,
                            "forbid_proto_keys": true
                        }
                    ]
                }),
            },
            CommitOp::PutNode {
                id: Some(POLICY_EDGE_RULES.into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: json!({
                    "rules": {
                        "links_to": {
                            "forbid_dst_prefixes_when_src_tags": {
                                "role:guest": ["policy:", "secret:"]
                            }
                        }
                    }
                }),
            },
            CommitOp::PutNode {
                id: Some("appr:1".into()),
                tags: vec!["approval_doc".into(), "guarded".into()],
                owner: "human:carol".into(),
                body: json!({ "approval_count": 2 }),
            },
            CommitOp::PutNode {
                id: Some("guest:1".into()),
                tags: vec!["role:guest".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
        ],
    )
    .expect("seed");

    // Non-human cannot add `status:approved` or `approval:yes`
    let e_tag = commit_as(
        &store,
        "agent:w1",
        CommitProvenance::Request,
        &[],
        &[CommitOp::AddTags { id: "appr:1".into(), actor: OMITTED_ACTOR.into(), tags: vec!["approval:yes".into()] }],
    );
    assert!(matches!(e_tag, Err(CommitError::PermissionDenied(_))));

    // Monotonic max cannot decrease (`2 -> 1`)
    let e_mono = commit_as(
        &store,
        "human:carol",
        CommitProvenance::Directive,
        &[],
        &[CommitOp::PatchNode { id: "appr:1".into(), actor: OMITTED_ACTOR.into(), patch: json!({ "approval_count": 1 }) }],
    );
    assert!(matches!(e_mono, Err(CommitError::Validation(_))));

    // Oversized body (> 256 bytes) rejected
    let big = "x".repeat(300);
    let e_big = commit_as(
        &store,
        "human:carol",
        CommitProvenance::Directive,
        &[],
        &[CommitOp::PatchNode { id: "appr:1".into(), actor: OMITTED_ACTOR.into(), patch: json!({ "approval_count": 3, "pad": big }) }],
    );
    assert!(matches!(e_big, Err(CommitError::Validation(_))));

    // Prototype pollution keys rejected
    let e_proto = commit_as(
        &store,
        "human:carol",
        CommitProvenance::Directive,
        &[],
        &[CommitOp::PatchNode { id: "appr:1".into(), actor: OMITTED_ACTOR.into(), patch: json!({ "nested": { "__proto__": true } }) }],
    );
    assert!(matches!(e_proto, Err(CommitError::Validation(_))));

    // Edge rule: guest source cannot link to `policy:*`
    let e_edge = commit_as(
        &store,
        "human:carol",
        CommitProvenance::Directive,
        &[],
        &[CommitOp::PutEdge {
            src: "guest:1".into(),
            dst: Handle::Node("policy:rbac".into()),
            kind: Some("links_to".into()),
            actor: OMITTED_ACTOR.into(),
        }],
    );
    assert!(matches!(e_edge, Err(CommitError::PermissionDenied(_))));
}

#[test]
fn deep_and_cyclic_scope_inheritance_is_bounded() {
    use impromptu_store::SqlVal::{Bool, Json, Text};
    let (store, mem) = make_store();
    setup_members_and_scope_tables(&store);

    let mut ops = vec![
        CommitOp::PutNode {
            id: Some(STORE_META_NODE_ID.into()),
            tags: vec!["meta".into()],
            owner: "store".into(),
            body: json!({ "multi_user": true }),
        },
        CommitOp::PutNode {
            id: Some(POLICY_RBAC.into()),
            tags: vec!["policy".into()],
            owner: "store".into(),
            body: json!({
                "enabled": true,
                "members_table": "store_members",
                "scope_acl_table": "scope_acls",
                "scope_tag_prefix": "scope:",
                "enforce_scope_acls": true,
                "tenancy": { "mode": "single_user", "owner": "human:carol" }
            }),
        },
        row_put("store_members", "human:carol", &[("principal", Text("human:carol".into())), ("role", Text("owner".into())), ("status", Text("active".into()))]),
        row_put("store_members", "human:alice", &[("principal", Text("human:alice".into())), ("role", Text("member".into())), ("status", Text("active".into()))]),
    ];

    // 18-hop chain s0 -> s1 -> ... -> s17 where ONLY s17 grants Alice (`member_roles`),
    // exceeding MAX_SCOPE_INHERITANCE_HOPS (16).
    for i in 0..=17 {
        let cur = format!("s{i}");
        let parent = if i < 17 {
            Text(format!("s{}", i + 1))
        } else {
            impromptu_store::SqlVal::Null
        };
        let mr = if i == 17 {
            json!({ "human:alice": "member" })
        } else {
            json!({})
        };
        ops.push(row_put("scope_acls", &cur, &[
            ("scope", Text(cur.clone())),
            ("parent_scope_id", parent),
            ("isolated", Bool(false)),
            ("read_roles", Json(json!(["member"]))),
            ("write_roles", Json(json!(["member"]))),
            ("member_roles", Json(mr)),
            ("deny_principals", Json(json!([]))),
            ("allow_principals", Json(json!([]))),
        ]));
    }
    // Cyclic scopes cyc-a <-> cyc-b
    ops.push(row_put("scope_acls", "cyc-a", &[
        ("scope", Text("cyc-a".into())),
        ("parent_scope_id", Text("cyc-b".into())),
        ("isolated", Bool(false)),
        ("read_roles", Json(json!(["member"]))),
        ("write_roles", Json(json!(["member"]))),
        ("member_roles", Json(json!({}))),
        ("deny_principals", Json(json!([]))),
        ("allow_principals", Json(json!([]))),
    ]));
    ops.push(row_put("scope_acls", "cyc-b", &[
        ("scope", Text("cyc-b".into())),
        ("parent_scope_id", Text("cyc-a".into())),
        ("isolated", Bool(false)),
        ("read_roles", Json(json!(["member"]))),
        ("write_roles", Json(json!(["member"]))),
        ("member_roles", Json(json!({}))),
        ("deny_principals", Json(json!([]))),
        ("allow_principals", Json(json!([]))),
    ]));
    ops.push(CommitOp::PutNode {
        id: Some("doc:deep".into()),
        tags: vec!["scope:s0".into()],
        owner: "human:carol".into(),
        body: json!({}),
    });
    ops.push(CommitOp::PutNode {
        id: Some("doc:cyc".into()),
        tags: vec!["scope:cyc-a".into()],
        owner: "human:carol".into(),
        body: json!({}),
    });
    commit_as(&store, "store", CommitProvenance::Directive, &[], &ops)
        .expect("seed");

    let authz = store.policy_engine().unwrap().read_authorizer();
    let alice_pol = SessionReadPolicy::Principal {
        bound: "human:alice".into(),
        is_human: true,
        restricted_tables: Default::default(),
        multi_user: true,
        authorizer: Some(impromptu_store::ReadAuthorizerHandle::new(authz)),
    };
    // Hop 17 exceeds MAX_SCOPE_INHERITANCE_HOPS (16), and cycle terminates deterministically -> both deny cleanly.
    assert!(alice_pol
        .execute_read(mem.as_ref(), StoreRead::Node { id: "doc:deep".into() })
        .is_err());
    assert!(alice_pol
        .execute_read(mem.as_ref(), StoreRead::Node { id: "doc:cyc".into() })
        .is_err());
}

struct FailingNodeReadBackend {
    inner: Arc<MemoryBackend>,
    fail_node_id: String,
}

impl impromptu_store::StoreBackend for FailingNodeReadBackend {
    fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<impromptu_store::CommitResult, CommitError> {
        self.inner.commit(preconditions, ops)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        if let StoreRead::Node { ref id } = req {
            if id == &self.fail_node_id {
                return Err(format!("injected node read failure for {id}"));
            }
        }
        self.inner.read(req)
    }

    fn subscribe(&self, handles: &[Handle]) -> impromptu_store::StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
        self.inner.subscribe_all()
    }
}

#[test]
fn check_backend_targeted_read_controller_revocation_and_error_propagation() {
    use impromptu_store::policy::{check_backend_targeted_read, PolicyRbacDoc};
    use impromptu_store::SqlVal::Text;

    let rbac: PolicyRbacDoc = serde_json::from_value(json!({
        "enabled": true,
        "members_table": "store_members",
        "revoked_tags": ["disabled", "custom:quarantined"],
        "enforce_scope_acls": false,
        "table_rules": {
            "owner_only_tbl": {
                "read_party": { "human": "owner", "agent": null }
            }
        }
    }))
    .expect("rbac doc");

    let (store, mem) = make_store();
    setup_members_and_scope_tables(&store);
    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[
            row_put(
                "store_members",
                "human:root",
                &[
                    ("principal", Text("human:root".into())),
                    ("role", Text("owner".into())),
                    ("status", Text("active".into())),
                ],
            ),
            row_put(
                "store_members",
                "human:alice",
                &[
                    ("principal", Text("human:alice".into())),
                    ("role", Text("member".into())),
                    ("status", Text("active".into())),
                ],
            ),
            CommitOp::PutNode {
                id: Some("doc:pub".into()),
                tags: vec!["doc".into()],
                owner: "human:root".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("doc:priv".into()),
                tags: vec!["doc".into(), "visibility:private".into()],
                owner: "human:root".into(),
                body: json!({}),
            },
        ],
    )
    .expect("seed");

    let pub_req = StoreRead::Node {
        id: "doc:pub".into(),
    };
    let priv_req = StoreRead::Node {
        id: "doc:priv".into(),
    };
    let owner_tbl_req = StoreRead::TableGet {
        table: "owner_only_tbl".into(),
        pk: Text("1".into()),
    };

    // Empty principal stays Ok(false); store principal stays Ok(true) even on private/human-only.
    for empty in ["", "   "] {
        assert_eq!(
            check_backend_targeted_read(mem.as_ref(), &rbac, empty, false, true, &pub_req),
            Ok(false)
        );
    }
    assert_eq!(
        check_backend_targeted_read(mem.as_ref(), &rbac, "store", false, true, &priv_req),
        Ok(true)
    );
    assert_eq!(
        check_backend_targeted_read(mem.as_ref(), &rbac, "store", false, true, &owner_tbl_req),
        Ok(true)
    );

    // Active controller allows canonical `--` handles (including mixed-case owner segment).
    for agent in ["agent:alice--w1", "agent:Alice--w1"] {
        assert_eq!(
            check_backend_targeted_read(mem.as_ref(), &rbac, agent, false, true, &pub_req),
            Ok(true),
            "{agent} with active controller"
        );
    }

    // Read errors on node:<p> and node:<ctrl> propagate instead of being swallowed.
    for (principal, fail_id) in [
        ("agent:alice--w1", "agent:alice--w1"),
        ("agent:alice--w1", "human:alice"),
        ("agent:Alice--w1", "human:alice"),
        ("human:alice", "human:alice"),
    ] {
        let failing = FailingNodeReadBackend {
            inner: Arc::clone(&mem),
            fail_node_id: fail_id.to_string(),
        };
        let err = check_backend_targeted_read(
            &failing,
            &rbac,
            principal,
            principal.starts_with("human:"),
            true,
            &pub_req,
        )
        .expect_err("node read failure must propagate");
        assert!(err.contains(fail_id), "unexpected error: {err}");
    }

    // Tagging node:human:alice with a revoked_tags entry revokes `--` agents even with an active row,
    // while legacy slash handle is not treated as controlled by human:alice.
    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[CommitOp::PutNode {
            id: Some("human:alice".into()),
            tags: vec!["human".into(), "custom:quarantined".into()],
            owner: "store".into(),
            body: json!({}),
        }],
    )
    .expect("tag controller");
    for agent in ["agent:alice--w1", "agent:Alice--w1"] {
        assert_eq!(
            check_backend_targeted_read(mem.as_ref(), &rbac, agent, false, true, &pub_req),
            Ok(false),
            "{agent} must be revoked when node:human:alice is tagged"
        );
    }
    assert_eq!(
        check_backend_targeted_read(mem.as_ref(), &rbac, "agent:alice/w1", false, true, &pub_req),
        Ok(true),
        "legacy slash handle must not inherit human:alice controller"
    );

    // Clear controller tag and verify suspended, revoked, guest, and unlisted controller rows.
    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[CommitOp::RemoveTags {
            id: "human:alice".into(),
            tags: vec!["custom:quarantined".into()],
            actor: OMITTED_ACTOR.into(),
        }],
    )
    .expect("untag controller");
    for (role, status) in [
        ("member", "suspended"),
        ("owner", "revoked"),
        ("guest", "active"),
    ] {
        commit_as(
            &store,
            "store",
            CommitProvenance::Directive,
            &[],
            &[row_put(
                "store_members",
                "human:alice",
                &[
                    ("principal", Text("human:alice".into())),
                    ("role", Text(role.into())),
                    ("status", Text(status.into())),
                ],
            )],
        )
        .expect("update alice");
        for agent in ["agent:alice--w1", "agent:Alice--w1"] {
            assert_eq!(
                check_backend_targeted_read(mem.as_ref(), &rbac, agent, false, false, &pub_req),
                Ok(false),
                "{agent} with {role}/{status}"
            );
        }
        assert_eq!(
            check_backend_targeted_read(
                mem.as_ref(),
                &rbac,
                "agent:alice/w1",
                false,
                false,
                &pub_req
            ),
            Ok(true),
            "legacy slash handle with {role}/{status}"
        );
    }

    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[CommitOp::TableDelete {
            table: "store_members".into(),
            pk: Text("human:alice".into()),
            actor: OMITTED_ACTOR.into(),
            silent: false,
        }],
    )
    .expect("delete alice");
    for agent in ["agent:alice--w1", "agent:Alice--w1"] {
        assert_eq!(
            check_backend_targeted_read(mem.as_ref(), &rbac, agent, false, false, &pub_req),
            Ok(false),
            "{agent} with unlisted controller"
        );
    }
    assert_eq!(
        check_backend_targeted_read(mem.as_ref(), &rbac, "agent:alice/w1", false, false, &pub_req),
        Ok(true),
        "legacy slash handle with unlisted human:alice"
    );
}

fn read_ctx(principal: &str, is_human: bool) -> impromptu_store::ReadAuthContext {
    impromptu_store::ReadAuthContext {
        principal: principal.to_string(),
        is_human,
        multi_user: true,
    }
}

fn member_row(principal: &str, role: &str) -> CommitOp {
    use impromptu_store::SqlVal::Text;
    row_put(
        "store_members",
        principal,
        &[
            ("principal", Text(principal.into())),
            ("role", Text(role.into())),
            ("status", Text("active".into())),
        ],
    )
}

fn scope_acl_row(
    scope: &str,
    parent: Option<&str>,
    isolated: bool,
    read_roles: serde_json::Value,
    deny_principals: serde_json::Value,
) -> CommitOp {
    use impromptu_store::SqlVal::{Bool, Json, Null, Text};
    row_put(
        "scope_acls",
        scope,
        &[
            ("scope", Text(scope.into())),
            ("parent_scope_id", parent.map_or(Null, |p| Text(p.into()))),
            ("isolated", Bool(isolated)),
            ("read_roles", Json(read_roles)),
            ("write_roles", Json(json!(["admin"]))),
            ("member_roles", Json(json!({}))),
            ("deny_principals", Json(deny_principals)),
            ("allow_principals", Json(json!([]))),
        ],
    )
}

#[test]
fn sync_reads_fail_closed_on_errors_and_unexpected_variants() {
    use impromptu_store::policy::{
        eval_scope_access_sync, PolicyRbacDoc, PolicyRole, ScopeOpKind, ScopeSubject,
    };
    use impromptu_store::{StoreBackend, StoreReadFn};
    use std::cell::Cell;

    let (store, mem) = make_store();
    setup_members_and_scope_tables(&store);

    let rbac_json = json!({
        "enabled": true,
        "members_table": "store_members",
        "scope_acl_table": "scope_acls",
        "scope_acl_node_prefix": "scope_acl:",
        "scope_tag_prefix": "scope:",
        "scope_node_id_prefix": "scope:",
        "scope_parent_edge_kind": "parent_scope",
        "enforce_scope_acls": true,
        "tenancy": { "mode": "single_user", "owner": "human:carol" }
    });
    let rbac: PolicyRbacDoc = serde_json::from_value(rbac_json.clone()).expect("rbac doc");

    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[
            CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["meta".into()],
                owner: "store".into(),
                body: json!({ "multi_user": true }),
            },
            CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: rbac_json,
            },
            member_row("human:carol", "owner"),
            member_row("human:alice", "member"),
            scope_acl_row("eng", None, false, json!(["member", "admin"]), json!([])),
            scope_acl_row("closed-root", None, false, json!(["owner"]), json!([])),
            // Isolation lives strictly on the scope node `scope:iso-child`.
            scope_acl_row("iso-child", Some("eng"), false, json!(["member"]), json!([])),
            CommitOp::PutNode {
                id: Some("scope:iso-child".into()),
                tags: vec!["isolated".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            // Parent lives strictly on the scope node `scope:node-parent-child`.
            scope_acl_row("node-parent-child", None, false, json!(["member"]), json!([])),
            CommitOp::PutNode {
                id: Some("scope:node-parent-child".into()),
                tags: vec!["scope".into()],
                owner: "human:carol".into(),
                body: json!({ "parent_scope_id": "closed-root" }),
            },
            // Parent lives strictly on the `parent_scope` edge from `scope:edge-child`.
            scope_acl_row("edge-child", None, false, json!(["member"]), json!([])),
            CommitOp::PutNode {
                id: Some("scope:edge-child".into()),
                tags: vec!["scope".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("closed-root".into()),
                tags: vec!["scope".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutEdge {
                src: "scope:edge-child".into(),
                dst: Handle::Node("closed-root".into()),
                kind: Some("parent_scope".into()),
                actor: OMITTED_ACTOR.into(),
            },
            // ACL lives strictly on node `scope_acl:acl-only` (no `scope_acls` table row).
            CommitOp::PutNode {
                id: Some("scope_acl:acl-only".into()),
                tags: vec!["acl".into()],
                owner: "human:carol".into(),
                body: json!({ "read_roles": ["owner"], "write_roles": ["owner"] }),
            },
            CommitOp::PutNode {
                id: Some("doc:closed".into()),
                tags: vec!["scope:closed-root".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("doc:acl-only".into()),
                tags: vec!["scope:acl-only".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("doc:iso".into()),
                tags: vec!["scope:iso-child".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("doc:node-parent".into()),
                tags: vec!["scope:node-parent-child".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("doc:edge-parent".into()),
                tags: vec!["scope:edge-child".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("priv:1".into()),
                tags: vec!["visibility:private".into()],
                owner: "human:carol".into(),
                body: json!({ "note": "hidden" }),
            },
        ],
    )
    .expect("seed");

    let authz = store.policy_engine().unwrap().read_authorizer();
    let alice = read_ctx("human:alice", true);
    let carol = read_ctx("human:carol", true);
    let base_read = |req: StoreRead| mem.read(req);
    let base_rf: &StoreReadFn<'_> = &base_read;

    // Baseline: every guarded target denies Alice without faults; Carol reads `doc:acl-only`.
    for id in [
        "doc:closed",
        "doc:acl-only",
        "doc:iso",
        "doc:node-parent",
        "doc:edge-parent",
        "priv:1",
    ] {
        assert_eq!(
            authz.can_read_target(&alice, &StoreRead::Node { id: id.into() }, base_rf),
            Ok(false),
            "baseline deny for {id}"
        );
    }
    assert_eq!(
        authz.can_read_target(&carol, &StoreRead::Node { id: "doc:acl-only".into() }, base_rf),
        Ok(true)
    );

    // 1. `scope_acl_table`: real Err and unexpected variant fail closed; missing-table breaks
    //    after the first candidate and falls through to `scope_acl_node_prefix`.
    for (label, fault, expect_substr) in [
        ("err", Err("injected table error".to_string()), "injected table error"),
        (
            "perm_denied_missing",
            Err("permission denied: unknown table 'scope_acls'".to_string()),
            "permission denied",
        ),
        ("unexpected", Ok(StoreReadResult::HeadSeq(7)), "unexpected TableGet result"),
    ] {
        let stub = |req: StoreRead| match req {
            StoreRead::TableGet { ref table, .. } if table == "scope_acls" => fault.clone(),
            other => mem.read(other),
        };
        let err = authz
            .can_read_target(&alice, &StoreRead::Node { id: "doc:closed".into() }, &stub)
            .expect_err(label);
        assert!(err.contains(expect_substr), "{label}: got {err}");
    }

    let alice_subj = ScopeSubject {
        principal: "human:alice",
        controller: None,
        is_human: true,
        role: PolicyRole::Member,
    };
    for missing_msg in [
        "unknown table 'scope_acls'",
        "table 'scope_acls' is not registered; call ensure_table first",
    ] {
        let table_gets = Cell::new(0usize);
        let stub = |req: StoreRead| match req {
            StoreRead::TableGet { ref table, .. } if table == "scope_acls" => {
                table_gets.set(table_gets.get() + 1);
                Err(missing_msg.to_string())
            }
            other => mem.read(other),
        };
        // `scope:acl-only` has two lookup candidates (`scope:acl-only`, `acl-only`);
        // missing-table must break on the first and still enforce `scope_acl:acl-only`.
        let eval = eval_scope_access_sync(&rbac, alice_subj, "scope:acl-only", ScopeOpKind::Read, &stub)
            .expect(missing_msg);
        assert_eq!(table_gets.get(), 1, "{missing_msg} must break candidate loop");
        assert!(!eval.allowed, "{missing_msg} must fall through to ACL node");
    }

    // 2 & 3. `scope_acl_node_prefix` and scope nodes (`isolated` / `parent`) fail closed.
    for (target_doc, fail_node_id) in [
        ("doc:acl-only", "scope_acl:acl-only"),
        ("doc:iso", "iso-child"),
        ("doc:iso", "scope:iso-child"),
        ("doc:node-parent", "scope:node-parent-child"),
    ] {
        for (label, fault, expect_substr) in [
            ("err", Err(format!("boom:{fail_node_id}")), "boom:"),
            ("unexpected", Ok(StoreReadResult::HeadSeq(7)), "unexpected Node result"),
        ] {
            let stub = |req: StoreRead| match req {
                StoreRead::Node { ref id } if id == fail_node_id => fault.clone(),
                other => mem.read(other),
            };
            let err = authz
                .can_read_target(&alice, &StoreRead::Node { id: target_doc.into() }, &stub)
                .unwrap_err();
            assert!(err.contains(expect_substr), "{target_doc}/{fail_node_id}/{label}: {err}");
        }
    }

    // Deleted ACL node returned directly by a reader is still treated as absent.
    let mut deleted_acl = store.node_get("scope_acl:acl-only").unwrap().unwrap();
    deleted_acl.deleted = true;
    let del_acl_stub = |req: StoreRead| match req {
        StoreRead::Node { ref id } if id == "scope_acl:acl-only" => {
            Ok(StoreReadResult::Node(Some(deleted_acl.clone())))
        }
        other => mem.read(other),
    };
    assert_eq!(
        authz.can_read_target(&alice, &StoreRead::Node { id: "doc:acl-only".into() }, &del_acl_stub),
        Ok(true)
    );

    // 4. `scope_parent_edge_kind` edges read fails closed (never drops `parent`).
    for (label, fault, expect_substr) in [
        ("err", Err("injected edge error".to_string()), "injected edge error"),
        ("unexpected", Ok(StoreReadResult::HeadSeq(7)), "unexpected Edges result"),
    ] {
        let stub = |req: StoreRead| match req {
            StoreRead::Edges { ref src, ref kind, .. }
                if src.as_deref() == Some("scope:edge-child")
                    && kind.as_deref() == Some("parent_scope") =>
            {
                fault.clone()
            }
            other => mem.read(other),
        };
        let err = authz
            .can_read_target(&alice, &StoreRead::Node { id: "doc:edge-parent".into() }, &stub)
            .expect_err(label);
        assert!(err.contains(expect_substr), "{label}: got {err}");
    }

    // 5. Target node read fails closed via `Node`, `Edges` (src and dst), and `Snapshot`.
    let target_reqs = [
        ("node", StoreRead::Node { id: "priv:1".into() }),
        (
            "edges_src",
            StoreRead::Edges { src: Some("priv:1".into()), dst: None, kind: None },
        ),
        (
            "edges_dst",
            StoreRead::Edges { src: None, dst: Some("node:priv:1".into()), kind: None },
        ),
        (
            "snapshot_node",
            StoreRead::Snapshot {
                reads: vec![StoreRead::HeadSeq, StoreRead::Node { id: "priv:1".into() }],
            },
        ),
        (
            "snapshot_edges",
            StoreRead::Snapshot {
                reads: vec![StoreRead::Edges {
                    src: Some("priv:1".into()),
                    dst: None,
                    kind: None,
                }],
            },
        ),
    ];
    for (req_label, req) in &target_reqs {
        for (fault_label, fault, expect_substr) in [
            ("err", Err("injected target error".to_string()), "injected target error"),
            ("unexpected", Ok(StoreReadResult::HeadSeq(7)), "unexpected Node result"),
        ] {
            let stub = |r: StoreRead| match r {
                StoreRead::Node { ref id } if id == "priv:1" => fault.clone(),
                other => mem.read(other),
            };
            let err = authz.can_read_target(&alice, req, &stub).unwrap_err();
            assert!(err.contains(expect_substr), "{req_label}/{fault_label}: got {err}");
        }
    }
}

#[test]
fn targeted_read_single_node_lookup_invalid_ids_and_owner_scope_eval() {
    use impromptu_store::policy::{check_backend_targeted_read, PolicyRbacDoc};
    use impromptu_store::StoreBackend;
    use std::cell::RefCell;

    let (store, mem) = make_store();
    setup_members_and_scope_tables(&store);

    let rbac_json = json!({
        "enabled": true,
        "members_table": "store_members",
        "scope_acl_table": "scope_acls",
        "scope_tag_prefix": "scope:",
        "scope_node_id_prefix": "scope:",
        "enforce_scope_acls": true,
        "guest_allow_read_own_node": true,
        "tenancy": { "mode": "single_user", "owner": "human:carol" }
    });

    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[
            CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["meta".into()],
                owner: "store".into(),
                body: json!({ "multi_user": true }),
            },
            CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: rbac_json,
            },
            member_row("human:carol", "owner"),
            member_row("human:alice", "member"),
            member_row("human:gary", "guest"),
            scope_acl_row("eng", None, false, json!(["member", "admin"]), json!([])),
            scope_acl_row(
                "owner-denied",
                None,
                false,
                json!(["member", "admin", "owner"]),
                json!(["human:carol"]),
            ),
            CommitOp::PutNode {
                id: Some("doc:pub".into()),
                tags: vec!["doc".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("doc:scoped".into()),
                tags: vec!["scope:eng".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("doc:owner-denied".into()),
                tags: vec!["scope:owner-denied".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("doc:owner-only".into()),
                tags: vec!["visibility:owner_only".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("doc:alice-priv".into()),
                tags: vec!["visibility:private".into()],
                owner: "human:alice".into(),
                body: json!({}),
            },
        ],
    )
    .expect("seed");

    let authz = store.policy_engine().unwrap().read_authorizer();
    let carol = read_ctx("human:carol", true);
    let alice = read_ctx("human:alice", true);
    let gary = read_ctx("human:gary", true);
    let base_read = |req: StoreRead| mem.read(req);
    // Warm policy bundle cache before counting target reads.
    assert_eq!(authz.can_read_target(&alice, &StoreRead::HeadSeq, &base_read), Ok(true));

    let count_target = |ctx: &impromptu_store::ReadAuthContext, req: &StoreRead| {
        let counts = RefCell::new(BTreeMap::<String, usize>::new());
        let counting = |r: StoreRead| {
            if let StoreRead::Node { ref id } = r {
                *counts.borrow_mut().entry(id.clone()).or_insert(0) += 1;
            }
            mem.read(r)
        };
        let res = authz.can_read_target(ctx, req, &counting);
        (res, counts.into_inner())
    };

    // Single `StoreRead::Node` per target ID on `Node` and `Edges`.
    for (req, watched) in [
        (StoreRead::Node { id: "doc:pub".into() }, vec!["doc:pub"]),
        (StoreRead::Node { id: "doc:scoped".into() }, vec!["doc:scoped"]),
        (StoreRead::Node { id: "doc:missing".into() }, vec!["doc:missing"]),
        (
            StoreRead::Edges { src: Some("doc:scoped".into()), dst: None, kind: None },
            vec!["doc:scoped"],
        ),
        (
            StoreRead::Edges { src: None, dst: Some("node:doc:scoped".into()), kind: None },
            vec!["doc:scoped"],
        ),
        (
            StoreRead::Edges {
                src: Some("doc:pub".into()),
                dst: Some("node:doc:pub".into()),
                kind: None,
            },
            vec!["doc:pub"],
        ),
        (
            StoreRead::Edges {
                src: Some("doc:pub".into()),
                dst: Some("role:lead".into()),
                kind: None,
            },
            vec!["doc:pub", "role:lead"],
        ),
    ] {
        let (res, counts) = count_target(&alice, &req);
        assert_eq!(res, Ok(true), "{req:?}");
        for id in watched {
            assert_eq!(counts.get(id).copied().unwrap_or(0), 1, "{req:?} count for {id}: {counts:?}");
        }
    }
    let (prefixed_res, prefixed_counts) =
        count_target(&alice, &StoreRead::Node { id: "node:doc:pub".into() });
    assert_eq!(prefixed_res, Ok(true));
    assert_eq!(
        prefixed_counts.get("doc:pub").copied().unwrap_or(0)
            + prefixed_counts.get("node:doc:pub").copied().unwrap_or(0),
        1,
        "unexpected reads: {prefixed_counts:?}"
    );

    // Non-node handle `role:lead` works cleanly on `Edges` for Member and denies Guest.
    let role_req = StoreRead::Edges { src: None, dst: Some("role:lead".into()), kind: None };
    let (gary_role, gary_role_counts) = count_target(&gary, &role_req);
    assert_eq!(gary_role, Ok(false));
    assert_eq!(gary_role_counts.get("role:lead").copied().unwrap_or(0), 1);
    let alice_pol = SessionReadPolicy::Principal {
        bound: "human:alice".into(),
        is_human: true,
        restricted_tables: Default::default(),
        multi_user: true,
        authorizer: Some(impromptu_store::ReadAuthorizerHandle::new(authz.clone())),
    };
    assert!(matches!(
        alice_pol.execute_read(mem.as_ref(), role_req).expect("role:lead edges"),
        StoreReadResult::Edges(_)
    ));

    // Invalid IDs failing `validate_id` never issue `StoreRead::Node`.
    let overlong = "x".repeat(257);
    for bad in ["bad id", "https://x", "node:bad id", "bad\nid", overlong.as_str()] {
        for req in [
            StoreRead::Node { id: bad.into() },
            StoreRead::Edges { src: None, dst: Some(bad.into()), kind: None },
        ] {
            for ctx in [&alice, &carol] {
                let (res, counts) = count_target(ctx, &req);
                assert_eq!(res, Ok(true), "{}/{req:?}", ctx.principal);
                assert!(counts.is_empty(), "{}/{req:?} called Node read: {counts:?}", ctx.principal);
            }
            let (res, counts) = count_target(&gary, &req);
            assert_eq!(res, Ok(false), "guest/{req:?}");
            assert!(counts.is_empty(), "guest/{req:?} called Node read: {counts:?}");
        }
        // Downstream backend validation runs for non-Guest (InvalidParams, not InternalError).
        let err = alice_pol
            .execute_read(mem.as_ref(), StoreRead::Node { id: bad.into() })
            .expect_err("downstream validation must reject invalid id");
        assert_eq!(err.code, -32602, "{bad}: got {err:?}");
    }

    // Invalid-ID `Guest` target matching `principal` honors `guest_allow_read_own_node` without reading.
    let bad_guest = read_ctx("human:bad id", true);
    let bad_own_req = StoreRead::Node { id: "human:bad id".into() };
    let (own_res, own_counts) = count_target(&bad_guest, &bad_own_req);
    assert_eq!(own_res, Ok(true));
    assert!(own_counts.is_empty(), "unexpected Node read: {own_counts:?}");
    let no_own_rbac: PolicyRbacDoc = serde_json::from_value(json!({
        "enabled": true,
        "members_table": "store_members",
        "guest_allow_read_own_node": false
    }))
    .expect("no-own rbac");
    assert_eq!(
        check_backend_targeted_read(mem.as_ref(), &no_own_rbac, "human:bad id", true, true, &bad_own_req),
        Ok(false)
    );

    // `Owner` still runs `eval_scope_access_sync` on `node_scopes` (matching `can_read_node`).
    let denied_node = store.node_get("doc:owner-denied").unwrap().unwrap();
    assert_eq!(authz.can_read_node(&carol, &denied_node, Some(&base_read)), Ok(false));
    assert_eq!(
        authz.can_read_target(&carol, &StoreRead::Node { id: "doc:owner-denied".into() }, &base_read),
        Ok(false)
    );
    assert_eq!(
        authz.can_read_target(
            &carol,
            &StoreRead::Edges { src: Some("doc:owner-denied".into()), dst: None, kind: None },
            &base_read,
        ),
        Ok(false)
    );
    let fail_eng_acl = |req: StoreRead| match req {
        StoreRead::TableGet { ref table, .. } if table == "scope_acls" => {
            Err("owner scope acl boom".to_string())
        }
        other => mem.read(other),
    };
    assert_eq!(
        authz.can_read_target(&carol, &StoreRead::Node { id: "doc:scoped".into() }, &fail_eng_acl),
        Err("owner scope acl boom".to_string())
    );
    assert_eq!(
        authz.can_read_target(&carol, &StoreRead::Node { id: "doc:scoped".into() }, &base_read),
        Ok(true)
    );
    assert_eq!(
        authz.can_read_target(&carol, &StoreRead::Node { id: "doc:owner-only".into() }, &base_read),
        Ok(true)
    );
    assert_eq!(
        authz.can_read_target(&alice, &StoreRead::Node { id: "doc:owner-only".into() }, &base_read),
        Ok(false)
    );
    assert_eq!(
        authz.can_read_target(&carol, &StoreRead::Node { id: "doc:alice-priv".into() }, &base_read),
        Ok(false)
    );
}

#[test]
fn guest_targeted_read_parity_and_uniform_denial() {
    use impromptu_store::policy::{check_backend_targeted_read, PolicyRbacDoc};
    use impromptu_store::StoreBackend;

    let (store, mem) = make_store();
    setup_members_and_scope_tables(&store);

    let rbac_json = json!({
        "enabled": true,
        "members_table": "store_members",
        "scope_acl_table": "scope_acls",
        "scope_tag_prefix": "scope:",
        "scope_node_id_prefix": "secret:",
        "enforce_scope_acls": true,
        "guest_allow_read_own_node": true,
        "guest_read_allow_tags": ["public"],
        "node_id_prefix_rules": {
            "state:human:": {
                "min_read_role": "member",
                "min_write_role": "member",
                "self_owned_human_allowed": true
            }
        },
        "tenancy": { "mode": "single_user", "owner": "human:carol" }
    });

    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[
            CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["meta".into()],
                owner: "store".into(),
                body: json!({ "multi_user": true }),
            },
            CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: rbac_json.clone(),
            },
            member_row("human:carol", "owner"),
            member_row("human:gary", "guest"),
            scope_acl_row("eng", None, false, json!(["guest", "member", "admin"]), json!([])),
            scope_acl_row("ops", None, false, json!(["member", "admin"]), json!([])),
            scope_acl_row("vault", None, true, json!(["owner"]), json!([])),
            CommitOp::PutNode {
                id: Some("msg-eng".into()),
                tags: vec!["scope:eng".into()],
                owner: "human:carol".into(),
                body: json!({ "text": "hello" }),
            },
            CommitOp::PutNode {
                id: Some("msg-public".into()),
                tags: vec!["public".into()],
                owner: "human:carol".into(),
                body: json!({ "text": "announcement" }),
            },
            CommitOp::PutNode {
                id: Some("msg-guest-owned".into()),
                tags: vec!["note".into()],
                owner: "human:gary".into(),
                body: json!({ "text": "mine" }),
            },
            CommitOp::PutNode {
                id: Some("msg-ops".into()),
                tags: vec!["scope:ops".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("msg-ops-public-owned".into()),
                tags: vec!["scope:ops".into(), "public".into()],
                owner: "human:gary".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("msg-dual".into()),
                tags: vec!["scope:eng".into(), "scope:ops".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("msg-foreign".into()),
                tags: vec!["note".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("msg-deleted".into()),
                tags: vec!["public".into(), "scope:eng".into()],
                owner: "human:gary".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("secret:vault".into()),
                tags: vec!["scope:vault".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("state:human:gary:ui.prefs".into()),
                tags: vec!["state".into()],
                owner: "human:gary".into(),
                body: json!({ "theme": "dark" }),
            },
        ],
    )
    .expect("seed");
    commit_as(
        &store,
        "human:carol",
        CommitProvenance::Directive,
        &[],
        &[CommitOp::DeleteNode { id: "msg-deleted".into(), actor: OMITTED_ACTOR.into() }],
    )
    .expect("delete msg-deleted");

    let authz = store.policy_engine().unwrap().read_authorizer();
    let gary = read_ctx("human:gary", true);
    let base_read = |req: StoreRead| mem.read(req);
    let gary_pol = SessionReadPolicy::Principal {
        bound: "human:gary".into(),
        is_human: true,
        restricted_tables: Default::default(),
        multi_user: true,
        authorizer: Some(impromptu_store::ReadAuthorizerHandle::new(authz.clone())),
    };

    // Allowed live non-prefix-scoped nodes match `can_read_node`.
    for id in ["msg-eng", "msg-public", "msg-guest-owned"] {
        let node = store.node_get(id).unwrap().unwrap();
        assert_eq!(authz.can_read_node(&gary, &node, Some(&base_read)), Ok(true), "{id}");
        assert_eq!(
            authz.can_read_target(&gary, &StoreRead::Node { id: id.into() }, &base_read),
            Ok(true),
            "{id}"
        );
        assert!(
            matches!(
                gary_pol.execute_read(mem.as_ref(), StoreRead::Node { id: id.into() }),
                Ok(StoreReadResult::Node(Some(_)))
            ),
            "{id}"
        );
    }

    // Absent `clean == principal` is allowed when `guest_allow_read_own_node` is true,
    // and absent prefix-scoped target in a guest-readable scope stays allowed.
    for id in ["human:gary", "secret:eng"] {
        assert_eq!(
            authz.can_read_target(&gary, &StoreRead::Node { id: id.into() }, &base_read),
            Ok(true),
            "{id}"
        );
        assert_eq!(
            gary_pol.execute_read(mem.as_ref(), StoreRead::Node { id: id.into() }).unwrap(),
            StoreReadResult::Node(None),
            "{id}"
        );
    }

    // Present `clean == principal` (even owned by `store`) is allowed.
    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[CommitOp::PutNode {
            id: Some("human:gary".into()),
            tags: vec!["human".into()],
            owner: "store".into(),
            body: json!({}),
        }],
    )
    .expect("seed human:gary");
    assert_eq!(
        authz.can_read_target(&gary, &StoreRead::Node { id: "human:gary".into() }, &base_read),
        Ok(true)
    );
    assert!(matches!(
        gary_pol.execute_read(mem.as_ref(), StoreRead::Node { id: "human:gary".into() }),
        Ok(StoreReadResult::Node(Some(_)))
    ));

    // Disabling `guest_allow_read_own_node` denies both `msg-guest-owned` and `human:gary`.
    let mut no_own_json = rbac_json;
    no_own_json["guest_allow_read_own_node"] = json!(false);
    let no_own_rbac: PolicyRbacDoc = serde_json::from_value(no_own_json).expect("no-own rbac");
    for id in ["msg-guest-owned", "human:gary"] {
        assert_eq!(
            check_backend_targeted_read(
                mem.as_ref(),
                &no_own_rbac,
                "human:gary",
                true,
                true,
                &StoreRead::Node { id: id.into() },
            ),
            Ok(false),
            "no-own {id}"
        );
    }

    // Unauthorized, deleted, absent, prefix-scoped, and `state:human:guest:*` targets all return
    // `Ok(false)` and identical `OPAQUE_PERMISSION_DENIED`.
    for id in [
        "msg-ops",
        "msg-ops-public-owned",
        "msg-dual",
        "msg-foreign",
        "msg-deleted",
        "msg-missing",
        "secret:vault",
        "secret:vault-missing",
        "state:human:gary:ui.prefs",
        "state:human:gary:missing",
        "policy:rbac",
        "policy:missing",
    ] {
        assert_eq!(
            authz.can_read_target(&gary, &StoreRead::Node { id: id.into() }, &base_read),
            Ok(false),
            "expected deny for {id}"
        );
        let err = gary_pol
            .execute_read(mem.as_ref(), StoreRead::Node { id: id.into() })
            .expect_err(id);
        assert_eq!(err.code, -32001, "{id}: {err:?}");
        assert_eq!(err.message, OPAQUE_PERMISSION_DENIED, "{id}: {err:?}");
    }

    // A reader returning `Node(Some(n))` with `deleted: true` is also denied for Guest.
    for id in ["msg-eng", "msg-public", "msg-guest-owned"] {
        let mut tombstone = store.node_get(id).unwrap().unwrap();
        tombstone.deleted = true;
        let stub = |req: StoreRead| match req {
            StoreRead::Node { id: ref rid } if rid == id => {
                Ok(StoreReadResult::Node(Some(tombstone.clone())))
            }
            other => mem.read(other),
        };
        assert_eq!(
            authz.can_read_target(&gary, &StoreRead::Node { id: id.into() }, &stub),
            Ok(false),
            "deleted tombstone {id}"
        );
    }
}

#[test]
fn edges_party_kind_rules_guest_policy_precondition_and_empty_table() {
    use impromptu_store::policy::{check_backend_targeted_read, PolicyRbacDoc};
    use impromptu_store::SqlVal::Text;
    use impromptu_store::{StoreBackend, TableQuery};

    let (store, mem) = make_store();
    setup_members_and_scope_tables(&store);

    let rbac_json = json!({
        "enabled": true,
        "members_table": "store_members",
        "tenancy": { "mode": "single_user", "owner": "human:carol" },
        "node_kind_rules": {
            "inbox": {
                "sender_and_assignee_only": true,
                "assignee_field": "target_agent",
                "read_party": { "human": "member", "agent": "agent" },
                "write_party": { "human": "guest", "agent": "agent" }
            },
            "admin_note": {
                "min_read_role": "admin"
            },
            "self_note": {
                "min_read_role": "admin",
                "self_owned_human_allowed": true
            }
        }
    });

    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[
            CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["meta".into()],
                owner: "store".into(),
                body: json!({ "multi_user": true }),
            },
            CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: rbac_json.clone(),
            },
            CommitOp::PutNode {
                id: Some("policy:app.setting".into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: json!({ "enabled": true }),
            },
            member_row("human:carol", "owner"),
            member_row("human:bob", "admin"),
            member_row("human:alice", "member"),
            member_row("human:dave", "member"),
            member_row("human:gary", "guest"),
            CommitOp::PutNode {
                id: Some("inbox:1".into()),
                tags: vec!["inbox".into()],
                owner: "human:alice".into(),
                body: json!({ "target_agent": "agent:carol--w1", "prompt": "secret dm" }),
            },
            CommitOp::PutNode {
                id: Some("admin-note:1".into()),
                tags: vec!["admin_note".into()],
                owner: "human:alice".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("self-note:1".into()),
                tags: vec!["self_note".into()],
                owner: "human:alice".into(),
                body: json!({}),
            },
        ],
    )
    .expect("seed");

    let authz = store.policy_engine().unwrap().read_authorizer();
    let base_read = |req: StoreRead| mem.read(req);
    let policy_for = |principal: &str, is_human: bool| SessionReadPolicy::Principal {
        bound: principal.into(),
        is_human,
        restricted_tables: Default::default(),
        multi_user: true,
        authorizer: Some(impromptu_store::ReadAuthorizerHandle::new(authz.clone())),
    };

    // 1. `sender_and_assignee_only` enforced on `Edges` (src and dst) as well as `Node`.
    for req in [
        StoreRead::Node { id: "inbox:1".into() },
        StoreRead::Edges { src: Some("inbox:1".into()), dst: None, kind: None },
        StoreRead::Edges { src: None, dst: Some("node:inbox:1".into()), kind: None },
    ] {
        assert_eq!(
            authz.can_read_target(&read_ctx("human:bob", true), &req, &base_read),
            Ok(false),
            "admin bob must be denied {req:?}"
        );
        let err = policy_for("human:bob", true)
            .execute_read(mem.as_ref(), req.clone())
            .expect_err("admin bob denied");
        assert_eq!(err.code, -32001);
        assert_eq!(err.message, OPAQUE_PERMISSION_DENIED);

        for (p, is_human) in [("human:alice", true), ("agent:carol--w1", false)] {
            assert_eq!(
                authz.can_read_target(&read_ctx(p, is_human), &req, &base_read),
                Ok(true),
                "{p} allowed {req:?}"
            );
            assert!(
                policy_for(p, is_human).execute_read(mem.as_ref(), req.clone()).is_ok(),
                "{p} execute_read {req:?}"
            );
        }
    }

    // 2. `node_kind_rules` `min_read_role` (with and without `self_owned_human_allowed`).
    for (id, principal, expected) in [
        ("admin-note:1", "human:alice", false),
        ("admin-note:1", "human:bob", true),
        ("admin-note:1", "human:carol", true),
        ("self-note:1", "human:alice", true),
        ("self-note:1", "human:dave", false),
        ("self-note:1", "human:bob", true),
    ] {
        let ctx = read_ctx(principal, true);
        for req in [
            StoreRead::Node { id: id.into() },
            StoreRead::Edges { src: Some(id.into()), dst: None, kind: None },
            StoreRead::Edges { src: None, dst: Some(format!("node:{id}")), kind: None },
        ] {
            assert_eq!(
                authz.can_read_target(&ctx, &req, &base_read),
                Ok(expected),
                "{principal} on {req:?}"
            );
        }
    }

    // 3. `Guest` `Precondition::NodeVersion` on existing `policy:*` matches absent `policy:missing`.
    for prov in [CommitProvenance::UntrustedData, CommitProvenance::Request] {
        for (id, expected) in [
            ("policy:rbac", 1),
            ("policy:rbac", 99),
            ("node:policy:rbac", 1),
            ("policy:app.setting", 1),
            ("policy:missing", 0),
            ("policy:missing", 1),
        ] {
            let err = commit_as(
                &store,
                "human:gary",
                prov,
                &[Precondition::NodeVersion { id: id.into(), expected }],
                &[],
            )
            .expect_err("guest policy precondition probe must fail");
            assert_eq!(
                err,
                CommitError::PermissionDenied(OPAQUE_PERMISSION_DENIED.to_string()),
                "{prov:?} ({id}, {expected}): got {err:?}"
            );
        }
    }
    // Non-Guest Member is unaffected by the Guest `policy:*` precondition check.
    commit_as(
        &store,
        "human:alice",
        CommitProvenance::Request,
        &[Precondition::NodeVersion { id: "policy:rbac".into(), expected: 1 }],
        &[],
    )
    .expect("member precondition on policy:rbac");

    // 4. Empty/whitespace `table` on `TableGet` and `TableQuery` returns `Ok(false)` (incl. Owner).
    let mut empty_allow_json = rbac_json;
    empty_allow_json["guest_write_allow_tables"] = json!([""]);
    let empty_allow_rbac: PolicyRbacDoc =
        serde_json::from_value(empty_allow_json).expect("empty-allow rbac");
    for blank in ["", "  ", "\t "] {
        for req in [
            StoreRead::TableGet { table: blank.into(), pk: Text("1".into()) },
            StoreRead::TableQuery { table: blank.into(), query: TableQuery::new() },
        ] {
            for (p, is_human) in [
                ("human:carol", true),
                ("human:bob", true),
                ("human:alice", true),
                ("agent:carol--w1", false),
                ("human:gary", true),
            ] {
                assert_eq!(
                    authz.can_read_target(&read_ctx(p, is_human), &req, &base_read),
                    Ok(false),
                    "{p} on {req:?}"
                );
            }
            for p in ["human:carol", "human:gary"] {
                assert_eq!(
                    check_backend_targeted_read(mem.as_ref(), &empty_allow_rbac, p, true, true, &req),
                    Ok(false),
                    "check_backend_targeted_read {p} on {req:?}"
                );
            }
        }
    }
    assert_eq!(
        authz.can_read_target(
            &read_ctx("human:carol", true),
            &StoreRead::TableGet { table: "notes".into(), pk: Text("1".into()) },
            &base_read,
        ),
        Ok(true)
    );
    assert_eq!(
        authz.can_read_target(
            &read_ctx("human:gary", true),
            &StoreRead::TableGet { table: "notes".into(), pk: Text("1".into()) },
            &base_read,
        ),
        Ok(false)
    );
}

#[test]
fn inbox_visibility_and_ring_emit_scoping_and_fanout_cap() {
    use impromptu_store::{EventsPageQuery, SqlVal, StoreBackend};

    let mem = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(mem.clone());

    // Seed multi-user members + plugins table + Ring2/Ring3a/Ring3b principals.
    mem.ensure_table_spec(&TableSpec::new(
        "store_members",
        "principal",
        vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
    ))
    .unwrap();
    mem.ensure_table_spec(&TableSpec::new(
        "plugins",
        "name",
        vec![
            ColSpec::new("name", ColType::Text),
            ColSpec::new("trust_ring", ColType::Text),
            ColSpec::new("namespace", ColType::Text),
            ColSpec::new("emit_allow", ColType::Json),
        ],
    ))
    .unwrap();

    let tbl_put = |table: &str, pk: &str, cols: &[(&str, SqlVal)]| CommitOp::TablePut {
        table: table.into(),
        pk: SqlVal::Text(pk.into()),
        actor: "store".into(),
        values: cols.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect(),
        silent: false,
    };

    mem.commit(
        &[],
        &[
            tbl_put("store_members", "human:carol", &[
                ("principal", SqlVal::Text("human:carol".into())),
                ("role", SqlVal::Text("owner".into())),
                ("status", SqlVal::Text("active".into())),
            ]),
            tbl_put("store_members", "human:guest", &[
                ("principal", SqlVal::Text("human:guest".into())),
                ("role", SqlVal::Text("guest".into())),
                ("status", SqlVal::Text("active".into())),
            ]),
            tbl_put("plugins", "race_ring2", &[
                ("name", SqlVal::Text("race_ring2".into())),
                ("trust_ring", SqlVal::Text("ring2".into())),
                ("namespace", SqlVal::Text("race".into())),
                ("emit_allow", SqlVal::Json(json!(["race.*", "inbox:race:*"]))),
            ]),
            CommitOp::PutNode {
                id: Some("agent:race_ring3a".into()),
                tags: vec![
                    "agent".into(),
                    "tier:ring3a".into(),
                    "ns:race".into(),
                    "cap:emit:race.round".into(),
                ],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("agent:race_ring3b".into()),
                tags: vec!["agent".into(), "tier:ring3b".into(), "ns:race".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("agent:worker1".into()),
                tags: vec!["agent".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("agent:worker2".into()),
                tags: vec!["agent".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("agent:worker10".into()),
                tags: vec!["agent".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("inbox:race:worker10".into()),
                tags: vec!["inbox".into()],
                owner: "human:carol".into(),
                body: json!({ "msg": "backing inbox node" }),
            },
            CommitOp::EmitEvent {
                kind: "inbox.wake".into(),
                actor: "agent:race_ring2".into(),
                target: "inbox:race:worker10".into(),
                payload: json!({ "round": 1 }),
            },
            CommitOp::EmitEvent {
                kind: "inbox.wake".into(),
                actor: "agent:race_ring2".into(),
                target: "inbox:race:worker1".into(),
                payload: json!({ "round": 1 }),
            },
            CommitOp::EmitEvent {
                kind: "inbox.wake".into(),
                actor: "agent:race_ring2".into(),
                target: "inbox:race:".into(),
                payload: json!({ "bad": true }),
            },
            CommitOp::EmitEvent {
                kind: "race.round".into(),
                actor: "agent:race_ring2".into(),
                target: "race.round".into(),
                payload: json!({ "round": 1 }),
            },
        ],
    )
    .unwrap();

    let pol = |bound: &str, is_human: bool| SessionReadPolicy::Principal {
        bound: bound.into(),
        is_human,
        restricted_tables: Default::default(),
        multi_user: true,
        authorizer: None,
    };

    let w1 = pol("agent:worker1", false);
    let w2 = pol("agent:worker2", false);
    let w10 = pol("agent:worker10", false);
    let owner = pol("human:carol", true);
    let guest = pol("human:guest", true);

    // 1. Owner-gated `inbox:` visibility across EventsSince, EventsPage, and Node lookup.
    let read_targets = |p: &SessionReadPolicy| -> Vec<String> {
        let res = p
            .execute_read(
                mem.as_ref(),
                StoreRead::EventsSince { since_seq: 0, limit: None },
            )
            .unwrap();
        let StoreReadResult::Events(evs) = res else { panic!("expected events") };
        evs.into_iter().map(|e| e.target).collect()
    };

    let w1_targets = read_targets(&w1);
    assert!(w1_targets.contains(&"inbox:race:worker1".to_string()));
    assert!(!w1_targets.contains(&"inbox:race:worker10".to_string()));
    assert!(!w1_targets.contains(&"inbox:race:".to_string()));

    let w2_targets = read_targets(&w2);
    assert!(!w2_targets.contains(&"inbox:race:worker10".to_string()));
    assert!(!w2_targets.contains(&"inbox:race:worker1".to_string()));
    assert!(!w2_targets.contains(&"inbox:race:".to_string()));

    let w10_targets = read_targets(&w10);
    assert!(w10_targets.contains(&"inbox:race:worker10".to_string()));
    assert!(!w10_targets.contains(&"inbox:race:worker1".to_string()));
    assert!(!w10_targets.contains(&"inbox:race:".to_string()));

    let owner_targets = read_targets(&owner);
    assert!(owner_targets.contains(&"inbox:race:worker10".to_string()));
    assert!(owner_targets.contains(&"inbox:race:worker1".to_string()));
    assert!(!owner_targets.contains(&"inbox:race:".to_string()));

    let guest_targets = read_targets(&guest);
    assert!(!guest_targets.contains(&"inbox:race:worker10".to_string()));
    assert!(!guest_targets.contains(&"inbox:race:worker1".to_string()));

    // Backing inbox node is visible ONLY to worker10 and owner; w1/w2/guest get opaque denial.
    assert!(w1
        .execute_read(mem.as_ref(), StoreRead::Node { id: "inbox:race:worker10".into() })
        .is_err());
    assert!(w2
        .execute_read(mem.as_ref(), StoreRead::Node { id: "inbox:race:worker10".into() })
        .is_err());
    assert!(guest
        .execute_read(mem.as_ref(), StoreRead::Node { id: "inbox:race:worker10".into() })
        .is_err());
    assert!(matches!(
        w10.execute_read(mem.as_ref(), StoreRead::Node { id: "inbox:race:worker10".into() }),
        Ok(StoreReadResult::Node(Some(_)))
    ));
    assert!(matches!(
        owner.execute_read(mem.as_ref(), StoreRead::Node { id: "inbox:race:worker10".into() }),
        Ok(StoreReadResult::Node(Some(_)))
    ));

    // EventsPage matches EventsSince (0 leakage for w2 on worker10's inbox).
    let page = w2
        .execute_events_page(
            mem.as_ref(),
            &EventsPageQuery {
                since_seq: 0,
                limit: Some(50),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(page.events.iter().all(|e| !e.target.starts_with("inbox:")));

    // 2. Ring2 / Ring3a / Ring3b emit scoping enforcement.
    let ring2 = pol("agent:race_ring2", false);
    assert!(ring2
        .authorize_commit_nodes(
            mem.as_ref(),
            &[],
            &[
                CommitOp::EmitEvent {
                    kind: "race.turn".into(),
                    actor: "agent:race_ring2".into(),
                    target: "race.turn".into(),
                    payload: json!({}),
                },
                CommitOp::EmitEvent {
                    kind: "inbox.wake".into(),
                    actor: "agent:race_ring2".into(),
                    target: "inbox:race:worker10".into(),
                    payload: json!({}),
                },
            ],
        )
        .is_ok());

    for bad_target in [
        "other.turn",
        "race_other.turn",
        "inbox:other:worker10",
        "channel:general",
        "*",
        "race.*",
        "inbox:race:*",
        "inbox:race:",
    ] {
        let err = ring2
            .authorize_commit_nodes(
                mem.as_ref(),
                &[],
                &[CommitOp::EmitEvent {
                    kind: "x".into(),
                    actor: "agent:race_ring2".into(),
                    target: bad_target.into(),
                    payload: json!({}),
                }],
            )
            .expect_err("cross-namespace or wildcard emit must be denied");
        assert!(
            matches!(err, CommitError::PermissionDenied(_)),
            "expected PermissionDenied for '{bad_target}', got {err:?}"
        );
    }

    let ring3a = pol("agent:race_ring3a", false);
    assert!(ring3a
        .authorize_commit_nodes(
            mem.as_ref(),
            &[],
            &[CommitOp::EmitEvent {
                kind: "race.round".into(),
                actor: "agent:race_ring3a".into(),
                target: "race.round".into(),
                payload: json!({}),
            }],
        )
        .is_ok());
    // Ring3a declared only `cap:emit:race.round`, so `inbox:race:worker10` is outside `emit_allow`.
    assert!(matches!(
        ring3a.authorize_commit_nodes(
            mem.as_ref(),
            &[],
            &[CommitOp::EmitEvent {
                kind: "inbox.wake".into(),
                actor: "agent:race_ring3a".into(),
                target: "inbox:race:worker10".into(),
                payload: json!({}),
            }],
        ),
        Err(CommitError::PermissionDenied(_))
    ));

    let ring3b = pol("agent:race_ring3b", false);
    assert!(matches!(
        ring3b.authorize_commit_nodes(
            mem.as_ref(),
            &[],
            &[CommitOp::EmitEvent {
                kind: "race.round".into(),
                actor: "agent:race_ring3b".into(),
                target: "race.round".into(),
                payload: json!({}),
            }],
        ),
        Err(CommitError::PermissionDenied(_))
    ));

    // 3. `<= 32` direct-inbox fan-out guard per commit.
    let mut ops_32: Vec<CommitOp> = (0..32)
        .map(|i| CommitOp::EmitEvent {
            kind: "inbox.wake".into(),
            actor: "agent:race_ring2".into(),
            target: format!("inbox:race:w{i}"),
            payload: json!({}),
        })
        .collect();
    ops_32.push(CommitOp::EmitEvent {
        kind: "channel.msg".into(),
        actor: "human:owner".into(),
        target: "channel:race".into(),
        payload: json!({}),
    });
    assert!(SessionReadPolicy::validate_commit_emit_limits(&ops_32).is_ok());
    assert!(ring2
        .authorize_commit_nodes(mem.as_ref(), &[], &ops_32[..32])
        .is_ok());

    let mut ops_33 = ops_32;
    ops_33.push(CommitOp::EmitEvent {
        kind: "inbox.wake".into(),
        actor: "agent:race_ring2".into(),
        target: "inbox:race:w32".into(),
        payload: json!({}),
    });
    assert!(matches!(
        SessionReadPolicy::validate_commit_emit_limits(&ops_33),
        Err(CommitError::Validation(_))
    ));
    assert!(matches!(
        SessionReadPolicy::AllowAll.authorize_commit_nodes(mem.as_ref(), &[], &ops_33),
        Err(CommitError::Validation(_))
    ));
    let _ = store;
}

#[test]
fn inbox_and_ring_emit_fail_closed_regressions() {
    use impromptu_store::{
        IncomingTreeQuery, ReadAuthContext, ReadAuthorizer, ReadAuthorizerHandle, SqlVal,
        StoreBackend, StoreReadFn,
    };

    struct DenyStoreMembersAuthz {
        rbac: bool,
    }

    impl ReadAuthorizer for DenyStoreMembersAuthz {
        fn name(&self) -> &str {
            "deny_store_members"
        }

        fn enforces_rbac(&self, _read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
            Ok(self.rbac)
        }

        fn can_read_table(
            &self,
            _ctx: &ReadAuthContext,
            table: &str,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            Ok(!table.eq_ignore_ascii_case("store_members"))
        }
    }

    let tbl_put = |table: &str, pk: &str, cols: &[(&str, SqlVal)]| CommitOp::TablePut {
        table: table.into(),
        pk: SqlVal::Text(pk.into()),
        actor: "store".into(),
        values: cols.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect(),
        silent: false,
    };
    let emit_op = |actor: &str, target: &str| CommitOp::EmitEvent {
        kind: "evt.test".into(),
        actor: actor.into(),
        target: target.into(),
        payload: json!({ "k": 1 }),
    };
    let mk_pol = |bound: &str, is_human: bool, multi_user: bool, authz: Option<ReadAuthorizerHandle>| {
        SessionReadPolicy::Principal {
            bound: bound.into(),
            is_human,
            restricted_tables: Default::default(),
            multi_user,
            authorizer: authz,
        }
    };
    let read_targets = |be: &dyn StoreBackend, p: &SessionReadPolicy| -> Vec<String> {
        let res = p
            .execute_read(be, StoreRead::EventsSince { since_seq: 0, limit: None })
            .unwrap();
        let StoreReadResult::Events(evs) = res else { panic!("expected events") };
        evs.into_iter().map(|e| e.target).collect()
    };

    // --- P1-1: Ring2/Ring3a namespace requirement, malformed emit_allow, node: prefix, reserved ns ---
    let mem = Arc::new(MemoryBackend::new());
    mem.ensure_table_spec(&TableSpec::new(
        "plugins",
        "name",
        vec![
            ColSpec::new("name", ColType::Text),
            ColSpec::new("trust_ring", ColType::Text),
            ColSpec::nullable("namespace", ColType::Text),
            ColSpec::nullable("emit_allow", ColType::Json),
            ColSpec::nullable("emit_schemes", ColType::Json),
        ],
    ))
    .unwrap();
    mem.commit(
        &[],
        &[
            // Missing namespace in plugins row with cross-ns emit_allow.
            tbl_put("plugins", "no_ns_r2", &[
                ("name", SqlVal::Text("no_ns_r2".into())),
                ("trust_ring", SqlVal::Text("ring2".into())),
                ("namespace", SqlVal::Null),
                ("emit_allow", SqlVal::Json(json!(["other.secret", "inbox:other:*", "channel:admin"]))),
                ("emit_schemes", SqlVal::Null),
            ]),
            // Valid Ring2 with wildcard own-namespace inbox + dot scope.
            tbl_put("plugins", "race_ok", &[
                ("name", SqlVal::Text("race_ok".into())),
                ("trust_ring", SqlVal::Text("ring2".into())),
                ("namespace", SqlVal::Text("race".into())),
                ("emit_allow", SqlVal::Json(json!(["race.*", "inbox:race:*"]))),
                ("emit_schemes", SqlVal::Null),
            ]),
            // Null emit_allow + null emit_schemes falls back to namespace-only scoping.
            tbl_put("plugins", "race_null", &[
                ("name", SqlVal::Text("race_null".into())),
                ("trust_ring", SqlVal::Text("ring2".into())),
                ("namespace", SqlVal::Text("race".into())),
                ("emit_allow", SqlVal::Null),
                ("emit_schemes", SqlVal::Null),
            ]),
            // Empty array denies all emits.
            tbl_put("plugins", "race_empty_arr", &[
                ("name", SqlVal::Text("race_empty_arr".into())),
                ("trust_ring", SqlVal::Text("ring2".into())),
                ("namespace", SqlVal::Text("race".into())),
                ("emit_allow", SqlVal::Json(json!([]))),
                ("emit_schemes", SqlVal::Null),
            ]),
            // Malformed JSON shapes in plugins row.
            tbl_put("plugins", "bad_str", &[
                ("name", SqlVal::Text("bad_str".into())),
                ("trust_ring", SqlVal::Text("ring2".into())),
                ("namespace", SqlVal::Text("race".into())),
                ("emit_allow", SqlVal::Json(json!("race.only"))),
                ("emit_schemes", SqlVal::Null),
            ]),
            tbl_put("plugins", "bad_elem_num", &[
                ("name", SqlVal::Text("bad_elem_num".into())),
                ("trust_ring", SqlVal::Text("ring2".into())),
                ("namespace", SqlVal::Text("race".into())),
                ("emit_allow", SqlVal::Json(json!(["race.turn", 123]))),
                ("emit_schemes", SqlVal::Null),
            ]),
            tbl_put("plugins", "bad_elem_empty", &[
                ("name", SqlVal::Text("bad_elem_empty".into())),
                ("trust_ring", SqlVal::Text("ring3a".into())),
                ("namespace", SqlVal::Text("race".into())),
                ("emit_allow", SqlVal::Json(json!(["race.turn", "  "]))),
                ("emit_schemes", SqlVal::Null),
            ]),
            tbl_put("plugins", "bad_schemes", &[
                ("name", SqlVal::Text("bad_schemes".into())),
                ("trust_ring", SqlVal::Text("ring2".into())),
                ("namespace", SqlVal::Text("race".into())),
                ("emit_allow", SqlVal::Null),
                ("emit_schemes", SqlVal::Json(json!("race.only"))),
            ]),
            // Valid node body must NOT mask malformed plugins.emit_allow.
            CommitOp::PutNode {
                id: Some("agent:bad_str".into()),
                tags: vec!["agent".into()],
                owner: "human:carol".into(),
                body: json!({ "emit_allow": ["race.turn"] }),
            },
            // Reserved namespaces `inbox` and `channel`.
            tbl_put("plugins", "ns_inbox", &[
                ("name", SqlVal::Text("ns_inbox".into())),
                ("trust_ring", SqlVal::Text("ring2".into())),
                ("namespace", SqlVal::Text("inbox".into())),
                ("emit_allow", SqlVal::Json(json!(["inbox.*"]))),
                ("emit_schemes", SqlVal::Null),
            ]),
            tbl_put("plugins", "ns_channel", &[
                ("name", SqlVal::Text("ns_channel".into())),
                ("trust_ring", SqlVal::Text("ring2".into())),
                ("namespace", SqlVal::Text("channel".into())),
                ("emit_allow", SqlVal::Json(json!(["channel.*"]))),
                ("emit_schemes", SqlVal::Null),
            ]),
            // Node-declared Ring3a without namespace and with malformed/null emit_allow.
            CommitOp::PutNode {
                id: Some("agent:no_ns_r3a".into()),
                tags: vec!["tier:ring3a".into(), "cap:emit:other.secret".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("agent:node_bad_str".into()),
                tags: vec!["tier:ring3a".into(), "ns:race".into()],
                owner: "human:carol".into(),
                body: json!({ "emit_allow": "race.only" }),
            },
            CommitOp::PutNode {
                id: Some("agent:node_bad_schemes".into()),
                tags: vec!["tier:ring3a".into(), "ns:race".into()],
                owner: "human:carol".into(),
                body: json!({ "emit_allow": null, "emit_schemes": ["race.turn", 123] }),
            },
            CommitOp::PutNode {
                id: Some("agent:node_bad_empty".into()),
                tags: vec!["tier:ring3a".into(), "ns:race".into()],
                owner: "human:carol".into(),
                body: json!({ "emit_allow": [""] }),
            },
            CommitOp::PutNode {
                id: Some("agent:node_null_allow".into()),
                tags: vec!["tier:ring3a".into(), "ns:race".into()],
                owner: "human:carol".into(),
                body: json!({ "emit_allow": null }),
            },
        ],
    )
    .unwrap();

    for (who, target) in [
        ("agent:no_ns_r2", "other.secret"),
        ("agent:no_ns_r2", "inbox:other:worker1"),
        ("agent:no_ns_r2", "channel:admin"),
        ("agent:no_ns_r3a", "other.secret"),
        ("agent:race_ok", "node:inbox:race:worker10"),
        ("agent:race_ok", "node:race.turn"),
        ("agent:race_null", "node:inbox:race:worker10"),
        ("agent:race_null", "other.turn"),
        ("agent:race_empty_arr", "race.turn"),
        ("agent:bad_str", "race.turn"),
        ("agent:bad_elem_num", "race.turn"),
        ("agent:bad_elem_empty", "race.turn"),
        ("agent:bad_schemes", "race.turn"),
        ("agent:ns_inbox", "inbox.tick"),
        ("agent:ns_channel", "channel.tick"),
        ("agent:node_bad_str", "race.turn"),
        ("agent:node_bad_schemes", "race.turn"),
        ("agent:node_bad_empty", "race.turn"),
        ("agent:node_null_allow", "other.turn"),
    ] {
        let p = mk_pol(who, false, true, None);
        let err = p
            .authorize_commit_nodes(mem.as_ref(), &[], &[emit_op(who, target)])
            .expect_err("emit must fail closed");
        assert!(
            matches!(err, CommitError::PermissionDenied(_)),
            "{who} -> {target}: got {err:?}"
        );
    }
    for who in ["agent:race_null", "agent:node_null_allow"] {
        let p = mk_pol(who, false, true, None);
        assert!(p
            .authorize_commit_nodes(mem.as_ref(), &[], &[emit_op(who, "race.turn")])
            .is_ok());
    }

    // Malformed SqlVal::Text and SqlVal::Int emit_allow columns in plugins table.
    let mem_txt = MemoryBackend::new();
    mem_txt
        .ensure_table_spec(&TableSpec::new(
            "plugins",
            "name",
            vec![
                ColSpec::new("name", ColType::Text),
                ColSpec::new("trust_ring", ColType::Text),
                ColSpec::new("namespace", ColType::Text),
                ColSpec::new("emit_allow", ColType::Text),
            ],
        ))
        .unwrap();
    for (name, raw) in [
        ("t_bad_json", "[bad"),
        ("t_empty", ""),
        ("t_trailing_comma", "race.turn,"),
        ("t_obj", "{}"),
        ("t_ok_csv", "race.turn, race.end"),
    ] {
        mem_txt
            .commit(
                &[],
                &[tbl_put("plugins", name, &[
                    ("name", SqlVal::Text(name.into())),
                    ("trust_ring", SqlVal::Text("ring2".into())),
                    ("namespace", SqlVal::Text("race".into())),
                    ("emit_allow", SqlVal::Text(raw.into())),
                ])],
            )
            .unwrap();
        let who = format!("agent:{name}");
        let res = mk_pol(&who, false, true, None).authorize_commit_nodes(
            &mem_txt,
            &[],
            &[emit_op(&who, "race.turn")],
        );
        if name == "t_ok_csv" {
            assert!(res.is_ok(), "{name}: {res:?}");
        } else {
            assert!(matches!(res, Err(CommitError::PermissionDenied(_))), "{name}: {res:?}");
        }
    }

    let mem_int = MemoryBackend::new();
    mem_int
        .ensure_table_spec(&TableSpec::new(
            "plugins",
            "name",
            vec![
                ColSpec::new("name", ColType::Text),
                ColSpec::new("trust_ring", ColType::Text),
                ColSpec::new("namespace", ColType::Text),
                ColSpec::new("emit_allow", ColType::Int),
            ],
        ))
        .unwrap();
    mem_int
        .commit(
            &[],
            &[tbl_put("plugins", "i_zero", &[
                ("name", SqlVal::Text("i_zero".into())),
                ("trust_ring", SqlVal::Text("ring2".into())),
                ("namespace", SqlVal::Text("race".into())),
                ("emit_allow", SqlVal::Int(0)),
            ])],
        )
        .unwrap();
    assert!(matches!(
        mk_pol("agent:i_zero", false, true, None).authorize_commit_nodes(
            &mem_int,
            &[],
            &[emit_op("agent:i_zero", "race.turn")],
        ),
        Err(CommitError::PermissionDenied(_))
    ));

    // --- P1-2 & P1-3: Multi-user unbacked pub/sub, controller revocation, & inbox squat/oracle ---
    mem.ensure_table_spec(&TableSpec::new(
        "store_members",
        "principal",
        vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
    ))
    .unwrap();
    mem.commit(
        &[],
        &[
            tbl_put("store_members", "human:carol", &[
                ("principal", SqlVal::Text("human:carol".into())),
                ("role", SqlVal::Text("owner".into())),
                ("status", SqlVal::Text("active".into())),
            ]),
            tbl_put("store_members", "human:alice", &[
                ("principal", SqlVal::Text("human:alice".into())),
                ("role", SqlVal::Text("member".into())),
                ("status", SqlVal::Text("active".into())),
            ]),
            tbl_put("store_members", "human:guest", &[
                ("principal", SqlVal::Text("human:guest".into())),
                ("role", SqlVal::Text("guest".into())),
                ("status", SqlVal::Text("active".into())),
            ]),
            tbl_put("store_members", "human:revoked", &[
                ("principal", SqlVal::Text("human:revoked".into())),
                ("role", SqlVal::Text("member".into())),
                ("status", SqlVal::Text("revoked".into())),
            ]),
            tbl_put("store_members", "human:noderev", &[
                ("principal", SqlVal::Text("human:noderev".into())),
                ("role", SqlVal::Text("member".into())),
                ("status", SqlVal::Text("active".into())),
            ]),
            CommitOp::PutNode {
                id: Some("human:noderev".into()),
                tags: vec!["role:revoked".into()],
                owner: "store".into(),
                body: json!({}),
            },
            // Active-looking node for human:revoked; revocation lives solely in store_members.
            CommitOp::PutNode {
                id: Some("human:revoked".into()),
                tags: vec!["role:member".into()],
                owner: "store".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("agent:rev_team".into()),
                tags: vec!["agent".into(), "disabled".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("channel:priv".into()),
                tags: vec!["visibility:private".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("inbox:race:worker10".into()),
                tags: vec!["inbox".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            emit_op("human:carol", "channel:race"),
            emit_op("human:carol", "race.round"),
            emit_op("human:carol", "channel:priv"),
            emit_op("human:carol", "inbox:inbox:worker1"),
            emit_op("human:carol", "inbox:channel:worker1"),
            emit_op("human:carol", "inbox:race:alice--w1"),
            emit_op("human:carol", "inbox:race:revoked--w1"),
            emit_op("human:carol", "inbox:race:guest--w1"),
            emit_op("human:carol", "inbox:race:unknown--w1"),
        ],
    )
    .unwrap();

    for (who, is_human) in [
        ("human:guest", true),
        ("human:unknown", true),
        ("human:owner", true),
        ("human:revoked", true),
        ("human:noderev", true),
        ("agent:rev_team", false),
        ("agent:guest--w1", false),
        ("agent:revoked--w1", false),
        ("agent:unknown--w1", false),
        ("agent:owner--w1", false),
    ] {
        let targets = read_targets(mem.as_ref(), &mk_pol(who, is_human, true, None));
        assert!(!targets.contains(&"channel:race".to_string()), "{who} saw channel:race");
        assert!(!targets.contains(&"race.round".to_string()), "{who} saw race.round");
        assert!(
            targets.iter().all(|t| !t.starts_with("inbox:")),
            "{who} saw inbox event: {targets:?}"
        );
    }

    let deny_sm = ReadAuthorizerHandle::new(Arc::new(DenyStoreMembersAuthz { rbac: true }));
    for (who, is_human, authz) in [
        ("human:carol", true, None),
        ("human:alice", true, None),
        ("agent:alice--w1", false, None),
        ("agent:worker1", false, None),
        ("agent:worker1", false, Some(deny_sm.clone())),
    ] {
        let targets = read_targets(mem.as_ref(), &mk_pol(who, is_human, true, authz));
        assert!(targets.contains(&"channel:race".to_string()), "{who} missed channel:race");
        assert!(targets.contains(&"race.round".to_string()), "{who} missed race.round");
        assert!(!targets.contains(&"inbox:inbox:worker1".to_string()));
        assert!(!targets.contains(&"inbox:channel:worker1".to_string()));
        if who != "human:carol" {
            assert!(!targets.contains(&"channel:priv".to_string()), "{who} saw channel:priv");
        }
    }
    assert!(read_targets(mem.as_ref(), &mk_pol("agent:alice--w1", false, true, None))
        .contains(&"inbox:race:alice--w1".to_string()));

    // Without store_members: role:guest controller node & unknown humans stay denied even when
    // an authorizer reports enforces_rbac = true and allows events (enforce_scope_acls = false).
    let mem_no_sm = MemoryBackend::new();
    mem_no_sm
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("human:nodeguest".into()),
                    tags: vec!["role:guest".into()],
                    owner: "store".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:nodemem".into()),
                    tags: vec!["role:member".into()],
                    owner: "store".into(),
                    body: json!({}),
                },
                emit_op("store", "channel:race"),
                emit_op("store", "inbox:race:nodeguest--w1"),
                emit_op("store", "inbox:race:nodemem--w1"),
            ],
        )
        .unwrap();
    for (who, is_human) in [
        ("human:unknown", true),
        ("human:nodeguest", true),
        ("agent:nodeguest--w1", false),
    ] {
        let targets = read_targets(&mem_no_sm, &mk_pol(who, is_human, true, Some(deny_sm.clone())));
        assert!(!targets.contains(&"channel:race".to_string()), "{who} saw channel:race");
        assert!(!targets.contains(&"inbox:race:nodeguest--w1".to_string()));
    }
    assert!(!read_targets(&mem_no_sm, &mk_pol("agent:nodeguest--w1", false, false, None))
        .contains(&"inbox:race:nodeguest--w1".to_string()));
    assert!(read_targets(&mem_no_sm, &mk_pol("human:nodemem", true, true, Some(deny_sm.clone())))
        .contains(&"channel:race".to_string()));
    assert!(read_targets(&mem_no_sm, &mk_pol("agent:nodemem--w1", false, true, None))
        .contains(&"inbox:race:nodemem--w1".to_string()));
    assert!(read_targets(&mem_no_sm, &mk_pol("agent:worker1", false, true, Some(deny_sm.clone())))
        .contains(&"channel:race".to_string()));

    // P1-3.2: Absent foreign/malformed inbox squat & existence-oracle prevention.
    let w1_plain = mk_pol("agent:worker1", false, true, None);
    let w1_authz = mk_pol("agent:worker1", false, true, Some(deny_sm));
    let present = "inbox:race:worker10";
    let absent = "inbox:race:worker99";
    let malformed = "inbox:race:";

    let present_read_err = w1_plain
        .execute_read(mem.as_ref(), StoreRead::Node { id: present.into() })
        .expect_err("present foreign inbox denied");
    for id in [present, absent, malformed, "inbox:inbox:worker1"] {
        // Commits & preconditions fail closed (with and without authorizer).
        let squat_op = CommitOp::PutNode {
            id: Some(id.into()),
            tags: vec!["visibility:private".into()],
            owner: "agent:worker1".into(),
            body: json!({}),
        };
        let patch_op = CommitOp::PatchNode {
            id: id.into(),
            patch: json!({ "x": 1 }),
            actor: "agent:worker1".into(),
        };
        for (pre, ops) in [
            (vec![], vec![squat_op]),
            (vec![], vec![patch_op]),
            (vec![Precondition::NodeVersion { id: id.into(), expected: 0 }], vec![]),
            (vec![Precondition::NodeVersion { id: id.into(), expected: 1 }], vec![]),
            (
                vec![Precondition::EdgeExists {
                    src: id.into(),
                    dst: Handle::Node("n:1".into()),
                    kind: None,
                    exists: false,
                }],
                vec![],
            ),
        ] {
            assert_eq!(
                w1_plain.authorize_commit_nodes(mem.as_ref(), &pre, &ops),
                Err(CommitError::PermissionDenied(format!(
                    "permission denied: 'agent:worker1' cannot access restricted node '{id}'"
                ))),
                "plain commit probe {id}"
            );
            assert_eq!(
                w1_authz.authorize_commit_nodes(mem.as_ref(), &pre, &ops),
                Err(CommitError::PermissionDenied(OPAQUE_PERMISSION_DENIED.to_string())),
                "authz commit probe {id}"
            );
        }

        // Targeted reads fail closed uniformly (no absent-vs-present oracle).
        for req in [
            StoreRead::Node { id: id.into() },
            StoreRead::NodeTagEntries {
                id: Some(id.into()),
                tag: None,
                before_ts: None,
                before_id: None,
                limit: None,
            },
            StoreRead::Edges { src: Some(id.into()), dst: None, kind: None },
            StoreRead::Edges { src: None, dst: Some(format!("node:{id}")), kind: None },
            StoreRead::Snapshot { reads: vec![StoreRead::Node { id: id.into() }] },
        ] {
            let pe = w1_plain.execute_read(mem.as_ref(), req.clone()).expect_err("plain deny");
            assert_eq!(pe.code, present_read_err.code, "plain code {id}");
            assert_eq!(
                pe.message,
                format!("permission denied: 'agent:worker1' cannot read restricted node '{id}'")
            );
            let ae = w1_authz.execute_read(mem.as_ref(), req).expect_err("authz deny");
            assert_eq!(ae.code, present_read_err.code, "authz code {id}");
            assert_eq!(ae.message, OPAQUE_PERMISSION_DENIED);
        }

        let tree_q = IncomingTreeQuery { root_id: id.into(), ..Default::default() };
        let pe = w1_plain.execute_incoming_tree(mem.as_ref(), &tree_q).expect_err("plain tree");
        assert_eq!(pe.code, present_read_err.code);
        let ae = w1_authz.execute_incoming_tree(mem.as_ref(), &tree_q).expect_err("authz tree");
        assert_eq!(ae.message, OPAQUE_PERMISSION_DENIED);
    }

    // StoreRead::Nodes still omits foreign backing inbox node.
    let StoreReadResult::Nodes(nodes) = w1_plain
        .execute_read(
            mem.as_ref(),
            StoreRead::Nodes {
                owner: None,
                tags: vec!["inbox".into()],
                any_tags: vec![],
                exclude_tags: vec![],
                order_by: None,
                limit: None,
            },
        )
        .unwrap()
    else {
        panic!("expected Nodes");
    };
    assert!(nodes.is_empty());

    // Own absent inbox, owner access to absent inbox, and Ring2 EmitEvent to absent inbox stay allowed.
    assert!(matches!(
        w1_plain.execute_read(mem.as_ref(), StoreRead::Node { id: "inbox:race:worker1".into() }),
        Ok(StoreReadResult::Node(None))
    ));
    assert!(w1_plain
        .authorize_commit_nodes(
            mem.as_ref(),
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox:race:worker1".into()),
                tags: vec!["inbox".into()],
                owner: "agent:worker1".into(),
                body: json!({}),
            }],
        )
        .is_ok());
    let carol = mk_pol("human:carol", true, true, None);
    assert!(matches!(
        carol.execute_read(mem.as_ref(), StoreRead::Node { id: absent.into() }),
        Ok(StoreReadResult::Node(None))
    ));
    assert!(mk_pol("agent:race_ok", false, true, None)
        .authorize_commit_nodes(mem.as_ref(), &[], &[emit_op("agent:race_ok", absent)])
        .is_ok());
}

#[test]
fn declarative_node_tag_entries_target_auth_and_unfiltered_parity() {
    use impromptu_store::policy::{check_backend_targeted_read, PolicyRbacDoc};
    use impromptu_store::{ReadAuthContext, ReadAuthorizerHandle, SqlVal, StoreBackend};
    use std::cell::RefCell;

    let nte = |id: Option<&str>, tag: Option<&str>| StoreRead::NodeTagEntries {
        id: id.map(str::to_string),
        tag: tag.map(str::to_string),
        before_ts: None,
        before_id: None,
        limit: Some(50),
    };

    let (store, mem) = make_store();
    setup_members_and_scope_tables(&store);

    let rbac_json = json!({
        "enabled": true,
        "members_table": "store_members",
        "scope_acl_table": "scope_acls",
        "scope_tag_prefix": "scope:",
        "scope_node_id_prefix": "secret:",
        "enforce_scope_acls": true,
        "guest_allow_read_own_node": true,
        "guest_read_allow_tags": ["public"],
        "node_id_prefix_rules": {
            "admin:": {
                "min_read_role": "admin",
                "min_write_role": "admin"
            },
            "state:human:": {
                "min_read_role": "member",
                "min_write_role": "member",
                "self_owned_human_allowed": true
            }
        },
        "tenancy": { "mode": "single_user", "owner": "human:carol" }
    });
    let rbac: PolicyRbacDoc = serde_json::from_value(rbac_json.clone()).expect("rbac doc");

    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[
            CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["meta".into()],
                owner: "store".into(),
                body: json!({ "multi_user": true }),
            },
            CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into(), "shared".into()],
                owner: "store".into(),
                body: rbac_json,
            },
            member_row("human:carol", "owner"),
            member_row("human:alice", "member"),
            member_row("human:bob", "member"),
            member_row("human:gary", "guest"),
            row_put(
                "store_members",
                "human:revoked",
                &[
                    ("principal", SqlVal::Text("human:revoked".into())),
                    ("role", SqlVal::Text("member".into())),
                    ("status", SqlVal::Text("revoked".into())),
                ],
            ),
            scope_acl_row("eng", None, false, json!(["guest", "member", "admin"]), json!([])),
            scope_acl_row("ops", None, false, json!(["member", "admin"]), json!([])),
            scope_acl_row("vault", None, true, json!(["owner"]), json!([])),
            CommitOp::PutNode {
                id: Some("doc:pub".into()),
                tags: vec!["public".into(), "shared".into()],
                owner: "human:carol".into(),
                body: json!({ "ok": true }),
            },
            CommitOp::PutNode {
                id: Some("doc:owner-only".into()),
                tags: vec!["shared".into(), "visibility:owner_only".into()],
                owner: "human:carol".into(),
                body: json!({ "secret": 1 }),
            },
            CommitOp::PutNode {
                id: Some("doc:alice-priv".into()),
                tags: vec!["shared".into(), "visibility:private".into()],
                owner: "human:alice".into(),
                body: json!({ "secret": 2 }),
            },
            CommitOp::PutNode {
                id: Some("doc:ops".into()),
                tags: vec!["shared".into(), "scope:ops".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("doc:vault".into()),
                tags: vec!["shared".into(), "scope:vault".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("secret:vault".into()),
                tags: vec!["shared".into(), "scope:vault".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("admin:cfg".into()),
                tags: vec!["shared".into()],
                owner: "human:carol".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("state:human:gary:prefs".into()),
                tags: vec!["shared".into()],
                owner: "human:gary".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("doc:gary-own".into()),
                tags: vec!["shared".into()],
                owner: "human:gary".into(),
                body: json!({}),
            },
        ],
    )
    .expect("seed");

    let authz = store
        .declarative_policy_read_authorizer()
        .expect("declarative authorizer");
    let base_read = |req: StoreRead| mem.read(req);
    let pol_for = |principal: &str| SessionReadPolicy::Principal {
        bound: principal.into(),
        is_human: true,
        restricted_tables: Default::default(),
        multi_user: true,
        authorizer: Some(ReadAuthorizerHandle::new(Arc::clone(&authz))),
    };

    let cases: &[(&str, &str, bool)] = &[
        // Owner (human:carol)
        ("human:carol", "doc:pub", true),
        ("human:carol", "doc:owner-only", true),
        ("human:carol", "doc:vault", true),
        ("human:carol", "secret:vault", true),
        ("human:carol", "admin:cfg", true),
        ("human:carol", POLICY_RBAC, true),
        ("human:carol", "doc:alice-priv", false),
        // Member (human:alice) — owns doc:alice-priv
        ("human:alice", "doc:pub", true),
        ("human:alice", "doc:alice-priv", true),
        ("human:alice", "doc:ops", true),
        ("human:alice", "doc:owner-only", false),
        ("human:alice", "doc:vault", false),
        ("human:alice", "secret:vault", false),
        ("human:alice", "secret:absent", false),
        ("human:alice", "admin:cfg", false),
        ("human:alice", "admin:absent", false),
        // Member (human:bob) — foreign private node
        ("human:bob", "doc:alice-priv", false),
        // Guest (human:gary)
        ("human:gary", "doc:pub", true),
        ("human:gary", "doc:gary-own", true),
        ("human:gary", "doc:owner-only", false),
        ("human:gary", "doc:alice-priv", false),
        ("human:gary", "doc:ops", false),
        ("human:gary", "doc:vault", false),
        ("human:gary", "secret:vault", false),
        ("human:gary", "secret:absent", false),
        ("human:gary", "admin:cfg", false),
        ("human:gary", "state:human:gary:prefs", false),
        ("human:gary", POLICY_RBAC, false),
        ("human:gary", "policy:absent", false),
        ("human:gary", "doc:absent", false),
        // Revoked member
        ("human:revoked", "doc:pub", false),
    ];

    for &(who, raw_id, want) in cases {
        let ctx = read_ctx(who, true);
        let pol = pol_for(who);
        let forms = [
            raw_id.to_string(),
            format!(" {raw_id} "),
            format!("node:{raw_id}"),
        ];
        for form in &forms {
            let node_req = StoreRead::Node { id: form.clone() };
            let nte_req = nte(Some(form), None);
            let nte_tagged = nte(Some(form), Some("shared"));
            let snap_req = StoreRead::Snapshot {
                reads: vec![nte(Some("doc:pub"), None), nte_req.clone()],
            };
            let node_res = authz.can_read_target(&ctx, &node_req, &base_read);
            assert_eq!(node_res, Ok(want), "{who} Node({form:?})");
            assert_eq!(
                authz.can_read_target(&ctx, &nte_req, &base_read),
                node_res,
                "{who} NodeTagEntries({form:?})"
            );
            assert_eq!(
                authz.can_read_target(&ctx, &nte_tagged, &base_read),
                node_res,
                "{who} tagged NodeTagEntries({form:?})"
            );
            assert_eq!(
                authz.can_read_target(&ctx, &snap_req, &base_read),
                Ok(want),
                "{who} Snapshot(NodeTagEntries({form:?}))"
            );
            assert_eq!(
                check_backend_targeted_read(mem.as_ref(), &rbac, who, true, true, &nte_req),
                Ok(want),
                "{who} check_backend_targeted_read({form:?})"
            );
            if !want {
                let node_err = pol.execute_read(mem.as_ref(), node_req).expect_err("node deny");
                let nte_err = pol.execute_read(mem.as_ref(), nte_req).expect_err("nte deny");
                let snap_err = pol.execute_read(mem.as_ref(), snap_req).expect_err("snap deny");
                assert_eq!(nte_err.code, node_err.code, "{who} {form:?}");
                assert_eq!(nte_err.message, OPAQUE_PERMISSION_DENIED, "{who} {form:?}");
                assert_eq!(snap_err.code, node_err.code, "{who} snap {form:?}");
                assert_eq!(snap_err.message, OPAQUE_PERMISSION_DENIED, "{who} snap {form:?}");
            }
        }
    }

    // Present vs. absent unauthorized policy:* and scope_node_id_prefix errors are identical.
    for (who, present, absent) in [
        ("human:gary", POLICY_RBAC, "policy:absent"),
        ("human:gary", "secret:vault", "secret:absent"),
        ("human:alice", "secret:vault", "secret:absent"),
        ("human:alice", "admin:cfg", "admin:absent"),
    ] {
        let pol = pol_for(who);
        let ep = pol.execute_read(mem.as_ref(), nte(Some(present), None)).unwrap_err();
        let ea = pol.execute_read(mem.as_ref(), nte(Some(absent), None)).unwrap_err();
        assert_eq!((ep.code, ep.message), (ea.code, ea.message), "{who} {present} vs {absent}");
    }

    // Unfiltered NodeTagEntries (None / "" / "   ") stay allowed for non-revoked callers
    // with zero blank target-node lookups and per-node filtering intact; revoked stays denied.
    for (who, want_ids) in [
        (
            "human:alice",
            vec!["doc:alice-priv", "doc:gary-own", "doc:ops", "doc:pub", POLICY_RBAC, "state:human:gary:prefs"],
        ),
        // `eval_can_read_node` permits `state:human:gary:prefs` via `self_owned_human_allowed`
        // (`node.owner == principal`), whereas `is_target_id_read_authorized_sync` checks
        // `clean == principal` on targeted reads (pre-existing, matching `StoreRead::Node`).
        ("human:gary", vec!["doc:gary-own", "doc:pub", "state:human:gary:prefs"]),
    ] {
        let ctx = read_ctx(who, true);
        let pol = pol_for(who);
        for blank in [None, Some(""), Some("   ")] {
            for tag in [None, Some("shared")] {
                let seen_blank = RefCell::new(Vec::new());
                let counting = |req: StoreRead| {
                    if let StoreRead::Node { ref id } = req {
                        if id.trim().is_empty() {
                            seen_blank.borrow_mut().push(id.clone());
                        }
                    }
                    mem.read(req)
                };
                assert_eq!(
                    authz.can_read_target(&ctx, &nte(blank, tag), &counting),
                    Ok(true),
                    "{who} blank={blank:?} tag={tag:?}"
                );
                assert!(seen_blank.borrow().is_empty(), "{who} blank lookup");
            }
            let StoreReadResult::NodeTagEntries(entries) = pol
                .execute_read(mem.as_ref(), nte(blank, Some("shared")))
                .expect("unfiltered scan")
            else {
                panic!("expected NodeTagEntries");
            };
            let mut got: Vec<&str> = entries.iter().map(|e| e.node_id.as_str()).collect();
            got.sort_unstable();
            let mut expected = want_ids.clone();
            expected.sort_unstable();
            assert_eq!(got, expected, "{who} filtered scan blank={blank:?}");
        }
    }
    let revoked_ctx = read_ctx("human:revoked", true);
    let revoked_pol = pol_for("human:revoked");
    for blank in [None, Some(""), Some("   ")] {
        for tag in [None, Some("shared")] {
            let req = nte(blank, tag);
            assert_eq!(authz.can_read_target(&revoked_ctx, &req, &base_read), Ok(false));
            let err = revoked_pol.execute_read(mem.as_ref(), req).expect_err("revoked deny");
            assert_eq!(err.message, OPAQUE_PERMISSION_DENIED);
        }
    }

    // Absent and disabled policy:rbac (and SingleUser) stay unchanged.
    for seed_disabled in [false, true] {
        let (su_store, su_mem) = make_store();
        let mut ops = vec![CommitOp::PutNode {
            id: Some("doc:owner-only".into()),
            tags: vec!["shared".into(), "visibility:owner_only".into()],
            owner: "human:owner".into(),
            body: json!({}),
        }];
        if seed_disabled {
            ops.push(CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: json!({ "enabled": false }),
            });
        }
        commit_as(&su_store, "store", CommitProvenance::Directive, &[], &ops).expect("seed su");
        let su_authz = su_store.declarative_policy_read_authorizer().unwrap();
        let su_read = |req: StoreRead| su_mem.read(req);
        for (principal, is_human, multi_user) in [
            ("human:owner", true, false),
            ("agent:w1", false, false),
            ("human:gary", true, true),
        ] {
            let ctx = ReadAuthContext {
                principal: principal.into(),
                is_human,
                multi_user,
            };
            for id in [None, Some("   "), Some("doc:owner-only"), Some(POLICY_RBAC)] {
                assert_eq!(
                    su_authz.can_read_target(&ctx, &nte(id, Some("shared")), &su_read),
                    Ok(true),
                    "disabled={seed_disabled} {principal} id={id:?}"
                );
            }
        }
    }
}

#[test]
fn declarative_guest_owner_fallback_excludes_system_prefix_nodes() {
    use impromptu_store::StoreBackend;

    let nte = |id: &str| StoreRead::NodeTagEntries {
        id: Some(id.to_string()),
        tag: None,
        before_ts: None,
        before_id: None,
        limit: Some(50),
    };

    let (store, mem) = make_store();
    setup_members_and_scope_tables(&store);

    let rbac_json = json!({
        "enabled": true,
        "members_table": "store_members",
        "scope_acl_table": "scope_acls",
        "scope_tag_prefix": "scope:",
        "enforce_scope_acls": true,
        "guest_allow_read_own_node": true,
        "guest_read_allow_tags": ["public"],
        "tenancy": { "mode": "single_user", "owner": "human:carol" }
    });

    // Seed human:gary as an Owner first so gary legitimately owns channel-less system:* nodes,
    // store:meta, and msg-guest-owned, then demote gary to Guest.
    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[
            CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["meta".into()],
                owner: "human:gary".into(),
                body: json!({ "multi_user": true }),
            },
            CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: rbac_json,
            },
            member_row("human:carol", "owner"),
            member_row("human:ada", "admin"),
            member_row("human:mike", "member"),
            member_row("human:gary", "owner"),
            CommitOp::PutNode {
                id: Some("human:gary".into()),
                tags: vec!["human".into()],
                owner: "store".into(),
                body: json!({}),
            },
        ],
    )
    .expect("seed roster");

    commit_as(
        &store,
        "human:gary",
        CommitProvenance::Directive,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("msg-guest-owned".into()),
                tags: vec!["note".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "text": "mine" }),
            },
            CommitOp::PutNode {
                id: Some("msg-public".into()),
                tags: vec!["public".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "text": "pub" }),
            },
            CommitOp::PutNode {
                id: Some("system:public_notice".into()),
                tags: vec!["public".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "text": "notice" }),
            },
        ],
    )
    .expect("seed allowed nodes");

    let authz = store.policy_engine().unwrap().read_authorizer();
    let base_read = |req: StoreRead| mem.read(req);
    let gary = read_ctx("human:gary", true);
    let sys_ids = ["system:maintenance", "system:cloud_health", "system:custom"];
    let store_only_ids = ["store:owner_pin", "store:meta2", "store:"];

    let check_sys_targets_denied = |phase: &str| {
        for raw in sys_ids.into_iter().chain(store_only_ids) {
            let variants = [
                raw.to_string(),
                format!(" {raw} "),
                format!("node:{raw}"),
                format!("  node:{raw}  "),
                format!("node: {raw}"),
            ];
            for v in &variants {
                for (kind, req) in [
                    ("Node", StoreRead::Node { id: v.clone() }),
                    ("NodeTagEntries", nte(v)),
                    (
                        "Edges.src",
                        StoreRead::Edges {
                            src: Some(v.clone()),
                            dst: None,
                            kind: None,
                        },
                    ),
                    (
                        "Edges.dst",
                        StoreRead::Edges {
                            src: None,
                            dst: Some(v.clone()),
                            kind: None,
                        },
                    ),
                ] {
                    assert_eq!(
                        authz.can_read_target(&gary, &req, &base_read),
                        Ok(false),
                        "{phase} {kind}({v:?}) must return Ok(false)"
                    );
                }
            }
        }
    };

    // Absent phase as Guest.
    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[member_row("human:gary", "guest")],
    )
    .expect("demote absent");
    check_sys_targets_denied("absent");

    // Promote back to Owner, create owned channel-less system:* nodes, then demote to Guest.
    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[member_row("human:gary", "owner")],
    )
    .expect("promote");
    commit_as(
        &store,
        "human:gary",
        CommitProvenance::Directive,
        &[],
        &sys_ids
            .iter()
            .map(|id| CommitOp::PutNode {
                id: Some((*id).into()),
                tags: vec!["kind:system".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "draining": true }),
            })
            .collect::<Vec<_>>(),
    )
    .expect("gary creates system nodes as owner");
    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &store_only_ids
            .iter()
            .map(|id| CommitOp::PutNode {
                id: Some((*id).into()),
                tags: vec!["system".into(), "auth:pin".into()],
                owner: "human:gary".into(),
                body: json!({ "owner_login": "gary@example.com", "principal": "human:gary" }),
            })
            .collect::<Vec<_>>(),
    )
    .expect("store seeds gary-owned store-only nodes");
    commit_as(
        &store,
        "store",
        CommitProvenance::Directive,
        &[],
        &[member_row("human:gary", "guest")],
    )
    .expect("demote present");

    // Present phase: identical Ok(false) on can_read_node and can_read_target.
    check_sys_targets_denied("present");
    for raw in sys_ids.into_iter().chain(store_only_ids) {
        let node = store.node_get(raw).unwrap().expect("present restricted node");
        assert_eq!(node.owner, "human:gary");
        assert_eq!(
            authz.can_read_node(&gary, &node, Some(&base_read)),
            Ok(false),
            "present can_read_node({raw})"
        );
        let mut padded = node.clone();
        padded.id = format!(" {raw} ");
        assert_eq!(
            authz.can_read_node(&gary, &padded, Some(&base_read)),
            Ok(false),
            "present can_read_node(padded {raw})"
        );
        let mut prefixed = node;
        prefixed.id = format!(" node: {raw} ");
        assert_eq!(
            authz.can_read_node(&gary, &prefixed, Some(&base_read)),
            Ok(false),
            "present can_read_node(node: {raw})"
        );
    }

    // Self node, owned msg-guest-owned, owned store:meta, and guest_read_allow_tags stay allowed.
    for id in [
        "human:gary",
        "msg-guest-owned",
        STORE_META_NODE_ID,
        "msg-public",
        "system:public_notice",
    ] {
        let node = store.node_get(id).unwrap().expect(id);
        assert_eq!(
            authz.can_read_node(&gary, &node, Some(&base_read)),
            Ok(true),
            "guest can_read_node({id})"
        );
        assert_eq!(
            authz.can_read_target(&gary, &StoreRead::Node { id: id.into() }, &base_read),
            Ok(true),
            "guest can_read_target({id})"
        );
    }

    // Owner, Admin, Member, and agent:* reads of system:maintenance and store:owner_pin stay allowed.
    for readable_id in ["system:maintenance", "store:owner_pin"] {
        let node = store.node_get(readable_id).unwrap().unwrap();
        for (who, is_human) in [
            ("human:carol", true),
            ("human:ada", true),
            ("human:mike", true),
            ("agent:w1", false),
            ("agent:lead", false),
        ] {
            let ctx = read_ctx(who, is_human);
            assert_eq!(
                authz.can_read_node(&ctx, &node, Some(&base_read)),
                Ok(true),
                "{who} can_read_node({readable_id})"
            );
            assert_eq!(
                authz.can_read_target(
                    &ctx,
                    &StoreRead::Node {
                        id: readable_id.into(),
                    },
                    &base_read,
                ),
                Ok(true),
                "{who} can_read_target({readable_id})"
            );
        }
    }
}

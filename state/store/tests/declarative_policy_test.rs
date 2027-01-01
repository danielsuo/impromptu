//! End-to-end tests for the pure, domain-free declarative `policy:*` engine,
//! server-clock fenced `lease:*` pipeline, bounded `pattern` engine, and
//! `DeclarativePolicyReadAuthorizer`.

use impromptu_store::policy::model::is_declarative_policy_node_id;
use impromptu_store::policy::pattern::{patterns_overlap, validate_lock_glob, CompiledRegex};
use impromptu_store::{
    host_protected_writes_rules, in_memory_store, is_policy_node_id,
    register_lease_commit_pipeline, Caller, ColSpec, ColType, CommitError, CommitMeta, CommitOp,
    CommitProvenance, CompiledPolicyBundle, Handle, MemoryBackend, Precondition, ProtectedWrites,
    ReadAuthContext, SqlVal, Store, StoreEvent, StoreRead, StoreReadResult, TableSpec,
    ALL_POLICY_NODE_IDS, DEFAULT_LEASE_TTL_MS, LEASE_COMPLETED_TAG, LEASE_NODE_KIND,
    MAX_LEASE_TTL_MS, MIN_LEASE_TTL_MS, OMITTED_ACTOR, POLICY_EDGE_RULES, POLICY_GRAPH_SCHEMA,
    POLICY_NODE_RULES, POLICY_PROTECTED_WRITES, POLICY_RBAC, POLICY_STATE_MACHINE,
    POLICY_TABLE_RULES, POLICY_TAG_RULES, STORE_PRINCIPAL,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

fn put_policy(store: &Store, caller: &Caller, id: &str, body: serde_json::Value) -> Result<(), CommitError> {
    store
        .commit_as(
            caller,
            &[],
            &[CommitOp::PutNode {
                id: Some(id.to_string()),
                tags: vec!["policy".to_string()],
                owner: OMITTED_ACTOR.to_string(),
                body,
            }],
        )
        .map(|_| ())
}

fn ensure_table(store: &Store, name: &str, pk: &str, cols: &[(&str, ColType)]) {
    let col_specs: Vec<ColSpec> = cols
        .iter()
        .map(|(cname, ctype)| ColSpec::new(*cname, *ctype))
        .collect();
    let spec = TableSpec::new(name, pk, col_specs).with_versioned(true);
    store.ensure_table_spec(&spec).unwrap();
}

#[test]
fn pattern_regex_and_glob_overlap_bounded() {
    let re = CompiledRegex::compile(r"^[a-z0-9_-]{1,16}$", false).unwrap();
    assert!(re.is_match("chan_1"));
    assert!(!re.is_match("BAD"));
    assert!(!re.is_match(""));

    let ci = CompiledRegex::compile(r"(secret|token)=[a-z0-9]+", true).unwrap();
    assert!(ci.is_match("Authorization: TOKEN=abc123"));
    assert!(!ci.is_match("hello world"));

    // Unbalanced / oversized patterns fail closed.
    assert!(CompiledRegex::compile("(unclosed", false).is_err());
    assert!(CompiledRegex::compile(&"a".repeat(5000), false).is_err());

    assert!(validate_lock_glob("src/*.rs").is_ok());
    assert!(patterns_overlap("src/**", "src/lib.rs"));
    assert!(patterns_overlap("src/a/*.rs", "src/*/foo.rs"));
    assert!(!patterns_overlap("src/*.rs", "tests/*.rs"));
}

#[test]
fn policy_docs_fail_closed_and_require_owner() {
    let store = in_memory_store();
    let owner = Caller::new("human:alice");
    let agent = Caller::new("agent:w1");

    // Non-owner cannot write policy:* nodes.
    let err = put_policy(&store, &agent, POLICY_RBAC, json!({ "enabled": true })).unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // Unknown policy:* node IDs still fail closed in direct bundle compilation APIs.
    let err = CompiledPolicyBundle::compile_policy_node("policy:unknown_rule", &json!({}))
        .unwrap_err();
    assert!(err.contains("unknown policy node id"), "{err}");
    let err = CompiledPolicyBundle::from_raw_docs(&BTreeMap::from([(
        "policy:unknown_rule".to_string(),
        json!({}),
    )]))
    .unwrap_err();
    assert!(err.contains("unknown policy node id"), "{err}");

    // Unknown fields rejected (`deny_unknown_fields`).
    let err = put_policy(&store, &owner, POLICY_RBAC, json!({ "bogus_field": 1 })).unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");

    // Malformed regex inside policy:tag_rules rejected.
    let err = put_policy(
        &store,
        &owner,
        POLICY_TAG_RULES,
        json!({ "rules": [{ "prefix": "tag:", "syntax_regex": "(unclosed" }] }),
    )
    .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");

    // Atomic batch previews policy:* node in the same commit.
    let err = store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(POLICY_GRAPH_SCHEMA.into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "nodes": [{
                            "kind": "widget",
                            "required_fields": ["title"],
                            "deny_unknown_fields": true
                        }]
                    }),
                },
                CommitOp::PutNode {
                    id: Some("widget:1".into()),
                    tags: vec!["widget".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "wrong": 1 }),
                },
            ],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");
}

#[test]
fn policy_protected_writes_extend_and_replace_defaults() {
    let store = in_memory_store();
    let owner = Caller::new("human:alice");
    let agent = Caller::new("agent:w1");

    ensure_table(&store, "custom_admin", "id", &[("id", ColType::Text)]);
    ensure_table(&store, "tool_grants", "id", &[("id", ColType::Text)]);

    put_policy(
        &store,
        &owner,
        POLICY_PROTECTED_WRITES,
        json!({
            "replace_defaults": false,
            "human_only_tables": ["custom_admin"],
            "protected_node_id_prefixes": ["secret_cfg:"],
            "isolated_edge_kinds": ["private_rel"]
        }),
    )
    .unwrap();

    // Custom human-only table & prefix block agent, while default `tool_grants` remains blocked.
    let mut vals = BTreeMap::new();
    vals.insert("id".into(), SqlVal::Text("r1".into()));
    for tbl in ["custom_admin", "tool_grants"] {
        let err = store
            .commit_as(
                &agent,
                &[],
                &[CommitOp::TablePut {
                    table: tbl.into(),
                    pk: SqlVal::Text("r1".into()),
                    values: vals.clone(),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap_err();
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{tbl}: {err:?}");
    }

    let err = store
        .commit_as(
            &agent,
            &[],
            &[CommitOp::PutNode {
                id: Some("secret_cfg:1".into()),
                tags: vec!["cfg".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // Replace defaults: `tool_grants` is no longer blocked, `custom_admin` stays blocked,
    // and canonical declarative `policy:*` nodes remain unconditionally owner-only.
    put_policy(
        &store,
        &owner,
        POLICY_PROTECTED_WRITES,
        json!({
            "replace_defaults": true,
            "human_only_tables": ["custom_admin"]
        }),
    )
    .unwrap();
    store
        .commit_as(
            &agent,
            &[],
            &[CommitOp::TablePut {
                table: "tool_grants".into(),
                pk: SqlVal::Text("r1".into()),
                values: vals,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();
    let err = put_policy(&store, &agent, POLICY_TAG_RULES, json!({ "rules": [] })).unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");
}

#[test]
fn policy_rbac_members_scope_acls_elevations_and_read_authorizer() {
    let store = in_memory_store();
    let owner = Caller::new("human:alice");
    let admin = Caller::new("human:bob");
    let member = Caller::new("human:carol");
    let agent = Caller::new("agent:w1");

    store.set_multi_user(true).unwrap();

    ensure_table(
        &store,
        "store_members",
        "principal",
        &[
            ("principal", ColType::Text),
            ("role", ColType::Text),
            ("status", ColType::Text),
            ("external_iss", ColType::Text),
        ],
    );
    ensure_table(
        &store,
        "channel_acls",
        "channel",
        &[
            ("channel", ColType::Text),
            ("read_roles", ColType::Json),
            ("write_roles", ColType::Json),
            ("allow_principals", ColType::Json),
            ("deny_principals", ColType::Json),
            ("owner_only_write", ColType::Bool),
        ],
    );
    ensure_table(
        &store,
        "elevations",
        "id",
        &[
            ("id", ColType::Text),
            ("principal", ColType::Text),
            ("power_group", ColType::Text),
            ("status", ColType::Text),
            ("expires_at_ms", ColType::Int),
        ],
    );
    ensure_table(&store, "audit_log", "id", &[("id", ColType::Text)]);

    let now_ms = store.now_ms();
    let sc = Caller::store();
    for (p, r, st) in [
        ("human:alice", "owner", "active"),
        ("human:bob", "admin", "active"),
        ("human:carol", "member", "active"),
    ] {
        let mut m = BTreeMap::new();
        m.insert("principal".into(), SqlVal::Text(p.into()));
        m.insert("role".into(), SqlVal::Text(r.into()));
        m.insert("status".into(), SqlVal::Text(st.into()));
        m.insert("external_iss".into(), SqlVal::Text("corp".into()));
        store
            .commit_as(
                &sc,
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(p.into()),
                    values: m,
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();
    }

    put_policy(
        &store,
        &owner,
        POLICY_RBAC,
        json!({
            "enabled": true,
            "members_table": "store_members",
            "scope_acl_table": "channel_acls",
            "scope_tag_prefix": "room:",
            "scope_body_fields": ["room"],
            "enforce_scope_acls": true,
            "elevations_table": "elevations",
            "acl_tables": ["channel_acls"],
            "acl_manage_min_role": "owner",
            "acl_manage_elevation": "channels_admin",
            "revoked_tags": ["status:suspended"],
            "restricted_read_tables": ["audit_log"],
            "table_rules": {
                "store_members": {
                    "write_min_role": "admin",
                    "admin_max_role_value": "member",
                    "role_col": "role",
                    "status_col": "status",
                    "immutable_cols": ["external_iss"],
                    "last_owner_guard": true
                },
                "elevations": {
                    "write_min_role": "owner",
                    "allow_self_pending_insert": true,
                    "status_gate_roles": { "active": "owner" }
                }
            },
            "node_kind_rules": {
                "post": {
                    "body_field_prefix_min_roles": [
                        { "field": "op", "prefix": "admin.", "min_role": "admin" }
                    ]
                }
            }
        }),
    )
    .unwrap();

    // Last-owner guard blocks owner demoting self when sole owner.
    let mut demote = BTreeMap::new();
    demote.insert("role".into(), SqlVal::Text("admin".into()));
    let err = store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::TablePatch {
                table: "store_members".into(),
                pk: SqlVal::Text("human:alice".into()),
                fields: demote,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PreconditionFailed(_)), "{err:?}");

    // Admin cannot promote self to owner or mutate immutable external_iss.
    let mut promo = BTreeMap::new();
    promo.insert("role".into(), SqlVal::Text("owner".into()));
    let err = store
        .commit_as(
            &admin,
            &[],
            &[CommitOp::TablePatch {
                table: "store_members".into(),
                pk: SqlVal::Text("human:bob".into()),
                fields: promo,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // Member cannot post `op: "admin.nuke"`, admin can.
    let err = store
        .commit_as(
            &member,
            &[],
            &[CommitOp::PutNode {
                id: Some("post:1".into()),
                tags: vec!["post".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "op": "admin.nuke" }),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // Scope ACL restricts room "ops" to admin+owner writes and member+admin reads.
    let mut acl_vals = BTreeMap::new();
    acl_vals.insert("channel".into(), SqlVal::Text("ops".into()));
    acl_vals.insert("read_roles".into(), SqlVal::Json(json!(["admin", "member"])));
    acl_vals.insert("write_roles".into(), SqlVal::Json(json!(["admin"])));
    acl_vals.insert("allow_principals".into(), SqlVal::Json(json!([])));
    acl_vals.insert("deny_principals".into(), SqlVal::Json(json!(["agent:w1"])));
    acl_vals.insert("owner_only_write".into(), SqlVal::Bool(false));
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::TablePut {
                table: "channel_acls".into(),
                pk: SqlVal::Text("ops".into()),
                values: acl_vals,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();

    // Member and explicitly-denied agent cannot write into room:ops, admin can.
    for denied in [&member, &agent] {
        let err = store
            .commit_as(
                denied,
                &[],
                &[CommitOp::PutNode {
                    id: Some("msg:ops-1".into()),
                    tags: vec!["post".into(), "room:ops".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "room": "ops" }),
                }],
            )
            .unwrap_err();
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");
    }

    store
        .commit_as(
            &admin,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg:ops-1".into()),
                tags: vec!["post".into(), "room:ops".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "room": "ops" }),
            }],
        )
        .unwrap();

    // Admin can insert pending self-elevation, cannot self-activate; owner activates -> admin can edit ACL.
    let mut elev = BTreeMap::new();
    elev.insert("id".into(), SqlVal::Text("el-1".into()));
    elev.insert("principal".into(), SqlVal::Text("human:bob".into()));
    elev.insert("power_group".into(), SqlVal::Text("channels_admin".into()));
    elev.insert("status".into(), SqlVal::Text("pending".into()));
    elev.insert("expires_at_ms".into(), SqlVal::Int(now_ms + 60_000));
    store
        .commit_as(
            &admin,
            &[Precondition::TableVersion {
                table: "elevations".into(),
                pk: SqlVal::Text("el-1".into()),
                expected: 0,
            }],
            &[CommitOp::TablePut {
                table: "elevations".into(),
                pk: SqlVal::Text("el-1".into()),
                values: elev,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();

    let mut act = BTreeMap::new();
    act.insert("status".into(), SqlVal::Text("active".into()));
    let err = store
        .commit_as(
            &admin,
            &[],
            &[CommitOp::TablePatch {
                table: "elevations".into(),
                pk: SqlVal::Text("el-1".into()),
                fields: act.clone(),
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::TablePatch {
                table: "elevations".into(),
                pk: SqlVal::Text("el-1".into()),
                fields: act,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();

    // ReadAuthorizer checks: member can read msg:ops-1, agent:w1 is denied by deny_principals;
    // restricted_read_tables hides audit_log from non-owners.
    let authz = store.declarative_policy_read_authorizer().unwrap();
    let msg_node = store.node_get("msg:ops-1").unwrap().unwrap();
    let read_fn = |req: StoreRead| store.backend().read(req);
    let read_ref: &impromptu_store::StoreReadFn<'_> = &read_fn;

    let ctx_member = ReadAuthContext {
        principal: "human:carol".into(),
        is_human: true,
        multi_user: true,
    };
    let ctx_agent = ReadAuthContext {
        principal: "agent:w1".into(),
        is_human: false,
        multi_user: true,
    };
    let ctx_owner = ReadAuthContext {
        principal: "human:alice".into(),
        is_human: true,
        multi_user: true,
    };
    assert!(authz.can_read_node(&ctx_member, &msg_node, Some(read_ref)).unwrap());
    assert!(!authz.can_read_node(&ctx_agent, &msg_node, Some(read_ref)).unwrap());
    assert!(!authz.can_read_table(&ctx_member, "audit_log", Some(read_ref)).unwrap());
    assert!(authz.can_read_table(&ctx_owner, "audit_log", Some(read_ref)).unwrap());
    assert!(!authz.allows_owner_only(&ctx_member, Some(read_ref)).unwrap());
    assert!(authz.allows_owner_only(&ctx_owner, Some(read_ref)).unwrap());
    assert!(authz.on_event(&StoreEvent {
        seq: 1,
        created_at: 0,
        kind: "node.put".into(),
        actor: "human:alice".into(),
        target: POLICY_RBAC.into(),
        payload: json!({}),
        client_op_id: None,
    }));
}

#[test]
fn policy_graph_schema_and_table_rules() {
    let store = in_memory_store();
    let owner = Caller::new("human:alice");
    let agent = Caller::new("agent:w1");

    ensure_table(
        &store,
        "read_cursors",
        "id",
        &[
            ("id", ColType::Text),
            ("principal", ColType::Text),
            ("scope", ColType::Text),
            ("seq", ColType::Int),
            ("updated_at_ms", ColType::Int),
        ],
    );

    put_policy(
        &store,
        &owner,
        POLICY_GRAPH_SCHEMA,
        json!({
            "enforce_registered_schemas": true,
            "require_non_empty_edge_kinds": true,
            "nodes": [{
                "kind": "room",
                "required_fields": ["name"],
                "field_types": { "name": "string" },
                "id_regex": "^room:[a-z0-9_-]{1,32}$",
                "field_equals_id_suffix": ["name"]
            }]
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &owner,
        POLICY_TABLE_RULES,
        json!({
            "tables": {
                "read_cursors": {
                    "pk_format": {
                        "kind": "self_length_prefixed",
                        "prefix": "rm:",
                        "principal_col": "principal",
                        "scope_col": "scope",
                        "id_col": "id",
                        "max_scope_bytes": 64
                    },
                    "allowed_ops": ["put", "patch"],
                    "allowed_columns": ["id", "principal", "scope", "seq", "updated_at_ms"],
                    "require_silent": true,
                    "monotonic_max_cols": ["seq"],
                    "non_negative_cols": ["seq"],
                    "stamp_now_cols": ["updated_at_ms"]
                }
            }
        }),
    )
    .unwrap();

    // Graph schema rejects bad id regex and mismatched suffix.
    let err = store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("room:BAD!".into()),
                tags: vec!["room".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "name": "BAD!" }),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");

    let err = store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("room:general".into()),
                tags: vec!["room".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "name": "other" }),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");

    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("room:general".into()),
                tags: vec!["room".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "name": "general" }),
            }],
        )
        .unwrap();

    // Table rules: monotonic_max_cols clamps upward, stamp_now_cols stamps server_now_ms,
    // foreign principal PK denied, TableDelete denied.
    let pk = format!("rm:{}:{}:general", agent.principal.len(), agent.principal);
    let mut vals = BTreeMap::new();
    vals.insert("id".into(), SqlVal::Text(pk.clone()));
    vals.insert("principal".into(), SqlVal::Text(agent.principal.clone()));
    vals.insert("scope".into(), SqlVal::Text("general".into()));
    vals.insert("seq".into(), SqlVal::Int(10));
    vals.insert("updated_at_ms".into(), SqlVal::Int(1));
    let res = store
        .commit_as(
            &agent,
            &[],
            &[CommitOp::TablePut {
                table: "read_cursors".into(),
                pk: SqlVal::Text(pk.clone()),
                values: vals.clone(),
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();
    assert!(res.events.is_empty(), "require_silent should suppress events");

    // Stale write with seq=5 clamps to max(10, 5) = 10.
    vals.insert("seq".into(), SqlVal::Int(5));
    store
        .commit_as(
            &agent,
            &[],
            &[CommitOp::TablePut {
                table: "read_cursors".into(),
                pk: SqlVal::Text(pk.clone()),
                values: vals,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();
    let row = match store
        .backend()
        .read(StoreRead::TableGet {
            table: "read_cursors".into(),
            pk: SqlVal::Text(pk.clone()),
        })
        .unwrap()
    {
        StoreReadResult::TableRow(Some(r)) => r,
        other => panic!("unexpected row: {other:?}"),
    };
    assert_eq!(row.columns.get("seq"), Some(&SqlVal::Int(10)));

    let err = store
        .commit_as(
            &agent,
            &[],
            &[CommitOp::TableDelete {
                table: "read_cursors".into(),
                pk: SqlVal::Text(pk),
                actor: OMITTED_ACTOR.into(),
                silent: true,
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");
}

#[test]
fn policy_tag_node_edge_and_state_machine_rules() {
    let store = in_memory_store();
    let owner = Caller::new("human:alice");
    let worker = Caller::new("agent:alice--w1");
    let reviewer = Caller::new("agent:rev1");

    put_policy(
        &store,
        &owner,
        POLICY_TAG_RULES,
        json!({
            "rules": [{
                "prefix": "notify:",
                "syntax_regex": "^notify:(human|agent):[a-z0-9_./-]+$",
                "max_per_node": 2,
                "provenance_min_for_human_target": "directive",
                "allow_self_human_target": true
            }]
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &owner,
        POLICY_NODE_RULES,
        json!({
            "rules": [
                {
                    "selector": { "kinds": ["work"] },
                    "human_only_fields": ["approved_budget"],
                    "forbid_regex_fields": {
                        "fields": ["summary"],
                        "patterns": ["sk-[a-z0-9]{10,}"],
                        "forbid_bool_true_fields": ["bypass_gate"]
                    },
                    "monotonic_min_enum": {
                        "stage": ["draft", "verified", "shipped"]
                    },
                    "schema_from_field": {
                        "schema_field": "output_schema",
                        "target_field": "output",
                        "require_when_tags": ["status:done"],
                        "target_must_be_present_when_tags": ["status:done"]
                    }
                },
                {
                    "selector": { "kinds": ["lock"] },
                    "unique_active_lock": {
                        "paths_field": "paths",
                        "mode_field": "mode",
                        "expires_at_ms_field": "expires_at_ms"
                    }
                }
            ]
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &owner,
        POLICY_EDGE_RULES,
        json!({
            "rules": {
                "approves": {
                    "src_must_equal_caller": true,
                    "forbid_self_target_owner": true,
                    "owner_fields": ["owner"],
                    "implementer_edge_kinds": ["assigned_to"],
                    "check_controller_conflict": true,
                    "mutually_exclusive_with": ["blocks"]
                },
                "depends_on": {
                    "acyclic": { "max_depth": 16, "max_visited": 128 }
                }
            }
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &owner,
        POLICY_STATE_MACHINE,
        json!({
            "machines": [{
                "kind": "work",
                "tag_prefix": "status:",
                "single_value": true,
                "allowed_values": ["todo", "in_review", "done"],
                "require_incoming_edges": [{
                    "status": "done",
                    "edge_kind": "approves",
                    "default_count": 1,
                    "blocking_edge_kinds": ["blocks"],
                    "collapse_by_controller": true
                }],
                "require_field_if_tag": [{
                    "tag": "status:done",
                    "required_fields_any": ["summary"]
                }]
            }]
        }),
    )
    .unwrap();

    // Create two work items by owner.
    for wid in ["work:1", "work:2"] {
        store
            .commit_as(
                &owner,
                &[],
                &[CommitOp::PutNode {
                    id: Some(wid.into()),
                    tags: vec!["work".into(), "status:todo".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "summary": "clean",
                        "stage": "verified",
                        "output_schema": {
                            "type": "object",
                            "required": ["ok"],
                            "properties": { "ok": { "type": "boolean" } }
                        }
                    }),
                }],
            )
            .unwrap();
    }

    // Tag rule: non-directive agent cannot tag `notify:human:alice`.
    let err = store
        .commit_as(
            &reviewer,
            &[],
            &[CommitOp::AddTags {
                id: "work:1".into(),
                tags: vec!["notify:human:alice".into()],
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // Node rule: secret regex rejected; human_only_fields rejected for agent; enum regression rejected.
    let err = store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PatchNode {
                id: "work:1".into(),
                patch: json!({ "summary": "leaked sk-1234567890abcdef" }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");

    let err = store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PatchNode {
                id: "work:1".into(),
                patch: json!({ "stage": "draft" }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");

    // Edge rule: controller-conflicting agent (`agent:alice--w1`) cannot approve Alice's node.
    let err = store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutEdge {
                src: worker.principal.clone(),
                dst: Handle::Node("work:1".into()),
                kind: Some("approves".into()),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // Acyclic check: work:1 -> work:2, then work:2 -> work:1 rejected.
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutEdge {
                src: "work:1".into(),
                dst: Handle::Node("work:2".into()),
                kind: Some("depends_on".into()),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap();
    let err = store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutEdge {
                src: "work:2".into(),
                dst: Handle::Node("work:1".into()),
                kind: Some("depends_on".into()),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");

    // Dynamic schema_from_field: cannot enter status:done without matching `output`.
    let err = store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::RemoveTags {
                    id: "work:1".into(),
                    tags: vec!["status:todo".into()],
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::AddTags {
                    id: "work:1".into(),
                    tags: vec!["status:done".into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");

    // State machine: even with valid `output`, cannot enter status:done without `approves` edge.
    let err = store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PatchNode {
                    id: "work:1".into(),
                    patch: json!({ "output": { "ok": true } }),
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::RemoveTags {
                    id: "work:1".into(),
                    tags: vec!["status:todo".into()],
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::AddTags {
                    id: "work:1".into(),
                    tags: vec!["status:done".into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PreconditionFailed(_)), "{err:?}");

    // Independent reviewer approves, output matches dynamic schema -> status:done succeeds!
    store
        .commit_as(
            &reviewer,
            &[],
            &[CommitOp::PutEdge {
                src: reviewer.principal.clone(),
                dst: Handle::Node("work:1".into()),
                kind: Some("approves".into()),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap();

    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PatchNode {
                    id: "work:1".into(),
                    patch: json!({ "output": { "ok": true } }),
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::RemoveTags {
                    id: "work:1".into(),
                    tags: vec!["status:todo".into()],
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::AddTags {
                    id: "work:1".into(),
                    tags: vec!["status:done".into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
        .unwrap();

    // Unique active lock overlap fails with PreconditionFailed.
    let exp = store.now_ms() + 60_000;
    store
        .commit_as(
            &reviewer,
            &[],
            &[CommitOp::PutNode {
                id: Some("lock:1".into()),
                tags: vec!["lock".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({
                    "paths": ["src/**"],
                    "mode": "exclusive",
                    "expires_at_ms": exp
                }),
            }],
        )
        .unwrap();
    let err = store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("lock:2".into()),
                tags: vec!["lock".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({
                    "paths": ["src/main.rs"],
                    "mode": "exclusive",
                    "expires_at_ms": exp
                }),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PreconditionFailed(_)), "{err:?}");
}

#[test]
fn lease_pipeline_enforces_fencing_clock_and_terminal_completion() {
    let clock = Arc::new(AtomicI64::new(1_000_000));
    let cc = Arc::clone(&clock);
    let backend = Arc::new(
        MemoryBackend::new().with_clock(Arc::new(move || cc.load(Ordering::SeqCst))),
    );
    let store = Store::from_backend(backend);
    register_lease_commit_pipeline(&store).unwrap();

    let a1 = Caller::new("agent:a1");
    let a2 = Caller::new("agent:a2");

    // Reserved lease:store:* denied.
    let err = store
        .commit_as(
            &a1,
            &[],
            &[CommitOp::PutNode {
                id: Some("lease:store:after_loop".into()),
                tags: vec![LEASE_NODE_KIND.into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({
                    "holder_principal": a1.principal,
                    "holder_boot_id": "b1",
                    "fencing_token": 1,
                    "ttl_ms": 10_000
                }),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // Acquire clamps ttl_ms below MIN_LEASE_TTL_MS up to MIN_LEASE_TTL_MS.
    store
        .commit_as(
            &a1,
            &[Precondition::NodeVersion {
                id: "lease:job:j1".into(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some("lease:job:j1".into()),
                tags: vec![LEASE_NODE_KIND.into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({
                    "holder_principal": a1.principal,
                    "holder_boot_id": "b1",
                    "fencing_token": 1,
                    "ttl_ms": 100
                }),
            }],
        )
        .unwrap();
    let n1 = store.node_get("lease:job:j1").unwrap().unwrap();
    assert_eq!(n1.body["ttl_ms"], MIN_LEASE_TTL_MS);
    assert_eq!(n1.body["expires_at_ms"], 1_000_000 + MIN_LEASE_TTL_MS);

    // Peer cannot steal before expiry.
    let err = store
        .commit_as(
            &a2,
            &[Precondition::NodeVersion {
                id: "lease:job:j1".into(),
                expected: n1.version,
            }],
            &[CommitOp::PatchNode {
                id: "lease:job:j1".into(),
                patch: json!({
                    "holder_principal": a2.principal,
                    "holder_boot_id": "b2",
                    "fencing_token": 2
                }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PreconditionFailed(_)), "{err:?}");

    // Advance past expiry -> steal succeeds with default TTL and token=2.
    clock.store(1_000_000 + MIN_LEASE_TTL_MS, Ordering::SeqCst);
    store
        .commit_as(
            &a2,
            &[Precondition::NodeVersion {
                id: "lease:job:j1".into(),
                expected: n1.version,
            }],
            &[CommitOp::PatchNode {
                id: "lease:job:j1".into(),
                patch: json!({
                    "holder_principal": a2.principal,
                    "holder_boot_id": "b2",
                    "fencing_token": 2
                }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap();
    let n2 = store.node_get("lease:job:j1").unwrap().unwrap();
    assert_eq!(n2.body["fencing_token"], 2);
    assert_eq!(n2.body["ttl_ms"], DEFAULT_LEASE_TTL_MS);

    // Renew clamps above MAX_LEASE_TTL_MS.
    clock.fetch_add(1_000, Ordering::SeqCst);
    store
        .commit_as(
            &a2,
            &[Precondition::NodeVersion {
                id: "lease:job:j1".into(),
                expected: n2.version,
            }],
            &[CommitOp::PatchNode {
                id: "lease:job:j1".into(),
                patch: json!({
                    "holder_principal": a2.principal,
                    "holder_boot_id": "b2",
                    "fencing_token": 2,
                    "ttl_ms": 999_999_999
                }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap();
    let n3 = store.node_get("lease:job:j1").unwrap().unwrap();
    assert_eq!(n3.body["ttl_ms"], MAX_LEASE_TTL_MS);

    // Complete in place with status:completed -> terminal & non-reclaimable.
    store
        .commit_as(
            &a2,
            &[Precondition::NodeVersion {
                id: "lease:job:j1".into(),
                expected: n3.version,
            }],
            &[
                CommitOp::PatchNode {
                    id: "lease:job:j1".into(),
                    patch: json!({
                        "holder_boot_id": "",
                        "expires_at_ms": 0,
                        "fencing_token": 2
                    }),
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::AddTags {
                    id: "lease:job:j1".into(),
                    tags: vec![LEASE_COMPLETED_TAG.into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
        .unwrap();

    clock.fetch_add(MAX_LEASE_TTL_MS + 10_000, Ordering::SeqCst);
    let err = store
        .commit_as(
            &a1,
            &[],
            &[CommitOp::PatchNode {
                id: "lease:job:j1".into(),
                patch: json!({
                    "holder_principal": a1.principal,
                    "holder_boot_id": "b1",
                    "fencing_token": 3
                }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PreconditionFailed(_)), "{err:?}");
    let _ = STORE_PRINCIPAL;
}

#[test]
fn all_21_gate2_invariants_via_declarative_policy_data() {
    let store = in_memory_store();
    let owner = Caller::new("human:alice");
    let member = Caller::new("human:bob");
    let guest = Caller::new("human:guest1");
    let worker = Caller::new("agent:alice--w1");
    let reviewer = Caller::new("agent:rev1");
    let sc = Caller::store();

    store.set_multi_user(true).unwrap();

    ensure_table(
        &store,
        "store_members",
        "principal",
        &[
            ("principal", ColType::Text),
            ("role", ColType::Text),
            ("status", ColType::Text),
        ],
    );
    ensure_table(
        &store,
        "channel_acls",
        "channel",
        &[
            ("channel", ColType::Text),
            ("read_roles", ColType::Json),
            ("write_roles", ColType::Json),
            ("allow_principals", ColType::Json),
            ("deny_principals", ColType::Json),
            ("owner_only_write", ColType::Bool),
        ],
    );
    ensure_table(
        &store,
        "ui_read_markers",
        "id",
        &[
            ("id", ColType::Text),
            ("principal", ColType::Text),
            ("scope_key", ColType::Text),
            ("last_read_seq", ColType::Int),
        ],
    );

    for (p, r) in [
        ("human:alice", "owner"),
        ("human:bob", "member"),
        ("human:guest1", "guest"),
    ] {
        let mut row = BTreeMap::new();
        row.insert("principal".into(), SqlVal::Text(p.into()));
        row.insert("role".into(), SqlVal::Text(r.into()));
        row.insert("status".into(), SqlVal::Text("active".into()));
        store
            .commit_as(
                &sc,
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(p.into()),
                    values: row,
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();
    }

    // Seed ALL declarative policy:* docs purely as Store data.
    put_policy(
        &store,
        &owner,
        POLICY_PROTECTED_WRITES,
        json!({
            "replace_defaults": false,
            "enforce_leases": true,
            "store_mutable_tag_prefixes": ["view:", "view_data_orphaned:"]
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &owner,
        POLICY_RBAC,
        json!({
            "enabled": true,
            "members_table": "store_members",
            "scope_acl_table": "channel_acls",
            "scope_tag_prefix": "channel:",
            "scope_body_fields": ["channel", "channels"],
            "scope_node_id_prefix": "channel:",
            "enforce_scope_acls": true,
            "acl_tables": ["channel_acls"],
            "acl_manage_min_role": "owner",
            "blob_ref": {
                "tag": "blob_ref",
                "id_prefix": "blob:",
                "check_scope_acls": true,
                "check_visibility": true
            }
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &owner,
        POLICY_TABLE_RULES,
        json!({
            "tables": {
                "ui_read_markers": {
                    "pk_format": {
                        "kind": "self_length_prefixed",
                        "prefix": "rm:",
                        "principal_col": "principal",
                        "scope_col": "scope_key",
                        "id_col": "id",
                        "max_scope_bytes": 128
                    },
                    "allowed_ops": ["put", "patch"],
                    "allowed_columns": ["id", "principal", "scope_key", "last_read_seq"],
                    "require_silent": true,
                    "monotonic_max_cols": ["last_read_seq"],
                    "non_negative_cols": ["last_read_seq"]
                }
            }
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &owner,
        POLICY_NODE_RULES,
        json!({
            "rules": [
                {
                    "selector": { "kinds": ["task"] },
                    "forbid_regex_fields": {
                        "fields": ["cl_description", "summary"],
                        "patterns": ["\\bTBR=", "--tbr\\b"],
                        "forbid_bool_true_fields": ["tbr"],
                        "case_insensitive": true
                    }
                },
                {
                    "selector": { "kinds": ["diff_comment"] },
                    "role_gated_tags": { "status:resolved": "member" },
                    "human_only_fields": ["resolved_by"]
                },
                {
                    "selector": { "kinds": ["view_class"] },
                    "role_gated_fields": { "ring": "owner", "exempt": "owner" },
                    "immutable_fields_for_non_human": ["ring"],
                    "forbid_self_exempt": {
                        "exempt_tags": ["exempt:policy"],
                        "exempt_bool_false_fields": ["enforce_ring"],
                        "min_exempt_role": "owner"
                    }
                },
                {
                    "selector": { "kinds": ["path_lock"] },
                    "unique_active_lock": {
                        "paths_field": "paths",
                        "mode_field": "mode",
                        "expires_at_ms_field": "expires_at_ms"
                    }
                },
                {
                    "selector": { "kinds": ["inbox"] },
                    "role_gated_kinds": {
                        "field": "kind",
                        "roles": { "owner_approval": "owner" },
                        "check_on_resolve": true,
                        "resolve_tags": ["status:resolved"]
                    },
                    "schema_from_field": {
                        "schema_field": "response_schema",
                        "target_field": "response",
                        "require_when_tags": ["status:resolved"],
                        "target_must_be_present_when_tags": ["status:resolved"]
                    }
                }
            ]
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &owner,
        POLICY_EDGE_RULES,
        json!({
            "rules": {
                "approves": {
                    "src_must_equal_caller": true,
                    "forbid_self_target_owner": true,
                    "owner_fields": ["owner"],
                    "implementer_edge_kinds": ["working_on"],
                    "check_controller_conflict": true,
                    "mutually_exclusive_with": ["changes_requested"]
                },
                "depends_on": {
                    "acyclic": { "max_depth": 16, "max_visited": 128 }
                }
            }
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &owner,
        POLICY_STATE_MACHINE,
        json!({
            "machines": [{
                "kind": "task",
                "tag_prefix": "status:",
                "single_value": true,
                "allowed_values": ["todo", "in_progress", "in_review", "done"],
                "require_incoming_edges": [{
                    "status": "done",
                    "edge_kind": "approves",
                    "default_count": 1,
                    "blocking_edge_kinds": ["changes_requested"],
                    "collapse_by_controller": true
                }],
                "block_tags_while_open_edges": [{
                    "edge_kinds": ["depends_on"],
                    "blocked_tags": ["status:done"],
                    "resolved_tags": ["status:done"]
                }],
                "require_field_if_tag": [{
                    "tag": "status:done",
                    "positive_int_fields": ["submitted_cl"],
                    "exempt_tags": ["no_cl"]
                }]
            }]
        }),
    )
    .unwrap();

    // 1. Guest default-deny on unconfigured scope (both write and read).
    let err = store
        .commit_as(
            &guest,
            &[],
            &[CommitOp::PutNode {
                id: Some("post:private-1".into()),
                tags: vec!["post".into(), "channel:private".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "channel": "private" }),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("post:private-1".into()),
                tags: vec!["post".into(), "channel:private".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "channel": "private" }),
            }],
        )
        .unwrap();
    let authz = store.declarative_policy_read_authorizer().unwrap();
    let read_fn = |req: StoreRead| store.backend().read(req);
    let read_ref: &impromptu_store::StoreReadFn<'_> = &read_fn;
    let priv_node = store.node_get("post:private-1").unwrap().unwrap();
    let guest_ctx = ReadAuthContext {
        principal: guest.principal.clone(),
        is_human: true,
        multi_user: true,
    };
    let member_ctx = ReadAuthContext {
        principal: member.principal.clone(),
        is_human: true,
        multi_user: true,
    };
    assert!(!authz.can_read_node(&guest_ctx, &priv_node, Some(read_ref)).unwrap());
    assert!(authz.can_read_node(&member_ctx, &priv_node, Some(read_ref)).unwrap());

    // 2. blob_ref ACL check (`blob:<sha256>` in restricted scope).
    let sha = "a".repeat(64);
    let mut acl_row = BTreeMap::new();
    acl_row.insert("channel".into(), SqlVal::Text("secret".into()));
    acl_row.insert("read_roles".into(), SqlVal::Json(json!(["owner"])));
    acl_row.insert("write_roles".into(), SqlVal::Json(json!(["owner"])));
    acl_row.insert("allow_principals".into(), SqlVal::Json(json!([])));
    acl_row.insert("deny_principals".into(), SqlVal::Json(json!([])));
    acl_row.insert("owner_only_write".into(), SqlVal::Bool(false));
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::TablePut {
                table: "channel_acls".into(),
                pk: SqlVal::Text("secret".into()),
                values: acl_row,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some(format!("blob:{sha}")),
                tags: vec!["blob_ref".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "id": sha, "channels": ["secret"] }),
            }],
        )
        .unwrap();
    let blob_node = store.node_get(&format!("blob:{sha}")).unwrap().unwrap();
    assert!(!authz.can_read_node(&member_ctx, &blob_node, Some(read_ref)).unwrap());

    // 3. view: & view_data_orphaned: store-mutable prefixes allow STORE_PRINCIPAL tag cleanup.
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("doc:v1".into()),
                tags: vec!["view:board".into(), "view_data_orphaned:old".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &sc,
            &[],
            &[CommitOp::RemoveTags {
                id: "doc:v1".into(),
                tags: vec!["view_data_orphaned:old".into()],
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap();

    // 4. diff_comment agent-resolve block.
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("dc:1".into()),
                tags: vec!["diff_comment".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "text": "fix nit" }),
            }],
        )
        .unwrap();
    let err = store
        .commit_as(
            &reviewer,
            &[],
            &[CommitOp::AddTags {
                id: "dc:1".into(),
                tags: vec!["status:resolved".into()],
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");
    store
        .commit_as(
            &member,
            &[],
            &[CommitOp::AddTags {
                id: "dc:1".into(),
                tags: vec!["status:resolved".into()],
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap();

    // 5. view_class ring self-escalation block.
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("vc:1".into()),
                tags: vec!["view_class".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "ring": "sandboxed", "enforce_ring": true }),
            }],
        )
        .unwrap();
    let err = store
        .commit_as(
            &reviewer,
            &[],
            &[CommitOp::PatchNode {
                id: "vc:1".into(),
                patch: json!({ "ring": "host", "enforce_ring": false }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // 6. ui_read_markers monotonic max clamp.
    let rm_pk = format!("rm:{}:{}:main", member.principal.len(), member.principal);
    let mut rm_vals = BTreeMap::new();
    rm_vals.insert("id".into(), SqlVal::Text(rm_pk.clone()));
    rm_vals.insert("principal".into(), SqlVal::Text(member.principal.clone()));
    rm_vals.insert("scope_key".into(), SqlVal::Text("main".into()));
    rm_vals.insert("last_read_seq".into(), SqlVal::Int(42));
    store
        .commit_as(
            &member,
            &[],
            &[CommitOp::TablePut {
                table: "ui_read_markers".into(),
                pk: SqlVal::Text(rm_pk.clone()),
                values: rm_vals.clone(),
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();
    rm_vals.insert("last_read_seq".into(), SqlVal::Int(7));
    store
        .commit_as(
            &member,
            &[],
            &[CommitOp::TablePut {
                table: "ui_read_markers".into(),
                pk: SqlVal::Text(rm_pk.clone()),
                values: rm_vals,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();
    let rm_row = match store
        .backend()
        .read(StoreRead::TableGet {
            table: "ui_read_markers".into(),
            pk: SqlVal::Text(rm_pk),
        })
        .unwrap()
    {
        StoreReadResult::TableRow(Some(r)) => r,
        other => panic!("unexpected row: {other:?}"),
    };
    assert_eq!(rm_row.columns.get("last_read_seq"), Some(&SqlVal::Int(42)));

    // 7. PathLocks exclusive glob conflict.
    let exp = store.now_ms() + 60_000;
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("pl:1".into()),
                tags: vec!["path_lock".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({
                    "paths": ["state/store/**"],
                    "mode": "exclusive",
                    "expires_at_ms": exp
                }),
            }],
        )
        .unwrap();
    let err = store
        .commit_as(
            &reviewer,
            &[],
            &[CommitOp::PutNode {
                id: Some("pl:2".into()),
                tags: vec!["path_lock".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({
                    "paths": ["state/store/src/*.rs"],
                    "mode": "exclusive",
                    "expires_at_ms": exp
                }),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PreconditionFailed(_)), "{err:?}");

    // 8. InboxNode owner-only resolution + response schema check.
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox:1".into()),
                tags: vec!["inbox".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({
                    "kind": "owner_approval",
                    "response_schema": {
                        "type": "object",
                        "required": ["approved"],
                        "properties": { "approved": { "type": "boolean" } }
                    }
                }),
            }],
        )
        .unwrap();
    let err = store
        .commit_as(
            &member,
            &[],
            &[
                CommitOp::PatchNode {
                    id: "inbox:1".into(),
                    patch: json!({ "response": { "approved": true } }),
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::AddTags {
                    id: "inbox:1".into(),
                    tags: vec!["status:resolved".into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PatchNode {
                    id: "inbox:1".into(),
                    patch: json!({ "response": { "approved": true } }),
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::AddTags {
                    id: "inbox:1".into(),
                    tags: vec!["status:resolved".into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
        .unwrap();

    // 9. CritiqueGate parity (forbid TBR= / --tbr + require submitted_cl > 0) +
    //    verdict forgery + open-blocker depends_on rejection.
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task:parent".into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "cl_description": "clean change" }),
                },
                CommitOp::PutNode {
                    id: Some("task:dep".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "cl_description": "blocker" }),
                },
                CommitOp::PutEdge {
                    src: "task:parent".into(),
                    dst: Handle::Node("task:dep".into()),
                    kind: Some("depends_on".into()),
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
        .unwrap();

    // TBR= rejected.
    let err = store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PatchNode {
                id: "task:parent".into(),
                patch: json!({ "cl_description": "rush TBR=alice" }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");

    // Verdict forgery: worker spoofing reviewer src rejected.
    let err = store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutEdge {
                src: reviewer.principal.clone(),
                dst: Handle::Node("task:parent".into()),
                kind: Some("approves".into()),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // Independent reviewer approves task:parent, submitted_cl set, but open blocker task:dep blocks done!
    store
        .commit_as(
            &reviewer,
            &[],
            &[CommitOp::PutEdge {
                src: reviewer.principal.clone(),
                dst: Handle::Node("task:parent".into()),
                kind: Some("approves".into()),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap();
    let err = store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PatchNode {
                    id: "task:parent".into(),
                    patch: json!({ "submitted_cl": 12345 }),
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::RemoveTags {
                    id: "task:parent".into(),
                    tags: vec!["status:in_review".into()],
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::AddTags {
                    id: "task:parent".into(),
                    tags: vec!["status:done".into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PreconditionFailed(_)), "{err:?}");

    // Close blocker task:dep (with reviewer approve + no_cl), then task:parent enters done.
    store
        .commit_as(
            &reviewer,
            &[],
            &[CommitOp::PutEdge {
                src: reviewer.principal.clone(),
                dst: Handle::Node("task:dep".into()),
                kind: Some("approves".into()),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::RemoveTags {
                    id: "task:dep".into(),
                    tags: vec!["status:todo".into()],
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::AddTags {
                    id: "task:dep".into(),
                    tags: vec!["status:done".into(), "no_cl".into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
        .unwrap();
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PatchNode {
                    id: "task:parent".into(),
                    patch: json!({ "submitted_cl": 12345 }),
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::RemoveTags {
                    id: "task:parent".into(),
                    tags: vec!["status:in_review".into()],
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::AddTags {
                    id: "task:parent".into(),
                    tags: vec!["status:done".into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
        .unwrap();

    // 10. `enforce_leases: true` from policy:protected_writes automatically enforces lease:*!
    store
        .commit_as(
            &worker,
            &[Precondition::NodeVersion {
                id: "lease:task:t9".into(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some("lease:task:t9".into()),
                tags: vec![LEASE_NODE_KIND.into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({
                    "holder_principal": worker.principal,
                    "holder_boot_id": "boot-9",
                    "fencing_token": 1,
                    "ttl_ms": 100
                }),
            }],
        )
        .unwrap();
    let l = store.node_get("lease:task:t9").unwrap().unwrap();
    assert_eq!(l.body["ttl_ms"], MIN_LEASE_TTL_MS);

    // 11. Fail-closed policy-mutation protection (non-owner cannot delete/weaken policy:*).
    let err = store
        .commit_as(
            &member,
            &[],
            &[CommitOp::DeleteNode {
                id: POLICY_NODE_RULES.into(),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");
}

#[test]
fn r1_security_edge_regressions() {
    let store = in_memory_store();
    let alice = Caller::new("human:alice");
    let bob = Caller::new("human:bob");
    let carol = Caller::new("human:carol");
    let guest = Caller::new("human:guest1");
    let agent = Caller::new("agent:alice--w1");
    let bare_agent = Caller::new("agent:alice");
    let sc = Caller::store();

    // P0-1: Even when store multi_user=false, policy:rbac tenancy classifies non-Owner human:*
    // (`human:bob` = member) so Bob CANNOT overwrite/delete policy:* or bypass protected_writes!
    ensure_table(
        &store,
        "store_members",
        "principal",
        &[
            ("principal", ColType::Text),
            ("role", ColType::Text),
            ("status", ColType::Text),
        ],
    );
    ensure_table(
        &store,
        "elevations",
        "id",
        &[
            ("id", ColType::Text),
            ("principal", ColType::Text),
            ("power_group", ColType::Text),
            ("status", ColType::Text),
            ("expires_at_ms", ColType::Int),
        ],
    );
    ensure_table(
        &store,
        "profiles",
        "id",
        &[
            ("id", ColType::Text),
            ("created_by", ColType::Text),
            ("bio", ColType::Text),
        ],
    );
    ensure_table(
        &store,
        "human_cfg",
        "k",
        &[("k", ColType::Text), ("v", ColType::Text)],
    );

    put_policy(
        &store,
        &alice,
        POLICY_PROTECTED_WRITES,
        json!({
            "replace_defaults": false,
            "human_only_tables": ["human_cfg"],
            "protected_node_tags": ["locked"]
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &alice,
        POLICY_RBAC,
        json!({
            "enabled": true,
            "tenancy": {
                "mode": "multi_user",
                "owners": ["human:alice"],
                "members": {
                    "human:bob": "member",
                    "human:guest1": "guest"
                }
            },
            "members_table": "store_members",
            "elevations_table": "elevations",
            "elevations_node_prefix": "elev:",
            "guest_write_allow_tags": ["comment"],
            "table_rules": {
                "store_members": {
                    "last_owner_guard": true,
                    "write_min_role": "admin"
                },
                "profiles": {
                    "immutable_cols": ["created_by"]
                }
            }
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &alice,
        POLICY_GRAPH_SCHEMA,
        json!({
            "nodes": [{
                "kind": "task",
                "id_prefix": "task:",
                "json_schema": { "type": "object" }
            }]
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &alice,
        POLICY_TAG_RULES,
        json!({
            "rules": [{
                "prefix": "status:",
                "single_segment_suffix": true,
                "max_per_node": 1
            }]
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &alice,
        POLICY_NODE_RULES,
        json!({
            "rules": [
                {
                    "selector": { "kinds": ["task"] },
                    "forbid_regex_fields": {
                        "fields": ["cl_description"],
                        "patterns": ["\\bTBR="],
                        "case_insensitive": true
                    }
                },
                {
                    "selector": { "kinds": ["inbox"] },
                    "role_gated_kinds": {
                        "field": "kind",
                        "roles": { "owner_approval": "owner" },
                        "check_on_create": true
                    }
                },
                {
                    "selector": { "kinds": ["view_class"] },
                    "monotonic_min_enum": { "ring": ["sandboxed", "elevated", "host"] },
                    "monotonic_false_only_fields": ["enforce_ring"]
                },
                {
                    "selector": { "kinds": ["path_lock", "write_lock"] },
                    "unique_active_lock": {
                        "paths_field": "paths",
                        "mode_field": "mode",
                        "expires_at_ms_field": "expires_at_ms"
                    }
                }
            ]
        }),
    )
    .unwrap();

    put_policy(
        &store,
        &alice,
        POLICY_STATE_MACHINE,
        json!({
            "machines": [{
                "kind": "ticket",
                "tag_prefix": "status:",
                "single_value": true,
                "allowed_values": ["todo", "done"],
                "require_incoming_edges": [{
                    "status": "done",
                    "edge_kind": "approves",
                    "default_count": 1
                }]
            }]
        }),
    )
    .unwrap();

    // P0-1a: Bob (member under policy:rbac) cannot delete or overwrite policy:*, even when
    // store.multi_user is false!
    let err = store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::DeleteNode {
                id: POLICY_RBAC.into(),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    let err = store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::PutNode {
                id: Some(POLICY_NODE_RULES.into()),
                tags: vec!["policy".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // P0-1b: Bob cannot modify a `locked` protected node, and guest cannot write `human_only_tables`.
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("cfg:1".into()),
                tags: vec!["locked".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "v": 1 }),
            }],
        )
        .unwrap();
    let err = store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::PatchNode {
                id: "cfg:1".into(),
                patch: json!({ "v": 2 }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    let mut hrow = BTreeMap::new();
    hrow.insert("k".into(), SqlVal::Text("k1".into()));
    hrow.insert("v".into(), SqlVal::Text("v1".into()));
    let err = store
        .commit_as(
            &guest,
            &[],
            &[CommitOp::TablePut {
                table: "human_cfg".into(),
                pk: SqlVal::Text("k1".into()),
                values: hrow,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // P0-2: Anonymous PutNode { id: None } cannot bypass graph_schema id_prefix, node_rules,
    // tag_rules, or state_machine!
    let err = store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: None,
                tags: vec!["task".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "cl_description": "clean" }),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");

    let err = store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: None,
                tags: vec!["ticket".into(), "status:done".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PreconditionFailed(_)), "{err:?}");

    let err = store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: None,
                tags: vec!["status:a:b".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");

    // P0-3a: Default protection on members_table, elevations_table, elevations_node_prefix.
    let mut erow = BTreeMap::new();
    erow.insert("id".into(), SqlVal::Text("el-1".into()));
    erow.insert("principal".into(), SqlVal::Text(agent.principal.clone()));
    erow.insert("power_group".into(), SqlVal::Text("ops_deploy".into()));
    erow.insert("status".into(), SqlVal::Text("active".into()));
    erow.insert("expires_at_ms".into(), SqlVal::Int(store.now_ms() + 60_000));
    let err = store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::TablePut {
                table: "elevations".into(),
                pk: SqlVal::Text("el-1".into()),
                values: erow.clone(),
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    let err = store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::PutNode {
                id: Some("elev:el-2".into()),
                tags: vec!["elevation".into(), "status:active".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "principal": bob.principal, "power_group": "ops", "expires_at_ms": store.now_ms() + 60_000 }),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // P0-3b: Bare principal `"alice"` in elevation must NOT match `agent:alice` or `human:alice`!
    erow.insert("id".into(), SqlVal::Text("el-bare".into()));
    erow.insert("principal".into(), SqlVal::Text("alice".into()));
    store
        .commit_as(
            &sc,
            &[],
            &[CommitOp::TablePut {
                table: "elevations".into(),
                pk: SqlVal::Text("el-bare".into()),
                values: erow,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();
    // Temporarily grant `ops` elevation permission on a kind to prove `agent:alice` doesn't get it.
    put_policy(
        &store,
        &alice,
        POLICY_RBAC,
        json!({
            "enabled": true,
            "members_table": "store_members",
            "elevations_table": "elevations",
            "elevations_node_prefix": "elev:",
            "guest_write_allow_tags": ["comment"],
            "node_kind_rules": {
                "ops_item": { "min_write_role": "owner", "allowed_elevation": "ops_deploy" }
            },
            "table_rules": {
                "store_members": { "last_owner_guard": true, "write_min_role": "admin" },
                "profiles": { "immutable_cols": ["created_by"] }
            }
        }),
    )
    .unwrap();
    let err = store
        .commit_as(
            &bare_agent,
            &[],
            &[CommitOp::PutNode {
                id: Some("ops:1".into()),
                tags: vec!["ops_item".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // P0-3c: Batch last_owner_guard prevents deleting ALL 2 owners in one commit!
    for p in ["human:alice", "human:carol"] {
        let mut r = BTreeMap::new();
        r.insert("principal".into(), SqlVal::Text(p.into()));
        r.insert("role".into(), SqlVal::Text("owner".into()));
        r.insert("status".into(), SqlVal::Text("active".into()));
        store
            .commit_as(
                &sc,
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(p.into()),
                    values: r,
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();
    }
    let mut g_row = BTreeMap::new();
    g_row.insert("principal".into(), SqlVal::Text("human:guest1".into()));
    g_row.insert("role".into(), SqlVal::Text("guest".into()));
    g_row.insert("status".into(), SqlVal::Text("active".into()));
    store
        .commit_as(
            &sc,
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text("human:guest1".into()),
                values: g_row,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();
    let mut b_row = BTreeMap::new();
    b_row.insert("principal".into(), SqlVal::Text("human:bob".into()));
    b_row.insert("role".into(), SqlVal::Text("member".into()));
    b_row.insert("status".into(), SqlVal::Text("active".into()));
    store
        .commit_as(
            &sc,
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text("human:bob".into()),
                values: b_row,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();
    let err = store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::TableDelete {
                    table: "store_members".into(),
                    pk: SqlVal::Text(alice.principal.clone()),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                },
                CommitOp::TableDelete {
                    table: "store_members".into(),
                    pk: SqlVal::Text(carol.principal.clone()),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                },
            ],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PreconditionFailed(_)), "{err:?}");

    // P1-1a: Guest cannot overwrite another user's node even with guest-allowed tag, nor write edges.
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("c:1".into()),
                tags: vec!["comment".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "text": "alice" }),
            }],
        )
        .unwrap();
    let err = store
        .commit_as(
            &guest,
            &[],
            &[CommitOp::PutNode {
                id: Some("c:1".into()),
                tags: vec!["comment".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "text": "hijacked" }),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    let err = store
        .commit_as(
            &guest,
            &[],
            &[CommitOp::PutEdge {
                src: guest.principal.clone(),
                dst: Handle::Node("c:1".into()),
                kind: Some("approves".into()),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // P1-1b: role_gated_kinds catches PatchNode upgrading `kind` from "info" -> "owner_approval".
    store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox:u1".into()),
                tags: vec!["inbox".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "kind": "info" }),
            }],
        )
        .unwrap();
    let err = store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::PatchNode {
                id: "inbox:u1".into(),
                patch: json!({ "kind": "owner_approval" }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // P1-1c: monotonic_min_enum & monotonic_false_only_fields reject nulling/clearing.
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("vc:mono".into()),
                tags: vec!["view_class".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "ring": "elevated", "enforce_ring": false }),
            }],
        )
        .unwrap();
    let err = store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PatchNode {
                id: "vc:mono".into(),
                patch: json!({ "ring": null }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");
    let err = store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PatchNode {
                id: "vc:mono".into(),
                patch: json!({ "enforce_ring": null }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::Validation(_)), "{err:?}");

    // P1-2a: immutable_cols rejects TablePut overwriting or dropping immutable columns.
    let mut prof = BTreeMap::new();
    prof.insert("id".into(), SqlVal::Text("p1".into()));
    prof.insert("created_by".into(), SqlVal::Text("human:alice".into()));
    prof.insert("bio".into(), SqlVal::Text("v1".into()));
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::TablePut {
                table: "profiles".into(),
                pk: SqlVal::Text("p1".into()),
                values: prof,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();
    let mut prof_drop = BTreeMap::new();
    prof_drop.insert("id".into(), SqlVal::Text("p1".into()));
    prof_drop.insert("bio".into(), SqlVal::Text("v2".into()));
    let err = store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::TablePut {
                table: "profiles".into(),
                pk: SqlVal::Text("p1".into()),
                values: prof_drop,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // P1-2b: Same-commit & multi-kind unique_active_lock conflict!
    let exp = store.now_ms() + 60_000;
    let err = store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("pl:batch-a".into()),
                    tags: vec!["path_lock".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "paths": ["state/store/**"], "mode": "exclusive", "expires_at_ms": exp }),
                },
                CommitOp::PutNode {
                    id: Some("pl:batch-b".into()),
                    tags: vec!["write_lock".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "paths": ["state/store/src/lib.rs"], "mode": "exclusive", "expires_at_ms": exp }),
                },
            ],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PreconditionFailed(_)), "{err:?}");
}

fn all_node_mutation_ops(id: &str) -> [(&'static str, CommitOp); 5] {
    [
        (
            "PutNode",
            CommitOp::PutNode {
                id: Some(id.to_string()),
                tags: vec!["policy".to_string()],
                owner: OMITTED_ACTOR.to_string(),
                body: json!({}),
            },
        ),
        (
            "PatchNode",
            CommitOp::PatchNode {
                id: id.to_string(),
                patch: json!({}),
                actor: OMITTED_ACTOR.to_string(),
            },
        ),
        (
            "DeleteNode",
            CommitOp::DeleteNode {
                id: id.to_string(),
                actor: OMITTED_ACTOR.to_string(),
            },
        ),
        (
            "AddTags",
            CommitOp::AddTags {
                id: id.to_string(),
                tags: vec!["extra".to_string()],
                actor: OMITTED_ACTOR.to_string(),
            },
        ),
        (
            "RemoveTags",
            CommitOp::RemoveTags {
                id: id.to_string(),
                tags: vec!["policy".to_string()],
                actor: OMITTED_ACTOR.to_string(),
            },
        ),
    ]
}

#[test]
fn declarative_policy_gate_scoped_to_canonical_ids() {
    let sc = Caller::store();
    let owner = Caller::new("human:alice");
    let admin = Caller::new("human:bob");
    let member = Caller::new("human:carol");
    let guest = Caller::new("human:guest1");
    let agent = Caller::new("agent:w1");

    // Prefix helper and host defaults: `policy:` tag prefix stays protected while node-ID
    // protection covers only the 8 canonical declarative IDs (even on ProtectedWrites::empty()).
    let host_rules = host_protected_writes_rules();
    assert!(!host_rules
        .protected_node_id_prefixes
        .iter()
        .any(|p| p == "policy:"));
    assert!(host_rules
        .protected_tag_prefixes
        .iter()
        .any(|p| p == "policy:"));

    let empty_pw = ProtectedWrites::empty();
    for pid in ALL_POLICY_NODE_IDS {
        let padded = format!(" {pid} ");
        assert!(is_policy_node_id(pid));
        assert!(is_policy_node_id(&padded));
        assert!(is_declarative_policy_node_id(pid), "{pid}");
        assert!(is_declarative_policy_node_id(&padded), "{padded:?}");
        assert!(empty_pw.is_protected_node_id(pid), "{pid}");
        assert!(empty_pw.is_protected_node_id(&padded), "{padded:?}");
    }
    for non_decl in [
        "policy:app.setting",
        "policy:unknown_rule",
        "policy:rbac.extra",
        "policy:",
    ] {
        assert!(is_policy_node_id(non_decl), "{non_decl}");
        assert!(!is_declarative_policy_node_id(non_decl), "{non_decl}");
        assert!(!empty_pw.is_protected_node_id(non_decl), "{non_decl}");
    }
    assert!(!is_policy_node_id("note:1"));
    assert!(!is_declarative_policy_node_id("note:1"));

    let empty_store = in_memory_store().with_protected_writes(ProtectedWrites::empty());
    for pid in ALL_POLICY_NODE_IDS {
        for target in [pid.to_string(), format!(" {pid} ")] {
            for (op_name, op) in all_node_mutation_ops(&target) {
                let err = empty_store.commit_as(&agent, &[], &[op]).unwrap_err();
                assert!(
                    matches!(err, CommitError::PermissionDenied(_)),
                    "empty_pw {op_name} {target:?}: {err:?}"
                );
            }
        }
    }
    put_policy(
        &empty_store,
        &agent,
        "policy:app.setting",
        json!({ "arbitrary_key": 1 }),
    )
    .unwrap();

    // Default store still protects `policy:*` tags from non-owners while allowing non-declarative
    // `policy:*` node IDs to pass through to downstream validators.
    let store = in_memory_store();
    put_policy(
        &store,
        &agent,
        "policy:default.setting",
        json!({ "arbitrary_key": true }),
    )
    .unwrap();
    let err = store
        .commit_as(
            &agent,
            &[],
            &[CommitOp::PutNode {
                id: Some("note:tagged".into()),
                tags: vec!["policy:custom".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // Multi-user store with `store_members`, all 8 canonical policy nodes seeded, and
    // `replace_defaults: true` clearing `protected_node_id_prefixes`.
    store.set_multi_user(true).unwrap();
    ensure_table(
        &store,
        "store_members",
        "principal",
        &[
            ("principal", ColType::Text),
            ("role", ColType::Text),
            ("status", ColType::Text),
        ],
    );
    for (p, r) in [
        ("human:alice", "owner"),
        ("human:bob", "admin"),
        ("human:carol", "member"),
        ("human:guest1", "guest"),
    ] {
        store
            .commit_as(
                &sc,
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(p.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(p.into())),
                        ("role".into(), SqlVal::Text(r.into())),
                        ("status".into(), SqlVal::Text("active".into())),
                    ]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();
    }
    let base_rbac = json!({
        "enabled": true,
        "members_table": "store_members",
        "enforce_scope_acls": false,
        "guest_read_allow_tags": ["policy"],
        "tenancy": {
            "mode": "multi_user",
            "owners": ["human:alice"],
            "members": {
                "human:bob": "admin",
                "human:carol": "member",
                "human:guest1": "guest"
            }
        }
    });
    put_policy(&store, &sc, POLICY_RBAC, base_rbac).unwrap();
    put_policy(
        &store,
        &owner,
        POLICY_PROTECTED_WRITES,
        json!({
            "replace_defaults": true,
            "protected_node_id_prefixes": []
        }),
    )
    .unwrap();
    for pid in ALL_POLICY_NODE_IDS {
        if pid != POLICY_RBAC && pid != POLICY_PROTECTED_WRITES {
            put_policy(&store, &owner, pid, json!({})).unwrap();
        }
        // Malformed bodies and unknown fields still fail closed on every canonical ID.
        for bad_body in [json!("not-an-object"), json!({ "bogus_field": 1 })] {
            let err = put_policy(&store, &owner, pid, bad_body.clone()).unwrap_err();
            assert!(
                matches!(err, CommitError::Validation(_)),
                "{pid} {bad_body}: {err:?}"
            );
        }
    }
    for bad_rbac in [
        json!({ "tenancy": { "mode": "multi_user" } }),
        json!({ "tenancy": { "mode": "multi_user", "owners": [] } }),
    ] {
        let err = put_policy(&store, &owner, POLICY_RBAC, bad_rbac.clone()).unwrap_err();
        assert!(
            matches!(err, CommitError::Validation(_)),
            "{bad_rbac}: {err:?}"
        );
    }

    // All non-owner callers (plus UntrustedData provenance on the owner) are denied on all 5
    // node ops for every canonical ID, including whitespace-padded variants.
    let untrusted_meta = CommitMeta {
        provenance: Some(CommitProvenance::UntrustedData),
        ..Default::default()
    };
    let denied_callers = [
        ("agent", &agent, CommitMeta::default()),
        ("admin", &admin, CommitMeta::default()),
        ("member", &member, CommitMeta::default()),
        ("guest", &guest, CommitMeta::default()),
        ("untrusted_owner", &owner, untrusted_meta),
    ];
    for (label, caller, meta) in &denied_callers {
        for pid in ALL_POLICY_NODE_IDS {
            for target in [pid.to_string(), format!(" {pid} ")] {
                for (op_name, op) in all_node_mutation_ops(&target) {
                    let err = store
                        .commit_with_meta(caller, &[], &[op], meta.clone())
                        .unwrap_err();
                    assert!(
                        matches!(err, CommitError::PermissionDenied(_)),
                        "{label} {op_name} {target:?}: {err:?}"
                    );
                }
            }
        }
    }

    // Non-declarative `policy:*` nodes bypass `compile_policy_node` and do not invalidate the
    // cached compiled bundle.
    let engine = store.policy_engine().unwrap();
    let before = engine.cached_bundle().expect("bundle cached after commit");
    put_policy(
        &store,
        &owner,
        "policy:app.setting",
        json!({ "arbitrary_key": 42 }),
    )
    .unwrap();
    put_policy(
        &store,
        &admin,
        "policy:app.setting",
        json!({ "arbitrary_key": 43 }),
    )
    .unwrap();
    put_policy(
        &store,
        &agent,
        "policy:custom.flag",
        json!({ "enabled": true, "note": "freeform" }),
    )
    .unwrap();
    for op in [
        CommitOp::PatchNode {
            id: "policy:custom.flag".into(),
            patch: json!({ "enabled": false }),
            actor: OMITTED_ACTOR.into(),
        },
        CommitOp::AddTags {
            id: "policy:custom.flag".into(),
            tags: vec!["extra".into()],
            actor: OMITTED_ACTOR.into(),
        },
        CommitOp::RemoveTags {
            id: "policy:custom.flag".into(),
            tags: vec!["extra".into()],
            actor: OMITTED_ACTOR.into(),
        },
        CommitOp::DeleteNode {
            id: "policy:custom.flag".into(),
            actor: OMITTED_ACTOR.into(),
        },
    ] {
        store.commit_as(&agent, &[], &[op]).unwrap();
    }
    let after = engine.cached_bundle().expect("bundle remains cached");
    assert!(Arc::ptr_eq(&before, &after));

    let non_decl_ops: Vec<CommitOp> = all_node_mutation_ops("policy:app.setting")
        .into_iter()
        .map(|(_, op)| op)
        .collect();
    engine.invalidate_if_ops_touch_policy(&non_decl_ops);
    assert!(Arc::ptr_eq(&before, &engine.cached_bundle().unwrap()));
    engine.invalidate_if_ops_touch_policy(&[CommitOp::DeleteNode {
        id: format!(" {POLICY_TAG_RULES} "),
        actor: OMITTED_ACTOR.into(),
    }]);
    assert!(engine.cached_bundle().is_none());

    // Guest reads remain denied on both canonical and non-declarative `policy:*` nodes and
    // events even when `guest_read_allow_tags` permits the `policy` tag.
    put_policy(&store, &owner, "note:public-policy", json!({ "ok": true })).unwrap();
    let authz = store.declarative_policy_read_authorizer().unwrap();
    let read_fn = |req: StoreRead| store.backend().read(req);
    let read_ref: &impromptu_store::StoreReadFn<'_> = &read_fn;
    let guest_ctx = ReadAuthContext {
        principal: guest.principal.clone(),
        is_human: true,
        multi_user: true,
    };
    let member_ctx = ReadAuthContext {
        principal: member.principal.clone(),
        is_human: true,
        multi_user: true,
    };
    let owner_ctx = ReadAuthContext {
        principal: owner.principal.clone(),
        is_human: true,
        multi_user: true,
    };
    let public_node = store.node_get("note:public-policy").unwrap().unwrap();
    let app_node = store.node_get("policy:app.setting").unwrap().unwrap();
    let rbac_node = store.node_get(POLICY_RBAC).unwrap().unwrap();
    assert!(authz
        .can_read_node(&guest_ctx, &public_node, Some(read_ref))
        .unwrap());
    assert!(!authz
        .can_read_node(&guest_ctx, &app_node, Some(read_ref))
        .unwrap());
    assert!(!authz
        .can_read_node(&guest_ctx, &rbac_node, Some(read_ref))
        .unwrap());
    assert!(authz
        .can_read_node(&member_ctx, &app_node, Some(read_ref))
        .unwrap());
    assert!(authz
        .can_read_node(&owner_ctx, &app_node, Some(read_ref))
        .unwrap());

    let mk_event = |target: &str| StoreEvent {
        seq: 1,
        created_at: 0,
        kind: "node.put".into(),
        actor: owner.principal.clone(),
        target: target.into(),
        payload: json!({}),
        client_op_id: None,
    };
    assert!(authz
        .can_read_event(&guest_ctx, &mk_event("node:note:public-policy"), read_ref)
        .unwrap());
    for target in ["policy:app.setting", "node:policy:app.setting", POLICY_RBAC] {
        let ev = mk_event(target);
        assert!(
            !authz.can_read_event(&guest_ctx, &ev, read_ref).unwrap(),
            "{target}"
        );
        assert!(
            authz.can_read_event(&member_ctx, &ev, read_ref).unwrap(),
            "{target}"
        );
    }
    assert!(authz.on_event(&mk_event("node:policy:app.setting")));

    // Explicit seeded `"policy:"` in `policy:protected_writes.protected_node_id_prefixes` denies
    // non-owners on non-declarative `policy:*` while still letting the owner write freeform data.
    put_policy(
        &store,
        &owner,
        POLICY_PROTECTED_WRITES,
        json!({
            "replace_defaults": true,
            "protected_node_id_prefixes": ["policy:"]
        }),
    )
    .unwrap();
    for caller in [&admin, &member, &agent, &guest] {
        for (op_name, op) in all_node_mutation_ops("policy:app.setting") {
            let err = store.commit_as(caller, &[], &[op]).unwrap_err();
            assert!(
                matches!(err, CommitError::PermissionDenied(_)),
                "seeded pw {} {op_name}: {err:?}",
                caller.principal
            );
        }
    }
    put_policy(
        &store,
        &owner,
        "policy:app.setting",
        json!({ "arbitrary_key": 99 }),
    )
    .unwrap();

    // Explicit seeded `"policy:"` in `policy:rbac.node_id_prefix_rules` also denies non-owners.
    put_policy(
        &store,
        &owner,
        POLICY_PROTECTED_WRITES,
        json!({
            "replace_defaults": true,
            "protected_node_id_prefixes": []
        }),
    )
    .unwrap();
    put_policy(
        &store,
        &owner,
        POLICY_RBAC,
        json!({
            "enabled": true,
            "members_table": "store_members",
            "enforce_scope_acls": false,
            "tenancy": {
                "mode": "multi_user",
                "owners": ["human:alice"],
                "members": {
                    "human:bob": "admin",
                    "human:carol": "member",
                    "human:guest1": "guest"
                }
            },
            "node_id_prefix_rules": {
                "policy:": { "min_write_role": "owner" }
            }
        }),
    )
    .unwrap();
    for caller in [&admin, &member, &agent, &guest] {
        for (op_name, op) in all_node_mutation_ops("policy:app.setting") {
            let err = store.commit_as(caller, &[], &[op]).unwrap_err();
            assert!(
                matches!(err, CommitError::PermissionDenied(_)),
                "seeded rbac {} {op_name}: {err:?}",
                caller.principal
            );
        }
    }
    put_policy(
        &store,
        &owner,
        "policy:app.setting",
        json!({ "arbitrary_key": 100 }),
    )
    .unwrap();
}

fn read_ctx(principal: &str, is_human: bool, multi_user: bool) -> ReadAuthContext {
    ReadAuthContext {
        principal: principal.to_string(),
        is_human,
        multi_user,
    }
}

fn make_event(
    kind: &str,
    actor: &str,
    target: &str,
    payload: serde_json::Value,
) -> StoreEvent {
    StoreEvent {
        seq: 1,
        created_at: 0,
        kind: kind.to_string(),
        actor: actor.to_string(),
        target: target.to_string(),
        payload,
        client_op_id: None,
    }
}

fn put_node_as_store(
    store: &Store,
    id: &str,
    tags: &[&str],
    owner: &str,
    body: serde_json::Value,
) -> impromptu_store::Node {
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(id.to_string()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                owner: owner.to_string(),
                body,
            }],
        )
        .unwrap();
    store.node_get(id).unwrap().unwrap()
}

fn ensure_members_table(store: &Store) {
    ensure_table(
        store,
        "store_members",
        "principal",
        &[
            ("principal", ColType::Text),
            ("role", ColType::Text),
            ("status", ColType::Text),
        ],
    );
}

fn put_member_row(store: &Store, principal: &str, role: &str, status: &str) {
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(principal.into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text(principal.into())),
                    ("role".into(), SqlVal::Text(role.into())),
                    ("status".into(), SqlVal::Text(status.into())),
                ]),
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();
}

fn seed_unregistered_acl_rbac(store: &Store, tenancy: Option<serde_json::Value>) {
    let mut doc = json!({
        "enabled": true,
        "members_table": "store_members",
        "scope_acl_table": "channel_acls",
        "scope_tag_prefix": "channel:",
        "scope_body_fields": ["channel", "channels"],
        "scope_node_id_prefix": "channel:",
        "enforce_scope_acls": true,
    });
    if let Some(t) = tenancy {
        doc["tenancy"] = t;
    }
    put_policy(store, &Caller::store(), POLICY_RBAC, doc).unwrap();
}

fn assert_unregistered_acl_tables(store: &Store) {
    let sm_err = store
        .backend()
        .read(StoreRead::TableQuery {
            table: "store_members".into(),
            query: impromptu_store::TableQuery::new().limit(1),
        })
        .unwrap_err();
    assert!(sm_err.contains("is not registered"), "unexpected: {sm_err}");
    let acl_err = store
        .backend()
        .read(StoreRead::TableGet {
            table: "channel_acls".into(),
            pk: SqlVal::Text("general".into()),
        })
        .unwrap_err();
    assert!(acl_err.contains("is not registered"), "unexpected: {acl_err}");

    let msg = put_node_as_store(
        store,
        "msg:gen-1",
        &["message", "channel:general"],
        "human:alice",
        json!({ "channel": "general", "text": "hi" }),
    );
    let ev = make_event(
        "node.put",
        "human:alice",
        "node:msg:gen-1",
        json!({
            "id": "msg:gen-1",
            "tags": ["message", "channel:general"],
            "body": { "channel": "general" },
        }),
    );

    seed_unregistered_acl_rbac(
        store,
        Some(json!({ "mode": "single_user", "owner": "human:alice" })),
    );
    let authz = store.declarative_policy_read_authorizer().unwrap();
    let read_fn = |req: StoreRead| store.backend().read(req);
    let read_ref: &impromptu_store::StoreReadFn<'_> = &read_fn;

    let owner = read_ctx("human:alice", true, false);
    let agent = read_ctx("agent:w1", false, false);
    let guest = read_ctx("human:guest", true, false);

    assert_eq!(authz.can_read_node(&owner, &msg, Some(read_ref)), Ok(true));
    assert_eq!(authz.can_read_event(&owner, &ev, read_ref), Ok(true));
    assert_eq!(authz.can_read_node(&agent, &msg, Some(read_ref)), Ok(true));
    assert_eq!(authz.can_read_event(&agent, &ev, read_ref), Ok(true));
    assert_eq!(authz.can_read_node(&guest, &msg, Some(read_ref)), Ok(false));
    assert_eq!(authz.can_read_event(&guest, &ev, read_ref), Ok(false));

    // Also verify default `tenancy: None` (as seeded without `--owner`).
    seed_unregistered_acl_rbac(store, None);
    assert_eq!(authz.can_read_node(&owner, &msg, Some(read_ref)), Ok(true));
    assert_eq!(authz.can_read_event(&owner, &ev, read_ref), Ok(true));
    assert_eq!(authz.can_read_node(&agent, &msg, Some(read_ref)), Ok(true));
    assert_eq!(authz.can_read_event(&agent, &ev, read_ref), Ok(true));
}

#[test]
fn read_authorizer_unregistered_acl_tables_vs_real_errors() {
    let store = in_memory_store();
    assert_unregistered_acl_tables(&store);

    seed_unregistered_acl_rbac(
        &store,
        Some(json!({ "mode": "single_user", "owner": "human:alice" })),
    );
    let authz = store.declarative_policy_read_authorizer().unwrap();
    let msg = store.node_get("msg:gen-1").unwrap().unwrap();
    let ev = make_event(
        "node.put",
        "human:alice",
        "node:msg:gen-1",
        json!({ "id": "msg:gen-1", "tags": ["message", "channel:general"] }),
    );
    let owner = read_ctx("human:alice", true, false);
    let agent = read_ctx("agent:w1", false, false);
    let guest = read_ctx("human:guest", true, false);

    let missing_cases = [
        "table '{t}' is not registered; call ensure_table first",
        "table 'x' does not exist",
        "unknown table '{t}'",
        "no such table: {t}",
        "table not found: {t}",
    ];
    for pat in missing_cases {
        let stub = |req: StoreRead| match req {
            StoreRead::TableQuery { table, .. } | StoreRead::TableGet { table, .. } => {
                Err(pat.replace("{t}", &table))
            }
            other => store.backend().read(other),
        };
        let r: &impromptu_store::StoreReadFn<'_> = &stub;
        assert_eq!(authz.can_read_node(&owner, &msg, Some(r)), Ok(true), "{pat}");
        assert_eq!(authz.can_read_event(&owner, &ev, r), Ok(true), "{pat}");
        assert_eq!(authz.can_read_node(&agent, &msg, Some(r)), Ok(true), "{pat}");
        assert_eq!(authz.can_read_event(&agent, &ev, r), Ok(true), "{pat}");
        assert_eq!(authz.can_read_node(&guest, &msg, Some(r)), Ok(false), "{pat}");
        assert_eq!(authz.can_read_event(&guest, &ev, r), Ok(false), "{pat}");
    }

    let real_errors = [
        "permission denied: principal 'agent:w1' cannot read restricted table 'store_members'",
        "permission denied: table 'store_members' is not registered",
        "row 'x' in table 'store_members' does not exist",
        "connection reset",
    ];
    for err_msg in real_errors {
        for target_tbl in ["store_members", "channel_acls"] {
            let stub = |req: StoreRead| match req {
                StoreRead::TableQuery { ref table, .. } if table == target_tbl => {
                    Err(err_msg.to_string())
                }
                StoreRead::TableGet { ref table, .. } if table == target_tbl => {
                    Err(err_msg.to_string())
                }
                other => store.backend().read(other),
            };
            let r: &impromptu_store::StoreReadFn<'_> = &stub;
            assert_eq!(
                authz.can_read_node(&owner, &msg, Some(r)),
                Err(err_msg.to_string()),
                "{target_tbl}: {err_msg}"
            );
            assert_eq!(
                authz.can_read_event(&owner, &ev, r),
                Err(err_msg.to_string()),
                "{target_tbl}: {err_msg}"
            );
        }
    }

    // Unseeded baseline also propagates real table errors instead of treating them as SingleUser.
    let unseeded = in_memory_store();
    let u_authz = unseeded.declarative_policy_read_authorizer().unwrap();
    for err_msg in real_errors {
        let stub = |req: StoreRead| match req {
            StoreRead::TableGet { .. } | StoreRead::TableQuery { .. } => Err(err_msg.to_string()),
            other => unseeded.backend().read(other),
        };
        let r: &impromptu_store::StoreReadFn<'_> = &stub;
        assert_eq!(u_authz.allows_owner_only(&owner, Some(r)), Err(err_msg.to_string()));
        assert_eq!(
            u_authz.can_read_table(&owner, "store_members", Some(r)),
            Err(err_msg.to_string())
        );
    }
}

#[cfg(feature = "sqlite")]
#[test]
fn read_authorizer_unregistered_acl_tables_sqlite() {
    let store = impromptu_store::open_sqlite_in_memory().unwrap();
    assert_unregistered_acl_tables(&store);
}

fn new_baseline_store(disabled_doc: bool) -> Store {
    let store = in_memory_store();
    if disabled_doc {
        put_policy(&store, &Caller::store(), POLICY_RBAC, json!({ "enabled": false })).unwrap();
    }
    store
}

fn session_policy_for(
    principal: &str,
    is_human: bool,
    multi_user: bool,
    authz: Option<Arc<dyn impromptu_store::ReadAuthorizer>>,
) -> impromptu_store::SessionReadPolicy {
    impromptu_store::SessionReadPolicy::Principal {
        bound: principal.to_string(),
        is_human,
        restricted_tables: std::collections::BTreeSet::new(),
        multi_user,
        authorizer: authz.map(impromptu_store::ReadAuthorizerHandle::new),
    }
}

fn assert_baseline_restricted_surface(
    authz: &dyn impromptu_store::ReadAuthorizer,
    ctx: &ReadAuthContext,
    policy_node: &impromptu_store::Node,
    read: &impromptu_store::StoreReadFn<'_>,
    expected: bool,
    label: &str,
) {
    assert_eq!(
        authz.can_read_table(ctx, "store_members", Some(read)),
        Ok(expected),
        "{label}: table store_members"
    );
    assert_eq!(
        authz.can_read_table(ctx, " STORE_MEMBERS ", Some(read)),
        Ok(expected),
        "{label}: table STORE_MEMBERS"
    );
    assert_eq!(
        authz.can_read_node(ctx, policy_node, Some(read)),
        Ok(expected),
        "{label}: policy node"
    );
    let events = [
        (
            "payload.table",
            make_event("table.put", STORE_PRINCIPAL, "", json!({ "table": "store_members" })),
        ),
        (
            "table:target",
            make_event("table.put", STORE_PRINCIPAL, "table:store_members:human:alice", json!({})),
        ),
        (
            "bare table_event_target",
            make_event(
                "table.put",
                STORE_PRINCIPAL,
                &impromptu_store::table_event_target("store_members", &SqlVal::Text("human:alice".into())),
                json!({}),
            ),
        ),
        (
            "policy target prefixed",
            make_event("node.put", STORE_PRINCIPAL, "node:policy:app.setting", json!({})),
        ),
        (
            "policy target bare",
            make_event("node.put", STORE_PRINCIPAL, POLICY_RBAC, json!({})),
        ),
        (
            "policy payload.id",
            make_event("node.put", STORE_PRINCIPAL, "", json!({ "id": "policy:app.setting" })),
        ),
    ];
    for (ev_name, ev) in events {
        assert_eq!(
            authz.can_read_event(ctx, &ev, read),
            Ok(expected),
            "{label}: {ev_name}"
        );
    }
}

#[test]
fn read_authorizer_unseeded_and_disabled_baseline_single_and_multi_user() {
    use impromptu_store::adapter::{try_resolve_store_profile, StoreProfile};
    use impromptu_store::{RowData, StoreServerAuth, StoreSessionAuth};
    use std::cell::Cell;
    use std::collections::BTreeSet;

    const REVOKED_TAGS: [&str; 4] = ["disabled", "status:suspended", "role:revoked", "rbac:denied"];

    for disabled_doc in [false, true] {
        let mode = if disabled_doc { "disabled" } else { "absent" };

        // (a) SingleUser parity (unregistered and ensured-empty store_members).
        for create_empty in [false, true] {
            let store = new_baseline_store(disabled_doc);
            if create_empty {
                ensure_members_table(&store);
            }
            let oo = put_node_as_store(
                &store,
                "note:oo",
                &["note", "visibility:owner_only"],
                "human:alice",
                json!({}),
            );
            let priv_node = put_node_as_store(
                &store,
                "note:priv",
                &["note", "visibility:private"],
                "human:alice",
                json!({}),
            );
            let pub_node = put_node_as_store(&store, "note:pub", &["note"], "human:alice", json!({}));
            let pub_ev = make_event("node.put", "human:alice", "node:note:pub", json!({}));
            let authz = store.declarative_policy_read_authorizer().unwrap();
            let read_fn = |req: StoreRead| store.backend().read(req);
            let r: &impromptu_store::StoreReadFn<'_> = &read_fn;

            for h in ["human:alice", "human:owner"] {
                let hc = read_ctx(h, true, false);
                assert_eq!(authz.allows_owner_only(&hc, Some(r)), Ok(true), "{mode}/{h}");
                assert_eq!(authz.can_read_table(&hc, "store_members", Some(r)), Ok(true), "{mode}/{h}");
                assert_eq!(authz.can_read_table(&hc, "", Some(r)), Ok(false), "{mode}/{h}");
            }
            for a in ["agent:w1", "agent:bob--lead"] {
                let ac = read_ctx(a, false, false);
                assert_eq!(authz.allows_owner_only(&ac, Some(r)), Ok(false), "{mode}/{a}");
                assert_eq!(authz.can_read_table(&ac, "store_members", Some(r)), Ok(true), "{mode}/{a}");
                assert_eq!(authz.can_read_node(&ac, &oo, Some(r)), Ok(false), "{mode}/{a}");
                assert_eq!(authz.can_read_node(&ac, &priv_node, Some(r)), Ok(false), "{mode}/{a}");
            }
            assert_eq!(
                authz.can_read_table(&read_ctx(STORE_PRINCIPAL, false, false), "store_members", Some(r)),
                Ok(true)
            );
            for empty in ["", "   "] {
                let ec = read_ctx(empty, true, false);
                assert_eq!(authz.allows_owner_only(&ec, Some(r)), Ok(false), "{mode}");
                assert_eq!(authz.can_read_table(&ec, "store_members", Some(r)), Ok(false), "{mode}");
                assert_eq!(authz.can_read_table(&ec, "notes", Some(r)), Ok(false), "{mode}");
                assert_eq!(authz.can_read_node(&ec, &pub_node, Some(r)), Ok(false), "{mode}");
                assert_eq!(authz.can_read_event(&ec, &pub_ev, r), Ok(false), "{mode}");
            }

            let srv = StoreServerAuth::unarmed().with_read_authorizer(Arc::clone(&authz));
            for p in ["human:alice", "agent:w1"] {
                let sess = StoreSessionAuth::for_principal(srv.clone(), p).unwrap();
                let scoped = sess.scoped_store(store.clone());
                assert_eq!(
                    try_resolve_store_profile(&scoped, true, false, None, None),
                    Ok(StoreProfile::Personal),
                    "{mode}/empty={create_empty}/{p}"
                );
            }
        }

        // (b) 0 extra store_members/store:meta reads on public nodes/events and other tables.
        {
            let store = new_baseline_store(disabled_doc);
            store.set_multi_user(true).unwrap();
            ensure_members_table(&store);
            put_member_row(&store, "human:alice", "owner", "active");
            put_member_row(&store, "human:bob", "member", "active");
            let pub_node =
                put_node_as_store(&store, "msg:pub-1", &["message"], "human:alice", json!({}));
            let non_policy =
                put_node_as_store(&store, "note:public-policy", &["note"], "human:alice", json!({}));
            let pub_ev = make_event(
                "node.put",
                "human:alice",
                "node:msg:pub-1",
                json!({ "id": "msg:pub-1", "tags": ["message"] }),
            );
            let tbl_ev = make_event(
                "table.put",
                "human:alice",
                "table:notes:1",
                json!({ "table": "notes", "pk": "1" }),
            );
            let authz = store.declarative_policy_read_authorizer().unwrap();
            authz.invalidate_all();

            let sm_reads = Cell::new(0usize);
            let meta_reads = Cell::new(0usize);
            let total_reads = Cell::new(0usize);
            let counting = |req: StoreRead| {
                total_reads.set(total_reads.get() + 1);
                match &req {
                    StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. }
                        if table.eq_ignore_ascii_case("store_members") =>
                    {
                        sm_reads.set(sm_reads.get() + 1);
                    }
                    StoreRead::Node { id } if id == impromptu_store::policy::STORE_META_NODE_ID => {
                        meta_reads.set(meta_reads.get() + 1);
                    }
                    _ => {}
                }
                store.backend().read(req)
            };
            let r: &impromptu_store::StoreReadFn<'_> = &counting;

            // Cold load reads only policy:* docs, never store_members or store:meta.
            assert_eq!(
                authz.can_read_node(&read_ctx("agent:bob--lead", false, true), &pub_node, Some(r)),
                Ok(true)
            );
            assert_eq!((sm_reads.get(), meta_reads.get()), (0, 0), "{mode}: cold");
            total_reads.set(0);

            for mu in [false, true] {
                for (p, is_h) in [
                    ("human:alice", true),
                    ("human:eve", true),
                    ("agent:bob--lead", false),
                ] {
                    let ctx = read_ctx(p, is_h, mu);
                    assert_eq!(authz.can_read_node(&ctx, &pub_node, Some(r)), Ok(true));
                    assert_eq!(authz.can_read_node(&ctx, &non_policy, Some(r)), Ok(true));
                    assert_eq!(authz.can_read_event(&ctx, &pub_ev, r), Ok(true));
                    assert_eq!(authz.can_read_event(&ctx, &tbl_ev, r), Ok(true));
                    assert_eq!(authz.can_read_table(&ctx, "notes", Some(r)), Ok(true));
                    assert_eq!(authz.can_read_table(&ctx, "audit_log", Some(r)), Ok(true));
                }
            }
            assert_eq!((sm_reads.get(), meta_reads.get(), total_reads.get()), (0, 0, 0), "{mode}: warm");
        }

        // (c), (d), (e) Populated store_members (no store:meta) + static vs dynamic MultiUser.
        {
            let store = new_baseline_store(disabled_doc);
            ensure_members_table(&store);
            put_member_row(&store, "human:alice", "owner", "active");
            put_member_row(&store, "human:bob", "admin", "active");
            put_member_row(&store, "human:carol", "member", "active");
            put_member_row(&store, "human:guest", "guest", "active");
            put_member_row(&store, "human:susp", "owner", "suspended");
            put_member_row(&store, "human:rev", "owner", "revoked");
            put_member_row(&store, "human:OWNER", "owner", "active");
            for (idx, tag) in REVOKED_TAGS.iter().enumerate() {
                let id = format!("human:revtag{idx}");
                put_member_row(&store, &id, "owner", "active");
                put_node_as_store(&store, &id, &[tag], STORE_PRINCIPAL, json!({}));
            }
            put_node_as_store(
                &store,
                "agent:alice--revoked",
                &["status:suspended"],
                STORE_PRINCIPAL,
                json!({}),
            );
            put_node_as_store(
                &store,
                "agent:team-revoked",
                &["rbac:denied"],
                STORE_PRINCIPAL,
                json!({}),
            );
            let policy_node = put_node_as_store(
                &store,
                "policy:app.setting",
                &["policy"],
                STORE_PRINCIPAL,
                json!({ "v": 1 }),
            );
            let oo_node = put_node_as_store(
                &store,
                "note:oo",
                &["note", "visibility:owner_only"],
                "human:alice",
                json!({}),
            );

            let authz = store.declarative_policy_read_authorizer().unwrap();
            authz.invalidate_all();
            assert!(authz.allows_owner_only(&read_ctx("human:alice", true, true), None).is_err());

            let max_sm_limit = Cell::new(None::<Option<usize>>);
            let sm_queries = Cell::new(0usize);
            let read_fn = |req: StoreRead| {
                if let StoreRead::TableQuery { ref table, ref query } = req {
                    if table == "store_members" {
                        sm_queries.set(sm_queries.get() + 1);
                        max_sm_limit.set(Some(query.limit));
                    }
                }
                store.backend().read(req)
            };
            let r: &impromptu_store::StoreReadFn<'_> = &read_fn;

            // Dynamic MultiUser allows_owner_only: active owner passes via TableGet (0 TableQuery).
            assert_eq!(
                authz.allows_owner_only(&read_ctx("human:alice", true, false), Some(r)),
                Ok(true),
                "{mode}"
            );
            assert_eq!(sm_queries.get(), 0, "{mode}: active owner uses TableGet only");

            // Unlisted human probes with limit(1) and fails closed.
            assert_eq!(
                authz.allows_owner_only(&read_ctx("human:unlisted", true, false), Some(r)),
                Ok(false),
                "{mode}"
            );
            assert_eq!(max_sm_limit.get(), Some(Some(1)), "{mode}: limit(1) probe");

            for denied_h in [
                "human:owner",
                "human:OWNER",
                "HUMAN:owner",
                "human:bob",
                "human:carol",
                "human:guest",
                "human:susp",
                "human:rev",
                "human:revtag0",
                "human:revtag1",
                "human:revtag2",
                "human:revtag3",
            ] {
                assert_eq!(
                    authz.allows_owner_only(&read_ctx(denied_h, true, false), Some(r)),
                    Ok(false),
                    "{mode}: dynamic owner_only {denied_h}"
                );
            }

            // Static ctx.multi_user == true allows an active unrevoked Owner when a reader
            // is present, and fails closed to Ok(false) when read is None (ADR 0001).
            assert_eq!(
                authz.allows_owner_only(&read_ctx("human:alice", true, true), Some(r)),
                Ok(true),
                "{mode}"
            );
            assert_eq!(
                authz.allows_owner_only(&read_ctx("human:alice", true, true), None),
                Ok(false),
                "{mode}"
            );
            // Cached read: None behavior.
            assert!(
                authz.allows_owner_only(&read_ctx("human:alice", true, false), None).is_err(),
                "{mode}"
            );
            assert_eq!(authz.allows_owner_only(&read_ctx("agent:w1", false, false), None), Ok(false));
            for (p, is_h) in [("human:alice", true), ("agent:w1", false)] {
                assert_eq!(
                    authz.can_read_table(&read_ctx(p, is_h, true), "store_members", None),
                    Ok(false),
                    "{mode}/{p}"
                );
                assert!(
                    authz.can_read_table(&read_ctx(p, is_h, false), "store_members", None).is_err(),
                    "{mode}/{p}"
                );
                assert_eq!(
                    authz.can_read_node(&read_ctx(p, is_h, true), &policy_node, None),
                    Ok(false),
                    "{mode}/{p}"
                );
                assert!(
                    authz.can_read_node(&read_ctx(p, is_h, false), &policy_node, None).is_err(),
                    "{mode}/{p}"
                );
                assert_eq!(authz.can_read_table(&read_ctx(p, is_h, true), "notes", None), Ok(true));
            }

            // Invalid/missing role or status returns Err.
            let bad_rows: [(Option<SqlVal>, Option<SqlVal>); 9] = [
                (Some(SqlVal::Text("superadmin".into())), Some(SqlVal::Text("active".into()))),
                (Some(SqlVal::Text("agent".into())), Some(SqlVal::Text("active".into()))),
                (Some(SqlVal::Text(String::new())), Some(SqlVal::Text("active".into()))),
                (Some(SqlVal::Null), Some(SqlVal::Text("active".into()))),
                (None, Some(SqlVal::Text("active".into()))),
                (Some(SqlVal::Text("owner".into())), Some(SqlVal::Text("pending".into()))),
                (Some(SqlVal::Text("owner".into())), Some(SqlVal::Text(String::new()))),
                (Some(SqlVal::Text("owner".into())), Some(SqlVal::Null)),
                (Some(SqlVal::Text("owner".into())), None),
            ];
            for (role, status) in bad_rows {
                let mut columns = BTreeMap::from([(
                    "principal".to_string(),
                    SqlVal::Text("human:bad".to_string()),
                )]);
                if let Some(rv) = role.clone() {
                    columns.insert("role".to_string(), rv);
                }
                if let Some(sv) = status.clone() {
                    columns.insert("status".to_string(), sv);
                }
                let row = RowData { columns, version: Some(1), updated_at: Some(0) };
                let stub = |req: StoreRead| match req {
                    StoreRead::TableGet { ref table, .. } if table == "store_members" => {
                        Ok(StoreReadResult::TableRow(Some(row.clone())))
                    }
                    other => store.backend().read(other),
                };
                let sr: &impromptu_store::StoreReadFn<'_> = &stub;
                let bad_ctx = read_ctx("human:bad", true, false);
                assert!(
                    authz.allows_owner_only(&bad_ctx, Some(sr)).is_err(),
                    "{mode}: role={role:?} status={status:?}"
                );
                assert!(
                    authz.can_read_table(&bad_ctx, "store_members", Some(sr)).is_err(),
                    "{mode}: table role={role:?} status={status:?}"
                );
            }

            // (e) Restricted surface on populated store_members.
            for mu in [false, true] {
                for (p, is_h) in [
                    ("human:alice", true),
                    ("human:bob", true),
                    ("human:carol", true),
                    ("agent:alice--lead", false),
                    ("agent:bob--lead", false),
                    ("agent:carol--lead", false),
                    ("agent:team-ok", false),
                    (STORE_PRINCIPAL, false),
                ] {
                    assert_baseline_restricted_surface(
                        authz.as_ref(),
                        &read_ctx(p, is_h, mu),
                        &policy_node,
                        r,
                        true,
                        &format!("{mode}/pop/mu={mu}/{p}"),
                    );
                }
                for (p, is_h) in [
                    ("human:guest", true),
                    ("human:susp", true),
                    ("human:rev", true),
                    ("human:revtag0", true),
                    ("human:revtag1", true),
                    ("human:revtag2", true),
                    ("human:revtag3", true),
                    ("human:unlisted", true),
                    ("human:owner", true),
                    ("human:OWNER", true),
                    ("agent:guest--w1", false),
                    ("agent:susp--w1", false),
                    ("agent:rev--w1", false),
                    ("agent:revtag0--w1", false),
                    ("agent:unlisted--w1", false),
                    ("agent:owner--w1", false),
                    ("agent:alice--revoked", false),
                    ("agent:team-revoked", false),
                    ("role:lead", false),
                ] {
                    assert_baseline_restricted_surface(
                        authz.as_ref(),
                        &read_ctx(p, is_h, mu),
                        &policy_node,
                        r,
                        false,
                        &format!("{mode}/pop/mu={mu}/{p}"),
                    );
                }
                // SessionReadPolicy parity with authorizer: None on owner_only and store_members.
                for (p, is_h) in [
                    ("human:alice", true),
                    ("human:bob", true),
                    ("human:carol", true),
                    ("human:guest", true),
                    ("human:unlisted", true),
                    ("human:owner", true),
                    ("agent:alice--lead", false),
                    ("agent:guest--w1", false),
                ] {
                    let base = session_policy_for(p, is_h, mu, None);
                    let with_a = session_policy_for(p, is_h, mu, Some(Arc::clone(&authz)));
                    let be = store.backend().as_ref();
                    assert_eq!(
                        with_a.is_node_visible_for_backend(be, &oo_node).unwrap(),
                        base.is_node_visible_for_backend(be, &oo_node).unwrap(),
                        "{mode}/srp-oo/mu={mu}/{p}"
                    );
                    assert_eq!(
                        with_a.is_table_readable_for_backend(be, "store_members").unwrap(),
                        base.is_table_readable_for_backend(be, "store_members").unwrap(),
                        "{mode}/srp-sm/mu={mu}/{p}"
                    );
                }
            }
        }

        // (d)/(e) Empty store_members on MultiUser (store:meta-only and static ctx.multi_user).
        for (set_meta, ctx_mu) in [(true, false), (false, true)] {
            let store = new_baseline_store(disabled_doc);
            if set_meta {
                store.set_multi_user(true).unwrap();
            }
            put_node_as_store(&store, "human:alice", &["role:owner"], STORE_PRINCIPAL, json!({}));
            put_node_as_store(&store, "human:admin", &["role:admin"], STORE_PRINCIPAL, json!({}));
            put_node_as_store(
                &store,
                "human:adminguest",
                &["role:admin", "role:guest"],
                STORE_PRINCIPAL,
                json!({}),
            );
            put_node_as_store(&store, "human:carol", &["role:member"], STORE_PRINCIPAL, json!({}));
            put_node_as_store(&store, "human:guest", &["role:guest"], STORE_PRINCIPAL, json!({}));
            put_node_as_store(
                &store,
                "human:both",
                &["role:guest", "role:member"],
                STORE_PRINCIPAL,
                json!({}),
            );
            put_node_as_store(&store, "human:untagged", &["human"], STORE_PRINCIPAL, json!({}));
            put_node_as_store(
                &store,
                "human:revowner",
                &["role:owner", "disabled"],
                STORE_PRINCIPAL,
                json!({}),
            );
            put_node_as_store(
                &store,
                "human:revadmin",
                &["role:admin", "rbac:denied"],
                STORE_PRINCIPAL,
                json!({}),
            );
            put_node_as_store(&store, "human:owner", &["role:owner"], STORE_PRINCIPAL, json!({}));
            let policy_node = put_node_as_store(
                &store,
                "policy:app.setting",
                &["policy"],
                STORE_PRINCIPAL,
                json!({}),
            );
            let oo_node = put_node_as_store(
                &store,
                "note:oo",
                &["note", "visibility:owner_only"],
                "human:alice",
                json!({}),
            );

            let authz = store.declarative_policy_read_authorizer().unwrap();
            let read_fn = |req: StoreRead| store.backend().read(req);
            let r: &impromptu_store::StoreReadFn<'_> = &read_fn;

            assert_eq!(
                authz.allows_owner_only(&read_ctx("human:alice", true, ctx_mu), Some(r)),
                Ok(false),
                "{mode}/meta={set_meta}/mu={ctx_mu}"
            );
            for (p, is_h) in [
                ("human:alice", true),
                ("human:admin", true),
                ("human:adminguest", true),
                ("human:carol", true),
                ("agent:carol--lead", false),
                ("agent:team-ok", false),
                (STORE_PRINCIPAL, false),
            ] {
                assert_baseline_restricted_surface(
                    authz.as_ref(),
                    &read_ctx(p, is_h, ctx_mu),
                    &policy_node,
                    r,
                    true,
                    &format!("{mode}/empty/meta={set_meta}/mu={ctx_mu}/{p}"),
                );
            }
            for (p, is_h) in [
                ("human:guest", true),
                ("human:both", true),
                ("human:untagged", true),
                ("human:missing", true),
                ("human:revowner", true),
                ("human:revadmin", true),
                ("human:owner", true),
                ("agent:untagged--lead", false),
                ("agent:guest--lead", false),
                ("agent:owner--lead", false),
            ] {
                assert_baseline_restricted_surface(
                    authz.as_ref(),
                    &read_ctx(p, is_h, ctx_mu),
                    &policy_node,
                    r,
                    false,
                    &format!("{mode}/empty/meta={set_meta}/mu={ctx_mu}/{p}"),
                );
            }

            // SessionReadPolicy: blocks !had_auth Member -> Owner promotion and untagged access.
            let allowed_sibs = BTreeSet::from(["telemetry.db".to_string()]);
            let be = store.backend().as_ref();
            for (p, is_h, want_sib, want_write) in [
                ("human:alice", true, true, true),
                ("human:admin", true, true, true),
                ("human:carol", true, false, true),
                ("human:untagged", true, false, false),
                ("human:guest", true, false, false),
                ("human:both", true, false, false),
                ("human:revadmin", true, false, false),
                ("agent:carol--lead", false, false, true),
                ("agent:untagged--lead", false, false, false),
            ] {
                let base = session_policy_for(p, is_h, ctx_mu, None);
                let with_a = session_policy_for(p, is_h, ctx_mu, Some(Arc::clone(&authz)));
                let sib = with_a
                    .authorize_open_sibling_for_backend(be, &allowed_sibs, "telemetry.db", None)
                    .is_ok();
                let base_sib = base
                    .authorize_open_sibling_for_backend(be, &allowed_sibs, "telemetry.db", None)
                    .is_ok();
                assert_eq!((sib, base_sib), (want_sib, want_sib), "{mode}/sib/{p}");

                let wr = with_a
                    .authorize_file_write_noclobber_for_backend(be, "artifacts/a.txt", None)
                    .is_ok();
                let base_wr = base
                    .authorize_file_write_noclobber_for_backend(be, "artifacts/a.txt", None)
                    .is_ok();
                assert_eq!((wr, base_wr), (want_write, want_write), "{mode}/wr/{p}");
                assert!(!with_a.is_node_visible_for_backend(be, &oo_node).unwrap());
                assert_eq!(
                    with_a.is_table_readable_for_backend(be, "store_members").unwrap(),
                    base.is_table_readable_for_backend(be, "store_members").unwrap(),
                    "{mode}/sm/{p}"
                );
            }
        }
    }
}

#[test]
fn read_authorizer_unseeded_standalone_visibility_and_on_event() {
    use impromptu_store::DeclarativePolicyEngine;
    use std::collections::HashMap;

    for disabled_doc in [false, true] {
        let store = new_baseline_store(disabled_doc);
        let sha = |c: &str| format!("blob:{}", c.repeat(64));
        let priv_blobs = [
            put_node_as_store(
                &store,
                &sha("1"),
                &["blob_ref", "visibility:private"],
                "human:alice",
                json!({}),
            ),
            put_node_as_store(
                &store,
                &sha("2"),
                &["blob_ref", "visibility:self"],
                "human:alice",
                json!({}),
            ),
            put_node_as_store(
                &store,
                &sha("3"),
                &["blob_ref"],
                "human:alice",
                json!({ "visibility": "private" }),
            ),
            put_node_as_store(
                &store,
                &sha("4"),
                &["blob_ref"],
                "human:alice",
                json!({ "tags": ["visibility:self"] }),
            ),
        ];
        let agent_priv = put_node_as_store(
            &store,
            &sha("5"),
            &["blob_ref", "visibility:private"],
            "agent:w1",
            json!({}),
        );
        let oo_blobs = [
            put_node_as_store(
                &store,
                &sha("6"),
                &["blob_ref", "visibility:owner_only"],
                "human:alice",
                json!({}),
            ),
            put_node_as_store(
                &store,
                &sha("7"),
                &["blob_ref", "visibility:owner-only"],
                "human:alice",
                json!({}),
            ),
            put_node_as_store(
                &store,
                &sha("8"),
                &["blob_ref"],
                "human:alice",
                json!({ "visibility": "owner-only" }),
            ),
            put_node_as_store(
                &store,
                &sha("9"),
                &["blob_ref"],
                "human:alice",
                json!({ "tags": ["visibility:owner_only"] }),
            ),
        ];
        let pub_blob =
            put_node_as_store(&store, &sha("a"), &["blob_ref"], "human:alice", json!({}));

        let authz = store.declarative_policy_read_authorizer().unwrap();
        let read_fn = |req: StoreRead| store.backend().read(req);
        let r: &impromptu_store::StoreReadFn<'_> = &read_fn;

        let empty = read_ctx("", true, false);
        let alice = read_ctx("human:alice", true, false);
        let carol = read_ctx("human:carol", true, false);
        let agent = read_ctx("agent:w1", false, false);
        let def_owner = read_ctx("human:owner", true, false);

        assert_eq!(authz.can_read_node(&empty, &pub_blob, Some(r)), Ok(false));
        for b in &priv_blobs {
            assert_eq!(authz.can_read_node(&alice, b, Some(r)), Ok(true), "{}", b.id);
            assert_eq!(authz.can_read_node(&carol, b, Some(r)), Ok(false), "{}", b.id);
            assert_eq!(authz.can_read_node(&agent, b, Some(r)), Ok(false), "{}", b.id);
        }
        assert_eq!(authz.can_read_node(&agent, &agent_priv, Some(r)), Ok(true));
        assert_eq!(authz.can_read_node(&alice, &agent_priv, Some(r)), Ok(false));

        // SingleUser owner_only blobs.
        for b in &oo_blobs {
            assert_eq!(authz.can_read_node(&alice, b, Some(r)), Ok(true), "{}", b.id);
            assert_eq!(authz.can_read_node(&agent, b, Some(r)), Ok(false), "{}", b.id);
        }

        // Populate store_members dynamically and verify owner_only blobs + event visibility.
        ensure_members_table(&store);
        put_member_row(&store, "human:alice", "owner", "active");
        put_member_row(&store, "human:carol", "member", "active");
        let alice_mu = read_ctx("human:alice", true, true);
        for b in &oo_blobs {
            assert_eq!(authz.can_read_node(&alice, b, Some(r)), Ok(true), "{}", b.id);
            assert_eq!(authz.can_read_node(&carol, b, Some(r)), Ok(false), "{}", b.id);
            assert_eq!(authz.can_read_node(&agent, b, Some(r)), Ok(false), "{}", b.id);
            assert_eq!(authz.can_read_node(&def_owner, b, Some(r)), Ok(false), "{}", b.id);
            assert_eq!(authz.can_read_node(&alice_mu, b, Some(r)), Ok(true), "{}", b.id);
            assert_eq!(authz.can_read_node(&alice_mu, b, None), Ok(false), "{}", b.id);
        }

        let priv_ev_owner = make_event(
            "node.put",
            "human:carol",
            "node:b1",
            json!({ "owner": "human:alice", "body": { "tags": ["visibility:private"] } }),
        );
        assert_eq!(authz.can_read_event(&alice, &priv_ev_owner, r), Ok(true));
        assert_eq!(authz.can_read_event(&carol, &priv_ev_owner, r), Ok(false));

        let self_ev_actor = make_event(
            "node.deleted",
            "human:alice",
            "node:b2",
            json!({ "visibility": ["self"] }),
        );
        assert_eq!(authz.can_read_event(&alice, &self_ev_actor, r), Ok(true));
        assert_eq!(authz.can_read_event(&carol, &self_ev_actor, r), Ok(false));

        for oo_payload in [
            json!({ "tags": ["visibility:owner_only"] }),
            json!({ "visibility": "owner-only" }),
            json!({ "body": { "visibility": "owner-only" } }),
        ] {
            let ev = make_event("node.put", "human:alice", "node:b3", oo_payload);
            assert_eq!(authz.can_read_event(&alice, &ev, r), Ok(true));
            assert_eq!(authz.can_read_event(&carol, &ev, r), Ok(false));
            assert_eq!(authz.can_read_event(&agent, &ev, r), Ok(false));
            assert_eq!(authz.can_read_event(&alice_mu, &ev, r), Ok(true));
        }
    }

    // on_event: uncached, cached absent, and cached disabled.
    let uncached_eng = Arc::new(DeclarativePolicyEngine::new());
    let absent_store = new_baseline_store(false);
    let absent_eng = absent_store.policy_engine().unwrap();
    let absent_authz = absent_eng.read_authorizer();
    let absent_read = |req: StoreRead| absent_store.backend().read(req);
    assert_eq!(
        absent_authz.can_read_table(&read_ctx("human:alice", true, false), "notes", Some(&absent_read)),
        Ok(true)
    );
    assert!(absent_eng.cached_bundle().is_some());

    let disabled_store = new_baseline_store(true);
    let disabled_eng = disabled_store.policy_engine().unwrap();
    let disabled_authz = disabled_eng.read_authorizer();
    let disabled_read = |req: StoreRead| disabled_store.backend().read(req);
    assert_eq!(
        disabled_authz.can_read_table(
            &read_ctx("human:alice", true, false),
            "notes",
            Some(&disabled_read),
        ),
        Ok(true)
    );
    assert!(disabled_eng.cached_bundle().is_some());

    let must_invalidate = [
        ("store:meta", make_event("node.put", STORE_PRINCIPAL, "store:meta", json!({}))),
        ("node:store:meta", make_event("node.put", STORE_PRINCIPAL, "node:store:meta", json!({}))),
        (
            "payload.id store:meta",
            make_event("node.put", STORE_PRINCIPAL, "", json!({ "id": "store:meta" })),
        ),
        (
            "payload.node_id store:meta",
            make_event("node.deleted", STORE_PRINCIPAL, "", json!({ "node_id": "node:store:meta" })),
        ),
        (
            "sm payload.table",
            make_event("table.put", STORE_PRINCIPAL, "", json!({ "table": "store_members" })),
        ),
        (
            "sm payload.table upper",
            make_event("table.put", STORE_PRINCIPAL, "", json!({ "table": "STORE_MEMBERS" })),
        ),
        (
            "sm table: target",
            make_event("table.put", STORE_PRINCIPAL, "table:store_members:human:alice", json!({})),
        ),
        (
            "sm table: target empty payload.table",
            make_event(
                "table.put",
                STORE_PRINCIPAL,
                "table:store_members:human:alice",
                json!({ "table": "" }),
            ),
        ),
        (
            "sm bare target",
            make_event("table.put", STORE_PRINCIPAL, "store_members:human:alice", json!({})),
        ),
        ("node human", make_event("node.put", STORE_PRINCIPAL, "human:alice", json!({}))),
        (
            "node:human tags",
            make_event("node.tags_added", STORE_PRINCIPAL, "node:human:alice", json!({})),
        ),
        ("node agent", make_event("node.deleted", STORE_PRINCIPAL, "agent:w1", json!({}))),
        (
            "node:agent owned",
            make_event("node.put", STORE_PRINCIPAL, "node:agent:bob--lead", json!({})),
        ),
        (
            "node payload.id human",
            make_event("node.put", STORE_PRINCIPAL, "", json!({ "id": "human:alice" })),
        ),
        (
            "node payload.node_id agent",
            make_event("node.put", STORE_PRINCIPAL, "", json!({ "node_id": "agent:w1" })),
        ),
    ];
    let must_ignore = [
        (
            "node.put message",
            make_event(
                "node.put",
                "human:alice",
                "node:msg:1",
                json!({ "id": "msg:1", "tags": ["message"] }),
            ),
        ),
        (
            "message.created",
            make_event("message.created", "human:alice", "node:msg:1", json!({})),
        ),
        (
            "message to human",
            make_event("message.created", "human:bob", "human:alice", json!({})),
        ),
        (
            "message to agent",
            make_event("message.created", "human:bob", "agent:w1", json!({})),
        ),
        (
            "other table",
            make_event("table.put", "human:alice", "table:messages:1", json!({ "table": "messages" })),
        ),
        (
            "node named store_members",
            make_event("node.put", "human:alice", "node:store_members:1", json!({})),
        ),
    ];

    for (state, eng, authz, was_cached) in [
        ("uncached", &uncached_eng, uncached_eng.read_authorizer(), false),
        ("absent", &absent_eng, absent_authz, true),
        ("disabled", &disabled_eng, disabled_authz, true),
    ] {
        for (name, ev) in &must_invalidate {
            assert!(authz.on_event(ev), "{state}: expected true for {name}");
        }
        assert_eq!(eng.cached_bundle().is_some(), was_cached, "{state}: bundle cache kept");
        for (name, ev) in &must_ignore {
            assert!(!authz.on_event(ev), "{state}: expected false for {name}");
        }
        assert!(authz.on_event(&make_event("node.put", STORE_PRINCIPAL, POLICY_RBAC, json!({}))));
        assert!(eng.cached_bundle().is_none(), "{state}: policy:* invalidates bundle");
    }

    // SessionReadPolicy cache clears on store_members event when policy:rbac is absent.
    let live = new_baseline_store(false);
    put_node_as_store(
        &live,
        "note:oo",
        &["note", "visibility:owner_only"],
        "human:alice",
        json!({}),
    );
    let live_authz = live.declarative_policy_read_authorizer().unwrap();
    let carol_srp = session_policy_for("human:carol", true, false, Some(live_authz));
    let mut cache = HashMap::new();
    let note_ev = make_event("note.ping", "human:alice", "node:note:oo", json!({}));
    assert!(carol_srp.is_event_visible(live.backend().as_ref(), &note_ev, &mut cache).unwrap());
    assert_eq!(cache.get("note:oo"), Some(&true));
    ensure_members_table(&live);
    put_member_row(&live, "human:alice", "owner", "active");
    put_member_row(&live, "human:carol", "member", "active");
    let sm_ev = make_event(
        "table.put",
        STORE_PRINCIPAL,
        "store_members:human:alice",
        json!({ "table": "store_members", "pk": "human:alice" }),
    );
    assert!(carol_srp.is_event_visible(live.backend().as_ref(), &sm_ev, &mut cache).unwrap());
    assert!(!carol_srp.is_event_visible(live.backend().as_ref(), &note_ev, &mut cache).unwrap());
}

#[test]
fn read_authorizer_seeded_resolve_read_role_dynamic_multi_user_and_guest() {
    use impromptu_store::RowData;

    // Populated members_table with ctx.multi_user == false.
    let store = in_memory_store();
    ensure_members_table(&store);
    put_member_row(&store, "human:alice", "owner", "active");
    put_member_row(&store, "human:OWNER", "owner", "active");
    let guest_pub = put_node_as_store(&store, "chan:pub", &["public"], "human:alice", json!({}));
    let authz = store.declarative_policy_read_authorizer().unwrap();
    let read_fn = |req: StoreRead| store.backend().read(req);
    let r: &impromptu_store::StoreReadFn<'_> = &read_fn;

    for tenancy in [
        None,
        Some(json!({ "mode": "single_user", "owner": "human:owner" })),
        Some(json!({ "mode": "single_user", "owner": "human:eve" })),
    ] {
        let mut doc = json!({
            "enabled": true,
            "members_table": "store_members",
            "enforce_scope_acls": false,
            "guest_read_allow_tags": ["public"],
            "guest_allow_read_own_node": true,
        });
        if let Some(ref t) = tenancy {
            doc["tenancy"] = t.clone();
        }
        put_policy(&store, &Caller::store(), POLICY_RBAC, doc).unwrap();
        let rbac_node = store.node_get(POLICY_RBAC).unwrap().unwrap();

        let eve = read_ctx("human:eve", true, false);
        assert_eq!(authz.allows_owner_only(&eve, Some(r)), Ok(false), "{tenancy:?}");
        assert_eq!(authz.can_read_node(&eve, &rbac_node, Some(r)), Ok(false), "{tenancy:?}");
        assert_eq!(authz.can_read_table(&eve, "notes", Some(r)), Ok(false), "{tenancy:?}");
        assert_eq!(authz.can_read_node(&eve, &guest_pub, Some(r)), Ok(true), "{tenancy:?}");

        let alice = read_ctx("human:alice", true, false);
        assert_eq!(authz.allows_owner_only(&alice, Some(r)), Ok(true), "{tenancy:?}");
        assert_eq!(authz.can_read_node(&alice, &rbac_node, Some(r)), Ok(true), "{tenancy:?}");

        for def_p in ["human:owner", "human:OWNER"] {
            let dc = read_ctx(def_p, true, false);
            assert_eq!(authz.allows_owner_only(&dc, Some(r)), Ok(false), "{tenancy:?}/{def_p}");
            assert_eq!(authz.can_read_node(&dc, &rbac_node, Some(r)), Ok(false), "{tenancy:?}/{def_p}");
            assert_eq!(authz.can_read_table(&dc, "notes", Some(r)), Ok(false), "{tenancy:?}/{def_p}");
            assert_eq!(authz.can_read_node(&dc, &guest_pub, Some(r)), Ok(false), "{tenancy:?}/{def_p}");
        }

        let agent = read_ctx("agent:w1", false, false);
        assert_eq!(authz.allows_owner_only(&agent, Some(r)), Ok(false), "{tenancy:?}");
        assert_eq!(authz.can_read_table(&agent, "notes", Some(r)), Ok(true), "{tenancy:?}");
    }

    // Missing role on a populated members_table row fails closed instead of falling through.
    let missing_role_stub = |req: StoreRead| match req {
        StoreRead::TableQuery { ref table, .. } if table == "store_members" => {
            Ok(StoreReadResult::TableRows(vec![RowData {
                columns: BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:eve".into())),
                    ("status".into(), SqlVal::Text("active".into())),
                ]),
                version: Some(1),
                updated_at: Some(0),
            }]))
        }
        other => store.backend().read(other),
    };
    assert!(
        authz
            .allows_owner_only(&read_ctx("human:eve", true, false), Some(&missing_role_stub))
            .is_err()
    );

    // tenancy: None, empty or unregistered members_table, ctx.multi_user == true.
    for create_empty in [false, true] {
        let s = in_memory_store();
        if create_empty {
            ensure_members_table(&s);
        }
        put_policy(
            &s,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": true,
                "members_table": "store_members",
                "enforce_scope_acls": false,
                "guest_read_allow_tags": ["public"],
                "guest_allow_read_own_node": true,
            }),
        )
        .unwrap();
        let rbac_node = s.node_get(POLICY_RBAC).unwrap().unwrap();
        let pub_node = put_node_as_store(&s, "chan:pub", &["public"], "human:alice", json!({}));
        put_node_as_store(&s, "human:alice", &["role:owner"], STORE_PRINCIPAL, json!({}));
        put_node_as_store(&s, "human:member", &["role:member"], STORE_PRINCIPAL, json!({}));
        put_node_as_store(&s, "human:guest", &["role:guest"], STORE_PRINCIPAL, json!({}));
        put_node_as_store(
            &s,
            "human:both",
            &["role:guest", "role:member"],
            STORE_PRINCIPAL,
            json!({}),
        );
        put_node_as_store(&s, "human:untagged", &["human"], STORE_PRINCIPAL, json!({}));
        put_node_as_store(&s, "human:owner", &["role:owner"], STORE_PRINCIPAL, json!({}));
        put_node_as_store(&s, "human:OWNER", &["role:owner"], STORE_PRINCIPAL, json!({}));

        let a = s.declarative_policy_read_authorizer().unwrap();
        let rf = |req: StoreRead| s.backend().read(req);
        let rr: &impromptu_store::StoreReadFn<'_> = &rf;

        for gp in ["human:guest", "human:both"] {
            let gc = read_ctx(gp, true, true);
            assert_eq!(a.allows_owner_only(&gc, Some(rr)), Ok(false), "{create_empty}/{gp}");
            assert_eq!(a.can_read_node(&gc, &rbac_node, Some(rr)), Ok(false), "{create_empty}/{gp}");
            assert_eq!(a.can_read_table(&gc, "notes", Some(rr)), Ok(false), "{create_empty}/{gp}");
            assert_eq!(a.can_read_node(&gc, &pub_node, Some(rr)), Ok(true), "{create_empty}/{gp}");
        }
        for mp in ["human:member", "human:untagged"] {
            let mc = read_ctx(mp, true, true);
            assert_eq!(a.allows_owner_only(&mc, Some(rr)), Ok(false), "{create_empty}/{mp}");
            assert_eq!(a.can_read_table(&mc, "notes", Some(rr)), Ok(true), "{create_empty}/{mp}");
        }
        assert_eq!(a.allows_owner_only(&read_ctx("human:alice", true, true), Some(rr)), Ok(true));
        for def_p in ["human:owner", "human:OWNER"] {
            let dc = read_ctx(def_p, true, true);
            assert_eq!(a.allows_owner_only(&dc, Some(rr)), Ok(false), "{create_empty}/{def_p}");
            assert_eq!(a.can_read_node(&dc, &rbac_node, Some(rr)), Ok(false), "{create_empty}/{def_p}");
            assert_eq!(a.can_read_table(&dc, "notes", Some(rr)), Ok(false), "{create_empty}/{def_p}");
            assert_eq!(a.can_read_node(&dc, &pub_node, Some(rr)), Ok(false), "{create_empty}/{def_p}");
        }
        // SingleUser human:owner remains allowed when members_table is empty.
        assert_eq!(a.allows_owner_only(&read_ctx("human:owner", true, false), Some(rr)), Ok(true));
    }
}

fn poll_ready<F: std::future::Future>(fut: F) -> F::Output {
    let mut pinned = std::pin::pin!(fut);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match pinned.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(out) => out,
        std::task::Poll::Pending => panic!("expected synchronous in-memory future to be ready"),
    }
}

fn make_seq_event(
    seq: u64,
    kind: &str,
    actor: &str,
    target: &str,
    payload: serde_json::Value,
) -> StoreEvent {
    StoreEvent {
        seq,
        created_at: 0,
        kind: kind.to_string(),
        actor: actor.to_string(),
        target: target.to_string(),
        payload,
        client_op_id: None,
    }
}

struct OverrideTableBackend {
    inner: Arc<MemoryBackend>,
    table: String,
    rows: Vec<impromptu_store::RowData>,
}

impl impromptu_store::StoreBackend for OverrideTableBackend {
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
        if let StoreRead::TableQuery { ref table, .. } = req {
            if table == &self.table {
                return Ok(StoreReadResult::TableRows(self.rows.clone()));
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

fn put_row_in_table(store: &Store, table: &str, principal: &str, role: &str, status: &str) {
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::TablePut {
                table: table.into(),
                pk: SqlVal::Text(principal.into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text(principal.into())),
                    ("role".into(), SqlVal::Text(role.into())),
                    ("status".into(), SqlVal::Text(status.into())),
                ]),
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
        )
        .unwrap();
}

fn validate_commit_direct(
    engine: &Arc<impromptu_store::DeclarativePolicyEngine>,
    backend: Arc<dyn impromptu_store::StoreBackend>,
    principal: &str,
    multi_user: bool,
    privilege: impromptu_store::CommitPrivilege,
    ops: &[CommitOp],
) -> Result<(), CommitError> {
    let validator = engine.commit_validator();
    let ctx = impromptu_store::CommitValidateContext {
        caller: Caller::new(principal),
        server_now_ms: 1_000,
        auth: impromptu_store::CommitCallerAuth {
            multi_user,
            privilege,
            provenance: None,
            initiating_principal: None,
        },
        meta: CommitMeta::default(),
        mutable_tag_prefixes: Vec::new(),
    };
    let sf = Some(impromptu_store::store_read_state_fn(backend, principal));
    poll_ready(validator.validate(&ctx, &[], ops, &sf))
}

#[test]
fn canonical_double_dash_controller_revocation_conflict_and_collapse() {
    use impromptu_store::StoreReadFn;

    // Exercise both canonical `store_members` and a custom `members_table` so commit-path
    // controller resolution is verified directly even without the built-in store_members resolver.
    for tbl in ["store_members", "team_members"] {
        let store = in_memory_store();
        ensure_table(
            &store,
            tbl,
            "principal",
            &[
                ("principal", ColType::Text),
                ("role", ColType::Text),
                ("status", ColType::Text),
            ],
        );
        put_row_in_table(&store, tbl, "human:root", "owner", "active");
        put_row_in_table(&store, tbl, "human:alice", "member", "active");
        put_policy(
            &store,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": true,
                "members_table": tbl,
                "revoked_tags": ["disabled", "custom:quarantined"],
                "enforce_scope_acls": false,
                "guest_read_allow_tags": ["public"],
                "guest_write_allow_tags": ["comment"],
            }),
        )
        .unwrap();
        let pub_node = put_node_as_store(&store, "doc:pub", &["public"], "human:root", json!({}));
        let authz = store.declarative_policy_read_authorizer().unwrap();
        let read_fn = |req: StoreRead| store.backend().read(req);
        let r: &StoreReadFn<'_> = &read_fn;

        let mut seq = 0u64;
        let mut try_comment = |who: &str| {
            seq += 1;
            store.commit_as(
                &Caller::new(who),
                &[],
                &[CommitOp::PutNode {
                    id: Some(format!("c:{seq}")),
                    tags: vec!["comment".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                }],
            )
        };

        // Active controller allows both `--` handles and legacy slash handle.
        for agent in ["agent:alice--w1", "agent:Alice--w1", "agent:alice/w1"] {
            assert_eq!(
                authz.can_read_node(&read_ctx(agent, false, false), &pub_node, Some(r)),
                Ok(true),
                "{tbl}: active read {agent}"
            );
            assert!(try_comment(agent).is_ok(), "{tbl}: active commit {agent}");
        }

        // Controller node tagged with a revoked_tags entry revokes `--` agents even while active.
        put_node_as_store(
            &store,
            "human:alice",
            &["human", "custom:quarantined"],
            STORE_PRINCIPAL,
            json!({}),
        );
        for agent in ["agent:alice--w1", "agent:Alice--w1"] {
            assert_eq!(
                authz.can_read_node(&read_ctx(agent, false, false), &pub_node, Some(r)),
                Ok(false),
                "{tbl}: tagged ctrl read {agent}"
            );
            let err = try_comment(agent).expect_err("tagged controller must revoke commit");
            assert!(matches!(err, CommitError::PermissionDenied(_)), "{tbl}/{agent}: {err:?}");
        }
        assert_eq!(
            authz.can_read_node(&read_ctx("agent:alice/w1", false, false), &pub_node, Some(r)),
            Ok(true),
            "{tbl}: slash handle must not inherit tagged human:alice"
        );
        assert!(
            try_comment("agent:alice/w1").is_ok(),
            "{tbl}: slash handle commit must not inherit tagged human:alice"
        );

        // Remove revocation tag and check suspended, revoked, guest, and unlisted controller rows.
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::RemoveTags {
                    id: "human:alice".into(),
                    tags: vec!["custom:quarantined".into()],
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .unwrap();
        for (role, status) in [
            ("member", "suspended"),
            ("owner", "revoked"),
            ("guest", "active"),
        ] {
            put_row_in_table(&store, tbl, "human:alice", role, status);
            for agent in ["agent:alice--w1", "agent:Alice--w1"] {
                assert_eq!(
                    authz.can_read_node(&read_ctx(agent, false, false), &pub_node, Some(r)),
                    Ok(false),
                    "{tbl}: {role}/{status} read {agent}"
                );
                let err = try_comment(agent).expect_err("restricted controller must revoke commit");
                assert!(
                    matches!(err, CommitError::PermissionDenied(_)),
                    "{tbl}/{role}/{status}/{agent}: {err:?}"
                );
            }
            assert_eq!(
                authz.can_read_node(&read_ctx("agent:alice/w1", false, false), &pub_node, Some(r)),
                Ok(true),
                "{tbl}: slash handle read {role}/{status}"
            );
            assert!(
                try_comment("agent:alice/w1").is_ok(),
                "{tbl}: slash handle commit {role}/{status}"
            );
        }

        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::TableDelete {
                    table: tbl.into(),
                    pk: SqlVal::Text("human:alice".into()),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();
        for agent in ["agent:alice--w1", "agent:Alice--w1"] {
            assert_eq!(
                authz.can_read_node(&read_ctx(agent, false, false), &pub_node, Some(r)),
                Ok(false),
                "{tbl}: unlisted ctrl read {agent}"
            );
            let err = try_comment(agent).expect_err("unlisted controller must revoke commit");
            assert!(matches!(err, CommitError::PermissionDenied(_)), "{tbl}/{agent}: {err:?}");
        }
        assert_eq!(
            authz.can_read_node(&read_ctx("agent:alice/w1", false, false), &pub_node, Some(r)),
            Ok(true),
            "{tbl}: slash handle read unlisted"
        );
        assert!(
            try_comment("agent:alice/w1").is_ok(),
            "{tbl}: slash handle commit unlisted"
        );
    }

    // Controller conflict and collapse_by_controller enforce `--` and ignore legacy `/`.
    let store = in_memory_store();
    let sc = Caller::store();
    ensure_members_table(&store);
    put_member_row(&store, "human:alice", "owner", "active");
    put_member_row(&store, "human:bob", "member", "active");
    put_member_row(&store, "human:carol", "member", "active");
    put_policy(
        &store,
        &sc,
        POLICY_RBAC,
        json!({ "enabled": true, "members_table": "store_members" }),
    )
    .unwrap();
    put_policy(
        &store,
        &sc,
        POLICY_EDGE_RULES,
        json!({
            "rules": {
                "approves": {
                    "src_must_equal_caller": true,
                    "forbid_self_target_owner": true,
                    "check_controller_conflict": true
                }
            }
        }),
    )
    .unwrap();
    put_policy(
        &store,
        &sc,
        POLICY_STATE_MACHINE,
        json!({
            "machines": [{
                "kind": "work",
                "tag_prefix": "status:",
                "single_value": true,
                "allowed_values": ["in_review", "done"],
                "require_incoming_edges": [{
                    "status": "done",
                    "edge_kind": "approves",
                    "default_count": 2,
                    "collapse_by_controller": true
                }]
            }]
        }),
    )
    .unwrap();
    put_node_as_store(&store, "work:alice", &["work", "status:in_review"], "human:alice", json!({}));
    put_node_as_store(&store, "work:bob", &["work", "status:in_review"], "human:bob", json!({}));
    put_node_as_store(&store, "work:slash", &["work", "status:in_review"], "human:bob", json!({}));

    let approve = |who: &str, target: &str| {
        store.commit_as(
            &Caller::new(who),
            &[],
            &[CommitOp::PutEdge {
                src: who.into(),
                dst: Handle::Node(target.into()),
                kind: Some("approves".into()),
                actor: OMITTED_ACTOR.into(),
            }],
        )
    };
    let mark_done = |target: &str| {
        store.commit_as(
            &Caller::new("human:bob"),
            &[],
            &[
                CommitOp::RemoveTags {
                    id: target.into(),
                    tags: vec!["status:in_review".into()],
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::AddTags {
                    id: target.into(),
                    tags: vec!["status:done".into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
    };

    for agent in ["agent:alice--w1", "agent:Alice--w1"] {
        let err = approve(agent, "work:alice").expect_err("controller conflict must deny");
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{agent}: {err:?}");
    }
    approve("agent:alice/w1", "work:alice")
        .expect("legacy slash handle must not conflict with human:alice");

    approve("agent:alice--r1", "work:bob").unwrap();
    approve("agent:alice--r2", "work:bob").unwrap();
    approve("agent:Alice--r3", "work:bob").unwrap();
    let err = mark_done("work:bob").expect_err("same-controller approvals must collapse to 1");
    assert!(matches!(err, CommitError::PreconditionFailed(_)), "{err:?}");
    approve("agent:carol--r1", "work:bob").unwrap();
    mark_done("work:bob").expect("second distinct controller satisfies quorum");

    approve("agent:alice/r1", "work:slash").unwrap();
    approve("agent:alice/r2", "work:slash").unwrap();
    mark_done("work:slash").expect("legacy slash handles must not collapse under human:alice");
}

#[test]
fn member_row_and_role_parity_commit_read_and_backend() {
    use impromptu_store::backend::resolve_store_members_caller_auth;
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{
        CommitPrivilege, DeclarativePolicyEngine, RowData, StoreBackend, StoreReadFn,
    };
    use std::collections::BTreeSet;

    // 1. Both backend.rs store_members helpers reject `human:OWNER` case-insensitively.
    {
        let store = in_memory_store();
        ensure_members_table(&store);
        put_member_row(&store, "human:alice", "owner", "active");
        put_member_row(&store, "human:OWNER", "owner", "active");
        for def_p in ["human:owner", "human:OWNER"] {
            let auth = resolve_store_members_caller_auth(store.backend().as_ref(), def_p)
                .unwrap()
                .expect("populated store_members");
            assert!(auth.multi_user, "{def_p}");
            assert_eq!(auth.privilege, CommitPrivilege::None, "{def_p}");
            assert_eq!(auth.provenance, Some(CommitProvenance::UntrustedData), "{def_p}");
        }
        let pw = ProtectedWrites::default();
        let write_policy = [CommitOp::PutNode {
            id: Some(POLICY_RBAC.into()),
            tags: vec!["policy".into()],
            owner: "human:OWNER".into(),
            body: json!({ "enabled": true }),
        }];
        let empty_tags = BTreeSet::new();
        let sf_owner = Some(impromptu_store::store_read_state_fn(
            store.backend().clone(),
            "human:OWNER",
        ));
        let err = poll_ready(pw.validate_commit_async(
            "human:OWNER",
            &[],
            &write_policy,
            &empty_tags,
            &sf_owner,
        ))
        .expect_err("resolve_human_auth_from_state must reject human:OWNER");
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

        let sf_alice = Some(impromptu_store::store_read_state_fn(
            store.backend().clone(),
            "human:alice",
        ));
        let alice_policy = [CommitOp::PutNode {
            id: Some(POLICY_RBAC.into()),
            tags: vec!["policy".into()],
            owner: "human:alice".into(),
            body: json!({ "enabled": true }),
        }];
        poll_ready(pw.validate_commit_async(
            "human:alice",
            &[],
            &alice_policy,
            &empty_tags,
            &sf_alice,
        ))
        .expect("active owner allowed via resolve_human_auth_from_state");
    }

    // 2. Strict member-row status/role parsing on both commit and read (custom table + store_members).
    let make_row = |principal: &str, role: Option<SqlVal>, status: Option<SqlVal>| {
        let mut columns = BTreeMap::from([("principal".into(), SqlVal::Text(principal.into()))]);
        if let Some(rv) = role {
            columns.insert("role".into(), rv);
        }
        if let Some(sv) = status {
            columns.insert("status".into(), sv);
        }
        RowData {
            columns,
            version: Some(1),
            updated_at: Some(0),
        }
    };
    let mem = Arc::new(MemoryBackend::new());
    let base = Store::from_backend(mem.clone());
    put_policy(
        &base,
        &Caller::store(),
        POLICY_RBAC,
        json!({
            "enabled": true,
            "members_table": "team_members",
            "enforce_scope_acls": false,
            "guest_read_allow_tags": ["public"],
            "guest_write_allow_tags": ["comment"],
            "node_kind_rules": {
                "owner_doc": { "min_write_role": "owner", "min_read_role": "owner" },
                "member_doc": { "min_write_role": "member", "min_read_role": "member" }
            }
        }),
    )
    .unwrap();
    let pub_node = put_node_as_store(&base, "doc:pub", &["public"], "human:alice", json!({}));
    let comment_op = |who: &str| {
        [CommitOp::PutNode {
            id: Some("c:1".into()),
            tags: vec!["comment".into()],
            owner: who.into(),
            body: json!({}),
        }]
    };
    let member_op = |who: &str| {
        [CommitOp::PutNode {
            id: Some("m:1".into()),
            tags: vec!["member_doc".into()],
            owner: who.into(),
            body: json!({}),
        }]
    };
    let owner_op = |who: &str| {
        [CommitOp::PutNode {
            id: Some("o:1".into()),
            tags: vec!["owner_doc".into()],
            owner: who.into(),
            body: json!({}),
        }]
    };

    let bad_human_rows: [(&str, Option<SqlVal>, Option<SqlVal>); 16] = [
        ("missing status", Some(SqlVal::Text("member".into())), None),
        ("null status", Some(SqlVal::Text("member".into())), Some(SqlVal::Null)),
        ("int status", Some(SqlVal::Text("member".into())), Some(SqlVal::Int(1))),
        ("bool status", Some(SqlVal::Text("member".into())), Some(SqlVal::Bool(true))),
        ("empty status", Some(SqlVal::Text("member".into())), Some(SqlVal::Text(String::new()))),
        ("blank status", Some(SqlVal::Text("member".into())), Some(SqlVal::Text("   ".into()))),
        ("pending status", Some(SqlVal::Text("member".into())), Some(SqlVal::Text("pending".into()))),
        ("missing role", None, Some(SqlVal::Text("active".into()))),
        ("null role", Some(SqlVal::Null), Some(SqlVal::Text("active".into()))),
        ("int role", Some(SqlVal::Int(2)), Some(SqlVal::Text("active".into()))),
        ("empty role", Some(SqlVal::Text(String::new())), Some(SqlVal::Text("active".into()))),
        ("unknown role", Some(SqlVal::Text("superadmin".into())), Some(SqlVal::Text("active".into()))),
        ("human agent role", Some(SqlVal::Text("agent".into())), Some(SqlVal::Text("active".into()))),
        ("human agent suspended", Some(SqlVal::Text("agent".into())), Some(SqlVal::Text("suspended".into()))),
        ("invalid role suspended", Some(SqlVal::Text("bogus".into())), Some(SqlVal::Text("suspended".into()))),
        ("missing role suspended", None, Some(SqlVal::Text("suspended".into()))),
    ];
    for (label, role, status) in bad_human_rows {
        let be: Arc<dyn StoreBackend> = Arc::new(OverrideTableBackend {
            inner: Arc::clone(&mem),
            table: "team_members".into(),
            rows: vec![make_row("human:alice", role, status)],
        });
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let authz = eng.read_authorizer();
        let rf = |req: StoreRead| be.read(req);
        assert!(
            authz.can_read_node(&read_ctx("human:alice", true, false), &pub_node, Some(&rf)).is_err(),
            "read must return Err for {label}"
        );
        let cerr = validate_commit_direct(
            &eng,
            Arc::clone(&be),
            "human:alice",
            false,
            CommitPrivilege::Owner,
            &comment_op("human:alice"),
        )
        .expect_err(label);
        assert!(matches!(cerr, CommitError::Backend(_)), "commit {label}: {cerr:?}");
    }

    // Valid trimmed status, suspended/revoked, agent role for !is_human, human:owner, and unlisted.
    let populated_be: Arc<dyn StoreBackend> = Arc::new(OverrideTableBackend {
        inner: Arc::clone(&mem),
        table: "team_members".into(),
        rows: vec![
            make_row("human:alice", Some(SqlVal::Text(" owner ".into())), Some(SqlVal::Text(" active ".into()))),
            make_row("human:susp", Some(SqlVal::Text("member".into())), Some(SqlVal::Text(" suspended ".into()))),
            make_row("human:rev", Some(SqlVal::Text("owner".into())), Some(SqlVal::Text("revoked".into()))),
            make_row("human:guest", Some(SqlVal::Text("guest".into())), Some(SqlVal::Text("active".into()))),
            make_row("human:OWNER", Some(SqlVal::Text("owner".into())), Some(SqlVal::Text("active".into()))),
            make_row("agent:bot", Some(SqlVal::Text("agent".into())), Some(SqlVal::Text(" active ".into()))),
            make_row("agent:bot-susp", Some(SqlVal::Text("agent".into())), Some(SqlVal::Text("suspended".into()))),
            make_row("agent:bot-bad", Some(SqlVal::Text("agent".into())), Some(SqlVal::Text("pending".into()))),
        ],
    });
    let eng = Arc::new(DeclarativePolicyEngine::new());
    let authz = eng.read_authorizer();
    let rf = |req: StoreRead| populated_be.read(req);
    let r: &StoreReadFn<'_> = &rf;

    assert_eq!(authz.allows_owner_only(&read_ctx("human:alice", true, false), Some(r)), Ok(true));
    assert!(validate_commit_direct(
        &eng,
        Arc::clone(&populated_be),
        "human:alice",
        false,
        CommitPrivilege::None,
        &owner_op("human:alice"),
    )
    .is_ok());

    for revoked_p in ["human:susp", "human:rev", "human:owner", "human:OWNER"] {
        assert_eq!(
            authz.can_read_node(&read_ctx(revoked_p, true, false), &pub_node, Some(r)),
            Ok(false),
            "{revoked_p} denied even on guest_read_allow_tags"
        );
        let err = validate_commit_direct(
            &eng,
            Arc::clone(&populated_be),
            revoked_p,
            false,
            CommitPrivilege::Owner,
            &comment_op(revoked_p),
        )
        .expect_err("revoked/default owner must be denied even on guest_write_allow_tags");
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{revoked_p}: {err:?}");
    }

    // Active guest and unlisted human (even with multi_user == false) resolve to non-revoked Guest.
    for gp in ["human:guest", "human:unlisted"] {
        assert_eq!(authz.can_read_node(&read_ctx(gp, true, false), &pub_node, Some(r)), Ok(true), "{gp}");
        assert_eq!(authz.can_read_table(&read_ctx(gp, true, false), "notes", Some(r)), Ok(false), "{gp}");
        assert!(
            validate_commit_direct(
                &eng,
                Arc::clone(&populated_be),
                gp,
                false,
                CommitPrivilege::Owner,
                &comment_op(gp),
            )
            .is_ok(),
            "{gp} may write guest-allowed comment"
        );
        let err = validate_commit_direct(
            &eng,
            Arc::clone(&populated_be),
            gp,
            false,
            CommitPrivilege::Owner,
            &member_op(gp),
        )
        .expect_err("unlisted/guest human must not write member_doc even when multi_user=false");
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{gp}: {err:?}");
    }

    // `agent` role remains valid only for `!is_human` rows (and still validates status).
    assert_eq!(authz.can_read_table(&read_ctx("agent:bot", false, false), "notes", Some(r)), Ok(true));
    assert!(validate_commit_direct(
        &eng,
        Arc::clone(&populated_be),
        "agent:bot",
        false,
        CommitPrivilege::None,
        &comment_op("agent:bot"),
    )
    .is_ok());
    assert_eq!(
        authz.can_read_node(&read_ctx("agent:bot-susp", false, false), &pub_node, Some(r)),
        Ok(false)
    );
    assert!(matches!(
        validate_commit_direct(
            &eng,
            Arc::clone(&populated_be),
            "agent:bot-susp",
            false,
            CommitPrivilege::None,
            &comment_op("agent:bot-susp"),
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(authz.can_read_table(&read_ctx("agent:bot-bad", false, false), "notes", Some(r)).is_err());
    assert!(matches!(
        validate_commit_direct(
            &eng,
            Arc::clone(&populated_be),
            "agent:bot-bad",
            false,
            CommitPrivilege::None,
            &comment_op("agent:bot-bad"),
        ),
        Err(CommitError::Backend(_))
    ));

    // 3. tenancy: None + multi_user: role:guest beats role:member, untagged stays Member,
    //    human:owner/OWNER rejected on commit, auth_priv gates role:owner on commit, and
    //    reads use node_is_active_owner (even when rbac.revoked_tags is empty).
    {
        let s = in_memory_store();
        put_policy(
            &s,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": true,
                "enforce_scope_acls": false,
                "guest_read_allow_tags": ["public"],
                "guest_write_allow_tags": ["comment"],
                "node_kind_rules": {
                    "owner_doc": { "min_write_role": "owner", "min_read_role": "owner" },
                    "member_doc": { "min_write_role": "member", "min_read_role": "member" }
                }
            }),
        )
        .unwrap();
        let pub_n = put_node_as_store(&s, "doc:pub", &["public"], "human:alice", json!({}));
        put_node_as_store(&s, "human:alice", &["role:owner"], STORE_PRINCIPAL, json!({}));
        put_node_as_store(&s, "human:dis-owner", &["role:owner", "disabled"], STORE_PRINCIPAL, json!({}));
        put_node_as_store(&s, "human:susp-owner", &["role:owner", "status:suspended"], STORE_PRINCIPAL, json!({}));
        put_node_as_store(&s, "human:rev-owner", &["role:owner", "role:revoked"], STORE_PRINCIPAL, json!({}));
        put_node_as_store(&s, "human:den-owner", &["role:owner", "rbac:denied"], STORE_PRINCIPAL, json!({}));
        put_node_as_store(&s, "human:both", &["role:guest", "role:member"], STORE_PRINCIPAL, json!({}));
        put_node_as_store(&s, "human:guest", &["role:guest"], STORE_PRINCIPAL, json!({}));
        put_node_as_store(&s, "human:member", &["role:member"], STORE_PRINCIPAL, json!({}));
        put_node_as_store(&s, "human:untagged", &["human"], STORE_PRINCIPAL, json!({}));

        let s_eng = s.policy_engine().unwrap();
        let s_authz = s_eng.read_authorizer();
        let s_rf = |req: StoreRead| s.backend().read(req);
        let sr: &StoreReadFn<'_> = &s_rf;

        for gp in ["human:guest", "human:both"] {
            assert!(validate_commit_direct(
                &s_eng,
                s.backend().clone(),
                gp,
                true,
                CommitPrivilege::None,
                &comment_op(gp),
            )
            .is_ok());
            assert!(
                matches!(
                    validate_commit_direct(
                        &s_eng,
                        s.backend().clone(),
                        gp,
                        true,
                        CommitPrivilege::None,
                        &member_op(gp),
                    ),
                    Err(CommitError::PermissionDenied(_))
                ),
                "{gp} must resolve to Guest on commit"
            );
        }
        for mp in ["human:member", "human:untagged"] {
            assert!(
                validate_commit_direct(
                    &s_eng,
                    s.backend().clone(),
                    mp,
                    true,
                    CommitPrivilege::None,
                    &member_op(mp),
                )
                .is_ok(),
                "{mp} stays Member on commit"
            );
        }
        for def_p in ["human:owner", "human:OWNER"] {
            assert!(
                matches!(
                    validate_commit_direct(
                        &s_eng,
                        s.backend().clone(),
                        def_p,
                        true,
                        CommitPrivilege::Owner,
                        &comment_op(def_p),
                    ),
                    Err(CommitError::PermissionDenied(_))
                ),
                "{def_p} must be rejected on commit under tenancy: None + multi_user"
            );
        }
        // SingleUser human:owner still succeeds when store:meta is not multi_user.
        assert!(s.commit_as(&Caller::new("human:owner"), &[], &comment_op(OMITTED_ACTOR)).is_ok());

        // Commit-path auth_priv gating: role:owner tag alone does not promote without auth_priv.
        assert!(matches!(
            validate_commit_direct(
                &s_eng,
                s.backend().clone(),
                "human:alice",
                true,
                CommitPrivilege::None,
                &owner_op("human:alice"),
            ),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(validate_commit_direct(
            &s_eng,
            s.backend().clone(),
            "human:alice",
            true,
            CommitPrivilege::Owner,
            &owner_op("human:alice"),
        )
        .is_ok());

        // Read-path node_is_active_owner rejects all 4 baseline revocation tags on role:owner.
        assert_eq!(s_authz.allows_owner_only(&read_ctx("human:alice", true, true), Some(sr)), Ok(true));
        for inactive in ["human:dis-owner", "human:susp-owner", "human:rev-owner", "human:den-owner"] {
            assert_eq!(
                s_authz.allows_owner_only(&read_ctx(inactive, true, true), Some(sr)),
                Ok(false),
                "{inactive} must not pass node_is_active_owner"
            );
        }

        // read: None fails closed when store:meta must be probed (members_table absent, !multi_user).
        assert!(s_authz.allows_owner_only(&read_ctx("human:member", true, false), None).is_err());
        assert!(s_authz.can_read_node(&read_ctx("human:member", true, false), &pub_n, None).is_err());
        // Non-human without controller does not need store:meta when members_table is absent.
        assert_eq!(s_authz.can_read_table(&read_ctx("agent:w1", false, false), "notes", None), Ok(true));

        // 4. store:meta multi_user: true is probed on reads when members_table is absent/empty and !multi_user.
        put_node_as_store(&s, STORE_META_NODE_ID, &["meta"], STORE_PRINCIPAL, json!({ "multi_user": true }));
        for with_empty_members in [false, true] {
            if with_empty_members {
                ensure_members_table(&s);
                put_policy(
                    &s,
                    &Caller::store(),
                    POLICY_RBAC,
                    json!({
                        "enabled": true,
                        "members_table": "store_members",
                        "enforce_scope_acls": false,
                        "guest_read_allow_tags": ["public"],
                    }),
                )
                .unwrap();
            }
            assert_eq!(s_authz.allows_owner_only(&read_ctx("human:alice", true, false), Some(sr)), Ok(true));
            assert_eq!(s_authz.allows_owner_only(&read_ctx("human:member", true, false), Some(sr)), Ok(false));
            assert_eq!(s_authz.can_read_table(&read_ctx("human:both", true, false), "notes", Some(sr)), Ok(false));
            assert_eq!(s_authz.can_read_node(&read_ctx("human:both", true, false), &pub_n, Some(sr)), Ok(true));
            for def_p in ["human:owner", "human:OWNER"] {
                assert_eq!(s_authz.can_read_node(&read_ctx(def_p, true, false), &pub_n, Some(sr)), Ok(false));
            }
        }

        // SingleUser with DEFAULT_HUMAN_PRINCIPAL probes store:meta for both other humans and
        // the default human owner, demoting/revoking on store:meta multi_user: true.
        put_policy(
            &s,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": true,
                "tenancy": { "mode": "single_user", "owner": "human:owner" },
                "enforce_scope_acls": false,
                "guest_read_allow_tags": ["public"],
            }),
        )
        .unwrap();
        assert_eq!(s_authz.allows_owner_only(&read_ctx("human:alice", true, false), Some(sr)), Ok(false));
        assert_eq!(s_authz.can_read_table(&read_ctx("human:alice", true, false), "notes", Some(sr)), Ok(false));
        assert_eq!(s_authz.can_read_node(&read_ctx("human:alice", true, false), &pub_n, Some(sr)), Ok(true));
        // Unlisted `human:alice` is deterministically Guest without probing `store:meta`.
        assert_eq!(s_authz.allows_owner_only(&read_ctx("human:alice", true, false), None), Ok(false));
        assert_eq!(s_authz.allows_owner_only(&read_ctx("human:owner", true, false), Some(sr)), Ok(false));
        assert_eq!(s_authz.can_read_node(&read_ctx("human:owner", true, false), &pub_n, Some(sr)), Ok(false));
        assert!(s_authz.allows_owner_only(&read_ctx("human:owner", true, false), None).is_err());

        put_policy(
            &s,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": true,
                "tenancy": {
                    "mode": "multi_user",
                    "owners": ["human:alice"],
                    "members": { "human:member": "member" }
                },
                "enforce_scope_acls": false,
            }),
        )
        .unwrap();
        assert_eq!(s_authz.allows_owner_only(&read_ctx("human:alice", true, false), Some(sr)), Ok(true));
        assert_eq!(s_authz.allows_owner_only(&read_ctx("human:alice", true, false), None), Ok(true));
        assert_eq!(s_authz.can_read_table(&read_ctx("human:member", true, false), "notes", None), Ok(true));
        assert_eq!(s_authz.can_read_table(&read_ctx("human:untagged", true, false), "notes", None), Ok(false));
    }
}

#[test]
fn on_event_heartbeat_suppression_and_fail_closed_watermarks() {
    use impromptu_store::{
        node_deleted_payload, node_put_event_payload, node_tags_delta_payload,
        DeclarativePolicyEngine,
    };

    let put_ev = |seq: u64, id: &str, tags: &[&str], version: u64, body: serde_json::Value| {
        let tvec: Vec<String> = tags.iter().map(|t| (*t).to_string()).collect();
        make_seq_event(
            seq,
            "node.put",
            id,
            &format!("node:{id}"),
            node_put_event_payload(id, &tvec, id, version, &body),
        )
    };
    let delta_ev = |seq: u64, kind: &str, id: &str, delta: &[&str], tags: &[&str], version: u64| {
        let dvec: Vec<String> = delta.iter().map(|t| (*t).to_string()).collect();
        let tvec: Vec<String> = tags.iter().map(|t| (*t).to_string()).collect();
        make_seq_event(
            seq,
            kind,
            id,
            &format!("node:{id}"),
            node_tags_delta_payload(id, &dvec, &tvec, version),
        )
    };

    // Uncached bundle fails closed even on repeated identical heartbeats.
    let uncached = Arc::new(DeclarativePolicyEngine::new());
    let uncached_authz = uncached.read_authorizer();
    assert!(uncached_authz.on_event(&put_ev(10, "agent:w1", &["agent"], 1, json!({"hb": 1}))));
    assert!(uncached_authz.on_event(&put_ev(11, "agent:w1", &["agent"], 2, json!({"hb": 2}))));

    for mode in ["absent", "disabled", "enabled"] {
        let store = in_memory_store();
        match mode {
            "absent" => {}
            "disabled" => {
                put_policy(
                    &store,
                    &Caller::store(),
                    POLICY_RBAC,
                    json!({ "enabled": false, "revoked_tags": ["custom:ban"] }),
                )
                .unwrap();
            }
            "enabled" => {
                put_policy(
                    &store,
                    &Caller::store(),
                    POLICY_RBAC,
                    json!({ "enabled": true, "revoked_tags": ["custom:ban"] }),
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
        let eng = store.policy_engine().unwrap();
        let authz = eng.read_authorizer();
        let warm = || {
            let rf = |req: StoreRead| store.backend().read(req);
            assert_eq!(
                authz.can_read_table(&read_ctx("agent:probe", false, false), "notes", Some(&rf)),
                Ok(true)
            );
            assert!(eng.cached_bundle().is_some());
        };
        warm();

        // First node.put (v1, seq=10) and duplicate -> true.
        let v1 = put_ev(10, "agent:w1", &["agent"], 1, json!({"hb": 1}));
        assert!(authz.on_event(&v1), "{mode}: first v1");
        assert!(authz.on_event(&v1), "{mode}: dup v1");

        // Heartbeat (v2, seq=11, changed body + offline tag) and duplicate -> false.
        let v2 = put_ev(11, "agent:w1", &["agent", "offline"], 2, json!({"hb": 2}));
        assert!(!authz.on_event(&v2), "{mode}: heartbeat v2");
        assert!(!authz.on_event(&v2), "{mode}: dup v2");

        // Case-insensitive deduplication across target, payload.id, and payload.node_id.
        let v3_delta = delta_ev(
            12,
            "node.tags_added",
            "agent:w1",
            &["offline"],
            &["agent", "offline"],
            3,
        );
        assert!(!authz.on_event(&v3_delta), "{mode}: non-auth tags_added v3");
        assert!(!authz.on_event(&make_seq_event(
            13,
            "node.tags_removed",
            "agent:w1",
            "node:agent:W1",
            json!({
                "id": "agent:w1",
                "node_id": "node:agent:w1",
                "delta": ["offline"],
                "tags": ["agent"],
                "version": 4,
            }),
        )), "{mode}: deduped tags_removed v4");

        // Every baseline auth tag (plus custom rbac.revoked_tags when enabled) invalidates on add/remove.
        let mut auth_tags = vec![
            "role:owner",
            "role:admin",
            "role:guest",
            "role:member",
            "disabled",
            "status:suspended",
            "role:revoked",
            "rbac:denied",
        ];
        if mode == "enabled" {
            auth_tags.push("custom:ban");
        }
        for (idx, tag) in auth_tags.into_iter().enumerate() {
            let pid = format!("human:u{idx}");
            assert!(authz.on_event(&put_ev(10, &pid, &["human"], 1, json!({}))));
            assert!(!authz.on_event(&put_ev(11, &pid, &["human"], 2, json!({"hb": 2}))));
            assert!(!authz.on_event(&delta_ev(12, "node.tags_added", &pid, &["offline"], &["human", "offline"], 3)));
            let add = delta_ev(13, "node.tags_added", &pid, &[tag], &["human", "offline", tag], 4);
            assert!(authz.on_event(&add), "{mode}: add {tag}");
            assert!(authz.on_event(&add), "{mode}: dup add {tag}");
            assert!(!authz.on_event(&put_ev(14, &pid, &["human", tag], 5, json!({"hb": 5}))));
            let rm = put_ev(15, &pid, &["human"], 6, json!({"hb": 6}));
            assert!(authz.on_event(&rm), "{mode}: remove {tag}");
            assert!(authz.on_event(&rm), "{mode}: dup remove {tag}");
            assert!(!authz.on_event(&put_ev(16, &pid, &["human"], 7, json!({"hb": 7}))));
        }

        // Custom revoked_tags is ignored when policy:rbac is absent or disabled.
        if mode != "enabled" {
            assert!(authz.on_event(&put_ev(10, "agent:cust", &["agent"], 1, json!({}))));
            assert!(!authz.on_event(&put_ev(11, "agent:cust", &["agent", "custom:ban"], 2, json!({}))));
        }

        // node.deleted, missing/zero version, missing/non-string tags or delta, 2 principals,
        // seq regression, stale version <= last_change_version, and wildcard agent:* all return true.
        let seed_peer = |id: &str| {
            assert!(authz.on_event(&put_ev(10, id, &["agent"], 1, json!({}))));
            assert!(!authz.on_event(&put_ev(11, id, &["agent"], 2, json!({}))));
        };

        seed_peer("agent:del");
        assert!(authz.on_event(&make_seq_event(
            12,
            "node.deleted",
            STORE_PRINCIPAL,
            "node:agent:del",
            node_deleted_payload("agent:del", Some(3), &["agent".into()], "agent:del", &json!({})),
        )));
        assert!(authz.on_event(&put_ev(13, "agent:del", &["agent"], 4, json!({}))));
        assert!(!authz.on_event(&put_ev(14, "agent:del", &["agent"], 5, json!({}))));

        let malformed = [
            ("missing version", "node.put", json!({ "id": "agent:m0", "tags": ["agent"] })),
            ("zero version", "node.put", json!({ "id": "agent:m1", "tags": ["agent"], "version": 0 })),
            ("missing tags", "node.put", json!({ "id": "agent:m2", "version": 3 })),
            ("non-string tags", "node.put", json!({ "id": "agent:m3", "tags": [123], "version": 3 })),
            ("missing delta", "node.tags_added", json!({ "id": "agent:m4", "tags": ["agent"], "version": 3 })),
            ("non-string delta", "node.tags_added", json!({ "id": "agent:m5", "tags": ["agent"], "delta": [true], "version": 3 })),
        ];
        for (i, (label, kind, payload)) in malformed.into_iter().enumerate() {
            let id = format!("agent:m{i}");
            seed_peer(&id);
            assert!(
                authz.on_event(&make_seq_event(12, kind, &id, &format!("node:{id}"), payload)),
                "{mode}: {label}"
            );
            assert!(authz.on_event(&put_ev(13, &id, &["agent"], 4, json!({}))), "{mode}: post-{label}");
        }

        // Two distinct principals in one event fail closed and invalidate both.
        seed_peer("agent:p1");
        seed_peer("agent:p2");
        assert!(authz.on_event(&make_seq_event(
            12,
            "node.put",
            STORE_PRINCIPAL,
            "node:agent:p1",
            json!({ "id": "agent:p2", "tags": ["agent"], "version": 3 }),
        )));
        assert!(authz.on_event(&put_ev(13, "agent:p1", &["agent"], 4, json!({}))));
        assert!(authz.on_event(&put_ev(14, "agent:p2", &["agent"], 4, json!({}))));

        // Stale version <= last_change_version and seq regression.
        seed_peer("agent:wm");
        assert!(authz.on_event(&put_ev(10, "agent:wm", &["agent"], 1, json!({}))), "{mode}: stale v1");
        assert!(authz.on_event(&put_ev(12, "agent:wm", &["agent", "disabled"], 3, json!({}))));
        assert!(authz.on_event(&put_ev(11, "agent:wm", &["agent"], 2, json!({}))), "{mode}: stale v2 <= lcv 3");
        // Stale v2 did not downgrade v3's disabled state, so un-revoking at v4 still returns true.
        assert!(authz.on_event(&put_ev(13, "agent:wm", &["agent"], 4, json!({}))));
        assert!(!authz.on_event(&put_ev(14, "agent:wm", &["agent"], 5, json!({}))));
        // Higher version with regressed seq returns true and clears known auth snapshot.
        assert!(authz.on_event(&put_ev(9, "agent:wm", &["agent"], 6, json!({}))), "{mode}: seq regression");
        assert!(authz.on_event(&put_ev(15, "agent:wm", &["agent"], 7, json!({}))));
        assert!(!authz.on_event(&put_ev(16, "agent:wm", &["agent"], 8, json!({}))));
        // Same version with regressed seq returns true.
        assert!(authz.on_event(&put_ev(15, "agent:wm", &["agent"], 8, json!({}))), "{mode}: same-ver seq regression");

        // Wildcard agent:* returns true and clears tracked principals.
        seed_peer("agent:wild");
        assert!(authz.on_event(&put_ev(20, "agent:*", &["agent"], 1, json!({}))));
        assert!(authz.on_event(&put_ev(21, "agent:wild", &["agent"], 3, json!({}))));

        // invalidate(), invalidate_all(), invalidate_if_ops_touch_policy(), and policy:* clear tracker.
        for reset in ["invalidate", "invalidate_all", "ops_touch_policy", "policy_event"] {
            assert!(authz.on_event(&put_ev(30, "agent:rst", &["agent"], 1, json!({}))));
            assert!(!authz.on_event(&put_ev(31, "agent:rst", &["agent"], 2, json!({}))));
            match reset {
                "invalidate" => eng.invalidate(),
                "invalidate_all" => authz.invalidate_all(),
                "ops_touch_policy" => eng.invalidate_if_ops_touch_policy(&[CommitOp::PutNode {
                    id: Some(POLICY_RBAC.into()),
                    tags: vec!["policy".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                }]),
                "policy_event" => {
                    assert!(authz.on_event(&make_seq_event(
                        32,
                        "node.put",
                        STORE_PRINCIPAL,
                        "node:policy:app.setting",
                        json!({}),
                    )));
                }
                _ => unreachable!(),
            }
            warm();
            assert!(
                authz.on_event(&put_ev(33, "agent:rst", &["agent"], 3, json!({}))),
                "{mode}: first event after {reset} must return true"
            );
            eng.invalidate();
            warm();
        }
    }

    // Bounded to 4_096 entries: 4_096th stays resident, 4_097th evicts oldest-key entry.
    let store = in_memory_store();
    let eng = store.policy_engine().unwrap();
    let authz = eng.read_authorizer();
    let rf = |req: StoreRead| store.backend().read(req);
    assert_eq!(authz.can_read_table(&read_ctx("agent:probe", false, false), "notes", Some(&rf)), Ok(true));
    assert!(authz.on_event(&put_ev(1, "agent:0000-first", &["agent"], 1, json!({}))));
    for i in 0..4_095u64 {
        let id = format!("agent:z-{i:04}");
        assert!(authz.on_event(&put_ev(10 + i, &id, &["agent"], 1, json!({}))));
    }
    assert!(!authz.on_event(&put_ev(5_000, "agent:0000-first", &["agent"], 2, json!({}))));
    for i in 4_095..4_200u64 {
        let id = format!("agent:z-{i:04}");
        assert!(authz.on_event(&put_ev(5_010 + i, &id, &["agent"], 1, json!({}))));
    }
    assert!(!authz.on_event(&put_ev(10_000, "agent:z-4199", &["agent"], 2, json!({}))));
    assert!(
        authz.on_event(&put_ev(10_001, "agent:0000-first", &["agent"], 3, json!({}))),
        "evicted principal must fail closed on next heartbeat"
    );
}

#[test]
fn seeded_on_event_gating_scope_acl_and_bare_table_event_reads() {
    use impromptu_store::{edge_event_payload, StoreReadFn};

    let store = in_memory_store();
    ensure_members_table(&store);
    put_member_row(&store, "human:alice", "owner", "active");
    put_member_row(&store, "human:bob", "member", "active");
    put_member_row(&store, "human:guest", "guest", "active");
    put_policy(
        &store,
        &Caller::store(),
        POLICY_RBAC,
        json!({
            "enabled": true,
            "members_table": "store_members",
            "scope_acl_table": "channel_acls",
            "scope_acl_node_prefix": "channel_acl:",
            "scope_node_id_prefix": "channel:",
            "scope_parent_edge_kind": "parent_scope",
            "elevations_table": "elevations",
            "elevations_node_prefix": "elev:",
            "acl_tables": ["extra_acls", "team_acls"],
            "restricted_read_tables": ["audit_log", "human"],
            "table_rules": {
                "store_members": { "read_min_role": "agent" }
            },
            "enforce_scope_acls": false,
        }),
    )
    .unwrap();
    let eng = store.policy_engine().unwrap();
    let authz = eng.read_authorizer();
    let rf = |req: StoreRead| store.backend().read(req);
    let r: &StoreReadFn<'_> = &rf;
    assert_eq!(authz.can_read_table(&read_ctx("human:alice", true, true), "notes", Some(r)), Ok(true));
    assert!(eng.cached_bundle().is_some());

    // Non-node events targeting principals or ACL/scope/elevation node prefixes return false.
    for kind in ["message", "wake.deliver", "agent.paged_in"] {
        for target in ["human:alice", "agent:w1", "channel_acl:ops", "channel:ops", "elev:1"] {
            assert!(
                !authz.on_event(&make_event(kind, "human:alice", target, json!({}))),
                "{kind} -> {target} must not invalidate"
            );
            assert!(
                !authz.on_event(&make_event(kind, "human:alice", &format!("node:{target}"), json!({}))),
                "{kind} -> node:{target} must not invalidate"
            );
        }
    }

    // node.put / node.deleted matching prefixes in target, payload.id, or payload.node_id return true.
    for kind in ["node.put", "node.deleted"] {
        for id in ["channel_acl:ops", "channel:ops", "elev:1"] {
            assert!(authz.on_event(&make_event(kind, STORE_PRINCIPAL, id, json!({}))), "{kind} target {id}");
            assert!(
                authz.on_event(&make_event(kind, STORE_PRINCIPAL, &format!("node:{id}"), json!({}))),
                "{kind} node:target {id}"
            );
            assert!(
                authz.on_event(&make_event(kind, STORE_PRINCIPAL, "", json!({ "id": id }))),
                "{kind} payload.id {id}"
            );
            assert!(
                authz.on_event(&make_event(kind, STORE_PRINCIPAL, "", json!({ "node_id": format!("node:{id}") }))),
                "{kind} payload.node_id {id}"
            );
        }
    }

    // table.* on any rbac.acl_tables entry returns true.
    for tbl in ["extra_acls", "team_acls"] {
        for kind in ["table.put", "table.patch", "table.deleted"] {
            assert!(authz.on_event(&make_event(kind, STORE_PRINCIPAL, &format!("{tbl}:1"), json!({}))));
            assert!(authz.on_event(&make_event(kind, STORE_PRINCIPAL, &format!("table:{tbl}:1"), json!({}))));
            assert!(authz.on_event(&make_event(kind, STORE_PRINCIPAL, "", json!({ "table": tbl }))));
        }
    }

    // edge.put / edge.deleted matching scope_parent_edge_kind or missing/non-string payload.kind.
    for kind in ["edge.put", "edge.deleted"] {
        assert!(authz.on_event(&make_event(
            kind,
            STORE_PRINCIPAL,
            "node:channel:sub",
            edge_event_payload("channel:sub", "node:channel:root", "parent_scope"),
        )));
        assert!(authz.on_event(&make_event(
            kind,
            STORE_PRINCIPAL,
            "node:channel:sub",
            edge_event_payload("channel:sub", "node:channel:root", ""),
        )));
        assert!(authz.on_event(&make_event(
            kind,
            STORE_PRINCIPAL,
            "node:channel:sub",
            json!({ "src": "channel:sub", "dst": "node:channel:root", "kind": null }),
        )));
        assert!(authz.on_event(&make_event(
            kind,
            STORE_PRINCIPAL,
            "node:channel:sub",
            json!({ "src": "channel:sub", "dst": "node:channel:root", "kind": 7 }),
        )));
        assert!(!authz.on_event(&make_event(
            kind,
            STORE_PRINCIPAL,
            "node:channel:sub",
            edge_event_payload("channel:sub", "node:channel:root", "depends_on"),
        )));
    }

    // Seeded eval_can_read_event checks bare non-`node:` `{table}:{pk}` targets on `table.*`.
    let owner = read_ctx("human:alice", true, true);
    let member = read_ctx("human:bob", true, true);
    let guest = read_ctx("human:guest", true, true);
    let bare_audit = make_event("table.put", STORE_PRINCIPAL, "audit_log:1", json!({}));
    assert_eq!(authz.can_read_event(&owner, &bare_audit, r), Ok(true));
    assert_eq!(authz.can_read_event(&member, &bare_audit, r), Ok(false));
    assert_eq!(authz.can_read_event(&guest, &bare_audit, r), Ok(false));

    let bare_sm = make_event("table.put", STORE_PRINCIPAL, "store_members:human:alice", json!({}));
    assert_eq!(authz.can_read_event(&owner, &bare_sm, r), Ok(true));
    assert_eq!(authz.can_read_event(&member, &bare_sm, r), Ok(true));
    assert_eq!(authz.can_read_event(&guest, &bare_sm, r), Ok(false));

    let node_audit = make_event("table.put", STORE_PRINCIPAL, "node:audit_log:1", json!({}));
    assert_eq!(authz.can_read_event(&member, &node_audit, r), Ok(true));
    assert_eq!(authz.can_read_event(&guest, &node_audit, r), Ok(true));

    // Even with `"human"` in restricted_read_tables, non-table.* message targeting human:alice is allowed.
    let msg_human = make_event("message", "human:alice", "human:alice", json!({}));
    assert_eq!(authz.can_read_event(&member, &msg_human, r), Ok(true));
    assert_eq!(authz.can_read_event(&guest, &msg_human, r), Ok(true));

    // node:policy:app.setting still invalidates.
    assert!(authz.on_event(&make_event("node.put", STORE_PRINCIPAL, "node:policy:app.setting", json!({}))));
    assert!(eng.cached_bundle().is_none());

    // Empty "" prefixes and empty scope_parent_edge_kind are ignored.
    put_policy(
        &store,
        &Caller::store(),
        POLICY_RBAC,
        json!({
            "enabled": true,
            "scope_acl_node_prefix": "",
            "elevations_node_prefix": "",
            "scope_node_id_prefix": "",
            "scope_parent_edge_kind": "",
        }),
    )
    .unwrap();
    assert_eq!(authz.can_read_table(&read_ctx("agent:probe", false, false), "notes", Some(r)), Ok(true));
    assert!(!authz.on_event(&make_event("node.put", STORE_PRINCIPAL, "node:msg:1", json!({ "id": "msg:1" }))));
    assert!(!authz.on_event(&make_event("edge.put", STORE_PRINCIPAL, "node:msg:1", json!({}))));
}

type StubStateFut = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<Option<serde_json::Value>, String>> + Send>,
>;
type StubStateFn = Arc<dyn Fn(String) -> StubStateFut + Send + Sync>;

fn validate_commit_with_state<F>(
    engine: &Arc<impromptu_store::DeclarativePolicyEngine>,
    backend: Arc<dyn impromptu_store::StoreBackend>,
    principal: &str,
    privilege: impromptu_store::CommitPrivilege,
    ops: &[CommitOp],
    intercept: F,
) -> (Result<(), CommitError>, Vec<String>)
where
    F: Fn(&str) -> Option<Result<Option<serde_json::Value>, String>> + Send + Sync + 'static,
{
    let base_sf = impromptu_store::store_read_state_fn(backend, principal);
    let keys = Arc::new(std::sync::Mutex::new(Vec::new()));
    let keys_rec = Arc::clone(&keys);
    let sf: StubStateFn = Arc::new(move |key: String| {
        keys_rec.lock().unwrap().push(key.clone());
        if let Some(res) = intercept(&key) {
            return Box::pin(std::future::ready(res));
        }
        base_sf(key)
    });
    let validator = engine.commit_validator();
    let ctx = impromptu_store::CommitValidateContext {
        caller: Caller::new(principal),
        server_now_ms: 1_000,
        auth: impromptu_store::CommitCallerAuth {
            multi_user: true,
            privilege,
            provenance: None,
            initiating_principal: None,
        },
        meta: CommitMeta::default(),
        mutable_tag_prefixes: Vec::new(),
    };
    let opt = Some(sf);
    let res = poll_ready(validator.validate(&ctx, &[], ops, &opt));
    let recorded = keys.lock().unwrap().clone();
    (res, recorded)
}

fn ensure_nullable_members_table(store: &Store, name: &str) {
    let spec = TableSpec::new(
        name,
        "principal",
        vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::nullable("role", ColType::Text),
            ColSpec::nullable("status", ColType::Text),
            ColSpec::nullable("invited_by", ColType::Text),
        ],
    )
    .with_versioned(true);
    store.ensure_table_spec(&spec).unwrap();
}

fn tbl_put(table: &str, pk: &str, cols: &[(&str, SqlVal)]) -> CommitOp {
    CommitOp::TablePut {
        table: table.to_string(),
        pk: SqlVal::Text(pk.to_string()),
        values: cols.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect(),
        actor: OMITTED_ACTOR.to_string(),
        silent: false,
    }
}

fn tbl_patch(table: &str, pk: &str, cols: &[(&str, SqlVal)]) -> CommitOp {
    CommitOp::TablePatch {
        table: table.to_string(),
        pk: SqlVal::Text(pk.to_string()),
        fields: cols.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect(),
        actor: OMITTED_ACTOR.to_string(),
        silent: false,
    }
}

fn tbl_del(table: &str, pk: &str) -> CommitOp {
    CommitOp::TableDelete {
        table: table.to_string(),
        pk: SqlVal::Text(pk.to_string()),
        actor: OMITTED_ACTOR.to_string(),
        silent: false,
    }
}

fn member_put(table: &str, pk: &str, role: &str, status: &str) -> CommitOp {
    tbl_put(
        table,
        pk,
        &[
            ("principal", SqlVal::Text(pk.to_string())),
            ("role", SqlVal::Text(role.to_string())),
            ("status", SqlVal::Text(status.to_string())),
        ],
    )
}

fn pk_reads_for(keys: &[String], table: &str) -> Vec<String> {
    let prefix = format!("table:{table}?pk=");
    keys.iter().filter(|k| k.starts_with(&prefix)).cloned().collect()
}

struct RecordingDistributedBackend {
    inner: Arc<MemoryBackend>,
    recorded_pre: std::sync::Mutex<Vec<Vec<Precondition>>>,
    concurrent_delete_once: std::sync::Mutex<Option<(String, String)>>,
}

impl impromptu_store::StoreBackend for RecordingDistributedBackend {
    fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<impromptu_store::CommitResult, CommitError> {
        self.recorded_pre.lock().unwrap().push(preconditions.to_vec());
        if let Some((table, pk)) = self.concurrent_delete_once.lock().unwrap().take() {
            self.inner
                .commit(
                    &[],
                    &[CommitOp::TableDelete {
                        table,
                        pk: SqlVal::Text(pk),
                        actor: STORE_PRINCIPAL.to_string(),
                        silent: false,
                    }],
                )
                .unwrap();
        }
        self.inner.commit(preconditions, ops)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        self.inner.read(req)
    }

    fn subscribe(&self, handles: &[Handle]) -> impromptu_store::StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
        self.inner.subscribe_all()
    }

    fn is_distributed(&self) -> bool {
        true
    }
}

#[test]
fn non_owner_role_cap_enforced_across_all_modes() {
    use impromptu_store::{CommitPrivilege, DeclarativePolicyEngine};

    let seed_roster = |tbl: &str, rule: Option<serde_json::Value>| {
        let mem = Arc::new(MemoryBackend::new());
        let store = Store::from_backend(mem.clone());
        ensure_nullable_members_table(&store, tbl);
        put_row_in_table(&store, tbl, "human:alice", "owner", "active");
        put_row_in_table(&store, tbl, "human:carol", "owner", "active");
        put_row_in_table(&store, tbl, "human:bob", "admin", "active");
        put_row_in_table(&store, tbl, "human:frank", "admin", "active");
        put_row_in_table(&store, tbl, "human:dave", "member", "active");
        let mut rbac = json!({ "enabled": true, "members_table": tbl });
        if let Some(r) = rule {
            rbac["table_rules"] = json!({ tbl: r });
        }
        put_policy(&store, &Caller::store(), POLICY_RBAC, rbac).unwrap();
        (store, mem)
    };

    let alice = Caller::new("human:alice");
    let bob = Caller::new("human:bob");
    let dave = Caller::new("human:dave");

    // Mode 1: is_members_tbl with admin_max_role_value omitted or explicitly "owner" (clamped to admin).
    for (label, rule) in [
        ("omitted", json!({ "write_min_role": "admin", "last_owner_guard": true })),
        (
            "owner_clamped",
            json!({
                "write_min_role": "admin",
                "admin_max_role_value": "owner",
                "last_owner_guard": true
            }),
        ),
    ] {
        // End-to-end on store_members (with default ProtectedWrites): Admin cannot touch an
        // existing Owner even when 2 active owners exist, while adding/updating a member works.
        let (sm_store, sm_mem) = seed_roster("store_members", Some(rule.clone()));
        sm_store
            .commit_as(&bob, &[], &[member_put("store_members", "human:eve", "member", "active")])
            .expect(label);
        sm_store
            .commit_as(
                &bob,
                &[],
                &[tbl_patch("store_members", "human:eve", &[("status", SqlVal::Text("suspended".into()))])],
            )
            .expect(label);
        for op in [
            tbl_patch("store_members", "human:carol", &[("role", SqlVal::Text("member".into()))]),
            member_put("store_members", "human:carol", "member", "active"),
            tbl_patch("store_members", "human:carol", &[("status", SqlVal::Text("suspended".into()))]),
            tbl_patch("store_members", "human:carol", &[("invited_by", SqlVal::Text("human:bob".into()))]),
            tbl_del("store_members", "human:carol"),
        ] {
            let err = sm_store.commit_as(&bob, &[], &[op]).unwrap_err();
            assert!(matches!(err, CommitError::PermissionDenied(_)), "{label}: {err:?}");
        }
        // Direct validator on store_members confirms Admin may add/update admin, never owner,
        // and rejects whitespace-padded PKs targeting an existing owner.
        let sm_eng = Arc::new(DeclarativePolicyEngine::new());
        for op in [
            member_put("store_members", "human:grace", "admin", "active"),
            tbl_patch("store_members", "human:frank", &[("status", SqlVal::Text("suspended".into()))]),
            tbl_del("store_members", "human:frank"),
        ] {
            validate_commit_direct(&sm_eng, sm_mem.clone(), "human:bob", true, CommitPrivilege::Admin, &[op])
                .expect(label);
        }
        for op in [
            member_put("store_members", "human:grace", "owner", "active"),
            member_put("store_members", "human:grace", " owner ", "active"),
            tbl_patch("store_members", "human:bob", &[("role", SqlVal::Text("owner".into()))]),
            tbl_del("store_members", " human:carol "),
        ] {
            let err = validate_commit_direct(
                &sm_eng,
                sm_mem.clone(),
                "human:bob",
                true,
                CommitPrivilege::Admin,
                &[op],
            )
            .unwrap_err();
            assert!(matches!(err, CommitError::PermissionDenied(_)), "{label}: {err:?}");
        }
        // A literal whitespace-padded existing owner row is also blocked for Admin.
        let (res, _) = validate_commit_with_state(
            &sm_eng,
            sm_mem.clone(),
            "human:bob",
            CommitPrivilege::Admin,
            &[tbl_del("store_members", " human:pad ")],
            |k| {
                (k == "table:store_members?pk=%20human%3Apad%20").then(|| {
                    Ok(Some(json!({ "principal": " human:pad ", "role": " owner ", "status": "active" })))
                })
            },
        );
        assert!(matches!(res, Err(CommitError::PermissionDenied(_))), "{label}: {res:?}");

        // End-to-end on custom members_table (no built-in store_members human-only cap).
        let (tm_store, _) = seed_roster("team_members", Some(rule));
        tm_store
            .commit_as(&bob, &[], &[member_put("team_members", "human:eve", "member", "active")])
            .expect(label);
        tm_store
            .commit_as(&bob, &[], &[member_put("team_members", "human:grace", "admin", "active")])
            .expect(label);
        tm_store
            .commit_as(
                &bob,
                &[],
                &[tbl_patch("team_members", "human:grace", &[("invited_by", SqlVal::Text("human:bob".into()))])],
            )
            .expect(label);
        for op in [
            member_put("team_members", "human:heidi", "owner", "active"),
            tbl_patch("team_members", "human:carol", &[("role", SqlVal::Text("admin".into()))]),
            tbl_patch("team_members", "human:carol", &[("status", SqlVal::Text("suspended".into()))]),
            tbl_del("team_members", "human:carol"),
        ] {
            let err = tm_store.commit_as(&bob, &[], &[op]).unwrap_err();
            assert!(matches!(err, CommitError::PermissionDenied(_)), "{label}: {err:?}");
        }
        // Member is still denied by write_min_role before role-column validation.
        let err = tm_store
            .commit_as(
                &dave,
                &[],
                &[tbl_put("team_members", "human:ivan", &[("principal", SqlVal::Text("human:ivan".into()))])],
            )
            .unwrap_err();
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{label}: {err:?}");
    }

    // Mode 2: admin_max_role_value = "member" and rule_opt = None both cap Admin at member.
    for (label, rule) in [
        (
            "member_cap",
            Some(json!({ "write_min_role": "admin", "admin_max_role_value": "member" })),
        ),
        ("no_rule", None),
    ] {
        let (store, _) = seed_roster("team_members", rule);
        store
            .commit_as(&bob, &[], &[member_put("team_members", "human:eve", "member", "active")])
            .expect(label);
        store
            .commit_as(
                &bob,
                &[],
                &[tbl_patch("team_members", "human:eve", &[("status", SqlVal::Text("suspended".into()))])],
            )
            .expect(label);
        store.commit_as(&bob, &[], &[tbl_del("team_members", "human:eve")]).expect(label);
        for op in [
            member_put("team_members", "human:grace", "admin", "active"),
            member_put("team_members", "human:grace", "owner", "active"),
            tbl_patch("team_members", "human:dave", &[("role", SqlVal::Text("admin".into()))]),
            tbl_patch("team_members", "human:frank", &[("role", SqlVal::Text("member".into()))]),
            member_put("team_members", "human:frank", "member", "active"),
            tbl_patch("team_members", "human:frank", &[("status", SqlVal::Text("suspended".into()))]),
            tbl_del("team_members", "human:frank"),
            tbl_patch("team_members", "human:bob", &[("invited_by", SqlVal::Text("self".into()))]),
            tbl_patch("team_members", "human:carol", &[("status", SqlVal::Text("suspended".into()))]),
            tbl_del("team_members", "human:carol"),
        ] {
            let err = store.commit_as(&bob, &[], &[op]).unwrap_err();
            assert!(matches!(err, CommitError::PermissionDenied(_)), "{label}: {err:?}");
        }
        let err = store
            .commit_as(&dave, &[], &[member_put("team_members", "human:eve", "member", "active")])
            .unwrap_err();
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{label}: {err:?}");
    }

    // Non-string, unparseable, and missing role values fail closed with Validation for non-Owner
    // across all 3 members-table modes, while Owner can repair or delete corrupt rows.
    let bad_sql_roles = [
        SqlVal::Null,
        SqlVal::Int(123),
        SqlVal::Bool(true),
        SqlVal::Json(json!("owner")),
        SqlVal::Text("bogus".into()),
        SqlVal::Text(String::new()),
    ];
    let corrupt_existing = [
        ("missing", json!({ "principal": "human:corrupt", "status": "active" })),
        ("null", json!({ "principal": "human:corrupt", "role": null, "status": "active" })),
        ("int", json!({ "principal": "human:corrupt", "role": 123, "status": "active" })),
        ("bogus", json!({ "principal": "human:corrupt", "role": "bogus", "status": "active" })),
        ("empty", json!({ "principal": "human:corrupt", "role": "", "status": "active" })),
    ];
    for (label, rule) in [
        ("omitted", Some(json!({ "write_min_role": "admin" }))),
        (
            "member_cap",
            Some(json!({ "write_min_role": "admin", "admin_max_role_value": "member" })),
        ),
        ("no_rule", None),
    ] {
        let (store, mem) = seed_roster("team_members", rule);
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let missing_put = tbl_put(
            "team_members",
            "human:new",
            &[
                ("principal", SqlVal::Text("human:new".into())),
                ("status", SqlVal::Text("active".into())),
            ],
        );
        let err = validate_commit_direct(&eng, mem.clone(), "human:bob", true, CommitPrivilege::Admin, &[missing_put])
            .unwrap_err();
        assert!(matches!(err, CommitError::Validation(_)), "{label}/missing_put: {err:?}");
        for bad in &bad_sql_roles {
            for op in [
                tbl_put(
                    "team_members",
                    "human:new",
                    &[
                        ("principal", SqlVal::Text("human:new".into())),
                        ("role", bad.clone()),
                        ("status", SqlVal::Text("active".into())),
                    ],
                ),
                tbl_patch("team_members", "human:dave", &[("role", bad.clone())]),
            ] {
                let err = validate_commit_direct(
                    &eng,
                    mem.clone(),
                    "human:bob",
                    true,
                    CommitPrivilege::Admin,
                    &[op],
                )
                .unwrap_err();
                assert!(matches!(err, CommitError::Validation(_)), "{label}/{bad:?}: {err:?}");
            }
        }
        // Patching a valid member without specifying role remains allowed.
        validate_commit_direct(
            &eng,
            mem.clone(),
            "human:bob",
            true,
            CommitPrivilege::Admin,
            &[tbl_patch("team_members", "human:dave", &[("status", SqlVal::Text("suspended".into()))])],
        )
        .expect(label);

        for (kind, row) in &corrupt_existing {
            for op in [
                member_put("team_members", "human:corrupt", "member", "active"),
                tbl_patch("team_members", "human:corrupt", &[("status", SqlVal::Text("suspended".into()))]),
                tbl_del("team_members", "human:corrupt"),
            ] {
                let r1 = row.clone();
                let (res, _) = validate_commit_with_state(
                    &eng,
                    mem.clone(),
                    "human:bob",
                    CommitPrivilege::Admin,
                    std::slice::from_ref(&op),
                    move |k| (k == "table:team_members?pk=human%3Acorrupt").then(|| Ok(Some(r1.clone()))),
                );
                assert!(matches!(res, Err(CommitError::Validation(_))), "{label}/{kind}: {res:?}");
                let r2 = row.clone();
                let (owner_res, _) = validate_commit_with_state(
                    &eng,
                    mem.clone(),
                    "human:alice",
                    CommitPrivilege::Owner,
                    std::slice::from_ref(&op),
                    move |k| (k == "table:team_members?pk=human%3Acorrupt").then(|| Ok(Some(r2.clone()))),
                );
                assert!(owner_res.is_ok(), "{label}/{kind} owner repair: {owner_res:?}");
            }
        }
        // End-to-end Owner repair of corrupt rows in team_members.
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    tbl_put(
                        "team_members",
                        "human:c1",
                        &[
                            ("principal", SqlVal::Text("human:c1".into())),
                            ("role", SqlVal::Null),
                            ("status", SqlVal::Text("active".into())),
                        ],
                    ),
                    member_put("team_members", "human:c2", "bogus", "active"),
                ],
            )
            .unwrap();
        assert!(matches!(
            store.commit_as(&bob, &[], &[tbl_del("team_members", "human:c1")]),
            Err(CommitError::Validation(_))
        ));
        store
            .commit_as(
                &alice,
                &[],
                &[
                    tbl_patch("team_members", "human:c1", &[("role", SqlVal::Text("member".into()))]),
                    tbl_del("team_members", "human:c2"),
                ],
            )
            .expect(label);
    }

    // Mode 3: non-members table uses admin_max_role_value directly (not clamped to admin) and
    // allows omitted role while still rejecting non-string/unparseable role values.
    let (store, mem) = seed_roster("team_members", None);
    ensure_nullable_members_table(&store, "project_roles");
    put_row_in_table(&store, "project_roles", "human:frank", "admin", "active");
    put_policy(
        &store,
        &Caller::store(),
        POLICY_RBAC,
        json!({
            "enabled": true,
            "members_table": "team_members",
            "table_rules": {
                "project_roles": { "write_min_role": "admin", "admin_max_role_value": "member" },
                "open_roles": { "write_min_role": "admin", "admin_max_role_value": "owner", "role_col": "tier" }
            }
        }),
    )
    .unwrap();
    let eng = Arc::new(DeclarativePolicyEngine::new());
    validate_commit_direct(
        &eng,
        mem.clone(),
        "human:bob",
        true,
        CommitPrivilege::Admin,
        &[tbl_put("project_roles", "human:new", &[("principal", SqlVal::Text("human:new".into()))])],
    )
    .unwrap();
    let (ok_missing_existing, _) = validate_commit_with_state(
        &eng,
        mem.clone(),
        "human:bob",
        CommitPrivilege::Admin,
        &[tbl_patch("project_roles", "human:norole", &[("status", SqlVal::Text("active".into()))])],
        |k| (k == "table:project_roles?pk=human%3Anorole").then(|| Ok(Some(json!({ "principal": "human:norole" })))),
    );
    assert!(ok_missing_existing.is_ok(), "{ok_missing_existing:?}");
    assert!(matches!(
        validate_commit_direct(
            &eng,
            mem.clone(),
            "human:bob",
            true,
            CommitPrivilege::Admin,
            &[tbl_del("project_roles", "human:frank")],
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    for bad in [SqlVal::Null, SqlVal::Int(7), SqlVal::Text("bogus".into())] {
        let err = validate_commit_direct(
            &eng,
            mem.clone(),
            "human:bob",
            true,
            CommitPrivilege::Admin,
            &[tbl_put("project_roles", "human:new", &[("role", bad)])],
        )
        .unwrap_err();
        assert!(matches!(err, CommitError::Validation(_)), "{err:?}");
    }
    let (bad_existing, _) = validate_commit_with_state(
        &eng,
        mem.clone(),
        "human:bob",
        CommitPrivilege::Admin,
        &[tbl_del("project_roles", "human:bad")],
        |k| (k == "table:project_roles?pk=human%3Abad").then(|| Ok(Some(json!({ "role": 99 })))),
    );
    assert!(matches!(bad_existing, Err(CommitError::Validation(_))), "{bad_existing:?}");
    validate_commit_direct(
        &eng,
        mem,
        "human:bob",
        true,
        CommitPrivilege::Admin,
        &[tbl_put("open_roles", "human:new", &[("tier", SqlVal::Text("owner".into()))])],
    )
    .unwrap();
}

#[test]
fn last_owner_guard_status_trim_patch_eligibility_and_scan_cap() {
    use impromptu_store::{CommitPrivilege, DeclarativePolicyEngine};

    let make_guarded = |extra_rows: &[(&str, &str, &str)]| {
        let mem = Arc::new(MemoryBackend::new());
        let store = Store::from_backend(mem.clone());
        ensure_nullable_members_table(&store, "store_members");
        put_row_in_table(&store, "store_members", "human:alice", "owner", "active");
        for (p, r, s) in extra_rows {
            put_row_in_table(&store, "store_members", p, r, s);
        }
        put_policy(
            &store,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": true,
                "members_table": "store_members",
                "table_rules": {
                    "store_members": { "write_min_role": "admin", "last_owner_guard": true }
                }
            }),
        )
        .unwrap();
        (store, mem, Arc::new(DeclarativePolicyEngine::new()))
    };

    let (store, mem, eng) = make_guarded(&[]);
    let drop_alice_ops = [
        tbl_del("store_members", "human:alice"),
        tbl_patch("store_members", "human:alice", &[("role", SqlVal::Text("admin".into()))]),
    ];

    // 1. Paired TablePut with missing, null, non-string, inactive, or malformed status.
    let bad_statuses: [(&str, Option<SqlVal>); 7] = [
        ("omitted", None),
        ("null", Some(SqlVal::Null)),
        ("int", Some(SqlVal::Int(123))),
        ("suspended", Some(SqlVal::Text("suspended".into()))),
        ("revoked", Some(SqlVal::Text("revoked".into()))),
        ("pending", Some(SqlVal::Text("pending".into()))),
        ("empty", Some(SqlVal::Text(String::new()))),
    ];
    for (label, st) in &bad_statuses {
        let mut cols = vec![
            ("principal", SqlVal::Text("human:bob".into())),
            ("role", SqlVal::Text("owner".into())),
        ];
        if let Some(v) = st {
            cols.push(("status", v.clone()));
        }
        let put_bob = tbl_put("store_members", "human:bob", &cols);
        for drop_op in &drop_alice_ops {
            let err = validate_commit_direct(
                &eng,
                mem.clone(),
                "human:alice",
                true,
                CommitPrivilege::Owner,
                &[put_bob.clone(), drop_op.clone()],
            )
            .unwrap_err();
            assert!(matches!(err, CommitError::PreconditionFailed(_)), "{label}: {err:?}");
        }
    }
    // Patching sole owner's role/status to null, non-string, or malformed is also rejected.
    for (col, val) in [
        ("role", SqlVal::Null),
        ("status", SqlVal::Null),
        ("status", SqlVal::Int(123)),
        ("status", SqlVal::Text("pending".into())),
    ] {
        let err = validate_commit_direct(
            &eng,
            mem.clone(),
            "human:alice",
            true,
            CommitPrivilege::Owner,
            &[tbl_patch("store_members", "human:alice", &[(col, val)])],
        )
        .unwrap_err();
        assert!(matches!(err, CommitError::PreconditionFailed(_)), "{col}: {err:?}");
    }

    // Existing second owner row with missing/null/non-string/malformed status does not count as
    // active, yet Owner can still repair or delete that corrupt row.
    for (label, bob_row) in [
        ("missing", json!({ "principal": "human:bob", "role": "owner" })),
        ("null", json!({ "principal": "human:bob", "role": "owner", "status": null })),
        ("int", json!({ "principal": "human:bob", "role": "owner", "status": 123 })),
        ("suspended", json!({ "principal": "human:bob", "role": "owner", "status": "suspended" })),
        ("pending", json!({ "principal": "human:bob", "role": "owner", "status": "pending" })),
    ] {
        let rows = json!([
            { "principal": "human:alice", "role": "owner", "status": "active" },
            bob_row,
        ]);
        let r_del = rows.clone();
        let (res, _) = validate_commit_with_state(
            &eng,
            mem.clone(),
            "human:alice",
            CommitPrivilege::Owner,
            &[tbl_del("store_members", "human:alice")],
            move |k| (k == "table:store_members?limit=10000").then(|| Ok(Some(r_del.clone()))),
        );
        assert!(matches!(res, Err(CommitError::PreconditionFailed(_))), "{label}: {res:?}");
        for repair in [
            tbl_patch("store_members", "human:bob", &[("status", SqlVal::Text("active".into()))]),
            tbl_del("store_members", "human:bob"),
        ] {
            let r_fix = rows.clone();
            let (ok, _) = validate_commit_with_state(
                &eng,
                mem.clone(),
                "human:alice",
                CommitPrivilege::Owner,
                &[repair],
                move |k| (k == "table:store_members?limit=10000").then(|| Ok(Some(r_fix.clone()))),
            );
            assert!(ok.is_ok(), "{label} repair: {ok:?}");
        }
    }

    // 2. Ineligible principals (human:owner case-insensitively and non-human:*) on is_members_tbl.
    for inelig in ["human:owner", "human:OWNER", "HUMAN:OWNER", "agent:bot"] {
        let (_, m2, e2) = make_guarded(&[(inelig, "owner", "active")]);
        for drop_op in &drop_alice_ops {
            let err = validate_commit_direct(
                &e2,
                m2.clone(),
                "human:alice",
                true,
                CommitPrivilege::Owner,
                std::slice::from_ref(drop_op),
            )
            .unwrap_err();
            assert!(matches!(err, CommitError::PreconditionFailed(_)), "{inelig}: {err:?}");
        }
        let err = validate_commit_direct(
            &eng,
            mem.clone(),
            "human:alice",
            true,
            CommitPrivilege::Owner,
            &[
                member_put("store_members", inelig, "owner", "active"),
                tbl_del("store_members", "human:alice"),
            ],
        )
        .unwrap_err();
        assert!(matches!(err, CommitError::PreconditionFailed(_)), "handoff {inelig}: {err:?}");
    }

    // Non-members table still counts non-human owners, and rejects blank-PK replacement.
    {
        let pm = Arc::new(MemoryBackend::new());
        let ps = Store::from_backend(pm.clone());
        ensure_table(&ps, "project_owners", "id", &[("id", ColType::Text), ("role", ColType::Text), ("status", ColType::Text)]);
        ps.commit_as(
            &Caller::store(),
            &[],
            &[tbl_put(
                "project_owners",
                "agent:bot",
                &[
                    ("id", SqlVal::Text("agent:bot".into())),
                    ("role", SqlVal::Text("owner".into())),
                    ("status", SqlVal::Text("active".into())),
                ],
            )],
        )
        .unwrap();
        put_policy(
            &ps,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": true,
                "table_rules": { "project_owners": { "write_min_role": "owner", "last_owner_guard": true } }
            }),
        )
        .unwrap();
        let pe = Arc::new(DeclarativePolicyEngine::new());
        assert!(matches!(
            validate_commit_direct(&pe, pm.clone(), "human:alice", true, CommitPrivilege::Owner, &[tbl_del("project_owners", "agent:bot")]),
            Err(CommitError::PreconditionFailed(_))
        ));
        assert!(matches!(
            validate_commit_direct(
                &pe,
                pm,
                "human:alice",
                true,
                CommitPrivilege::Owner,
                &[
                    tbl_put("project_owners", "   ", &[("role", SqlVal::Text("owner".into())), ("status", SqlVal::Text("active".into()))]),
                    tbl_del("project_owners", "agent:bot"),
                ],
            ),
            Err(CommitError::PreconditionFailed(_))
        ));
    }

    // 3. Whitespace-padded role/status (" owner " / " active ").
    {
        let pm = Arc::new(MemoryBackend::new());
        let ps = Store::from_backend(pm.clone());
        ensure_nullable_members_table(&ps, "store_members");
        put_row_in_table(&ps, "store_members", "human:alice", " owner ", " active ");
        put_policy(
            &ps,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": true,
                "members_table": "store_members",
                "table_rules": { "store_members": { "write_min_role": "admin", "last_owner_guard": true } }
            }),
        )
        .unwrap();
        let pe = Arc::new(DeclarativePolicyEngine::new());
        for drop_op in &drop_alice_ops {
            let err = validate_commit_direct(
                &pe,
                pm.clone(),
                "human:alice",
                true,
                CommitPrivilege::Owner,
                std::slice::from_ref(drop_op),
            )
            .unwrap_err();
            assert!(matches!(err, CommitError::PreconditionFailed(_)), "padded: {err:?}");
        }
        validate_commit_direct(
            &pe,
            pm,
            "human:alice",
            true,
            CommitPrivilege::Owner,
            &[
                member_put("store_members", "human:bob", " owner ", " active "),
                tbl_del("store_members", "human:alice"),
            ],
        )
        .unwrap();
    }

    // 4. Surrounding whitespace on table name (ot) or pk.
    for op in [
        tbl_del(" store_members ", "human:alice"),
        tbl_del(" STORE_MEMBERS ", " human:alice "),
        tbl_del("store_members", " human:alice "),
        tbl_patch("store_members", " human:alice ", &[("role", SqlVal::Text("member".into()))]),
        member_put("store_members", " human:alice ", "member", "active"),
    ] {
        let err = validate_commit_direct(&eng, mem.clone(), "human:alice", true, CommitPrivilege::Owner, &[op])
            .unwrap_err();
        assert!(matches!(err, CommitError::PreconditionFailed(_)), "ws sole: {err:?}");
    }
    let (_, two_mem, two_eng) = make_guarded(&[("human:carol", "owner", "active")]);
    for batch in [
        [tbl_del("store_members", "human:alice"), tbl_del(" store_members ", "human:carol")],
        [tbl_del("store_members", "human:alice"), tbl_del("store_members", " human:carol ")],
    ] {
        let err = validate_commit_direct(&two_eng, two_mem.clone(), "human:alice", true, CommitPrivilege::Owner, &batch)
            .unwrap_err();
        assert!(matches!(err, CommitError::PreconditionFailed(_)), "ws batch: {err:?}");
    }

    // 5. TablePatch of a missing PK returns PreconditionFailed (never inserts phantom active row).
    for batch in [
        vec![
            tbl_patch("store_members", "human:ghost", &[("role", SqlVal::Text("owner".into()))]),
            tbl_del("store_members", "human:alice"),
        ],
        vec![tbl_patch("store_members", "human:ghost", &[("role", SqlVal::Text("owner".into()))])],
        vec![
            tbl_del("store_members", "human:alice"),
            tbl_patch("store_members", "human:alice", &[("role", SqlVal::Text("owner".into()))]),
        ],
    ] {
        let err = validate_commit_direct(&eng, mem.clone(), "human:alice", true, CommitPrivilege::Owner, &batch)
            .unwrap_err();
        assert!(matches!(err, CommitError::PreconditionFailed(_)), "missing patch: {err:?}");
    }
    validate_commit_direct(
        &eng,
        mem.clone(),
        "human:alice",
        true,
        CommitPrivilege::Owner,
        &[
            member_put("store_members", "human:bob", "member", "active"),
            tbl_patch("store_members", "human:bob", &[("role", SqlVal::Text("owner".into()))]),
            tbl_del("store_members", "human:alice"),
        ],
    )
    .unwrap();

    // 6. Atomic handoff succeeds end-to-end.
    store
        .commit_as(
            &Caller::new("human:alice"),
            &[],
            &[
                member_put("store_members", "human:bob", "owner", "active"),
                tbl_del("store_members", "human:alice"),
            ],
        )
        .unwrap();

    // 7. Deleting human:owner succeeds alongside human:alice and when human:owner is the only row.
    let (with_def, _, _) = make_guarded(&[("human:owner", "owner", "active")]);
    with_def
        .commit_as(&Caller::new("human:alice"), &[], &[tbl_del("store_members", "human:owner")])
        .unwrap();
    {
        let om = Arc::new(MemoryBackend::new());
        let os = Store::from_backend(om.clone());
        ensure_nullable_members_table(&os, "store_members");
        put_row_in_table(&os, "store_members", "human:owner", "owner", "active");
        put_policy(
            &os,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": true,
                "members_table": "store_members",
                "tenancy": { "mode": "multi_user", "owners": ["agent:bootstrap"] },
                "table_rules": { "store_members": { "write_min_role": "admin", "last_owner_guard": true } }
            }),
        )
        .unwrap();
        let oe = Arc::new(DeclarativePolicyEngine::new());
        // Non-store caller exercises last_owner_guard directly with initial_active_owners == 0.
        validate_commit_direct(
            &oe,
            om.clone(),
            "agent:bootstrap",
            true,
            CommitPrivilege::Owner,
            &[tbl_del("store_members", "human:owner")],
        )
        .unwrap();
        // Scan cap still fails closed when 10,000 rows contain zero eligible active owners.
        let cap_zero = Arc::new(serde_json::Value::Array(
            (0..10_000)
                .map(|i| json!({ "principal": format!("human:m{i}"), "role": "member", "status": "active" }))
                .collect(),
        ));
        let (res, _) = validate_commit_with_state(
            &oe,
            om,
            "agent:bootstrap",
            CommitPrivilege::Owner,
            &[tbl_del("store_members", "human:m0")],
            move |k| (k == "table:store_members?limit=10000").then(|| Ok(Some((*cap_zero).clone()))),
        );
        assert!(matches!(res, Err(CommitError::PermissionDenied(_))), "cap_zero: {res:?}");
        os.commit_as(&Caller::store(), &[], &[tbl_del("store_members", "human:owner")]).unwrap();
    }

    // 8. Scan cap fails closed (PermissionDenied) at 10,000 rows, allows 9,999 rows.
    let mut rows_vec = Vec::with_capacity(10_000);
    rows_vec.push(json!({ "principal": "human:alice", "role": "owner", "status": "active" }));
    rows_vec.push(json!({ "principal": "human:carol", "role": "owner", "status": "active" }));
    for i in 2..9_999 {
        rows_vec.push(json!({ "principal": format!("human:m{i}"), "role": "member", "status": "active" }));
    }
    let under_cap = Arc::new(serde_json::Value::Array(rows_vec.clone()));
    let (ok_under, _) = validate_commit_with_state(
        &two_eng,
        two_mem.clone(),
        "human:alice",
        CommitPrivilege::Owner,
        &[member_put("store_members", "human:new", "member", "active")],
        move |k| (k == "table:store_members?limit=10000").then(|| Ok(Some((*under_cap).clone()))),
    );
    assert!(ok_under.is_ok(), "9999 rows: {ok_under:?}");

    rows_vec.push(json!({ "principal": "human:m9999", "role": "member", "status": "active" }));
    let at_cap = Arc::new(serde_json::Value::Array(rows_vec));
    for op in [
        tbl_del("store_members", "human:alice"),
        member_put("store_members", "human:new", "member", "active"),
    ] {
        let cap = Arc::clone(&at_cap);
        let (res, _) = validate_commit_with_state(
            &two_eng,
            two_mem.clone(),
            "human:alice",
            CommitPrivilege::Owner,
            &[op],
            move |k| (k == "table:store_members?limit=10000").then(|| Ok(Some((*cap).clone()))),
        );
        assert!(matches!(res, Err(CommitError::PermissionDenied(_))), "10000 rows: {res:?}");
    }
}

#[test]
fn last_owner_guard_pins_surviving_owner_table_version() {
    use impromptu_store::{CommitPrivilege, DeclarativePolicyEngine};

    let seed = |rows: &[(&str, &str, &str)]| {
        let mem = Arc::new(MemoryBackend::new());
        let store = Store::from_backend(mem.clone());
        ensure_nullable_members_table(&store, "store_members");
        for (p, r, s) in rows {
            put_row_in_table(&store, "store_members", p, r, s);
        }
        put_policy(
            &store,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": true,
                "members_table": "store_members",
                "table_rules": {
                    "store_members": { "write_min_role": "admin", "last_owner_guard": true }
                }
            }),
        )
        .unwrap();
        (mem, Arc::new(DeclarativePolicyEngine::new()))
    };

    let (mem, eng) = seed(&[
        ("human:alice", "owner", "active"),
        ("human:bob", "owner", "active"),
        ("human:adm", "admin", "active"),
        ("human:dave", "member", "active"),
        ("human:eve", "owner", "suspended"),
        ("human:owner", "owner", "active"),
    ]);

    // Deleting, demoting, or suspending 1 of 2 owners pins the surviving owner in O(1).
    for op in [
        tbl_del("store_members", "human:alice"),
        tbl_patch("store_members", "human:alice", &[("role", SqlVal::Text("admin".into()))]),
        tbl_patch("store_members", "human:alice", &[("status", SqlVal::Text("suspended".into()))]),
    ] {
        let (res, keys) = validate_commit_with_state(
            &eng,
            mem.clone(),
            "human:alice",
            CommitPrivilege::Owner,
            &[op],
            |_| None,
        );
        assert!(res.is_ok(), "{res:?}");
        assert_eq!(pk_reads_for(&keys, "store_members"), vec!["table:store_members?pk=human%3Abob"]);
    }

    // Deleting 1 of 3 owners still pins only a single survivor (O(1)).
    let (mem3, eng3) = seed(&[
        ("human:alice", "owner", "active"),
        ("human:bob", "owner", "active"),
        ("human:carol", "owner", "active"),
    ]);
    let (res, keys) = validate_commit_with_state(
        &eng3,
        mem3,
        "human:alice",
        CommitPrivilege::Owner,
        &[tbl_del("store_members", "human:alice")],
        |_| None,
    );
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(pk_reads_for(&keys, "store_members"), vec!["table:store_members?pk=human%3Abob"]);

    // Normal Member insert (by Owner or Admin) and deleting suspended/ineligible owners run 0
    // survivor-pin reads.
    for op in [
        member_put("store_members", "human:new", "member", "active"),
        tbl_del("store_members", "human:eve"),
        tbl_del("store_members", "human:owner"),
    ] {
        let (res, keys) = validate_commit_with_state(
            &eng,
            mem.clone(),
            "human:alice",
            CommitPrivilege::Owner,
            &[op],
            |_| None,
        );
        assert!(res.is_ok(), "{res:?}");
        assert!(pk_reads_for(&keys, "store_members").is_empty(), "{keys:?}");
    }
    let (res, keys) = validate_commit_with_state(
        &eng,
        mem.clone(),
        "human:adm",
        CommitPrivilege::Admin,
        &[member_put("store_members", "human:new", "member", "active")],
        |_| None,
    );
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(pk_reads_for(&keys, "store_members"), vec!["table:store_members?pk=human%3Anew"]);

    // Partial TablePatch on the surviving owner still pins it.
    for patch in [
        tbl_patch("store_members", "human:bob", &[("invited_by", SqlVal::Text("human:alice".into()))]),
        tbl_patch("store_members", "human:bob", &[("role", SqlVal::Text("owner".into()))]),
        tbl_patch("store_members", "human:bob", &[("status", SqlVal::Text("active".into()))]),
    ] {
        let (res, keys) = validate_commit_with_state(
            &eng,
            mem.clone(),
            "human:alice",
            CommitPrivilege::Owner,
            &[tbl_del("store_members", "human:alice"), patch],
            |_| None,
        );
        assert!(res.is_ok(), "{res:?}");
        let pins = pk_reads_for(&keys, "store_members");
        assert!(!pins.is_empty() && pins.iter().all(|k| k == "table:store_members?pk=human%3Abob"), "{pins:?}");
    }

    // Promoting via partial TablePatch (role-only or status-only) pins and verifies pre-batch state.
    let (sole_mem, sole_eng) = seed(&[
        ("human:alice", "owner", "active"),
        ("human:dave", "member", "active"),
        ("human:eve", "owner", "suspended"),
    ]);
    let (res, keys) = validate_commit_with_state(
        &sole_eng,
        sole_mem.clone(),
        "human:alice",
        CommitPrivilege::Owner,
        &[
            tbl_del("store_members", "human:alice"),
            tbl_patch("store_members", "human:dave", &[("role", SqlVal::Text("owner".into()))]),
        ],
        |_| None,
    );
    assert!(res.is_ok(), "{res:?}");
    assert!(pk_reads_for(&keys, "store_members").contains(&"table:store_members?pk=human%3Adave".to_string()));
    for stale in [
        None,
        Some(json!({ "principal": "human:dave", "role": "member", "status": "suspended" })),
    ] {
        let (res, _) = validate_commit_with_state(
            &sole_eng,
            sole_mem.clone(),
            "human:alice",
            CommitPrivilege::Owner,
            &[
                tbl_del("store_members", "human:alice"),
                tbl_patch("store_members", "human:dave", &[("role", SqlVal::Text("owner".into()))]),
            ],
            move |k| (k == "table:store_members?pk=human%3Adave").then(|| Ok(stale.clone())),
        );
        assert!(matches!(res, Err(CommitError::PreconditionFailed(_))), "{res:?}");
    }
    let (res, keys) = validate_commit_with_state(
        &sole_eng,
        sole_mem.clone(),
        "human:alice",
        CommitPrivilege::Owner,
        &[
            tbl_del("store_members", "human:alice"),
            tbl_patch("store_members", "human:eve", &[("status", SqlVal::Text("active".into()))]),
        ],
        |_| None,
    );
    assert!(res.is_ok(), "{res:?}");
    assert!(pk_reads_for(&keys, "store_members").contains(&"table:store_members?pk=human%3Aeve".to_string()));
    let (res, _) = validate_commit_with_state(
        &sole_eng,
        sole_mem,
        "human:alice",
        CommitPrivilege::Owner,
        &[
            tbl_del("store_members", "human:alice"),
            tbl_patch("store_members", "human:eve", &[("status", SqlVal::Text("active".into()))]),
        ],
        |k| {
            (k == "table:store_members?pk=human%3Aeve").then(|| {
                Ok(Some(json!({ "principal": "human:eve", "role": "member", "status": "suspended" })))
            })
        },
    );
    assert!(matches!(res, Err(CommitError::PreconditionFailed(_))), "{res:?}");

    // Stale/missing survivor on pin read returns PreconditionFailed; backend error propagates.
    for stale in [
        None,
        Some(json!({ "principal": "human:bob", "role": "admin", "status": "active" })),
        Some(json!({ "principal": "human:bob", "role": "owner", "status": "suspended" })),
        Some(json!({ "principal": "human:bob", "role": "owner" })),
    ] {
        let (res, _) = validate_commit_with_state(
            &eng,
            mem.clone(),
            "human:alice",
            CommitPrivilege::Owner,
            &[tbl_del("store_members", "human:alice")],
            move |k| (k == "table:store_members?pk=human%3Abob").then(|| Ok(stale.clone())),
        );
        assert!(matches!(res, Err(CommitError::PreconditionFailed(_))), "{res:?}");
    }
    let (err_res, _) = validate_commit_with_state(
        &eng,
        mem.clone(),
        "human:alice",
        CommitPrivilege::Owner,
        &[tbl_del("store_members", "human:alice")],
        |k| (k == "table:store_members?pk=human%3Abob").then(|| Err("pin read failed".into())),
    );
    assert!(matches!(err_res, Err(CommitError::Backend(_))), "{err_res:?}");

    // Writing a surviving eligible owner with both role=owner and status=active skips pinning.
    for batch in [
        vec![
            tbl_del("store_members", "human:alice"),
            member_put("store_members", "human:zoe", "owner", "active"),
        ],
        vec![
            tbl_del("store_members", "human:alice"),
            tbl_patch(
                "store_members",
                "human:dave",
                &[
                    ("role", SqlVal::Text("owner".into())),
                    ("status", SqlVal::Text("active".into())),
                ],
            ),
        ],
        vec![
            tbl_del("store_members", "human:alice"),
            member_put("store_members", "human:zoe", "owner", "suspended"),
            tbl_patch("store_members", "human:zoe", &[("status", SqlVal::Text("active".into()))]),
        ],
    ] {
        let (res, keys) = validate_commit_with_state(
            &eng,
            mem.clone(),
            "human:alice",
            CommitPrivilege::Owner,
            &batch,
            |_| None,
        );
        assert!(res.is_ok(), "{res:?}");
        assert!(pk_reads_for(&keys, "store_members").is_empty(), "{keys:?}");
    }

    // Ineligible or subsequently removed/suspended fresh owner still pins human:bob.
    for batch in [
        vec![
            tbl_del("store_members", "human:alice"),
            member_put("store_members", "agent:bot", "owner", "active"),
        ],
        vec![
            tbl_del("store_members", "human:alice"),
            member_put("store_members", "human:zoe", "owner", "active"),
            tbl_del("store_members", "human:zoe"),
        ],
        vec![
            tbl_del("store_members", "human:alice"),
            member_put("store_members", "human:zoe", "owner", "active"),
            tbl_patch("store_members", "human:zoe", &[("status", SqlVal::Text("suspended".into()))]),
        ],
    ] {
        let (res, keys) = validate_commit_with_state(
            &eng,
            mem.clone(),
            "human:alice",
            CommitPrivilege::Owner,
            &batch,
            |_| None,
        );
        assert!(res.is_ok(), "{res:?}");
        assert!(pk_reads_for(&keys, "store_members").contains(&"table:store_members?pk=human%3Abob".to_string()));
    }

    // End-to-end distributed Store: records TableVersion precondition and blocks concurrent
    // deletion of both active owners.
    let rec = Arc::new(RecordingDistributedBackend {
        inner: Arc::new(MemoryBackend::new()),
        recorded_pre: std::sync::Mutex::new(Vec::new()),
        concurrent_delete_once: std::sync::Mutex::new(None),
    });
    let dist = Store::from_backend(rec.clone());
    ensure_nullable_members_table(&dist, "store_members");
    put_row_in_table(&dist, "store_members", "human:alice", "owner", "active");
    put_row_in_table(&dist, "store_members", "human:bob", "owner", "active");
    put_policy(
        &dist,
        &Caller::store(),
        POLICY_RBAC,
        json!({
            "enabled": true,
            "members_table": "store_members",
            "table_rules": { "store_members": { "write_min_role": "admin", "last_owner_guard": true } }
        }),
    )
    .unwrap();
    rec.recorded_pre.lock().unwrap().clear();
    dist.commit_as(
        &Caller::new("human:alice"),
        &[],
        &[member_put("store_members", "human:new", "member", "active")],
    )
    .unwrap();
    let insert_pre = rec.recorded_pre.lock().unwrap().pop().unwrap();
    assert!(!insert_pre.iter().any(|p| matches!(p, Precondition::TableVersion { .. })), "{insert_pre:?}");

    rec.recorded_pre.lock().unwrap().clear();
    *rec.concurrent_delete_once.lock().unwrap() = Some(("store_members".into(), "human:bob".into()));
    let err = dist
        .commit_as(&Caller::new("human:alice"), &[], &[tbl_del("store_members", "human:alice")])
        .unwrap_err();
    assert!(matches!(err, CommitError::PreconditionFailed(_)), "concurrent delete: {err:?}");
    let del_pre = rec.recorded_pre.lock().unwrap().clone();
    assert!(
        del_pre.first().is_some_and(|ps| ps.contains(&Precondition::TableVersion {
            table: "store_members".into(),
            pk: SqlVal::Text("human:bob".into()),
            expected: 1,
        })),
        "expected TableVersion pin on human:bob, got {del_pre:?}"
    );
    let alice_row = dist
        .backend()
        .read(StoreRead::TableGet {
            table: "store_members".into(),
            pk: SqlVal::Text("human:alice".into()),
        })
        .unwrap();
    assert!(matches!(alice_row, StoreReadResult::TableRow(Some(_))), "alice must survive");
}

#[test]
fn exempt_when_child_edge_kind_requires_live_incoming_child() {
    use impromptu_store::{CommitPrivilege, DeclarativePolicyEngine};

    let put_work = |id: &str, status: &str| CommitOp::PutNode {
        id: Some(id.to_string()),
        tags: vec!["work".to_string(), format!("status:{status}")],
        owner: OMITTED_ACTOR.to_string(),
        body: json!({}),
    };
    let put_edge = |src: &str, dst: &str, kind: Option<&str>| CommitOp::PutEdge {
        actor: OMITTED_ACTOR.to_string(),
        src: src.to_string(),
        dst: Handle::Node(dst.to_string()),
        kind: kind.map(str::to_string),
    };
    let del_edge = |src: &str, dst: &str, kind: &str| CommitOp::DeleteEdge {
        actor: OMITTED_ACTOR.to_string(),
        src: src.to_string(),
        dst: Handle::Node(dst.to_string()),
        kind: Some(kind.to_string()),
    };
    let del_node = |id: &str| CommitOp::DeleteNode {
        id: id.to_string(),
        actor: OMITTED_ACTOR.to_string(),
    };
    let make_machine = |mode: &str, child_ek: &str| {
        let mut m = json!({
            "kind": "work",
            "tag_prefix": "status:",
            "single_value": true,
            "allowed_values": ["todo", "done", "superseded"],
        });
        match mode {
            "require_incoming_edges" => {
                m["require_incoming_edges"] = json!([{
                    "status": "done",
                    "edge_kind": "approves",
                    "default_count": 1,
                    "exempt_when_child_edge_kind": child_ek,
                }]);
            }
            "require_field_if_tag" => {
                m["require_field_if_tag"] = json!([{
                    "tag": "status:done",
                    "required_fields_any": ["summary"],
                    "exempt_when_child_edge_kind": child_ek,
                }]);
            }
            "require_linked_node_or_field" => {
                m["require_linked_node_or_field"] = json!([{
                    "tag": "status:done",
                    "required_fields_any": ["submitted_change"],
                    "linked_edge_kind": "verified_by",
                    "linked_node_kind": "receipt",
                    "exempt_when_child_edge_kind": child_ek,
                }]);
            }
            _ => unreachable!(),
        }
        json!({ "machines": [m] })
    };
    let assert_not_exempt = |mode: &str, case: &str, res: Result<(), CommitError>| match (mode, res) {
        ("require_incoming_edges", Err(CommitError::PreconditionFailed(_))) => {}
        ("require_field_if_tag" | "require_linked_node_or_field", Err(CommitError::Validation(_))) => {}
        (_, other) => panic!("{mode}/{case}: expected non-exempt rejection, got {other:?}"),
    };

    let worker = Caller::new("agent:w1");
    for mode in [
        "require_incoming_edges",
        "require_field_if_tag",
        "require_linked_node_or_field",
    ] {
        let mem = Arc::new(MemoryBackend::new());
        let store = Store::from_backend(mem.clone());
        put_policy(&store, &Caller::store(), POLICY_STATE_MACHINE, make_machine(mode, "subtask_of")).unwrap();

        // 1. Leaf child with outgoing child --subtask_of--> parent is NOT exempt; parent IS exempt.
        store
            .commit_as(
                &worker,
                &[],
                &[
                    put_work("p:live", "todo"),
                    put_work("c:live", "todo"),
                    put_edge("c:live", "p:live", Some("subtask_of")),
                ],
            )
            .unwrap();
        assert_not_exempt(
            mode,
            "outgoing_leaf",
            store.commit_as(&worker, &[], &[put_work("c:live", "done")]).map(|_| ()),
        );
        store.commit_as(&worker, &[], &[put_work("p:live", "done")]).expect(mode);

        // Removing the only incoming edge from an already-done parent is NOT exempt.
        assert_not_exempt(
            mode,
            "delete_edge_already_done",
            store.commit_as(&worker, &[], &[del_edge("c:live", "p:live", "subtask_of")]).map(|_| ()),
        );

        // 2. Same-batch-created incoming child (and same-batch edge to existing child) IS exempt.
        store
            .commit_as(
                &worker,
                &[],
                &[
                    put_work("p:batch", "done"),
                    put_work("c:batch", "todo"),
                    put_edge("c:batch", "p:batch", Some("subtask_of")),
                ],
            )
            .expect(mode);
        store
            .commit_as(
                &worker,
                &[],
                &[
                    put_work("p:link", "done"),
                    put_edge("c:batch", "p:link", Some("subtask_of")),
                ],
            )
            .expect(mode);

        // 3. Dangling/missing incoming child is NOT exempt.
        store
            .commit_as(
                &worker,
                &[],
                &[put_work("p:dangling", "todo"), put_edge("c:missing", "p:dangling", Some("subtask_of"))],
            )
            .unwrap();
        assert_not_exempt(
            mode,
            "dangling",
            store.commit_as(&worker, &[], &[put_work("p:dangling", "done")]).map(|_| ()),
        );

        // 4. Prior-deleted incoming child is NOT exempt.
        store
            .commit_as(
                &worker,
                &[],
                &[
                    put_work("p:prior", "todo"),
                    put_work("c:prior", "todo"),
                    put_edge("c:prior", "p:prior", Some("subtask_of")),
                ],
            )
            .unwrap();
        store.commit_as(&worker, &[], &[del_node("c:prior")]).unwrap();
        assert_not_exempt(
            mode,
            "prior_deleted",
            store.commit_as(&worker, &[], &[put_work("p:prior", "done")]).map(|_| ()),
        );

        // Adding a second live child (even tagged status:superseded, domain-free) exempts parent.
        store
            .commit_as(
                &worker,
                &[],
                &[
                    put_work("c:sup", "superseded"),
                    put_edge("c:sup", "p:prior", Some("subtask_of")),
                    put_work("p:prior", "done"),
                ],
            )
            .expect(mode);

        // 5. Same-batch-deleted incoming child is NOT exempt.
        store
            .commit_as(
                &worker,
                &[],
                &[
                    put_work("p:same_del", "todo"),
                    put_work("c:same_del", "todo"),
                    put_edge("c:same_del", "p:same_del", Some("subtask_of")),
                ],
            )
            .unwrap();
        assert_not_exempt(
            mode,
            "same_batch_deleted_child",
            store
                .commit_as(&worker, &[], &[del_node("c:same_del"), put_work("p:same_del", "done")])
                .map(|_| ()),
        );

        // 6. Same-batch DeleteEdge is NOT exempt.
        assert_not_exempt(
            mode,
            "same_batch_delete_edge",
            store
                .commit_as(
                    &worker,
                    &[],
                    &[del_edge("c:same_del", "p:same_del", "subtask_of"), put_work("p:same_del", "done")],
                )
                .map(|_| ()),
        );

        // 7. Self-edge parent -> parent (and node:-prefixed self-edge / empty src) is NOT exempt.
        store
            .commit_as(
                &worker,
                &[],
                &[put_work("p:self", "todo"), put_edge("p:self", "p:self", Some("subtask_of"))],
            )
            .unwrap();
        assert_not_exempt(
            mode,
            "self_edge",
            store.commit_as(&worker, &[], &[put_work("p:self", "done")]).map(|_| ()),
        );
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let (res, _) = validate_commit_with_state(
            &eng,
            mem.clone(),
            "agent:w1",
            CommitPrivilege::None,
            &[put_work("p:stub", "done")],
            |k| {
                (k == "edges?dst=node%3Ap%3Astub").then(|| {
                    Ok(Some(json!([
                        { "src": "", "dst": "node:p:stub", "kind": "subtask_of", "created_at": 0 },
                        { "src": "node: ", "dst": "node:p:stub", "kind": "subtask_of", "created_at": 0 },
                        { "src": "node:p:stub", "dst": "node:p:stub", "kind": "subtask_of", "created_at": 0 },
                    ])))
                })
            },
        );
        assert_not_exempt(mode, "empty_or_prefixed_self_src", res);

        // 8. Child node read error propagates instead of silently treating the child as absent.
        let (err_res, _) = validate_commit_with_state(
            &eng,
            mem.clone(),
            "agent:w1",
            CommitPrivilege::None,
            &[put_work("p:same_del", "done")],
            |k| (k == "node:c:same_del").then(|| Err("child read failed".into())),
        );
        assert!(matches!(err_res, Err(CommitError::Backend(_))), "{mode}/read_err: {err_res:?}");

        // 9. Trimmed case-insensitive kind matches; blank kind does not match untyped edges.
        put_policy(&store, &Caller::store(), POLICY_STATE_MACHINE, make_machine(mode, " SUBTASK_OF ")).unwrap();
        store.commit_as(&worker, &[], &[put_work("p:same_del", "done")]).expect(mode);

        put_policy(&store, &Caller::store(), POLICY_STATE_MACHINE, make_machine(mode, "   ")).unwrap();
        store
            .commit_as(
                &worker,
                &[],
                &[
                    put_work("p:untyped", "todo"),
                    put_work("c:untyped", "todo"),
                    put_edge("c:untyped", "p:untyped", None),
                ],
            )
            .unwrap();
        assert_not_exempt(
            mode,
            "blank_kind",
            store.commit_as(&worker, &[], &[put_work("p:untyped", "done")]).map(|_| ()),
        );
    }
}

fn validate_commit_ctx_with_state<F>(
    engine: &Arc<impromptu_store::DeclarativePolicyEngine>,
    backend: Arc<dyn impromptu_store::StoreBackend>,
    ctx: &impromptu_store::CommitValidateContext,
    ops: &[CommitOp],
    intercept: F,
) -> (Result<(), CommitError>, Vec<String>)
where
    F: Fn(&str) -> Option<Result<Option<serde_json::Value>, String>> + Send + Sync + 'static,
{
    let validator = engine.commit_validator();
    validate_with_recording_state(validator.as_ref(), backend, ctx, ops, intercept)
}

fn make_validate_ctx(
    principal: &str,
    multi_user: bool,
    privilege: impromptu_store::CommitPrivilege,
    auth_prov: Option<CommitProvenance>,
    meta_prov: Option<CommitProvenance>,
) -> impromptu_store::CommitValidateContext {
    impromptu_store::CommitValidateContext {
        caller: Caller::new(principal),
        server_now_ms: 1_000,
        auth: impromptu_store::CommitCallerAuth {
            multi_user,
            privilege,
            provenance: auth_prov,
            initiating_principal: None,
        },
        meta: CommitMeta {
            provenance: meta_prov,
            ..CommitMeta::default()
        },
        mutable_tag_prefixes: Vec::new(),
    }
}

fn make_raw_node(id: &str, tags: &[&str]) -> impromptu_store::Node {
    impromptu_store::Node {
        id: id.to_string(),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: STORE_PRINCIPAL.to_string(),
        body: json!({}),
        version: 1,
        updated_at: 0,
        deleted: false,
    }
}

fn tiered_rbac_doc(tenancy: Option<serde_json::Value>, with_members_table: bool) -> serde_json::Value {
    let mut doc = json!({
        "enabled": true,
        "enforce_scope_acls": false,
        "guest_read_allow_tags": ["public"],
        "guest_write_allow_tags": ["comment"],
        "restricted_read_tables": ["secrets"],
        "node_kind_rules": {
            "owner_doc": { "min_read_role": "owner", "min_write_role": "owner" },
            "admin_doc": { "min_read_role": "admin", "min_write_role": "admin" },
            "member_doc": { "min_read_role": "member", "min_write_role": "member" },
            "agent_doc": { "min_read_role": "agent", "min_write_role": "agent" }
        }
    });
    if let Some(t) = tenancy {
        doc["tenancy"] = t;
    }
    if with_members_table {
        doc["members_table"] = json!("store_members");
    }
    doc
}

fn put_kind_op(id: &str, kind: &str, owner: &str) -> [CommitOp; 1] {
    [CommitOp::PutNode {
        id: Some(id.to_string()),
        tags: vec![kind.to_string()],
        owner: owner.to_string(),
        body: json!({}),
    }]
}

#[test]
fn single_user_tenancy_demotes_on_multi_user_and_keeps_non_shared_parity() {
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{CommitPrivilege, StoreReadFn};
    use std::cell::Cell;

    let policy_edit = |owner: &str| {
        [CommitOp::PutNode {
            id: Some(POLICY_TAG_RULES.to_string()),
            tags: vec!["policy".to_string()],
            owner: owner.to_string(),
            body: json!({ "rules": [] }),
        }]
    };

    // 1. Empty-roster (absent or empty members_table) store:meta multi_user: true demotes
    //    SingleUser across all owner variants on both read and commit paths.
    for with_empty_members in [false, true] {
        for owner_cfg in ["human:owner", " human:owner ", "human:alice", "agent:bot"] {
            let s = in_memory_store();
            if with_empty_members {
                ensure_members_table(&s);
            }
            put_node_as_store(&s, STORE_META_NODE_ID, &["meta"], STORE_PRINCIPAL, json!({ "multi_user": true }));
            // Even a role:owner tag on human:alice must not escape SingleUser -> Guest demotion.
            put_node_as_store(&s, "human:alice", &["role:owner"], STORE_PRINCIPAL, json!({}));
            let pub_n = put_node_as_store(&s, "doc:pub", &["public"], STORE_PRINCIPAL, json!({}));
            let oo_n = put_node_as_store(
                &s,
                "doc:oo",
                &["note"],
                STORE_PRINCIPAL,
                json!({ "visibility": "owner_only" }),
            );
            let owner_n = put_node_as_store(&s, "doc:owner", &["owner_doc"], STORE_PRINCIPAL, json!({}));
            let member_n = put_node_as_store(&s, "doc:member", &["member_doc"], STORE_PRINCIPAL, json!({}));
            let agent_n = put_node_as_store(&s, "doc:agent", &["agent_doc"], STORE_PRINCIPAL, json!({}));
            put_policy(
                &s,
                &Caller::store(),
                POLICY_RBAC,
                tiered_rbac_doc(
                    Some(json!({ "mode": "single_user", "owner": owner_cfg })),
                    with_empty_members,
                ),
            )
            .unwrap();
            let eng = s.policy_engine().unwrap();
            let authz = eng.read_authorizer();
            let rf = |req: StoreRead| s.backend().read(req);
            let r: &StoreReadFn<'_> = &rf;

            for ctx_mu in [false, true] {
                let lbl = format!("members={with_empty_members} owner={owner_cfg:?} ctx_mu={ctx_mu}");

                // Default human (case-insensitive) is revoked Guest, never Owner.
                for (def_p, is_human) in [
                    ("human:owner", true),
                    ("human:OWNER", true),
                    ("HUMAN:Owner", false),
                ] {
                    let dc = read_ctx(def_p, is_human, ctx_mu);
                    assert_eq!(authz.allows_owner_only(&dc, Some(r)), Ok(false), "{lbl}/{def_p}");
                    assert_eq!(authz.can_read_node(&dc, &pub_n, Some(r)), Ok(false), "{lbl}/{def_p} pub");
                    assert_eq!(authz.can_read_table(&dc, "notes", Some(r)), Ok(false), "{lbl}/{def_p} notes");
                    let res = validate_commit_direct(
                        &eng,
                        s.backend().clone(),
                        def_p,
                        ctx_mu,
                        CommitPrivilege::Owner,
                        &put_kind_op("c:def", "comment", def_p),
                    );
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(ref m)) if m.contains("revoked")),
                        "{lbl}/{def_p} commit: {res:?}"
                    );
                    let pol = validate_commit_direct(
                        &eng,
                        s.backend().clone(),
                        def_p,
                        ctx_mu,
                        CommitPrivilege::Owner,
                        &policy_edit(def_p),
                    );
                    assert!(matches!(pol, Err(CommitError::PermissionDenied(_))), "{lbl}/{def_p} pol: {pol:?}");
                }

                // Under uniform StoreRoster (ADR 0001), `SingleUser { owner }` normalizes to
                // `StoreRoster { owners: { owner } }`: `human:alice` is Owner iff explicitly
                // named as `owner`, and non-revoked Guest otherwise (even with `role:owner` tag).
                let alice_is_owner = owner_cfg == "human:alice";
                let alice = read_ctx("human:alice", true, ctx_mu);
                assert_eq!(authz.allows_owner_only(&alice, Some(r)), Ok(alice_is_owner), "{lbl}/alice oo");
                assert_eq!(authz.can_read_node(&alice, &pub_n, Some(r)), Ok(true), "{lbl}/alice pub");
                assert_eq!(authz.can_read_node(&alice, &member_n, Some(r)), Ok(alice_is_owner), "{lbl}/alice member");
                assert_eq!(authz.can_read_node(&alice, &owner_n, Some(r)), Ok(alice_is_owner), "{lbl}/alice owner");
                assert_eq!(authz.can_read_table(&alice, "notes", Some(r)), Ok(alice_is_owner), "{lbl}/alice notes");
                assert!(
                    validate_commit_direct(
                        &eng,
                        s.backend().clone(),
                        "human:alice",
                        ctx_mu,
                        CommitPrivilege::Owner,
                        &put_kind_op("c:alice", "comment", "human:alice"),
                    )
                    .is_ok(),
                    "{lbl}/alice comment"
                );
                for (id, kind) in [("m:alice", "member_doc"), ("o:alice", "owner_doc")] {
                    let res = validate_commit_direct(
                        &eng,
                        s.backend().clone(),
                        "human:alice",
                        ctx_mu,
                        CommitPrivilege::Owner,
                        &put_kind_op(id, kind, "human:alice"),
                    );
                    if alice_is_owner {
                        assert!(res.is_ok(), "{lbl}/alice {kind}: {res:?}");
                    } else {
                        assert!(matches!(res, Err(CommitError::PermissionDenied(_))), "{lbl}/alice {kind}: {res:?}");
                    }
                }
                let alice_pol = validate_commit_direct(
                    &eng,
                    s.backend().clone(),
                    "human:alice",
                    ctx_mu,
                    CommitPrivilege::Owner,
                    &policy_edit("human:alice"),
                );
                if alice_is_owner {
                    assert!(alice_pol.is_ok(), "{lbl}/alice policy edit: {alice_pol:?}");
                } else {
                    assert!(matches!(alice_pol, Err(CommitError::PermissionDenied(_))), "{lbl}/alice policy edit");
                }

                // agent:owner--lead is always revoked (unrostered default controller);
                // agent:alice--w1 is active iff `human:alice` is the configured roster owner.
                for (owned, want_ok) in [
                    ("agent:alice--w1", alice_is_owner),
                    ("agent:owner--lead", false),
                ] {
                    let oc = read_ctx(owned, false, ctx_mu);
                    assert_eq!(authz.can_read_node(&oc, &pub_n, Some(r)), Ok(want_ok), "{lbl}/{owned} pub");
                    assert_eq!(authz.can_read_table(&oc, "notes", Some(r)), Ok(want_ok), "{lbl}/{owned} notes");
                    let res = validate_commit_direct(
                        &eng,
                        s.backend().clone(),
                        owned,
                        ctx_mu,
                        CommitPrivilege::None,
                        &put_kind_op("c:owned", "comment", owned),
                    );
                    if want_ok {
                        assert!(res.is_ok(), "{lbl}/{owned} commit: {res:?}");
                    } else {
                        assert!(
                            matches!(res, Err(CommitError::PermissionDenied(ref m)) if m.contains("revoked")),
                            "{lbl}/{owned} commit: {res:?}"
                        );
                    }
                }

                // agent:bot is Owner iff explicitly named in `StoreRoster.owners`, else Agent.
                let bot_is_owner = owner_cfg == "agent:bot";
                let bot = read_ctx("agent:bot", false, ctx_mu);
                assert_eq!(authz.allows_owner_only(&bot, Some(r)), Ok(false), "{lbl}/bot oo");
                assert_eq!(authz.can_read_node(&bot, &oo_n, Some(r)), Ok(bot_is_owner), "{lbl}/bot oo_n");
                assert_eq!(authz.can_read_node(&bot, &owner_n, Some(r)), Ok(bot_is_owner), "{lbl}/bot owner_n");
                assert_eq!(authz.can_read_node(&bot, &member_n, Some(r)), Ok(bot_is_owner), "{lbl}/bot member_n");
                assert_eq!(authz.can_read_node(&bot, &agent_n, Some(r)), Ok(true), "{lbl}/bot agent_n");
                assert_eq!(authz.can_read_table(&bot, "secrets", Some(r)), Ok(bot_is_owner), "{lbl}/bot secrets");
                assert_eq!(authz.can_read_table(&bot, "notes", Some(r)), Ok(true), "{lbl}/bot notes");
                assert!(
                    validate_commit_direct(
                        &eng,
                        s.backend().clone(),
                        "agent:bot",
                        ctx_mu,
                        CommitPrivilege::None,
                        &put_kind_op("a:bot", "agent_doc", "agent:bot"),
                    )
                    .is_ok(),
                    "{lbl}/bot agent_doc"
                );
                for (id, kind) in [("m:bot", "member_doc"), ("o:bot", "owner_doc")] {
                    let res = validate_commit_direct(
                        &eng,
                        s.backend().clone(),
                        "agent:bot",
                        ctx_mu,
                        CommitPrivilege::Owner,
                        &put_kind_op(id, kind, "agent:bot"),
                    );
                    if bot_is_owner {
                        assert!(res.is_ok(), "{lbl}/bot {kind}: {res:?}");
                    } else {
                        assert!(matches!(res, Err(CommitError::PermissionDenied(_))), "{lbl}/bot {kind}: {res:?}");
                    }
                }
            }

            // End-to-end store.commit_as enforces the same uniform StoreRoster on shared store.
            assert!(matches!(
                s.commit_as(&Caller::new("human:owner"), &[], &put_kind_op("c:e2e-o", "comment", OMITTED_ACTOR)),
                Err(CommitError::PermissionDenied(_))
            ));
            let alice_e2e = s.commit_as(&Caller::new("human:alice"), &[], &put_kind_op("m:e2e-a", "member_doc", OMITTED_ACTOR));
            if owner_cfg == "human:alice" {
                assert!(alice_e2e.is_ok(), "{owner_cfg:?}: {alice_e2e:?}");
            } else {
                assert!(matches!(alice_e2e, Err(CommitError::PermissionDenied(_))));
            }
            assert!(
                s.commit_as(&Caller::new("human:alice"), &[], &put_kind_op("c:e2e-a", "comment", OMITTED_ACTOR))
                    .is_ok()
            );
            let bot_e2e = s.commit_as(&Caller::new("agent:bot"), &[], &put_kind_op("o:e2e-b", "owner_doc", OMITTED_ACTOR));
            if owner_cfg == "agent:bot" {
                assert!(bot_e2e.is_ok(), "{owner_cfg:?}: {bot_e2e:?}");
            } else {
                assert!(matches!(bot_e2e, Err(CommitError::PermissionDenied(_))));
            }

            // With bundle already cached and !ctx.multi_user, read: None and store:meta Err
            // fail closed for unrostered default-human principals; non-default principals
            // evaluate uniformly from `StoreRoster` without probing `store:meta`.
            let meta_err_rf = |req: StoreRead| match req {
                StoreRead::Node { ref id } if id == STORE_META_NODE_ID => Err("meta boom".into()),
                other => s.backend().read(other),
            };
            let err_r: &StoreReadFn<'_> = &meta_err_rf;
            for (p, is_h) in [("human:owner", true), ("human:OWNER", true), ("HUMAN:Owner", false)] {
                let c = read_ctx(p, is_h, false);
                assert!(authz.can_read_node(&c, &pub_n, None).is_err(), "{owner_cfg:?}/{p} None");
                assert!(authz.can_read_node(&c, &pub_n, Some(err_r)).is_err(), "{owner_cfg:?}/{p} Err");
            }
            let (cres, _) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &make_validate_ctx("human:owner", false, CommitPrivilege::None, None, None),
                &put_kind_op("c:err", "comment", "human:owner"),
                |k| (k == "node:store:meta").then(|| Err("meta boom".into())),
            );
            assert!(matches!(cres, Err(CommitError::Backend(_))), "{owner_cfg:?} commit meta err: {cres:?}");
        }
    }

    // 2. Non-shared (!multi_user) store with `owner: "human:owner"`: only `human:owner`
    //    is Owner; unlisted `human:alice` (and `agent:alice--w1`) is denied Owner (ADR 0001).
    for owner_cfg in ["human:owner", " human:owner "] {
        let s = in_memory_store();
        put_policy(
            &s,
            &Caller::store(),
            POLICY_RBAC,
            tiered_rbac_doc(Some(json!({ "mode": "single_user", "owner": owner_cfg })), false),
        )
        .unwrap();
        let authz = s.declarative_policy_read_authorizer().unwrap();
        let rf = |req: StoreRead| s.backend().read(req);
        let r: &StoreReadFn<'_> = &rf;

        assert_eq!(authz.allows_owner_only(&read_ctx("human:owner", true, false), Some(r)), Ok(true), "{owner_cfg:?}/human:owner");
        assert!(
            s.commit_as(
                &Caller::new("human:owner"),
                &[],
                &put_kind_op("o:owner", "owner_doc", OMITTED_ACTOR),
            )
            .is_ok(),
            "{owner_cfg:?}/human:owner strict-first owner_doc"
        );
        assert!(
            s.commit_as(&Caller::new("human:owner"), &[], &policy_edit(OMITTED_ACTOR)).is_ok(),
            "{owner_cfg:?}/human:owner strict-first policy edit"
        );
        assert_eq!(authz.allows_owner_only(&read_ctx("human:alice", true, false), Some(r)), Ok(false), "{owner_cfg:?}/human:alice");
        assert!(matches!(
            s.commit_as(
                &Caller::new("human:alice"),
                &[],
                &put_kind_op("o:alice", "owner_doc", OMITTED_ACTOR),
            ),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            s.commit_as(&Caller::new("human:alice"), &[], &policy_edit(OMITTED_ACTOR)),
            Err(CommitError::PermissionDenied(_))
        ));
        assert_eq!(authz.can_read_table(&read_ctx("agent:alice--w1", false, false), "notes", Some(r)), Ok(false));
        assert!(matches!(
            s.commit_as(
                &Caller::new("agent:alice--w1"),
                &[],
                &put_kind_op("a:aw", "agent_doc", OMITTED_ACTOR),
            ),
            Err(CommitError::PermissionDenied(_))
        ));
    }

    // SingleUser { owner: "human:alice" } on non-shared store: alice & agent:alice--w1 succeed,
    // human:owner is non-revoked Guest (can read public & write comment via strict-first retry),
    // and human:bob / agent:w1 issue 0 store:meta reads.
    {
        let s = in_memory_store();
        let pub_n = put_node_as_store(&s, "doc:pub", &["public"], STORE_PRINCIPAL, json!({}));
        put_policy(
            &s,
            &Caller::store(),
            POLICY_RBAC,
            tiered_rbac_doc(Some(json!({ "mode": "single_user", "owner": "human:alice" })), false),
        )
        .unwrap();
        let authz = s.declarative_policy_read_authorizer().unwrap();
        let meta_reads = Cell::new(0usize);
        let count_rf = |req: StoreRead| {
            if matches!(&req, StoreRead::Node { id } if id == STORE_META_NODE_ID) {
                meta_reads.set(meta_reads.get() + 1);
            }
            s.backend().read(req)
        };
        let cr: &StoreReadFn<'_> = &count_rf;

        assert_eq!(authz.allows_owner_only(&read_ctx("human:alice", true, false), Some(cr)), Ok(true));
        assert_eq!(authz.can_read_table(&read_ctx("agent:alice--w1", false, false), "notes", Some(cr)), Ok(true));
        assert_eq!(authz.allows_owner_only(&read_ctx("human:owner", true, false), Some(cr)), Ok(false));
        assert_eq!(authz.can_read_node(&read_ctx("human:owner", true, false), &pub_n, Some(cr)), Ok(true));
        assert!(
            s.commit_as(&Caller::new("human:alice"), &[], &put_kind_op("o:a", "owner_doc", OMITTED_ACTOR))
                .is_ok()
        );
        assert!(s.commit_as(&Caller::new("human:alice"), &[], &policy_edit(OMITTED_ACTOR)).is_ok());
        assert!(
            s.commit_as(&Caller::new("human:owner"), &[], &put_kind_op("c:o", "comment", OMITTED_ACTOR))
                .is_ok()
        );
        assert!(
            s.commit_as(&Caller::new("agent:alice--w1"), &[], &put_kind_op("a:w1", "agent_doc", OMITTED_ACTOR))
                .is_ok()
        );

        // Warm bundle cache after policy_edit, then verify 0 store:meta reads for bob and w1.
        assert_eq!(authz.enforces_rbac(Some(cr)), Ok(true));
        meta_reads.set(0);
        let bob = read_ctx("human:bob", true, false);
        let w1 = read_ctx("agent:w1", false, false);
        assert_eq!(authz.allows_owner_only(&bob, Some(cr)), Ok(false));
        assert_eq!(authz.can_read_table(&bob, "notes", Some(cr)), Ok(false));
        assert_eq!(authz.can_read_node(&bob, &pub_n, Some(cr)), Ok(true));
        assert_eq!(authz.can_read_table(&w1, "notes", Some(cr)), Ok(true));
        assert_eq!(authz.can_read_table(&w1, "secrets", Some(cr)), Ok(false));
        assert_eq!(meta_reads.get(), 0, "human:bob and agent:w1 must issue 0 store:meta reads");
        assert_eq!(authz.allows_owner_only(&bob, None), Ok(false));
        assert_eq!(authz.can_read_table(&w1, "notes", None), Ok(true));
    }

    // Non-shared SingleUser { owner: "agent:bot" } keeps agent:bot as Owner (using owner.trim()).
    {
        let s = in_memory_store();
        put_policy(
            &s,
            &Caller::store(),
            POLICY_RBAC,
            tiered_rbac_doc(Some(json!({ "mode": "single_user", "owner": " agent:bot " })), false),
        )
        .unwrap();
        let authz = s.declarative_policy_read_authorizer().unwrap();
        let rf = |req: StoreRead| s.backend().read(req);
        assert_eq!(authz.can_read_table(&read_ctx("agent:bot", false, false), "secrets", Some(&rf)), Ok(true));
        assert!(
            s.commit_as(&Caller::new("agent:bot"), &[], &put_kind_op("o:bot", "owner_doc", OMITTED_ACTOR))
                .is_ok()
        );
    }
}

#[test]
fn static_multi_user_revokes_default_human_on_shared_and_keeps_legacy_non_shared() {
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{CommitPrivilege, StoreReadFn};
    use std::cell::Cell;

    let make_tenancy = |listed: &str, role: &str| -> serde_json::Value {
        if role == "owner" {
            json!({
                "mode": "multi_user",
                "owners": [listed, "human:alice"],
                "members": { "human:member": "member" }
            })
        } else {
            json!({
                "mode": "multi_user",
                "owners": ["human:alice"],
                "members": {
                    listed: role,
                    "human:member": "member"
                }
            })
        }
    };

    // 1. Shared store (store:meta multi_user: true and/or ctx.multi_user = true) revokes
    //    human:owner, human:OWNER, and agent:owner--lead across all 4 roles and both roster modes.
    for with_empty_members in [false, true] {
        for listed in ["human:owner", "human:OWNER"] {
            for role in ["owner", "admin", "member", "guest"] {
                for (set_meta, ctx_mu) in [(true, false), (false, true), (true, true)] {
                    let s = in_memory_store();
                    if with_empty_members {
                        ensure_members_table(&s);
                    }
                    if set_meta {
                        put_node_as_store(
                            &s,
                            STORE_META_NODE_ID,
                            &["meta"],
                            STORE_PRINCIPAL,
                            json!({ "multi_user": true }),
                        );
                    }
                    let pub_n = put_node_as_store(&s, "doc:pub", &["public"], STORE_PRINCIPAL, json!({}));
                    put_policy(
                        &s,
                        &Caller::store(),
                        POLICY_RBAC,
                        tiered_rbac_doc(Some(make_tenancy(listed, role)), with_empty_members),
                    )
                    .unwrap();
                    let eng = s.policy_engine().unwrap();
                    let authz = eng.read_authorizer();
                    let meta_reads = Cell::new(0usize);
                    let count_rf = |req: StoreRead| {
                        if matches!(&req, StoreRead::Node { id } if id == STORE_META_NODE_ID) {
                            meta_reads.set(meta_reads.get() + 1);
                        }
                        s.backend().read(req)
                    };
                    let cr: &StoreReadFn<'_> = &count_rf;
                    let lbl = format!(
                        "members={with_empty_members} listed={listed} role={role} meta={set_meta} ctx_mu={ctx_mu}"
                    );

                    for (p, is_h) in [
                        ("human:owner", true),
                        ("human:OWNER", true),
                        ("HUMAN:Owner", false),
                        ("agent:owner--lead", false),
                    ] {
                        let c = read_ctx(p, is_h, ctx_mu);
                        assert_eq!(authz.allows_owner_only(&c, Some(cr)), Ok(false), "{lbl}/{p} oo");
                        assert_eq!(authz.can_read_node(&c, &pub_n, Some(cr)), Ok(false), "{lbl}/{p} pub");
                        assert_eq!(authz.can_read_table(&c, "notes", Some(cr)), Ok(false), "{lbl}/{p} notes");
                        let res = validate_commit_direct(
                            &eng,
                            s.backend().clone(),
                            p,
                            ctx_mu,
                            CommitPrivilege::Owner,
                            &put_kind_op("c:1", "comment", p),
                        );
                        assert!(
                            matches!(res, Err(CommitError::PermissionDenied(ref m)) if m.contains("revoked")),
                            "{lbl}/{p} commit: {res:?}"
                        );
                    }

                    // Non-default callers keep 0 store:meta reads on reads.
                    meta_reads.set(0);
                    assert_eq!(authz.allows_owner_only(&read_ctx("human:alice", true, ctx_mu), Some(cr)), Ok(true));
                    assert_eq!(
                        authz.can_read_table(&read_ctx("human:member", true, ctx_mu), "notes", Some(cr)),
                        Ok(true)
                    );
                    assert_eq!(
                        authz.can_read_table(&read_ctx("human:untagged", true, ctx_mu), "notes", Some(cr)),
                        Ok(false)
                    );
                    assert_eq!(meta_reads.get(), 0, "{lbl} non-default meta reads");

                    if !ctx_mu {
                        let meta_err_rf = |req: StoreRead| match req {
                            StoreRead::Node { ref id } if id == STORE_META_NODE_ID => Err("meta err".into()),
                            other => s.backend().read(other),
                        };
                        let err_r: &StoreReadFn<'_> = &meta_err_rf;
                        for (p, is_h) in [
                            ("human:owner", true),
                            ("human:OWNER", true),
                            ("HUMAN:Owner", false),
                            ("agent:owner--lead", false),
                        ] {
                            let c = read_ctx(p, is_h, false);
                            assert!(authz.can_read_node(&c, &pub_n, None).is_err(), "{lbl}/{p} None");
                            assert!(authz.can_read_node(&c, &pub_n, Some(err_r)).is_err(), "{lbl}/{p} Err");
                            let (cres, _) = validate_commit_ctx_with_state(
                                &eng,
                                s.backend().clone(),
                                &make_validate_ctx(p, false, CommitPrivilege::None, None, None),
                                &put_kind_op("c:err", "comment", p),
                                |k| (k == "node:store:meta").then(|| Err("meta err".into())),
                            );
                            assert!(matches!(cres, Err(CommitError::Backend(_))), "{lbl}/{p} commit err: {cres:?}");
                        }
                    }
                }
            }
        }
    }

    // 2. Legacy non-shared (!multi_user, no store:meta) static owners = ["human:owner"] stays
    //    allowed for human:owner and agent:owner--lead, and non-default callers issue 0 meta reads.
    for with_empty_members in [false, true] {
        let s = in_memory_store();
        if with_empty_members {
            ensure_members_table(&s);
        }
        put_policy(
            &s,
            &Caller::store(),
            POLICY_RBAC,
            tiered_rbac_doc(
                Some(json!({
                    "mode": "multi_user",
                    "owners": ["human:owner", "human:alice"],
                    "members": { "human:member": "member" }
                })),
                with_empty_members,
            ),
        )
        .unwrap();
        let authz = s.declarative_policy_read_authorizer().unwrap();
        let meta_reads = Cell::new(0usize);
        let count_rf = |req: StoreRead| {
            if matches!(&req, StoreRead::Node { id } if id == STORE_META_NODE_ID) {
                meta_reads.set(meta_reads.get() + 1);
            }
            s.backend().read(req)
        };
        let cr: &StoreReadFn<'_> = &count_rf;

        assert_eq!(authz.allows_owner_only(&read_ctx("human:owner", true, false), Some(cr)), Ok(true));
        assert_eq!(authz.can_read_table(&read_ctx("agent:owner--lead", false, false), "notes", Some(cr)), Ok(true));
        assert!(
            s.commit_as(&Caller::new("human:owner"), &[], &put_kind_op("o:leg", "owner_doc", OMITTED_ACTOR))
                .is_ok(),
            "legacy human:owner strict-first commit (members={with_empty_members})"
        );
        assert!(
            s.commit_as(
                &Caller::new("agent:owner--lead"),
                &[],
                &put_kind_op("a:leg", "agent_doc", OMITTED_ACTOR),
            )
            .is_ok(),
            "legacy agent:owner--lead commit (members={with_empty_members})"
        );

        meta_reads.set(0);
        assert_eq!(authz.allows_owner_only(&read_ctx("human:alice", true, false), Some(cr)), Ok(true));
        assert_eq!(authz.can_read_table(&read_ctx("human:member", true, false), "notes", Some(cr)), Ok(true));
        assert_eq!(authz.can_read_table(&read_ctx("human:untagged", true, false), "notes", Some(cr)), Ok(false));
        assert_eq!(meta_reads.get(), 0, "non-default callers must issue 0 store:meta reads");
        if !with_empty_members {
            assert_eq!(authz.allows_owner_only(&read_ctx("human:alice", true, false), None), Ok(true));
            assert_eq!(authz.can_read_table(&read_ctx("human:member", true, false), "notes", None), Ok(true));
            assert_eq!(authz.can_read_table(&read_ctx("human:untagged", true, false), "notes", None), Ok(false));
        }
    }
}

#[test]
fn disabled_rbac_ignored_in_commit_eval_and_provenance_clamped_downward() {
    use impromptu_store::{CommitPrivilege, DeclarativePolicyEngine};

    // 1. Disabled policy:rbac must not elevate human:alice on multi_user or scan
    //    members_table / elevations_table (or elevations_node_prefix).
    let table_rules = json!({
        "tables": {
            "items": {
                "caller_col": "author",
                "reject_untrusted_provenance": true
            }
        }
    });
    let spoof_op = [tbl_put(
        "items",
        "i:1",
        &[
            ("id", SqlVal::Text("i:1".into())),
            ("author", SqlVal::Text("human:bob".into())),
        ],
    )];
    let self_op = [tbl_put(
        "items",
        "i:2",
        &[
            ("id", SqlVal::Text("i:2".into())),
            ("author", SqlVal::Text("human:alice".into())),
        ],
    )];

    {
        let s = in_memory_store();
        ensure_members_table(&s);
        put_member_row(&s, "human:alice", "owner", "active");
        ensure_table(&s, "elevations", "id", &[("id", ColType::Text), ("principal", ColType::Text)]);
        ensure_table(&s, "items", "id", &[("id", ColType::Text), ("author", ColType::Text)]);
        put_policy(
            &s,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": false,
                "tenancy": { "mode": "multi_user", "owners": ["human:alice"] },
                "members_table": "store_members",
                "elevations_table": "elevations",
                "elevations_node_prefix": "elev:",
                "revoked_tags": ["disabled"]
            }),
        )
        .unwrap();
        put_policy(&s, &Caller::store(), POLICY_TABLE_RULES, table_rules.clone()).unwrap();
        let eng = Arc::new(DeclarativePolicyEngine::new());

        let (res, keys) = validate_commit_ctx_with_state(
            &eng,
            s.backend().clone(),
            &make_validate_ctx("human:alice", true, CommitPrivilege::None, None, None),
            &spoof_op,
            |_| None,
        );
        assert!(
            matches!(res, Err(CommitError::PermissionDenied(ref m)) if m.contains("caller 'human:alice'")),
            "disabled rbac must not elevate human:alice to Owner: {res:?}"
        );
        assert!(
            !keys.iter().any(|k| {
                k.starts_with("table:store_members")
                    || k.starts_with("table:elevations")
                    || k == "nodes?tag=elevation"
                    || k == "node:human:alice"
            }),
            "disabled rbac must not scan roster, elevations, or actor node: {keys:?}"
        );
        // Self-authored row still succeeds as Member.
        let (ok_self, _) = validate_commit_ctx_with_state(
            &eng,
            s.backend().clone(),
            &make_validate_ctx("human:alice", true, CommitPrivilege::None, None, None),
            &self_op,
            |_| None,
        );
        assert!(ok_self.is_ok(), "self row: {ok_self:?}");
    }

    // 2. Disabled policy:rbac with SingleUser { owner: "human:bob" } must not demote
    //    human:alice on a non-shared (!multi_user) store.
    {
        let s = in_memory_store();
        ensure_table(&s, "items", "id", &[("id", ColType::Text), ("author", ColType::Text)]);
        put_policy(
            &s,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": false,
                "tenancy": { "mode": "single_user", "owner": "human:bob" },
                "members_table": "store_members",
                "elevations_table": "elevations"
            }),
        )
        .unwrap();
        put_policy(&s, &Caller::store(), POLICY_TABLE_RULES, table_rules.clone()).unwrap();
        let eng = Arc::new(DeclarativePolicyEngine::new());

        let (res, keys) = validate_commit_ctx_with_state(
            &eng,
            s.backend().clone(),
            &make_validate_ctx("human:alice", false, CommitPrivilege::Owner, None, None),
            &spoof_op,
            |_| None,
        );
        assert!(res.is_ok(), "disabled SingleUser rbac must not demote human:alice: {res:?}");
        // Unprivileged `human:alice` (`CommitPrivilege::None`) is never auto-promoted to Owner.
        let (unpriv, _) = validate_commit_ctx_with_state(
            &eng,
            s.backend().clone(),
            &make_validate_ctx("human:alice", false, CommitPrivilege::None, None, None),
            &spoof_op,
            |_| None,
        );
        assert!(matches!(unpriv, Err(CommitError::PermissionDenied(_))), "{unpriv:?}");
        // Only the O(1) effective-tenancy limit=1 probe is allowed; no full roster scan,
        // point lookup, or elevations scan may run for a disabled policy:rbac doc.
        assert!(
            !keys.iter().any(|k| {
                (k.starts_with("table:store_members") && k != "table:store_members?limit=1")
                    || k.starts_with("table:elevations")
            }),
            "disabled rbac must not scan tables on SingleUser: {keys:?}"
        );
    }

    // 3. Direct validate downward-clamps auth.provenance and meta.provenance via min.
    {
        let s = in_memory_store();
        ensure_table(&s, "items", "id", &[("id", ColType::Text), ("author", ColType::Text)]);
        put_policy(
            &s,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": true,
                "tenancy": { "mode": "multi_user", "owners": ["human:alice"] },
                "reject_untrusted_writes": true,
                "enforce_scope_acls": false
            }),
        )
        .unwrap();
        put_policy(&s, &Caller::store(), POLICY_TABLE_RULES, table_rules).unwrap();
        put_policy(
            &s,
            &Caller::store(),
            POLICY_TAG_RULES,
            json!({
                "rules": [{
                    "prefix": "ping:",
                    "provenance_min_for_human_target": "directive",
                    "allow_self_human_target": false
                }]
            }),
        )
        .unwrap();
        put_policy(
            &s,
            &Caller::store(),
            POLICY_NODE_RULES,
            json!({
                "rules": [{
                    "selector": { "kinds": ["req_blocked"] },
                    "reject_provenance": ["request"]
                }]
            }),
        )
        .unwrap();
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let note_op = put_kind_op("n:1", "note", "human:alice");
        let policy_op = [CommitOp::PutNode {
            id: Some(POLICY_EDGE_RULES.to_string()),
            tags: vec!["policy".to_string()],
            owner: "human:alice".to_string(),
            body: json!({ "rules": {} }),
        }];
        let ping_op = [CommitOp::PutNode {
            id: Some("n:ping".to_string()),
            tags: vec!["note".to_string(), "ping:human:bob".to_string()],
            owner: "human:alice".to_string(),
            body: json!({}),
        }];
        let req_blocked_op = put_kind_op("n:rb", "req_blocked", "human:alice");

        let run = |ap, mp, ops: &[CommitOp]| {
            validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &make_validate_ctx("human:alice", true, CommitPrivilege::Owner, ap, mp),
                ops,
                |_| None,
            )
            .0
        };

        // UntrustedData in either auth or meta clamps to UntrustedData and denies writes + policy edits.
        for (ap, mp) in [
            (Some(CommitProvenance::Directive), Some(CommitProvenance::UntrustedData)),
            (Some(CommitProvenance::UntrustedData), Some(CommitProvenance::Directive)),
            (Some(CommitProvenance::Request), Some(CommitProvenance::UntrustedData)),
            (Some(CommitProvenance::UntrustedData), Some(CommitProvenance::Request)),
        ] {
            let nr = run(ap, mp, &note_op);
            assert!(matches!(nr, Err(CommitError::PermissionDenied(_))), "({ap:?}, {mp:?}) note: {nr:?}");
            let tr = run(ap, mp, &self_op);
            assert!(matches!(tr, Err(CommitError::PermissionDenied(_))), "({ap:?}, {mp:?}) table: {tr:?}");
            let pr = run(ap, mp, &policy_op);
            assert!(
                matches!(pr, Err(CommitError::PermissionDenied(ref m)) if m.contains("cannot modify policy node")),
                "({ap:?}, {mp:?}) policy: {pr:?}"
            );
        }

        // Also check policy edit denial with no policy:rbac loaded (exercises
        // resolve_effective_privilege directly), while Directive/Directive succeeds.
        let bare = in_memory_store();
        let bare_eng = Arc::new(DeclarativePolicyEngine::new());
        for (ap, mp) in [
            (Some(CommitProvenance::Directive), Some(CommitProvenance::UntrustedData)),
            (Some(CommitProvenance::UntrustedData), Some(CommitProvenance::Directive)),
        ] {
            let (pr, _) = validate_commit_ctx_with_state(
                &bare_eng,
                bare.backend().clone(),
                &make_validate_ctx("human:alice", false, CommitPrivilege::Owner, ap, mp),
                &policy_op,
                |_| None,
            );
            assert!(
                matches!(pr, Err(CommitError::PermissionDenied(ref m)) if m.contains("cannot modify policy node")),
                "bare ({ap:?}, {mp:?}) policy: {pr:?}"
            );
        }
        let (bare_ok, _) = validate_commit_ctx_with_state(
            &bare_eng,
            bare.backend().clone(),
            &make_validate_ctx(
                "human:alice",
                false,
                CommitPrivilege::Owner,
                Some(CommitProvenance::Directive),
                Some(CommitProvenance::Directive),
            ),
            &policy_op,
            |_| None,
        );
        assert!(bare_ok.is_ok(), "bare Directive policy: {bare_ok:?}");

        // (Directive, Request) and (Request, Directive) clamp to Request (not Directive, not UntrustedData).
        for (ap, mp) in [
            (Some(CommitProvenance::Directive), Some(CommitProvenance::Request)),
            (Some(CommitProvenance::Request), Some(CommitProvenance::Directive)),
        ] {
            assert!(run(ap, mp, &note_op).is_ok(), "({ap:?}, {mp:?}) note allowed as Request");
            assert!(run(ap, mp, &self_op).is_ok(), "({ap:?}, {mp:?}) table allowed as Request");
            let ping = run(ap, mp, &ping_op);
            assert!(
                matches!(ping, Err(CommitError::PermissionDenied(ref m)) if m.contains("lacks provenance Directive")),
                "({ap:?}, {mp:?}) ping: {ping:?}"
            );
            let rb = run(ap, mp, &req_blocked_op);
            assert!(
                matches!(rb, Err(CommitError::PermissionDenied(ref m)) if m.contains("provenance 'Request'")),
                "({ap:?}, {mp:?}) req_blocked: {rb:?}"
            );
        }

        // (Directive, Directive), (Directive, None), and (None, Directive) stay Directive.
        for (ap, mp) in [
            (Some(CommitProvenance::Directive), Some(CommitProvenance::Directive)),
            (Some(CommitProvenance::Directive), None),
            (None, Some(CommitProvenance::Directive)),
        ] {
            let ping = run(ap, mp, &ping_op);
            assert!(ping.is_ok(), "({ap:?}, {mp:?}) ping: {ping:?}");
            let rb = run(ap, mp, &req_blocked_op);
            assert!(rb.is_ok(), "({ap:?}, {mp:?}) req_blocked: {rb:?}");
            let pr = run(ap, mp, &policy_op);
            assert!(pr.is_ok(), "({ap:?}, {mp:?}) policy: {pr:?}");
        }
    }
}

#[test]
fn raw_unnormalized_revoked_and_guest_tags_match_ci_without_promoting_roles() {
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{CommitPrivilege, DeclarativePolicyEngine, StoreReadFn};

    // 1. Padded/mixed-case " CUSTOM:BAN " in rbac.revoked_tags, raw node tags, or both
    //    revokes on both read and commit (including owned-agent controller revocation).
    for (cfg_tag, node_tag) in [
        ("custom:ban", " CUSTOM:BAN "),
        (" CUSTOM:BAN ", "custom:ban"),
        (" CUSTOM:BAN ", " Custom:Ban "),
    ] {
        let s = in_memory_store();
        put_node_as_store(&s, STORE_META_NODE_ID, &["meta"], STORE_PRINCIPAL, json!({ "multi_user": true }));
        let pub_n = put_node_as_store(&s, "doc:pub", &["public"], STORE_PRINCIPAL, json!({}));
        let mut doc = tiered_rbac_doc(
            Some(json!({ "mode": "multi_user", "owners": ["human:alice"] })),
            false,
        );
        doc["revoked_tags"] = json!([cfg_tag]);
        put_policy(&s, &Caller::store(), POLICY_RBAC, doc).unwrap();
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let authz = eng.read_authorizer();

        let raw_alice = make_raw_node("human:alice", &["role:owner", node_tag]);
        let raw_alice_json = serde_json::to_value(&raw_alice).unwrap();
        let rf = |req: StoreRead| match req {
            StoreRead::Node { ref id } if id == "human:alice" => {
                Ok(StoreReadResult::Node(Some(raw_alice.clone())))
            }
            other => s.backend().read(other),
        };
        let r: &StoreReadFn<'_> = &rf;
        let lbl = format!("cfg={cfg_tag:?} node={node_tag:?}");

        for (p, is_h) in [("human:alice", true), ("agent:alice--w1", false)] {
            let c = read_ctx(p, is_h, true);
            assert_eq!(authz.allows_owner_only(&c, Some(r)), Ok(false), "{lbl}/{p} oo");
            assert_eq!(authz.can_read_node(&c, &pub_n, Some(r)), Ok(false), "{lbl}/{p} pub");
            let val = raw_alice_json.clone();
            let (res, _) = validate_commit_with_state(
                &eng,
                s.backend().clone(),
                p,
                CommitPrivilege::Owner,
                &put_kind_op("c:1", "comment", p),
                move |k| (k == "node:human:alice").then(|| Ok(Some(val.clone()))),
            );
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(ref m)) if m.contains("revoked")),
                "{lbl}/{p} commit: {res:?}"
            );
        }
    }

    // 2. role_from_human_node (tenancy: None, multi_user: true): raw " ROLE:GUEST " alongside
    //    "role:member" yields Guest on read and commit; raw " ROLE:ADMIN " is NOT promoted to
    //    Admin (nor does it override " ROLE:GUEST "); exact "role:admin" stays Admin.
    let raw_nodes: Arc<BTreeMap<String, impromptu_store::Node>> = Arc::new(BTreeMap::from([
        ("human:both".into(), make_raw_node("human:both", &[" ROLE:GUEST ", "role:member"])),
        ("human:rawadmin".into(), make_raw_node("human:rawadmin", &[" ROLE:ADMIN "])),
        (
            "human:rawadminguest".into(),
            make_raw_node("human:rawadminguest", &[" ROLE:ADMIN ", " ROLE:GUEST "]),
        ),
        ("human:rawmember".into(), make_raw_node("human:rawmember", &[" ROLE:MEMBER "])),
        ("human:exactadmin".into(), make_raw_node("human:exactadmin", &["role:admin", " ROLE:GUEST "])),
        ("human:exactmember".into(), make_raw_node("human:exactmember", &["role:member"])),
    ]));

    {
        let s = in_memory_store();
        put_node_as_store(&s, STORE_META_NODE_ID, &["meta"], STORE_PRINCIPAL, json!({ "multi_user": true }));
        let pub_n = put_node_as_store(&s, "doc:pub", &["public"], STORE_PRINCIPAL, json!({}));
        let member_n = put_node_as_store(&s, "doc:member", &["member_doc"], STORE_PRINCIPAL, json!({}));
        let admin_n = put_node_as_store(&s, "doc:admin", &["admin_doc"], STORE_PRINCIPAL, json!({}));
        put_policy(&s, &Caller::store(), POLICY_RBAC, tiered_rbac_doc(None, false)).unwrap();
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let authz = eng.read_authorizer();
        let rf = |req: StoreRead| match req {
            StoreRead::Node { ref id } if raw_nodes.contains_key(id) => {
                Ok(StoreReadResult::Node(raw_nodes.get(id).cloned()))
            }
            other => s.backend().read(other),
        };
        let r: &StoreReadFn<'_> = &rf;
        let commit_as_raw = |p: &str, kind: &str| {
            let map = Arc::clone(&raw_nodes);
            validate_commit_with_state(
                &eng,
                s.backend().clone(),
                p,
                CommitPrivilege::None,
                &put_kind_op("x:1", kind, p),
                move |k| {
                    k.strip_prefix("node:")
                        .and_then(|id| map.get(id))
                        .map(|n| Ok(Some(serde_json::to_value(n).unwrap())))
                },
            )
            .0
        };

        for gp in ["human:both", "human:rawadminguest"] {
            let c = read_ctx(gp, true, true);
            assert_eq!(authz.can_read_node(&c, &pub_n, Some(r)), Ok(true), "{gp} pub");
            assert_eq!(authz.can_read_node(&c, &member_n, Some(r)), Ok(false), "{gp} member");
            assert_eq!(authz.can_read_table(&c, "notes", Some(r)), Ok(false), "{gp} notes");
            assert!(commit_as_raw(gp, "comment").is_ok(), "{gp} comment");
            assert!(matches!(commit_as_raw(gp, "member_doc"), Err(CommitError::PermissionDenied(_))), "{gp} member_doc");
        }
        // Owned agent of human:both is revoked because controller resolves to Guest.
        assert_eq!(authz.can_read_node(&read_ctx("agent:both--w1", false, true), &pub_n, Some(r)), Ok(false));
        assert!(matches!(
            commit_as_raw("agent:both--w1", "comment"),
            Err(CommitError::PermissionDenied(_))
        ));

        // Raw " ROLE:ADMIN " is NOT promoted to Admin (falls back to untagged Member).
        let ra = read_ctx("human:rawadmin", true, true);
        assert_eq!(authz.can_read_node(&ra, &admin_n, Some(r)), Ok(false));
        assert_eq!(authz.can_read_node(&ra, &member_n, Some(r)), Ok(true));
        assert!(matches!(commit_as_raw("human:rawadmin", "admin_doc"), Err(CommitError::PermissionDenied(_))));
        assert!(commit_as_raw("human:rawadmin", "member_doc").is_ok());

        // Exact "role:admin" retains Admin precedence over guest tag.
        let ea = read_ctx("human:exactadmin", true, true);
        assert_eq!(authz.can_read_node(&ea, &admin_n, Some(r)), Ok(true));
        assert!(commit_as_raw("human:exactadmin", "admin_doc").is_ok());

        // Non-canonical-prefix "HUMAN:Owner" (is_human = false) is also probed and revoked
        // under tenancy: None on store:meta multi_user: true.
        let mixed_def = read_ctx("HUMAN:Owner", false, false);
        assert_eq!(authz.can_read_node(&mixed_def, &pub_n, Some(r)), Ok(false));
        assert!(authz.can_read_node(&mixed_def, &pub_n, None).is_err());
    }

    // 3. Baseline (unseeded and disabled policy:rbac) on empty-roster MultiUser: raw
    //    " ROLE:GUEST " denies member & owned-agent controller access, and raw
    //    " ROLE:ADMIN " / " ROLE:MEMBER " are NOT promoted.
    for disabled_doc in [false, true] {
        let s = new_baseline_store(disabled_doc);
        s.set_multi_user(true).unwrap();
        let policy_node = put_node_as_store(&s, "policy:app.setting", &["policy"], STORE_PRINCIPAL, json!({}));
        let authz = s.declarative_policy_read_authorizer().unwrap();
        let rf = |req: StoreRead| match req {
            StoreRead::Node { ref id } if raw_nodes.contains_key(id) => {
                Ok(StoreReadResult::Node(raw_nodes.get(id).cloned()))
            }
            other => s.backend().read(other),
        };
        let r: &StoreReadFn<'_> = &rf;

        for (p, is_h, expected) in [
            ("human:both", true, false),
            ("agent:both--w1", false, false),
            ("human:rawadmin", true, false),
            ("agent:rawadmin--w1", false, false),
            ("human:rawadminguest", true, false),
            ("human:rawmember", true, false),
            ("agent:rawmember--w1", false, false),
            ("human:exactadmin", true, true),
            ("human:exactmember", true, true),
            ("agent:exactmember--w1", false, true),
        ] {
            assert_baseline_restricted_surface(
                authz.as_ref(),
                &read_ctx(p, is_h, false),
                &policy_node,
                r,
                expected,
                &format!("disabled={disabled_doc}/{p}"),
            );
        }
    }
}

#[test]
fn populated_members_table_demotes_unlisted_non_human_single_user_owner() {
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{CommitPrivilege, DeclarativePolicyEngine, StoreReadFn};
    use std::cell::Cell;

    let setup = |tbl: &str, tenancy: serde_json::Value, populated: bool| {
        let s = in_memory_store();
        ensure_nullable_members_table(&s, tbl);
        if populated {
            put_row_in_table(&s, tbl, "human:carol", "owner", "active");
        }
        let owner_n = put_node_as_store(&s, "doc:owner", &["owner_doc"], STORE_PRINCIPAL, json!({}));
        let member_n = put_node_as_store(&s, "doc:member", &["member_doc"], STORE_PRINCIPAL, json!({}));
        let agent_n = put_node_as_store(&s, "doc:agent", &["agent_doc"], STORE_PRINCIPAL, json!({}));
        let mut doc = tiered_rbac_doc(Some(tenancy), false);
        doc["members_table"] = json!(tbl);
        put_policy(&s, &Caller::store(), POLICY_RBAC, doc).unwrap();
        (s, owner_n, member_n, agent_n)
    };

    // 1. Populated members_table (default and custom), no store:meta, ctx.multi_user = false:
    //    under uniform StoreRoster, `SingleUser { owner: "agent:bot" }` matches
    //    `MultiUser { owners: ["agent:bot"] }` (explicit static owner) while an
    //    unlisted `agent:other` stays Agent, with 0 store:meta reads.
    for tbl in ["store_members", "custom_members"] {
        let (s, owner_n, member_n, agent_n) =
            setup(tbl, json!({ "mode": "single_user", "owner": "agent:bot" }), true);
        let authz = s.declarative_policy_read_authorizer().unwrap();
        let meta_reads = Cell::new(0usize);
        let rf = |req: StoreRead| {
            if matches!(&req, StoreRead::Node { id } if id == STORE_META_NODE_ID) {
                meta_reads.set(meta_reads.get() + 1);
                return Err("store:meta must not be read when members_table is populated".into());
            }
            s.backend().read(req)
        };
        let r: &StoreReadFn<'_> = &rf;
        let bot = read_ctx("agent:bot", false, false);
        assert_eq!(authz.can_read_node(&bot, &owner_n, Some(r)), Ok(true), "{tbl} owner_n");
        assert_eq!(authz.can_read_node(&bot, &member_n, Some(r)), Ok(true), "{tbl} member_n");
        assert_eq!(authz.can_read_node(&bot, &agent_n, Some(r)), Ok(true), "{tbl} agent_n");
        assert_eq!(authz.can_read_table(&bot, "secrets", Some(r)), Ok(true), "{tbl} secrets");
        assert_eq!(authz.can_read_table(&bot, "notes", Some(r)), Ok(true), "{tbl} notes");
        let other = read_ctx("agent:other", false, false);
        assert_eq!(authz.can_read_node(&other, &owner_n, Some(r)), Ok(false), "{tbl} other owner_n");
        assert_eq!(authz.can_read_node(&other, &member_n, Some(r)), Ok(false), "{tbl} other member_n");
        assert_eq!(authz.can_read_node(&other, &agent_n, Some(r)), Ok(true), "{tbl} other agent_n");
        assert_eq!(authz.can_read_table(&other, "secrets", Some(r)), Ok(false), "{tbl} other secrets");
        assert_eq!(authz.can_read_table(&other, "notes", Some(r)), Ok(true), "{tbl} other notes");
        assert_eq!(meta_reads.get(), 0, "{tbl} read path must issue 0 store:meta reads");

        let eng = Arc::new(DeclarativePolicyEngine::new());
        let (ok_agent, keys) = validate_commit_ctx_with_state(
            &eng,
            s.backend().clone(),
            &make_validate_ctx("agent:other", false, CommitPrivilege::None, None, None),
            &put_kind_op("a:other", "agent_doc", "agent:other"),
            |_| None,
        );
        assert!(ok_agent.is_ok(), "{tbl} agent_doc: {ok_agent:?}");
        assert!(
            !keys.iter().any(|k| k == "node:store:meta"),
            "{tbl} commit path should skip store:meta when roster is populated: {keys:?}"
        );
        for (id, kind) in [("m:other", "member_doc"), ("o:other", "owner_doc")] {
            let res = validate_commit_direct(
                &eng,
                s.backend().clone(),
                "agent:other",
                false,
                CommitPrivilege::Owner,
                &put_kind_op(id, kind, "agent:other"),
            );
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(_))),
                "{tbl} direct {kind}: {res:?}"
            );
        }
        assert!(
            s.commit_as(
                &Caller::new("agent:other"),
                &[],
                &put_kind_op("a:e2e", "agent_doc", OMITTED_ACTOR),
            )
            .is_ok(),
            "{tbl} e2e agent_doc"
        );
        let e2e_owner = s.commit_as(
            &Caller::new("agent:other"),
            &[],
            &put_kind_op("o:e2e", "owner_doc", OMITTED_ACTOR),
        );
        assert!(
            matches!(e2e_owner, Err(CommitError::PermissionDenied(_))),
            "{tbl} e2e owner_doc: {e2e_owner:?}"
        );
    }

    // 2. Empty members_table + !multi_user keeps SingleUser { owner: "agent:bot" } as Owner.
    {
        let (s, owner_n, _, _) = setup(
            "store_members",
            json!({ "mode": "single_user", "owner": "agent:bot" }),
            false,
        );
        let authz = s.declarative_policy_read_authorizer().unwrap();
        let rf = |req: StoreRead| s.backend().read(req);
        let bot = read_ctx("agent:bot", false, false);
        assert_eq!(authz.can_read_node(&bot, &owner_n, Some(&rf)), Ok(true));
        assert_eq!(authz.can_read_table(&bot, "secrets", Some(&rf)), Ok(true));
        assert!(
            s.commit_as(
                &Caller::new("agent:bot"),
                &[],
                &put_kind_op("o:empty", "owner_doc", OMITTED_ACTOR),
            )
            .is_ok()
        );
    }

    // 3. Non-default static MultiUser { owners: ["agent:bootstrap"] } stays unchanged with a
    //    populated members_table (both ctx.multi_user = false and true).
    {
        let (s, owner_n, _, _) = setup(
            "store_members",
            json!({ "mode": "multi_user", "owners": ["agent:bootstrap"] }),
            true,
        );
        let authz = s.declarative_policy_read_authorizer().unwrap();
        let meta_reads = Cell::new(0usize);
        let rf = |req: StoreRead| {
            if matches!(&req, StoreRead::Node { id } if id == STORE_META_NODE_ID) {
                meta_reads.set(meta_reads.get() + 1);
            }
            s.backend().read(req)
        };
        let eng = Arc::new(DeclarativePolicyEngine::new());
        for ctx_mu in [false, true] {
            let boot = read_ctx("agent:bootstrap", false, ctx_mu);
            assert_eq!(authz.can_read_node(&boot, &owner_n, Some(&rf)), Ok(true), "mu={ctx_mu}");
            assert_eq!(authz.can_read_table(&boot, "secrets", Some(&rf)), Ok(true), "mu={ctx_mu}");
            assert!(
                validate_commit_direct(
                    &eng,
                    s.backend().clone(),
                    "agent:bootstrap",
                    ctx_mu,
                    CommitPrivilege::None,
                    &put_kind_op(&format!("o:boot-{ctx_mu}"), "owner_doc", "agent:bootstrap"),
                )
                .is_ok(),
                "mu={ctx_mu}"
            );
        }
        assert_eq!(meta_reads.get(), 0);
        assert!(
            s.commit_as(
                &Caller::new("agent:bootstrap"),
                &[],
                &put_kind_op("o:boot-e2e", "owner_doc", OMITTED_ACTOR),
            )
            .is_ok()
        );
    }
}

#[test]
fn owner_request_provenance_clamped_on_effective_multi_user() {
    use impromptu_store::{
        CommitAuthResolver, CommitCallerAuth, CommitPrivilege, DeclarativePolicyEngine,
        ProtectedWritesRules,
    };

    let make_store = || {
        let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
            human_only_tables: ["reaction_catalog".into()].into_iter().collect(),
            ..Default::default()
        });
        let s = in_memory_store().with_protected_writes(pw);
        ensure_table(&s, "reaction_catalog", "id", &[("id", ColType::Text)]);
        s
    };
    let policy_op = |owner: &str| {
        [CommitOp::PutNode {
            id: Some(POLICY_EDGE_RULES.to_string()),
            tags: vec!["policy".to_string()],
            owner: owner.to_string(),
            body: json!({ "rules": {} }),
        }]
    };
    let rc_op = |id: &str, actor: &str| {
        [CommitOp::TablePut {
            table: "reaction_catalog".into(),
            pk: SqlVal::Text(id.into()),
            values: BTreeMap::from([("id".into(), SqlVal::Text(id.into()))]),
            actor: actor.into(),
            silent: false,
        }]
    };
    let commit_prov = |s: &Store, who: &str, prov: Option<CommitProvenance>, ops: &[CommitOp]| {
        let handle = match prov {
            Some(p) => s.clone().with_commit_meta(CommitMeta {
                provenance: Some(p),
                ..CommitMeta::default()
            }),
            None => s.clone(),
        };
        handle.commit_as(&Caller::new(who), &[], ops)
    };
    let install_resolver = |s: &Store, multi_user: bool| {
        s.hooks()
            .unwrap()
            .mutate_context(move |ctx| {
                ctx.extensions.insert(CommitAuthResolver::new(move |_, p| {
                    let (privilege, provenance) = match p {
                        "human:alice" => (CommitPrivilege::Owner, Some(CommitProvenance::Directive)),
                        "human:bob" => (CommitPrivilege::Admin, Some(CommitProvenance::Request)),
                        _ => (CommitPrivilege::None, Some(CommitProvenance::UntrustedData)),
                    };
                    Ok(Some(CommitCallerAuth {
                        multi_user,
                        privilege,
                        provenance,
                        initiating_principal: Some(p.to_string()),
                    }))
                }));
                Ok(())
            })
            .unwrap();
    };
    let static_rbac = || {
        json!({
            "enabled": true,
            "enforce_scope_acls": false,
            "tenancy": {
                "mode": "multi_user",
                "owners": ["human:alice"],
                "members": { "human:bob": "admin" }
            }
        })
    };
    let req = Some(CommitProvenance::Request);
    let dir = Some(CommitProvenance::Directive);

    // 1. Enabled policy:rbac across all effective multi_user modes:
    //    - ctx_multi_user = true (no store:meta, no members_table)
    //    - store:meta multi_user = true (ctx_mu = false, strict-first and caller_auth = Some(false))
    //    - members_table-only populated (store_members and custom_members; ctx_mu = false, no store:meta)
    for (label, set_meta, members_tbl, ctx_mu, resolver_mu) in [
        ("ctx_mu", false, None, true, Some(true)),
        ("meta_strict_first", true, None, false, None),
        ("meta_resolver_false", true, None, false, Some(false)),
        ("store_members_only", false, Some("store_members"), false, None),
        ("store_members_resolver_false", false, Some("store_members"), false, Some(false)),
        ("custom_members_only", false, Some("custom_members"), false, None),
    ] {
        let s = make_store();
        if set_meta {
            s.set_multi_user(true).unwrap();
        }
        let rbac = if let Some(tbl) = members_tbl {
            ensure_nullable_members_table(&s, tbl);
            put_row_in_table(&s, tbl, "human:alice", "owner", "active");
            put_row_in_table(&s, tbl, "human:bob", "admin", "active");
            json!({
                "enabled": true,
                "enforce_scope_acls": false,
                "members_table": tbl,
                "tenancy": { "mode": "single_user", "owner": "human:alice" }
            })
        } else {
            static_rbac()
        };
        put_policy(&s, &Caller::store(), POLICY_RBAC, rbac).unwrap();
        if let Some(rmu) = resolver_mu {
            install_resolver(&s, rmu);
        }

        // Direct validate_async: Owner + Request (incl. clamped Directive+Request) denied on policy:*.
        let eng = Arc::new(DeclarativePolicyEngine::new());
        for (ap, mp) in [(req, None), (None, req), (dir, req), (req, dir)] {
            let (res, _) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &make_validate_ctx("human:alice", ctx_mu, CommitPrivilege::Owner, ap, mp),
                &policy_op("human:alice"),
                |_| None,
            );
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(ref m)) if m.contains("cannot modify policy node")),
                "{label} direct ({ap:?}, {mp:?}): {res:?}"
            );
        }
        for (ap, mp) in [(dir, None), (None, dir), (None, None)] {
            let (res, _) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &make_validate_ctx("human:alice", ctx_mu, CommitPrivilege::Owner, ap, mp),
                &policy_op("human:alice"),
                |_| None,
            );
            assert!(res.is_ok(), "{label} direct allow ({ap:?}, {mp:?}): {res:?}");
        }

        // ProtectedWrites store.commit_as / with_commit_meta:
        // Owner + Request gets (false, false) -> denied on both policy:* and admin-scoped reaction_catalog.
        let p_err = commit_prov(&s, "human:alice", req, &policy_op(OMITTED_ACTOR));
        assert!(
            matches!(p_err, Err(CommitError::PermissionDenied(_))),
            "{label} owner+req policy: {p_err:?}"
        );
        let rc_err = commit_prov(&s, "human:alice", req, &rc_op("rc:alice-req", "human:alice"));
        assert!(
            matches!(rc_err, Err(CommitError::PermissionDenied(ref m)) if m.contains("reaction_catalog")),
            "{label} owner+req reaction_catalog: {rc_err:?}"
        );

        // Admin + Request retains (false, true) -> denied on policy:*, allowed on reaction_catalog.
        let admin_p = commit_prov(&s, "human:bob", req, &policy_op(OMITTED_ACTOR));
        assert!(
            matches!(admin_p, Err(CommitError::PermissionDenied(_))),
            "{label} admin+req policy: {admin_p:?}"
        );
        let admin_rc = commit_prov(&s, "human:bob", req, &rc_op("rc:bob-req", "human:bob"));
        assert!(admin_rc.is_ok(), "{label} admin+req reaction_catalog: {admin_rc:?}");

        // Owner + Directive and Owner + None pass both policy:* and reaction_catalog.
        for (tag, prov) in [("dir", dir), ("none", None)] {
            let p_ok = commit_prov(&s, "human:alice", prov, &policy_op(OMITTED_ACTOR));
            assert!(p_ok.is_ok(), "{label} owner+{tag} policy: {p_ok:?}");
            let rc_ok = commit_prov(
                &s,
                "human:alice",
                prov,
                &rc_op(&format!("rc:alice-{tag}"), "human:alice"),
            );
            assert!(rc_ok.is_ok(), "{label} owner+{tag} reaction_catalog: {rc_ok:?}");
        }
    }

    // 2. No policy:rbac (and disabled policy:rbac) with ctx_multi_user = true.
    for disabled in [false, true] {
        let s = make_store();
        if disabled {
            put_policy(&s, &Caller::store(), POLICY_RBAC, json!({ "enabled": false })).unwrap();
        }
        let eng = Arc::new(DeclarativePolicyEngine::new());
        for (ap, mp) in [(req, None), (None, req), (dir, req), (req, dir)] {
            let (res, _) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &make_validate_ctx("human:alice", true, CommitPrivilege::Owner, ap, mp),
                &policy_op("human:alice"),
                |_| None,
            );
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(ref m)) if m.contains("cannot modify policy node")),
                "no-rbac disabled={disabled} direct ({ap:?}, {mp:?}): {res:?}"
            );
        }
        for (ap, mp) in [(dir, None), (None, None)] {
            let (res, _) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &make_validate_ctx("human:alice", true, CommitPrivilege::Owner, ap, mp),
                &policy_op("human:alice"),
                |_| None,
            );
            assert!(res.is_ok(), "no-rbac disabled={disabled} direct ({ap:?}, {mp:?}): {res:?}");
        }
        // Admin + Request still denied on policy:* directly.
        let (admin_dir, _) = validate_commit_ctx_with_state(
            &eng,
            s.backend().clone(),
            &make_validate_ctx("human:bob", true, CommitPrivilege::Admin, req, None),
            &policy_op("human:bob"),
            |_| None,
        );
        assert!(matches!(admin_dir, Err(CommitError::PermissionDenied(_))));

        install_resolver(&s, true);
        assert!(matches!(
            commit_prov(&s, "human:alice", req, &policy_op(OMITTED_ACTOR)),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            commit_prov(&s, "human:alice", req, &rc_op("rc:a-req", "human:alice")),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            commit_prov(&s, "human:bob", req, &policy_op(OMITTED_ACTOR)),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(
            commit_prov(&s, "human:bob", req, &rc_op("rc:b-req", "human:bob")).is_ok(),
            "no-rbac disabled={disabled} admin+req reaction_catalog"
        );
        for (tag, prov) in [("dir", dir), ("none", None)] {
            assert!(commit_prov(&s, "human:alice", prov, &policy_op(OMITTED_ACTOR)).is_ok());
            assert!(
                commit_prov(&s, "human:alice", prov, &rc_op(&format!("rc:a-{tag}"), "human:alice"))
                    .is_ok()
            );
        }
    }

    // 3. !multi_user SingleUser Owner + Request still succeeds via strict-first retry
    //    (both enabled policy:rbac and no policy:rbac) and on direct validate_async.
    for with_rbac in [false, true] {
        let s = make_store();
        if with_rbac {
            put_policy(
                &s,
                &Caller::store(),
                POLICY_RBAC,
                json!({
                    "enabled": true,
                    "enforce_scope_acls": false,
                    "tenancy": { "mode": "single_user", "owner": "human:alice" }
                }),
            )
            .unwrap();
        }
        let eng = Arc::new(DeclarativePolicyEngine::new());
        // Owner + Request provenance is clamped uniformly for all N (ADR 0001).
        let (direct_req, _) = validate_commit_ctx_with_state(
            &eng,
            s.backend().clone(),
            &make_validate_ctx("human:alice", false, CommitPrivilege::Owner, req, None),
            &policy_op("human:alice"),
            |_| None,
        );
        assert!(
            matches!(direct_req, Err(CommitError::PermissionDenied(_))),
            "single-user rbac={with_rbac} direct req: {direct_req:?}"
        );
        let p_req = commit_prov(&s, "human:alice", req, &policy_op(OMITTED_ACTOR));
        assert!(
            matches!(p_req, Err(CommitError::PermissionDenied(_))),
            "single-user rbac={with_rbac} policy req: {p_req:?}"
        );
        let (direct_dir, _) = validate_commit_ctx_with_state(
            &eng,
            s.backend().clone(),
            &make_validate_ctx("human:alice", false, CommitPrivilege::Owner, dir, None),
            &policy_op("human:alice"),
            |_| None,
        );
        assert!(direct_dir.is_ok(), "single-user rbac={with_rbac} direct dir: {direct_dir:?}");
        let p_ok = commit_prov(&s, "human:alice", dir, &policy_op(OMITTED_ACTOR));
        assert!(p_ok.is_ok(), "single-user rbac={with_rbac} policy dir: {p_ok:?}");
        let rc_ok = commit_prov(&s, "human:alice", dir, &rc_op("rc:su", "human:alice"));
        assert!(rc_ok.is_ok(), "single-user rbac={with_rbac} reaction_catalog: {rc_ok:?}");
    }
}

#[test]
fn enabled_rbac_with_cached_bundle_and_no_state_fails_closed() {
    use impromptu_store::{
        CommitPrivilege, CommitValidateContext, CommitValidator, DeclarativePolicyEngine,
        PipelineFut, ProtectedWritesRules, StoreReadFn, DECLARATIVE_POLICY_VALIDATOR_NAME,
    };
    use std::collections::BTreeSet;

    struct NoopPolicyValidator;
    impl CommitValidator for NoopPolicyValidator {
        fn name(&self) -> &str {
            DECLARATIVE_POLICY_VALIDATOR_NAME
        }
        fn validate<'a>(
            &'a self,
            _ctx: &'a CommitValidateContext,
            _preconditions: &'a [Precondition],
            _ops: &'a [CommitOp],
            _state: &'a Option<StubStateFn>,
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            Box::pin(std::future::ready(Ok(())))
        }
    }

    let empty_tags = BTreeSet::new();
    let del_rbac = [CommitOp::DeleteNode {
        id: POLICY_RBAC.to_string(),
        actor: "human:alice".to_string(),
    }];
    let bad_policy = [CommitOp::PutNode {
        id: Some(POLICY_EDGE_RULES.to_string()),
        tags: vec!["policy".to_string()],
        owner: "human:alice".to_string(),
        body: json!({ "rules": [] }),
    }];
    let note_op = put_kind_op("n:1", "note", "human:alice");
    let rc_op = [CommitOp::TablePut {
        table: "reaction_catalog".into(),
        pk: SqlVal::Text("rc:1".into()),
        values: BTreeMap::from([("id".into(), SqlVal::Text("rc:1".into()))]),
        actor: "human:alice".into(),
        silent: false,
    }];
    let make_pw = || {
        ProtectedWrites::default().with_rules(ProtectedWritesRules {
            human_only_tables: ["reaction_catalog".into()].into_iter().collect(),
            ..Default::default()
        })
    };

    // 1. Cached enabled policy:rbac + state = None fails closed with CommitError::Backend
    //    on both DeclarativePolicyEngine (warmed via read) and ProtectedWrites::validate_commit_async
    //    (warmed via validate), even for DeleteNode(policy:rbac) or invalid policy payloads.
    {
        let s = in_memory_store();
        put_policy(
            &s,
            &Caller::store(),
            POLICY_RBAC,
            json!({
                "enabled": true,
                "enforce_scope_acls": false,
                "tenancy": { "mode": "multi_user", "owners": ["human:carol"] }
            }),
        )
        .unwrap();

        let eng = Arc::new(DeclarativePolicyEngine::new());
        let rf = |req: StoreRead| s.backend().read(req);
        let r: &StoreReadFn<'_> = &rf;
        assert_eq!(eng.read_authorizer().enforces_rbac(Some(r)), Ok(true));
        let validator = eng.commit_validator();
        for (ctx_mu, priv_tier) in [
            (false, CommitPrivilege::None),
            (false, CommitPrivilege::Owner),
            (true, CommitPrivilege::None),
            (true, CommitPrivilege::Owner),
        ] {
            let ctx = make_validate_ctx("human:alice", ctx_mu, priv_tier, None, None);
            for (op_name, ops) in [
                ("del_rbac", &del_rbac[..]),
                ("bad_policy", &bad_policy[..]),
                ("note", &note_op[..]),
            ] {
                let res = poll_ready(validator.validate(&ctx, &[], ops, &None));
                assert!(
                    matches!(res, Err(CommitError::Backend(ref m)) if m.contains("missing state reader")),
                    "engine mu={ctx_mu} priv={priv_tier:?} {op_name}: {res:?}"
                );
            }
        }

        let warm_sf = Some(impromptu_store::store_read_state_fn(
            s.backend().clone(),
            STORE_PRINCIPAL,
        ));
        for with_noop_validator in [false, true] {
            let pw = make_pw();
            if with_noop_validator {
                pw.register_commit_validator(Arc::new(NoopPolicyValidator)).unwrap();
            }
            poll_ready(pw.validate_commit_async(STORE_PRINCIPAL, &[], &[], &empty_tags, &warm_sf))
                .unwrap();
            for (op_name, ops) in [
                ("del_rbac", &del_rbac[..]),
                ("bad_policy", &bad_policy[..]),
                ("rc_op", &rc_op[..]),
                ("note", &note_op[..]),
            ] {
                let res = poll_ready(pw.validate_commit_async(
                    "human:alice",
                    &[],
                    ops,
                    &empty_tags,
                    &None,
                ));
                assert!(
                    matches!(res, Err(CommitError::Backend(ref m)) if m.contains("missing state reader")),
                    "pw noop={with_noop_validator} {op_name}: {res:?}"
                );
            }
        }
    }

    // 2. Absent policy:rbac and disabled policy:rbac retain existing state = None behavior.
    {
        let bare = in_memory_store();
        let warm_sf = Some(impromptu_store::store_read_state_fn(
            bare.backend().clone(),
            STORE_PRINCIPAL,
        ));
        let pw = make_pw();
        poll_ready(pw.validate_commit_async(STORE_PRINCIPAL, &[], &[], &empty_tags, &warm_sf))
            .unwrap();
        assert!(
            poll_ready(pw.validate_commit_async("human:alice", &[], &note_op, &empty_tags, &None))
                .is_ok()
        );
        assert!(
            poll_ready(pw.validate_commit_async("human:alice", &[], &rc_op, &empty_tags, &None))
                .is_ok()
        );
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let rf = |req: StoreRead| bare.backend().read(req);
        assert_eq!(eng.read_authorizer().enforces_rbac(Some(&rf)), Ok(false));
        let v = eng.commit_validator();
        let su_ctx = make_validate_ctx("human:alice", false, CommitPrivilege::None, None, None);
        assert!(poll_ready(v.validate(&su_ctx, &[], &note_op, &None)).is_ok());
        assert!(matches!(
            poll_ready(v.validate(&su_ctx, &[], &bad_policy, &None)),
            Err(CommitError::PermissionDenied(_))
        ));
        let su_owner = make_validate_ctx("human:alice", false, CommitPrivilege::Owner, None, None);
        assert!(matches!(
            poll_ready(v.validate(&su_owner, &[], &bad_policy, &None)),
            Err(CommitError::Validation(_))
        ));
        let mu_none = make_validate_ctx("human:alice", true, CommitPrivilege::None, None, None);
        assert!(matches!(
            poll_ready(v.validate(&mu_none, &[], &bad_policy, &None)),
            Err(CommitError::PermissionDenied(_))
        ));
    }
    {
        let dis = in_memory_store();
        put_policy(&dis, &Caller::store(), POLICY_RBAC, json!({ "enabled": false })).unwrap();
        let warm_sf = Some(impromptu_store::store_read_state_fn(
            dis.backend().clone(),
            STORE_PRINCIPAL,
        ));
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let rf = |req: StoreRead| dis.backend().read(req);
        assert_eq!(eng.read_authorizer().enforces_rbac(Some(&rf)), Ok(false));
        let v = eng.commit_validator();
        let su_ctx = make_validate_ctx("human:alice", false, CommitPrivilege::None, None, None);
        assert!(matches!(
            poll_ready(v.validate(&su_ctx, &[], &del_rbac, &None)),
            Err(CommitError::PermissionDenied(_))
        ));
        let su_owner = make_validate_ctx("human:alice", false, CommitPrivilege::Owner, None, None);
        assert!(poll_ready(v.validate(&su_owner, &[], &del_rbac, &None)).is_ok());
        assert!(matches!(
            poll_ready(v.validate(&su_owner, &[], &bad_policy, &None)),
            Err(CommitError::Validation(_))
        ));
        let mu_owner = make_validate_ctx("human:alice", true, CommitPrivilege::Owner, None, None);
        assert!(poll_ready(v.validate(&mu_owner, &[], &del_rbac, &None)).is_ok());
        let mu_none = make_validate_ctx("human:alice", true, CommitPrivilege::None, None, None);
        assert!(matches!(
            poll_ready(v.validate(&mu_none, &[], &del_rbac, &None)),
            Err(CommitError::PermissionDenied(_))
        ));
        // Non-deleting op still hits validate_async's existing bundle.has_any state: None guard.
        assert!(matches!(
            poll_ready(v.validate(&su_ctx, &[], &note_op, &None)),
            Err(CommitError::Backend(_))
        ));

        let pw = make_pw();
        poll_ready(pw.validate_commit_async(STORE_PRINCIPAL, &[], &[], &empty_tags, &warm_sf))
            .unwrap();
        assert!(
            poll_ready(pw.validate_commit_async("human:alice", &[], &del_rbac, &empty_tags, &None))
                .is_ok()
        );
        let pw_noop = make_pw();
        pw_noop.register_commit_validator(Arc::new(NoopPolicyValidator)).unwrap();
        poll_ready(pw_noop.validate_commit_async(STORE_PRINCIPAL, &[], &[], &empty_tags, &warm_sf))
            .unwrap();
        assert!(
            poll_ready(pw_noop.validate_commit_async("human:alice", &[], &rc_op, &empty_tags, &None))
                .is_ok()
        );
    }
}

#[test]
fn malformed_table_scan_state_fails_closed_across_all_callers() {
    use impromptu_store::{CommitPrivilege, DeclarativePolicyEngine};

    let malformed = [
        ("object", json!({ "rows": [] })),
        ("string", json!("not-an-array")),
        ("null", serde_json::Value::Null),
        ("number", json!(42)),
    ];
    let empty = [("none", None), ("empty_array", Some(json!([])))];
    let note_op = put_kind_op("n:scan", "note", "human:alice");
    let del_owner_op = [tbl_del("project_owners", "agent:bot")];
    let cases = [
        (
            "members_table",
            "table:store_members?limit=10000",
            json!({
                "enabled": true,
                "enforce_scope_acls": false,
                "members_table": "store_members"
            }),
            &note_op[..],
        ),
        (
            "elevations_table",
            "table:elevations?limit=10000",
            json!({
                "enabled": true,
                "enforce_scope_acls": false,
                "elevations_table": "elevations"
            }),
            &note_op[..],
        ),
        (
            "last_owner_guard",
            "table:project_owners?limit=10000",
            json!({
                "enabled": true,
                "enforce_scope_acls": false,
                "table_rules": {
                    "project_owners": { "write_min_role": "owner", "last_owner_guard": true }
                }
            }),
            &del_owner_op[..],
        ),
    ];

    for (label, target_key, rbac_doc, ops) in cases {
        let s = in_memory_store();
        put_policy(&s, &Caller::store(), POLICY_RBAC, rbac_doc).unwrap();
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let ctx = make_validate_ctx(
            "human:alice",
            true,
            CommitPrivilege::Owner,
            Some(CommitProvenance::Directive),
            None,
        );
        for (kind, payload) in &malformed {
            let val = payload.clone();
            let (res, keys) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &ctx,
                ops,
                move |k| (k == target_key).then(|| Ok(Some(val.clone()))),
            );
            assert!(keys.iter().any(|k| k == target_key), "{label}/{kind} keys={keys:?}");
            assert!(
                matches!(res, Err(CommitError::Backend(ref m)) if m.contains("state payload")),
                "{label}/{kind} must fail closed with Backend error: {res:?}"
            );
        }
        for (kind, payload) in &empty {
            let val = payload.clone();
            let (res, keys) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &ctx,
                ops,
                move |k| (k == target_key).then(|| Ok(val.clone())),
            );
            assert!(keys.iter().any(|k| k == target_key), "{label}/{kind} keys={keys:?}");
            assert!(res.is_ok(), "{label}/{kind} must treat empty/missing as Ok: {res:?}");
        }
    }
}

#[test]
fn direct_validator_probes_effective_multi_user_only_on_policy_writes() {
    use impromptu_store::{CommitPrivilege, DeclarativePolicyEngine};

    let dir = Some(CommitProvenance::Directive);
    let req = Some(CommitProvenance::Request);
    let make_policy_ops = |actor: &str| {
        [
            (
                "put",
                CommitOp::PutNode {
                    id: Some(POLICY_EDGE_RULES.to_string()),
                    tags: vec!["policy".to_string()],
                    owner: actor.to_string(),
                    body: json!({ "rules": {} }),
                },
            ),
            (
                "patch",
                CommitOp::PatchNode {
                    id: POLICY_EDGE_RULES.to_string(),
                    patch: json!({ "rules": {} }),
                    actor: actor.to_string(),
                },
            ),
            (
                "delete",
                CommitOp::DeleteNode {
                    id: POLICY_EDGE_RULES.to_string(),
                    actor: actor.to_string(),
                },
            ),
            (
                "add_tags",
                CommitOp::AddTags {
                    id: POLICY_EDGE_RULES.to_string(),
                    tags: vec!["reviewed".to_string()],
                    actor: actor.to_string(),
                },
            ),
            (
                "remove_tags",
                CommitOp::RemoveTags {
                    id: POLICY_EDGE_RULES.to_string(),
                    tags: vec!["reviewed".to_string()],
                    actor: actor.to_string(),
                },
            ),
        ]
    };

    // 1. Absent or disabled policy:rbac with ctx.auth.multi_user = false against store:meta
    //    multi_user: true OR populated store_members (no store:meta).
    for disabled in [false, true] {
        for mode in ["meta", "members"] {
            let s = in_memory_store();
            if mode == "meta" {
                s.set_multi_user(true).unwrap();
            } else {
                ensure_members_table(&s);
                put_member_row(&s, "human:carol", "owner", "active");
            }
            if disabled {
                put_policy(&s, &Caller::store(), POLICY_RBAC, json!({ "enabled": false })).unwrap();
            }
            let eng = Arc::new(DeclarativePolicyEngine::new());

            for (who, priv_tier, ap, mp) in [
                ("human:alice", CommitPrivilege::None, None, None),
                ("human:alice", CommitPrivilege::Owner, req, None),
                ("human:alice", CommitPrivilege::Owner, dir, req),
                ("human:owner", CommitPrivilege::Owner, dir, None),
                ("human:OWNER", CommitPrivilege::Owner, dir, None),
                ("HUMAN:OWNER", CommitPrivilege::Owner, dir, None),
            ] {
                let ctx = make_validate_ctx(who, false, priv_tier, ap, mp);
                for (op_name, op) in make_policy_ops(who) {
                    let (res, _) = validate_commit_ctx_with_state(
                        &eng,
                        s.backend().clone(),
                        &ctx,
                        &[op],
                        |_| None,
                    );
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "disabled={disabled} mode={mode} {who} {priv_tier:?} ({ap:?},{mp:?}) {op_name}: {res:?}"
                    );
                }
            }

            // Explicit ctx.auth.multi_user = true also rejects default human even with state = None.
            let v = eng.commit_validator();
            for def_p in ["human:owner", "human:OWNER", "HUMAN:OWNER"] {
                let ctx = make_validate_ctx(def_p, true, CommitPrivilege::Owner, dir, None);
                let del = [CommitOp::DeleteNode {
                    id: POLICY_RBAC.to_string(),
                    actor: def_p.to_string(),
                }];
                let res = poll_ready(v.validate(&ctx, &[], &del, &None));
                assert!(
                    matches!(res, Err(CommitError::PermissionDenied(_))),
                    "disabled={disabled} mode={mode} ctx_mu=true {def_p}: {res:?}"
                );
            }

            // store and non-default Owner + Directive succeed across all 5 policy op variants.
            for (who, ctx_mu, priv_tier, ap) in [
                (STORE_PRINCIPAL, false, CommitPrivilege::None, None),
                ("human:alice", false, CommitPrivilege::Owner, dir),
                ("human:alice", true, CommitPrivilege::Owner, dir),
            ] {
                let mut ctx = make_validate_ctx(who, ctx_mu, priv_tier, ap, None);
                if who == STORE_PRINCIPAL {
                    ctx.caller = Caller::store();
                }
                for (op_name, op) in make_policy_ops(who) {
                    let (res, keys) = validate_commit_ctx_with_state(
                        &eng,
                        s.backend().clone(),
                        &ctx,
                        &[op],
                        |_| None,
                    );
                    assert!(
                        res.is_ok(),
                        "disabled={disabled} mode={mode} {who} mu={ctx_mu} {op_name}: {res:?}"
                    );
                    if who == STORE_PRINCIPAL {
                        assert!(
                            !keys.iter().any(|k| {
                                k == "node:store:meta" || k == "table:store_members?limit=1"
                            }),
                            "store must not probe tenancy: {keys:?}"
                        );
                    }
                }
            }
        }
    }

    // 2. Uniform policy-write gate (ADR 0001): `CommitPrivilege::None` is denied even on
    //    empty/missing store_members; explicit `CommitPrivilege::Owner` succeeds; malformed
    //    store_members probe on a default-human policy write fails closed.
    for create_empty in [false, true] {
        let s = in_memory_store();
        if create_empty {
            ensure_members_table(&s);
        }
        let eng = Arc::new(DeclarativePolicyEngine::new());
        for who in ["human:alice", "human:owner"] {
            let unpriv = make_validate_ctx(who, false, CommitPrivilege::None, None, None);
            let owner_ctx = make_validate_ctx(who, false, CommitPrivilege::Owner, None, None);
            for (op_name, op) in make_policy_ops(who) {
                let (denied, _) = validate_commit_ctx_with_state(
                    &eng,
                    s.backend().clone(),
                    &unpriv,
                    std::slice::from_ref(&op),
                    |_| None,
                );
                assert!(
                    matches!(denied, Err(CommitError::PermissionDenied(_))),
                    "unpriv empty={create_empty} {who} {op_name}: {denied:?}"
                );
                let (res, _) = validate_commit_ctx_with_state(
                    &eng,
                    s.backend().clone(),
                    &owner_ctx,
                    &[op],
                    |_| None,
                );
                assert!(res.is_ok(), "owner empty={create_empty} {who} {op_name}: {res:?}");
            }
        }
        let su_ctx = make_validate_ctx("human:alice", false, CommitPrivilege::None, None, None);
        let su_owner = make_validate_ctx("human:alice", false, CommitPrivilege::Owner, None, None);
        let del = [CommitOp::DeleteNode {
            id: POLICY_EDGE_RULES.to_string(),
            actor: "human:alice".to_string(),
        }];
        assert!(matches!(
            poll_ready(eng.commit_validator().validate(&su_ctx, &[], &del, &None)),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(poll_ready(eng.commit_validator().validate(&su_owner, &[], &del, &None)).is_ok());
        let def_owner =
            make_raw_validate_ctx("human:owner", true, CommitPrivilege::Owner, None, None);
        let (bad_res, _) = validate_commit_ctx_with_state(
            &eng,
            s.backend().clone(),
            &def_owner,
            &del,
            |k| (k == "table:store_members?limit=1").then(|| Ok(Some(json!({})))),
        );
        assert!(matches!(bad_res, Err(CommitError::Backend(_))), "bad probe: {bad_res:?}");

        // 3. Ordinary non-policy commits (including non-declarative policy:store.settings) make
        //    0 store:meta / table:store_members?limit=1 reads when !bundle.has_any.
        let settings_ops = [
            CommitOp::PutNode {
                id: Some("policy:store.settings".to_string()),
                tags: vec!["policy".to_string()],
                owner: "human:alice".to_string(),
                body: json!({ "theme": "compact" }),
            },
            CommitOp::PatchNode {
                id: "policy:store.settings".to_string(),
                patch: json!({ "theme": "calm" }),
                actor: "human:alice".to_string(),
            },
            CommitOp::AddTags {
                id: "policy:store.settings".to_string(),
                tags: vec!["pinned".to_string()],
                actor: "human:alice".to_string(),
            },
            CommitOp::RemoveTags {
                id: "policy:store.settings".to_string(),
                tags: vec!["pinned".to_string()],
                actor: "human:alice".to_string(),
            },
            CommitOp::DeleteNode {
                id: "policy:store.settings".to_string(),
                actor: "human:alice".to_string(),
            },
        ];
        let note_op = put_kind_op("n:plain", "note", "human:alice");
        for (label, ops) in [("note", &note_op[..]), ("settings", &settings_ops[..])] {
            let (res, keys) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &su_ctx,
                ops,
                |_| None,
            );
            assert!(res.is_ok(), "empty={create_empty} {label}: {res:?}");
            assert!(
                !keys
                    .iter()
                    .any(|k| k == "node:store:meta" || k == "table:store_members?limit=1"),
                "empty={create_empty} {label} must issue 0 tenancy reads: {keys:?}"
            );
        }
    }

    // 4. Non-policy commit still fails closed on state = None when bundle.has_any (even without
    //    policy:rbac or with enabled policy:rbac).
    for (label, pid, doc) in [
        ("edge_rules", POLICY_EDGE_RULES, json!({ "rules": {} })),
        ("rbac", POLICY_RBAC, json!({ "enabled": true, "enforce_scope_acls": false })),
    ] {
        let s = in_memory_store();
        put_policy(&s, &Caller::store(), pid, doc).unwrap();
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let rf = |r: StoreRead| s.backend().read(r);
        let _ = eng.read_authorizer().enforces_rbac(Some(&rf)).unwrap();
        let ctx = make_validate_ctx("human:alice", false, CommitPrivilege::None, None, None);
        let note_op = put_kind_op("n:nostate", "note", "human:alice");
        let res = poll_ready(eng.commit_validator().validate(&ctx, &[], &note_op, &None));
        assert!(
            matches!(res, Err(CommitError::Backend(ref m)) if m.contains("missing state reader")),
            "{label} state=None: {res:?}"
        );
    }
}

#[test]
fn resolve_subject_without_rbac_probes_populated_store_members() {
    use impromptu_store::{CommitPrivilege, DeclarativePolicyEngine};

    let table_rules = json!({
        "tables": { "items": { "caller_col": "author" } }
    });
    let pw_doc = json!({
        "protected_node_id_prefixes": ["secret:"]
    });
    let spoof_op = [tbl_put(
        "items",
        "i:1",
        &[
            ("id", SqlVal::Text("i:1".into())),
            ("author", SqlVal::Text("human:bob".into())),
        ],
    )];
    let self_op = [tbl_put(
        "items",
        "i:2",
        &[
            ("id", SqlVal::Text("i:2".into())),
            ("author", SqlVal::Text("human:alice".into())),
        ],
    )];
    let secret_op = put_kind_op("secret:1", "note", "human:alice");
    let ctx = make_validate_ctx("human:alice", false, CommitPrivilege::None, None, None);

    for disabled in [false, true] {
        for (doc_label, pid, doc, owner_only_op) in [
            ("table_rules", POLICY_TABLE_RULES, &table_rules, &spoof_op[..]),
            ("protected_writes", POLICY_PROTECTED_WRITES, &pw_doc, &secret_op[..]),
        ] {
            let s = in_memory_store();
            ensure_table(&s, "items", "id", &[("id", ColType::Text), ("author", ColType::Text)]);
            put_policy(&s, &Caller::store(), pid, doc.clone()).unwrap();
            if disabled {
                put_policy(&s, &Caller::store(), POLICY_RBAC, json!({ "enabled": false })).unwrap();
            }
            let eng = Arc::new(DeclarativePolicyEngine::new());

            // Missing and empty store_members never auto-promote `CommitPrivilege::None`
            // to Owner; explicit `CommitPrivilege::Owner` succeeds (ADR 0001).
            let owner_ctx = make_validate_ctx("human:alice", false, CommitPrivilege::Owner, None, None);
            let (missing_res, _) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &ctx,
                owner_only_op,
                |_| None,
            );
            assert!(
                matches!(missing_res, Err(CommitError::PermissionDenied(_))),
                "disabled={disabled} {doc_label} missing unpriv: {missing_res:?}"
            );
            let (missing_ok, _) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &owner_ctx,
                owner_only_op,
                |_| None,
            );
            assert!(missing_ok.is_ok(), "disabled={disabled} {doc_label} missing owner: {missing_ok:?}");
            ensure_members_table(&s);
            let (empty_res, _) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &ctx,
                owner_only_op,
                |_| None,
            );
            assert!(
                matches!(empty_res, Err(CommitError::PermissionDenied(_))),
                "disabled={disabled} {doc_label} empty unpriv: {empty_res:?}"
            );

            // Malformed table:store_members?limit=1 returns Err(CommitError::Backend(_)).
            for bad in [json!({}), json!("bad"), serde_json::Value::Null, json!(7)] {
                let val = bad.clone();
                let (bad_res, _) = validate_commit_ctx_with_state(
                    &eng,
                    s.backend().clone(),
                    &ctx,
                    owner_only_op,
                    move |k| (k == "table:store_members?limit=1").then(|| Ok(Some(val.clone()))),
                );
                assert!(
                    matches!(bad_res, Err(CommitError::Backend(_))),
                    "disabled={disabled} {doc_label} bad={bad}: {bad_res:?}"
                );
            }

            // Populated store_members without store:meta must not promote caller to Owner.
            put_member_row(&s, "human:carol", "owner", "active");
            let (denied, _) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &ctx,
                owner_only_op,
                |_| None,
            );
            assert!(
                matches!(denied, Err(CommitError::PermissionDenied(_))),
                "disabled={disabled} {doc_label} populated: {denied:?}"
            );
            if doc_label == "table_rules" {
                let (ok_self, _) = validate_commit_ctx_with_state(
                    &eng,
                    s.backend().clone(),
                    &ctx,
                    &self_op,
                    |_| None,
                );
                assert!(ok_self.is_ok(), "disabled={disabled} self row: {ok_self:?}");
            }
        }
    }
}

#[test]
fn default_human_multi_user_preserves_only_exact_owner_on_non_shared_empty_roster() {
    use impromptu_store::{
        CommitAuthResolver, CommitCallerAuth, CommitPrivilege, DeclarativePolicyEngine,
        ProtectedWritesRules,
    };

    let dir = Some(CommitProvenance::Directive);
    let req = Some(CommitProvenance::Request);
    let has_tenancy_read = |keys: &[String]| {
        keys.iter()
            .any(|k| k == "node:store:meta" || k == "table:store_members?limit=1")
    };
    let del_policy = |actor: &str| {
        [CommitOp::DeleteNode {
            id: POLICY_EDGE_RULES.to_string(),
            actor: actor.to_string(),
        }]
    };
    let actor_op = |id: &str, owner: &str| {
        [CommitOp::PutNode {
            id: Some(id.to_string()),
            tags: vec!["actor".to_string(), "role:lead".to_string()],
            owner: owner.to_string(),
            body: json!({ "name": "lead" }),
        }]
    };
    let rc_op = |id: &str, actor: &str| {
        [CommitOp::TablePut {
            table: "reaction_catalog".into(),
            pk: SqlVal::Text(id.into()),
            values: BTreeMap::from([("id".into(), SqlVal::Text(id.into()))]),
            actor: actor.into(),
            silent: false,
        }]
    };
    let make_pw_store = |disabled: bool, create_empty: bool| {
        let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
            human_only_tables: ["reaction_catalog".into()].into_iter().collect(),
            ..Default::default()
        });
        let s = in_memory_store().with_protected_writes(pw);
        ensure_table(&s, "reaction_catalog", "id", &[("id", ColType::Text)]);
        if create_empty {
            ensure_members_table(&s);
        }
        if disabled {
            put_policy(&s, &Caller::store(), POLICY_RBAC, json!({ "enabled": false })).unwrap();
        }
        s
    };
    let set_resolver = |s: &Store,
                        privilege: CommitPrivilege,
                        provenance: Option<CommitProvenance>| {
        s.hooks()
            .unwrap()
            .mutate_context(move |ctx| {
                ctx.extensions.insert(CommitAuthResolver::new(move |_, p| {
                    Ok(Some(CommitCallerAuth {
                        multi_user: true,
                        privilege,
                        provenance,
                        initiating_principal: Some(p.to_string()),
                    }))
                }));
                Ok(())
            })
            .unwrap();
    };

    for disabled in [false, true] {
        for create_empty in [false, true] {
            let s = make_pw_store(disabled, create_empty);
            let eng = Arc::new(DeclarativePolicyEngine::new());

            // 1. Direct validator with ctx_multi_user = true on a non-shared empty-roster store:
            //    exact human:owner + Owner + Directive/None is allowed.
            for ap in [dir, None] {
                let ctx = make_validate_ctx("human:owner", true, CommitPrivilege::Owner, ap, None);
                let (res, _) = validate_commit_ctx_with_state(
                    &eng,
                    s.backend().clone(),
                    &ctx,
                    &del_policy("human:owner"),
                    |_| None,
                );
                assert!(
                    res.is_ok(),
                    "disabled={disabled} empty={create_empty} exact owner ap={ap:?}: {res:?}"
                );
            }

            // 2. Zero-read denials with ctx_multi_user = true: None (strict-first), Owner+Request,
            //    Admin, and non-exact ASCII case variants of human:owner.
            for (who, priv_tier, ap, mp) in [
                ("human:owner", CommitPrivilege::None, None, None),
                ("human:owner", CommitPrivilege::None, dir, None),
                ("human:alice", CommitPrivilege::None, None, None),
                ("human:owner", CommitPrivilege::Owner, req, None),
                ("human:owner", CommitPrivilege::Owner, dir, req),
                ("human:alice", CommitPrivilege::Owner, req, None),
                ("human:owner", CommitPrivilege::Admin, req, None),
                ("human:owner", CommitPrivilege::Admin, dir, None),
                ("human:OWNER", CommitPrivilege::Owner, dir, None),
                ("HUMAN:OWNER", CommitPrivilege::Owner, dir, None),
            ] {
                let mut ctx = make_validate_ctx(who, true, priv_tier, ap, mp);
                ctx.caller = Caller::raw(who);
                let (res, keys) = validate_commit_ctx_with_state(
                    &eng,
                    s.backend().clone(),
                    &ctx,
                    &del_policy(who),
                    |_| None,
                );
                assert!(
                    matches!(res, Err(CommitError::PermissionDenied(_))),
                    "disabled={disabled} empty={create_empty} {who} {priv_tier:?} ({ap:?},{mp:?}): {res:?}"
                );
                assert!(
                    !has_tenancy_read(&keys),
                    "disabled={disabled} empty={create_empty} {who} {priv_tier:?} ({ap:?},{mp:?}) must issue 0 tenancy reads: {keys:?}"
                );
            }

            // 3. state = None fails closed even on a non-shared empty-roster store; malformed or
            //    erroring store_members / store:meta probe returns Err(CommitError::Backend(_)).
            let owner_ctx =
                make_validate_ctx("human:owner", true, CommitPrivilege::Owner, dir, None);
            let no_state = poll_ready(eng.commit_validator().validate(
                &owner_ctx,
                &[],
                &del_policy("human:owner"),
                &None,
            ));
            assert!(
                matches!(no_state, Err(CommitError::PermissionDenied(_))),
                "disabled={disabled} empty={create_empty} state=None: {no_state:?}"
            );
            for bad in [json!({}), json!("bad"), serde_json::Value::Null, json!(9)] {
                let val = bad.clone();
                let (res, _) = validate_commit_ctx_with_state(
                    &eng,
                    s.backend().clone(),
                    &owner_ctx,
                    &del_policy("human:owner"),
                    move |k| (k == "table:store_members?limit=1").then(|| Ok(Some(val.clone()))),
                );
                assert!(
                    matches!(res, Err(CommitError::Backend(_))),
                    "disabled={disabled} empty={create_empty} bad={bad}: {res:?}"
                );
            }
            let (err_res, _) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &owner_ctx,
                &del_policy("human:owner"),
                |k| (k == "node:store:meta").then(|| Err("meta read failed".into())),
            );
            assert!(
                matches!(err_res, Err(CommitError::Backend(ref m)) if m.contains("meta read failed")),
                "disabled={disabled} empty={create_empty} meta err: {err_res:?}"
            );

            // 4. ProtectedWrites strict-first (true, CommitPrivilege::None) and SingleUser
            //    ordinary commits perform 0 tenancy reads for human:owner and human:alice.
            let pw = ProtectedWrites::default();
            let empty_tags = std::collections::BTreeSet::new();
            for who in ["human:owner", "human:alice"] {
                let base_sf = impromptu_store::store_read_state_fn(s.backend().clone(), who);
                let keys = Arc::new(std::sync::Mutex::new(Vec::new()));
                let keys_rec = Arc::clone(&keys);
                let sf: StubStateFn = Arc::new(move |key: String| {
                    keys_rec.lock().unwrap().push(key.clone());
                    base_sf(key)
                });
                let note = put_kind_op(&format!("n:sf:{who}"), "note", who);
                let res = poll_ready(pw.validate_commit_async(who, &[], &note, &empty_tags, &Some(sf)));
                assert!(res.is_ok(), "disabled={disabled} empty={create_empty} sf {who}: {res:?}");
                let recorded = keys.lock().unwrap().clone();
                assert!(
                    !has_tenancy_read(&recorded),
                    "disabled={disabled} empty={create_empty} strict-first {who} keys={recorded:?}"
                );
                if !disabled {
                    let su_ctx = make_validate_ctx(who, false, CommitPrivilege::None, None, None);
                    let (su_res, su_keys) = validate_commit_ctx_with_state(
                        &eng,
                        s.backend().clone(),
                        &su_ctx,
                        &note,
                        |_| None,
                    );
                    assert!(su_res.is_ok(), "empty={create_empty} su {who}: {su_res:?}");
                    assert!(
                        !has_tenancy_read(&su_keys),
                        "empty={create_empty} SingleUser {who} keys={su_keys:?}"
                    );
                }
            }

            // 5. ProtectedWrites end-to-end (including is_admin via reaction_catalog and actor
            //    node writes) with a CommitAuthResolver returning multi_user = true.
            for (idx, prov) in [dir, None].into_iter().enumerate() {
                set_resolver(&s, CommitPrivilege::Owner, prov);
                assert!(
                    s.commit_as(
                        &Caller::new("human:owner"),
                        &[],
                        &actor_op(&format!("agent:lead-{idx}"), "human:owner"),
                    )
                    .is_ok(),
                    "disabled={disabled} empty={create_empty} actor write prov={prov:?}"
                );
                assert!(
                    s.commit_as(
                        &Caller::new("human:owner"),
                        &[],
                        &rc_op(&format!("rc-owner-{idx}"), "human:owner"),
                    )
                    .is_ok(),
                    "disabled={disabled} empty={create_empty} rc write prov={prov:?}"
                );
            }
            set_resolver(&s, CommitPrivilege::Owner, dir);
            for bad_case in ["human:OWNER", "HUMAN:OWNER"] {
                let res = s.commit_as(
                    &Caller::raw(bad_case),
                    &[],
                    &actor_op("agent:lead-case", bad_case),
                );
                assert!(
                    matches!(res, Err(CommitError::PermissionDenied(_))),
                    "disabled={disabled} empty={create_empty} {bad_case} actor: {res:?}"
                );
                let rc_res = s.commit_as(
                    &Caller::raw(bad_case),
                    &[],
                    &rc_op("rc-case", bad_case),
                );
                assert!(
                    matches!(rc_res, Err(CommitError::PermissionDenied(_))),
                    "disabled={disabled} empty={create_empty} {bad_case} rc: {rc_res:?}"
                );
            }
            set_resolver(&s, CommitPrivilege::Owner, req);
            assert!(matches!(
                s.commit_as(&Caller::new("human:owner"), &[], &rc_op("rc-req", "human:owner")),
                Err(CommitError::PermissionDenied(_))
            ));
            for prov in [req, dir] {
                set_resolver(&s, CommitPrivilege::Admin, prov);
                assert!(
                    matches!(
                        s.commit_as(
                            &Caller::new("human:owner"),
                            &[],
                            &rc_op("rc-def-admin", "human:owner"),
                        ),
                        Err(CommitError::PermissionDenied(_))
                    ),
                    "disabled={disabled} empty={create_empty} human:owner Admin prov={prov:?}"
                );
                assert!(
                    s.commit_as(
                        &Caller::new("human:bob"),
                        &[],
                        &rc_op(&format!("rc-bob-{prov:?}"), "human:bob"),
                    )
                    .is_ok(),
                    "disabled={disabled} empty={create_empty} human:bob Admin prov={prov:?}"
                );
            }
        }

        // 6. Explicit ctx_multi_user = true denies exact human:owner + Owner + Directive when
        //    store:meta is multi_user: true OR store_members is populated (both direct validator
        //    and ProtectedWrites).
        for mode in ["meta", "members"] {
            let s = make_pw_store(disabled, mode == "members");
            if mode == "meta" {
                s.set_multi_user(true).unwrap();
            } else {
                put_member_row(&s, "human:carol", "owner", "active");
            }
            let eng = Arc::new(DeclarativePolicyEngine::new());
            let owner_ctx =
                make_validate_ctx("human:owner", true, CommitPrivilege::Owner, dir, None);
            let (res, _) = validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &owner_ctx,
                &del_policy("human:owner"),
                |_| None,
            );
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(_))),
                "disabled={disabled} mode={mode} direct ctx_mu=true: {res:?}"
            );
            set_resolver(&s, CommitPrivilege::Owner, dir);
            assert!(
                matches!(
                    s.commit_as(
                        &Caller::new("human:owner"),
                        &[],
                        &actor_op("agent:lead-shared", "human:owner"),
                    ),
                    Err(CommitError::PermissionDenied(_))
                ),
                "disabled={disabled} mode={mode} pw actor ctx_mu=true"
            );
            assert!(
                matches!(
                    s.commit_as(
                        &Caller::new("human:owner"),
                        &[],
                        &rc_op("rc-shared", "human:owner"),
                    ),
                    Err(CommitError::PermissionDenied(_))
                ),
                "disabled={disabled} mode={mode} pw rc ctx_mu=true"
            );
        }
    }
}

fn validate_with_recording_state<F>(
    validator: &dyn impromptu_store::CommitValidator,
    backend: Arc<dyn impromptu_store::StoreBackend>,
    ctx: &impromptu_store::CommitValidateContext,
    ops: &[CommitOp],
    intercept: F,
) -> (Result<(), CommitError>, Vec<String>)
where
    F: Fn(&str) -> Option<Result<Option<serde_json::Value>, String>> + Send + Sync + 'static,
{
    let base_sf = impromptu_store::store_read_state_fn(backend, &ctx.caller.principal);
    let keys = Arc::new(std::sync::Mutex::new(Vec::new()));
    let keys_rec = Arc::clone(&keys);
    let sf: StubStateFn = Arc::new(move |key: String| {
        keys_rec.lock().unwrap().push(key.clone());
        if let Some(res) = intercept(&key) {
            return Box::pin(std::future::ready(res));
        }
        base_sf(key)
    });
    let res = poll_ready(validator.validate(ctx, &[], ops, &Some(sf)));
    let recorded = keys.lock().unwrap().clone();
    (res, recorded)
}

fn make_raw_validate_ctx(
    principal: &str,
    multi_user: bool,
    privilege: impromptu_store::CommitPrivilege,
    auth_prov: Option<CommitProvenance>,
    meta_prov: Option<CommitProvenance>,
) -> impromptu_store::CommitValidateContext {
    let mut ctx = make_validate_ctx(principal, multi_user, privilege, auth_prov, meta_prov);
    ctx.caller = Caller::raw(principal);
    ctx
}

#[test]
fn resolve_subject_without_rbac_clamps_default_human_and_preserves_legacy_owner() {
    use impromptu_store::{CommitPrivilege, DeclarativePolicyEngine};

    let dir = Some(CommitProvenance::Directive);
    let req = Some(CommitProvenance::Request);
    let make_store = |disabled: bool, create_empty: bool| {
        let s = in_memory_store();
        ensure_table(&s, "human_notes", "id", &[("id", ColType::Text)]);
        ensure_table(&s, "items", "id", &[("id", ColType::Text), ("author", ColType::Text)]);
        ensure_table(&s, "spoof_only", "id", &[("id", ColType::Text), ("author", ColType::Text)]);
        if create_empty {
            ensure_members_table(&s);
        }
        if disabled {
            put_policy(&s, &Caller::store(), POLICY_RBAC, json!({ "enabled": false })).unwrap();
        }
        put_policy(
            &s,
            &Caller::store(),
            POLICY_PROTECTED_WRITES,
            json!({ "human_only_tables": ["human_notes"] }),
        )
        .unwrap();
        put_policy(
            &s,
            &Caller::store(),
            POLICY_TABLE_RULES,
            json!({
                "tables": {
                    "items": { "caller_col": "author", "reject_untrusted_provenance": true },
                    "spoof_only": { "caller_col": "author" }
                }
            }),
        )
        .unwrap();
        put_policy(
            &s,
            &Caller::store(),
            POLICY_NODE_RULES,
            json!({
                "rules": [{
                    "selector": { "kinds": ["gated"] },
                    "role_gated_fields": {
                        "agent_f": "agent",
                        "member_f": "member",
                        "admin_f": "admin",
                        "owner_f": "owner"
                    }
                }]
            }),
        )
        .unwrap();
        s
    };
    let human_only_op = [tbl_put("human_notes", "h:1", &[("id", SqlVal::Text("h:1".into()))])];
    let item_op = |tbl: &str, author: &str| {
        [tbl_put(
            tbl,
            "i:1",
            &[
                ("id", SqlVal::Text("i:1".into())),
                ("author", SqlVal::Text(author.into())),
            ],
        )]
    };
    let gated_op = |field: &str, owner: &str| {
        [CommitOp::PutNode {
            id: Some("g:1".to_string()),
            tags: vec!["gated".to_string()],
            owner: owner.to_string(),
            body: json!({ field: true }),
        }]
    };
    let count_key = |keys: &[String], want: &str| keys.iter().filter(|k| k.as_str() == want).count();
    let assert_guest_untrusted = |eng: &Arc<DeclarativePolicyEngine>,
                                  s: &Store,
                                  ctx: &impromptu_store::CommitValidateContext,
                                  label: &str| {
        let who = ctx.caller.principal.as_str();
        let (ho, keys) =
            validate_commit_ctx_with_state(eng, s.backend().clone(), ctx, &human_only_op, |_| None);
        assert!(
            matches!(ho, Err(CommitError::PermissionDenied(ref m)) if m.contains("non-guest human")),
            "{label} human_only: {ho:?}"
        );
        let (self_item, _) = validate_commit_ctx_with_state(
            eng,
            s.backend().clone(),
            ctx,
            &item_op("items", who),
            |_| None,
        );
        assert!(
            matches!(self_item, Err(CommitError::PermissionDenied(ref m)) if m.contains("untrusted provenance")),
            "{label} reject_untrusted_provenance: {self_item:?}"
        );
        let (spoof, _) = validate_commit_ctx_with_state(
            eng,
            s.backend().clone(),
            ctx,
            &item_op("spoof_only", "human:bob"),
            |_| None,
        );
        assert!(
            matches!(spoof, Err(CommitError::PermissionDenied(ref m)) if m.contains("must equal caller")),
            "{label} caller_col spoof: {spoof:?}"
        );
        let (agent_f, _) = validate_commit_ctx_with_state(
            eng,
            s.backend().clone(),
            ctx,
            &gated_op("agent_f", who),
            |_| None,
        );
        assert!(
            matches!(agent_f, Err(CommitError::PermissionDenied(ref m)) if m.contains("lacks role agent")),
            "{label} role must be Guest (< Agent): {agent_f:?}"
        );
        keys
    };

    for disabled in [false, true] {
        // 1. Shared MultiUser (store:meta or populated store_members): all default-human case
        //    variants clamp to Guest + UntrustedData even with Owner + Directive, with no second
        //    tenancy probe when ctx_multi_user is false.
        for mode in ["meta", "members"] {
            let s = make_store(disabled, mode == "members");
            if mode == "meta" {
                s.set_multi_user(true).unwrap();
            } else {
                put_member_row(&s, "human:carol", "owner", "active");
            }
            let eng = Arc::new(DeclarativePolicyEngine::new());
            for ctx_mu in [false, true] {
                for who in ["human:owner", "human:OWNER", "HUMAN:OWNER"] {
                    for (priv_tier, ap) in [
                        (CommitPrivilege::Owner, dir),
                        (CommitPrivilege::Owner, None),
                        (CommitPrivilege::Admin, dir),
                        (CommitPrivilege::None, None),
                    ] {
                        let ctx = make_raw_validate_ctx(who, ctx_mu, priv_tier, ap, None);
                        let lbl = format!(
                            "disabled={disabled} mode={mode} ctx_mu={ctx_mu} {who} {priv_tier:?} {ap:?}"
                        );
                        let keys = assert_guest_untrusted(&eng, &s, &ctx, &lbl);
                        if !ctx_mu {
                            assert_eq!(count_key(&keys, "node:store:meta"), 1, "{lbl}: {keys:?}");
                            let want_sm = usize::from(mode == "members");
                            assert_eq!(
                                count_key(&keys, "table:store_members?limit=1"),
                                want_sm,
                                "{lbl}: {keys:?}"
                            );
                        } else if who != "human:owner" || priv_tier != CommitPrivilege::Owner {
                            assert_eq!(count_key(&keys, "node:store:meta"), 0, "{lbl}: {keys:?}");
                            assert_eq!(
                                count_key(&keys, "table:store_members?limit=1"),
                                0,
                                "{lbl}: {keys:?}"
                            );
                        }
                    }
                }
            }
        }

        // 2. Non-shared empty-roster store: ctx_multi_user = true preserves exact human:owner
        //    with Owner + Directive/None (downgrading Owner + Request to Member), clamps case
        //    variants and Admin/None to Guest + UntrustedData, fails closed on malformed probes,
        //    and keeps SingleUser (ctx_multi_user = false) human:owner as Owner.
        for create_empty in [false, true] {
            let s = make_store(disabled, create_empty);
            let eng = Arc::new(DeclarativePolicyEngine::new());
            for ap in [dir, None] {
                let ctx = make_raw_validate_ctx("human:owner", true, CommitPrivilege::Owner, ap, None);
                for (op_lbl, ops) in [
                    ("human_only", &human_only_op[..]),
                    ("spoof", &item_op("items", "human:bob")[..]),
                    ("owner_f", &gated_op("owner_f", "human:owner")[..]),
                ] {
                    let (res, _) =
                        validate_commit_ctx_with_state(&eng, s.backend().clone(), &ctx, ops, |_| {
                            None
                        });
                    assert!(
                        res.is_ok(),
                        "disabled={disabled} empty={create_empty} legacy owner {ap:?} {op_lbl}: {res:?}"
                    );
                }
            }
            // Exact human:owner + Owner + Request downgrades to Member (not Owner/Admin, not Guest).
            for (ap, mp) in [(req, None), (None, req), (dir, req), (req, dir)] {
                let ctx = make_raw_validate_ctx("human:owner", true, CommitPrivilege::Owner, ap, mp);
                let lbl = format!("disabled={disabled} empty={create_empty} legacy req ({ap:?},{mp:?})");
                for (op_lbl, ops) in [
                    ("human_only", &human_only_op[..]),
                    ("self_item", &item_op("items", "human:owner")[..]),
                    ("member_f", &gated_op("member_f", "human:owner")[..]),
                ] {
                    let (res, _) =
                        validate_commit_ctx_with_state(&eng, s.backend().clone(), &ctx, ops, |_| {
                            None
                        });
                    assert!(res.is_ok(), "{lbl} allow {op_lbl}: {res:?}");
                }
                for (op_lbl, ops) in [
                    ("spoof", &item_op("spoof_only", "human:bob")[..]),
                    ("admin_f", &gated_op("admin_f", "human:owner")[..]),
                    ("owner_f", &gated_op("owner_f", "human:owner")[..]),
                ] {
                    let (res, _) =
                        validate_commit_ctx_with_state(&eng, s.backend().clone(), &ctx, ops, |_| {
                            None
                        });
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "{lbl} deny {op_lbl}: {res:?}"
                    );
                }
            }
            for (who, priv_tier, ap) in [
                ("human:OWNER", CommitPrivilege::Owner, dir),
                ("HUMAN:OWNER", CommitPrivilege::Owner, dir),
                ("human:owner", CommitPrivilege::Admin, dir),
                ("human:owner", CommitPrivilege::Admin, req),
                ("human:owner", CommitPrivilege::None, dir),
                ("human:owner", CommitPrivilege::None, None),
            ] {
                let ctx = make_raw_validate_ctx(who, true, priv_tier, ap, None);
                let lbl = format!("disabled={disabled} empty={create_empty} {who} {priv_tier:?} {ap:?}");
                let keys = assert_guest_untrusted(&eng, &s, &ctx, &lbl);
                assert_eq!(count_key(&keys, "node:store:meta"), 0, "{lbl}: {keys:?}");
                assert_eq!(count_key(&keys, "table:store_members?limit=1"), 0, "{lbl}: {keys:?}");
            }
            // Malformed table:store_members?limit=1 fails closed with CommitError::Backend.
            for ap in [dir, req] {
                let ctx = make_raw_validate_ctx("human:owner", true, CommitPrivilege::Owner, ap, None);
                for bad in [json!({}), json!("bad"), serde_json::Value::Null, json!(3)] {
                    let val = bad.clone();
                    let (res, _) = validate_commit_ctx_with_state(
                        &eng,
                        s.backend().clone(),
                        &ctx,
                        &human_only_op,
                        move |k| (k == "table:store_members?limit=1").then(|| Ok(Some(val.clone()))),
                    );
                    assert!(
                        matches!(res, Err(CommitError::Backend(_))),
                        "disabled={disabled} empty={create_empty} ap={ap:?} bad={bad}: {res:?}"
                    );
                }
            }
            // Uniform empty-roster parity (ADR 0001): `Owner + Directive` is Owner;
            // `None` and `Owner + Request` stay Member (human_only ok, owner-only denied),
            // each with a single effective-tenancy probe.
            for (priv_tier, ap, is_owner) in [
                (CommitPrivilege::None, None, false),
                (CommitPrivilege::Owner, dir, true),
                (CommitPrivilege::Owner, req, false),
            ] {
                let ctx = make_raw_validate_ctx("human:owner", false, priv_tier, ap, None);
                for (op_lbl, ops) in [
                    ("human_only", &human_only_op[..]),
                    ("spoof", &item_op("items", "human:bob")[..]),
                    ("owner_f", &gated_op("owner_f", "human:owner")[..]),
                ] {
                    let (res, keys) =
                        validate_commit_ctx_with_state(&eng, s.backend().clone(), &ctx, ops, |_| {
                            None
                        });
                    if is_owner || op_lbl == "human_only" {
                        assert!(
                            res.is_ok(),
                            "disabled={disabled} empty={create_empty} su {priv_tier:?} {ap:?} {op_lbl}: {res:?}"
                        );
                    } else {
                        assert!(
                            matches!(res, Err(CommitError::PermissionDenied(_))),
                            "disabled={disabled} empty={create_empty} su {priv_tier:?} {ap:?} {op_lbl}: {res:?}"
                        );
                    }
                    assert_eq!(count_key(&keys, "node:store:meta"), 1, "su {op_lbl}: {keys:?}");
                    assert_eq!(
                        count_key(&keys, "table:store_members?limit=1"),
                        1,
                        "su {op_lbl}: {keys:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn multi_user_owner_request_downgrades_subject_role_to_member() {
    use impromptu_store::{CommitPrivilege, DeclarativePolicyEngine};

    let req = Some(CommitProvenance::Request);
    let dir = Some(CommitProvenance::Directive);
    let req_pairs = [(req, None), (None, req), (dir, req), (req, dir)];
    let allow_pairs = [(dir, None), (None, dir), (dir, dir), (None, None)];

    let item_op = |author: &str| {
        [tbl_put(
            "items",
            "i:1",
            &[
                ("id", SqlVal::Text("i:1".into())),
                ("author", SqlVal::Text(author.into())),
            ],
        )]
    };
    let self_pk_op = |pk: &str| [tbl_put("prefs", pk, &[("id", SqlVal::Text(pk.into()))])];
    let gated_op = |field: &str, owner: &str| {
        [CommitOp::PutNode {
            id: Some("g:1".to_string()),
            tags: vec!["gated".to_string()],
            owner: owner.to_string(),
            body: json!({ field: true }),
        }]
    };
    let policy_op = |owner: &str| {
        [CommitOp::PutNode {
            id: Some(POLICY_EDGE_RULES.to_string()),
            tags: vec!["policy".to_string()],
            owner: owner.to_string(),
            body: json!({ "rules": {} }),
        }]
    };
    let ping_op = |owner: &str| {
        [CommitOp::PutNode {
            id: Some("n:ping".to_string()),
            tags: vec!["note".to_string(), "ping:human:carol".to_string()],
            owner: owner.to_string(),
            body: json!({}),
        }]
    };
    let admin_tbl_op = [tbl_put("admin_cfg", "a:1", &[("id", SqlVal::Text("a:1".into()))])];
    let elev_tbl_op = [tbl_put("elevations", "e:1", &[("id", SqlVal::Text("e:1".into()))])];
    let elev_node_op = |owner: &str| put_kind_op("elev:1", "note", owner);
    let add_member_op = [member_put("store_members", "human:dave", "member", "active")];
    let add_owner_op = [member_put("store_members", "human:dave", "owner", "active")];

    let seed_common = |s: &Store| {
        ensure_table(s, "items", "id", &[("id", ColType::Text), ("author", ColType::Text)]);
        ensure_table(s, "prefs", "id", &[("id", ColType::Text)]);
        ensure_table(s, "admin_cfg", "id", &[("id", ColType::Text)]);
        ensure_table(s, "elevations", "id", &[("id", ColType::Text)]);
        put_policy(
            s,
            &Caller::store(),
            POLICY_TABLE_RULES,
            json!({
                "tables": {
                    "items": { "caller_col": "author", "reject_untrusted_provenance": true },
                    "prefs": { "pk_format": { "kind": "caller_self" } }
                }
            }),
        )
        .unwrap();
        put_policy(
            s,
            &Caller::store(),
            POLICY_NODE_RULES,
            json!({
                "rules": [{
                    "selector": { "kinds": ["gated"] },
                    "role_gated_fields": {
                        "member_f": "member",
                        "admin_f": "admin",
                        "owner_f": "owner"
                    }
                }]
            }),
        )
        .unwrap();
        put_policy(
            s,
            &Caller::store(),
            POLICY_TAG_RULES,
            json!({
                "rules": [{
                    "prefix": "ping:",
                    "provenance_min_for_human_target": "directive",
                    "allow_self_human_target": false
                }]
            }),
        )
        .unwrap();
    };

    for (label, with_rbac, use_members, set_meta, ctx_mu) in [
        ("no_rbac_ctx_mu", false, false, false, true),
        ("no_rbac_meta", false, false, true, false),
        ("no_rbac_members", false, true, false, false),
        ("rbac_static_ctx_mu", true, false, false, true),
        ("rbac_static_meta", true, false, true, false),
        ("rbac_members_only", true, true, false, false),
    ] {
        let s = in_memory_store();
        seed_common(&s);
        if set_meta {
            s.set_multi_user(true).unwrap();
        }
        if use_members {
            ensure_members_table(&s);
            put_member_row(&s, "human:alice", "owner", "active");
            put_member_row(&s, "human:bob", "admin", "active");
        }
        if with_rbac {
            let tenancy = (!use_members).then(|| {
                json!({
                    "mode": "multi_user",
                    "owners": ["human:alice"],
                    "members": { "human:bob": "admin" }
                })
            });
            let mut doc = tiered_rbac_doc(tenancy, use_members);
            doc["elevations_table"] = json!("elevations");
            doc["elevations_node_prefix"] = json!("elev:");
            doc["table_rules"] = json!({ "admin_cfg": { "write_min_role": "admin" } });
            put_policy(&s, &Caller::store(), POLICY_RBAC, doc).unwrap();
        }
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let run = |ctx: &impromptu_store::CommitValidateContext, ops: &[CommitOp]| {
            validate_commit_ctx_with_state(&eng, s.backend().clone(), ctx, ops, |_| None).0
        };

        // Owner + Request (all 4 clamped pairs) -> Member.
        for (ap, mp) in req_pairs {
            let ctx = make_validate_ctx("human:alice", ctx_mu, CommitPrivilege::Owner, ap, mp);
            let tag = format!("{label} owner ({ap:?},{mp:?})");
            for (op_lbl, ops) in [
                ("spoof", &item_op("human:bob")[..]),
                ("other_pref", &self_pk_op("human:bob")[..]),
                ("admin_f", &gated_op("admin_f", "human:alice")[..]),
                ("owner_f", &gated_op("owner_f", "human:alice")[..]),
                ("policy", &policy_op("human:alice")[..]),
            ] {
                let res = run(&ctx, ops);
                assert!(
                    matches!(res, Err(CommitError::PermissionDenied(_))),
                    "{tag} deny {op_lbl}: {res:?}"
                );
            }
            for (op_lbl, ops) in [
                ("self_item", &item_op("human:alice")[..]),
                ("self_pref", &self_pk_op("human:alice")[..]),
                ("member_f", &gated_op("member_f", "human:alice")[..]),
            ] {
                let res = run(&ctx, ops);
                assert!(res.is_ok(), "{tag} allow {op_lbl}: {res:?}");
            }
            if with_rbac {
                for (op_lbl, ops) in [
                    ("owner_doc", &put_kind_op("o:1", "owner_doc", "human:alice")[..]),
                    ("admin_doc", &put_kind_op("a:1", "admin_doc", "human:alice")[..]),
                    ("admin_cfg", &admin_tbl_op[..]),
                    ("elev_tbl", &elev_tbl_op[..]),
                    ("elev_node", &elev_node_op("human:alice")[..]),
                ] {
                    let res = run(&ctx, ops);
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "{tag} deny {op_lbl}: {res:?}"
                    );
                }
                if use_members {
                    let res = run(&ctx, &add_member_op);
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "{tag} deny members_table: {res:?}"
                    );
                }
                let m_res = run(&ctx, &put_kind_op("m:1", "member_doc", "human:alice"));
                assert!(m_res.is_ok(), "{tag} allow member_doc: {m_res:?}");
            }

            // Admin + Request stays Admin (passes Admin gates, denied on Owner gates).
            let actx = make_validate_ctx("human:bob", ctx_mu, CommitPrivilege::Admin, ap, mp);
            assert!(run(&actx, &gated_op("admin_f", "human:bob")).is_ok(), "{label} admin_f");
            assert!(run(&actx, &item_op("human:bob")).is_ok(), "{label} admin self_item");
            assert!(matches!(
                run(&actx, &gated_op("owner_f", "human:bob")),
                Err(CommitError::PermissionDenied(_))
            ));
            assert!(matches!(
                run(&actx, &item_op("human:alice")),
                Err(CommitError::PermissionDenied(_))
            ));
            assert!(matches!(
                run(&actx, &policy_op("human:bob")),
                Err(CommitError::PermissionDenied(_))
            ));
            if with_rbac {
                assert!(run(&actx, &put_kind_op("a:2", "admin_doc", "human:bob")).is_ok());
                assert!(run(&actx, &admin_tbl_op).is_ok());
                assert!(matches!(
                    run(&actx, &put_kind_op("o:2", "owner_doc", "human:bob")),
                    Err(CommitError::PermissionDenied(_))
                ));
                if use_members {
                    assert!(run(&actx, &add_member_op).is_ok(), "{label} admin add member");
                    assert!(matches!(
                        run(&actx, &add_owner_op),
                        Err(CommitError::PermissionDenied(_))
                    ));
                }
            }

            // Caller::store() stays Owner / Directive even with Request provenance.
            let mut sctx = make_validate_ctx(STORE_PRINCIPAL, ctx_mu, CommitPrivilege::Owner, ap, mp);
            sctx.caller = Caller::store();
            assert!(run(&sctx, &item_op("human:bob")).is_ok(), "{label} store spoof");
            assert!(run(&sctx, &gated_op("owner_f", STORE_PRINCIPAL)).is_ok(), "{label} store owner_f");
            assert!(run(&sctx, &policy_op(STORE_PRINCIPAL)).is_ok(), "{label} store policy");
            assert!(run(&sctx, &ping_op(STORE_PRINCIPAL)).is_ok(), "{label} store directive");
        }

        // Owner + Directive / None stays Owner.
        for (ap, mp) in allow_pairs {
            let ctx = make_validate_ctx("human:alice", ctx_mu, CommitPrivilege::Owner, ap, mp);
            let tag = format!("{label} owner ({ap:?},{mp:?})");
            assert!(run(&ctx, &item_op("human:bob")).is_ok(), "{tag} spoof");
            assert!(run(&ctx, &self_pk_op("human:bob")).is_ok(), "{tag} other_pref");
            assert!(run(&ctx, &gated_op("owner_f", "human:alice")).is_ok(), "{tag} owner_f");
            assert!(run(&ctx, &policy_op("human:alice")).is_ok(), "{tag} policy");
            if with_rbac {
                assert!(run(&ctx, &put_kind_op("o:1", "owner_doc", "human:alice")).is_ok());
                assert!(run(&ctx, &admin_tbl_op).is_ok());
                assert!(run(&ctx, &elev_tbl_op).is_ok());
                assert!(run(&ctx, &elev_node_op("human:alice")).is_ok());
                if use_members {
                    assert!(run(&ctx, &add_owner_op).is_ok(), "{tag} add owner");
                }
            }
        }
    }

    // SingleUser Owner + Request stays Owner for both rbac == None and rbac == Some.
    for with_rbac in [false, true] {
        let s = in_memory_store();
        seed_common(&s);
        if with_rbac {
            let mut doc = tiered_rbac_doc(
                Some(json!({ "mode": "single_user", "owner": "human:alice" })),
                false,
            );
            doc["table_rules"] = json!({ "admin_cfg": { "write_min_role": "admin" } });
            put_policy(&s, &Caller::store(), POLICY_RBAC, doc).unwrap();
        }
        let eng = Arc::new(DeclarativePolicyEngine::new());
        // Owner + Request downgrades to Member uniformly for all N (ADR 0001).
        for (ap, mp) in req_pairs {
            let ctx = make_validate_ctx("human:alice", false, CommitPrivilege::Owner, ap, mp);
            let run = |ops: &[CommitOp]| {
                validate_commit_ctx_with_state(&eng, s.backend().clone(), &ctx, ops, |_| None).0
            };
            assert!(matches!(run(&item_op("human:bob")), Err(CommitError::PermissionDenied(_))), "su rbac={with_rbac} spoof");
            assert!(matches!(run(&gated_op("owner_f", "human:alice")), Err(CommitError::PermissionDenied(_))), "su rbac={with_rbac} owner_f");
            assert!(matches!(run(&policy_op("human:alice")), Err(CommitError::PermissionDenied(_))), "su rbac={with_rbac} policy");
            if with_rbac {
                assert!(matches!(run(&put_kind_op("o:1", "owner_doc", "human:alice")), Err(CommitError::PermissionDenied(_))));
                assert!(matches!(run(&admin_tbl_op), Err(CommitError::PermissionDenied(_))));
            }
        }
    }
}

#[test]
fn rbac_probes_store_members_tenancy_for_absent_or_custom_members_table() {
    use impromptu_store::{CommitPrivilege, DeclarativePolicyEngine, StoreReadFn};
    use std::cell::RefCell;

    let policy_op = |owner: &str| {
        [CommitOp::PutNode {
            id: Some(POLICY_EDGE_RULES.to_string()),
            tags: vec!["policy".to_string()],
            owner: owner.to_string(),
            body: json!({ "rules": {} }),
        }]
    };
    let count_sm_limit1 = |keys: &[String]| {
        keys.iter()
            .filter(|k| k.as_str() == "table:store_members?limit=1")
            .count()
    };

    // 1. store:meta absent, store_members populated: members_table None and empty custom_members
    //    both treat the store as MultiUser on commit and read, and fail closed on malformed probes.
    for members_tbl in [None, Some("custom_members")] {
        for (t_lbl, tenancy) in [
            ("none", None),
            ("su_owner", Some(json!({ "mode": "single_user", "owner": "human:owner" }))),
            ("su_alice", Some(json!({ "mode": "single_user", "owner": "human:alice" }))),
            ("mu_owner", Some(json!({ "mode": "multi_user", "owners": ["human:owner", "human:alice"] }))),
        ] {
            let s = in_memory_store();
            ensure_members_table(&s);
            put_member_row(&s, "human:carol", "owner", "active");
            if let Some(tbl) = members_tbl {
                ensure_nullable_members_table(&s, tbl);
            }
            let pub_n = put_node_as_store(&s, "doc:pub", &["public"], STORE_PRINCIPAL, json!({}));
            let mut doc = tiered_rbac_doc(tenancy, false);
            if let Some(tbl) = members_tbl {
                doc["members_table"] = json!(tbl);
            }
            put_policy(&s, &Caller::store(), POLICY_RBAC, doc).unwrap();
            let eng = Arc::new(DeclarativePolicyEngine::new());
            let authz = eng.read_authorizer();
            let rf = |req: StoreRead| s.backend().read(req);
            let r: &StoreReadFn<'_> = &rf;
            let lbl = format!("tbl={members_tbl:?} tenancy={t_lbl}");

            for (def_p, is_h) in [
                ("human:owner", true),
                ("human:OWNER", true),
                ("HUMAN:OWNER", false),
            ] {
                let dc = read_ctx(def_p, is_h, false);
                assert_eq!(authz.allows_owner_only(&dc, Some(r)), Ok(false), "{lbl}/{def_p} oo");
                assert_eq!(authz.can_read_node(&dc, &pub_n, Some(r)), Ok(false), "{lbl}/{def_p} pub");
                let ctx = make_raw_validate_ctx(
                    def_p,
                    false,
                    CommitPrivilege::Owner,
                    Some(CommitProvenance::Directive),
                    None,
                );
                let (cres, _) = validate_commit_ctx_with_state(
                    &eng,
                    s.backend().clone(),
                    &ctx,
                    &put_kind_op("c:1", "comment", def_p),
                    |_| None,
                );
                assert!(
                    matches!(cres, Err(CommitError::PermissionDenied(ref m)) if m.contains("revoked")),
                    "{lbl}/{def_p} commit: {cres:?}"
                );
                let (pres, _) = validate_commit_ctx_with_state(
                    &eng,
                    s.backend().clone(),
                    &ctx,
                    &policy_op(def_p),
                    |_| None,
                );
                assert!(matches!(pres, Err(CommitError::PermissionDenied(_))), "{lbl}/{def_p} pol: {pres:?}");
            }

            if !matches!(t_lbl, "mu_owner" | "su_alice") {
                let alice_r = read_ctx("human:alice", true, false);
                assert_eq!(authz.allows_owner_only(&alice_r, Some(r)), Ok(false), "{lbl} alice oo");
                assert_eq!(
                    authz.can_read_table(&alice_r, "notes", Some(r)),
                    Ok(t_lbl == "none"),
                    "{lbl} alice notes"
                );
                let alice_c =
                    make_validate_ctx("human:alice", false, CommitPrivilege::None, None, None);
                let (ores, _) = validate_commit_ctx_with_state(
                    &eng,
                    s.backend().clone(),
                    &alice_c,
                    &put_kind_op("o:1", "owner_doc", "human:alice"),
                    |_| None,
                );
                assert!(
                    matches!(ores, Err(CommitError::PermissionDenied(_))),
                    "{lbl} alice owner_doc: {ores:?}"
                );
                let (pres, _) = validate_commit_ctx_with_state(
                    &eng,
                    s.backend().clone(),
                    &alice_c,
                    &policy_op("human:alice"),
                    |_| None,
                );
                assert!(matches!(pres, Err(CommitError::PermissionDenied(_))), "{lbl} alice pol: {pres:?}");
            }

            // Malformed store_members probe fails closed on both commit and read.
            let owner_ctx =
                make_raw_validate_ctx("human:owner", false, CommitPrivilege::Owner, None, None);
            for bad in [json!({}), json!("bad"), serde_json::Value::Null, json!(5)] {
                let val = bad.clone();
                let (bres, _) = validate_commit_ctx_with_state(
                    &eng,
                    s.backend().clone(),
                    &owner_ctx,
                    &put_kind_op("c:bad", "comment", "human:owner"),
                    move |k| (k == "table:store_members?limit=1").then(|| Ok(Some(val.clone()))),
                );
                assert!(matches!(bres, Err(CommitError::Backend(_))), "{lbl} bad={bad}: {bres:?}");
            }
            let bad_rf = |req: StoreRead| match &req {
                StoreRead::TableQuery { table, query }
                    if table == "store_members" && query.limit == Some(1) =>
                {
                    Ok(StoreReadResult::Node(None))
                }
                _ => s.backend().read(req),
            };
            assert!(
                authz.allows_owner_only(&read_ctx("human:owner", true, false), Some(&bad_rf)).is_err(),
                "{lbl} read malformed probe"
            );
            let err_rf = |req: StoreRead| match &req {
                StoreRead::TableQuery { table, query }
                    if table == "store_members" && query.limit == Some(1) =>
                {
                    Err("backend boom".into())
                }
                _ => s.backend().read(req),
            };
            assert!(
                authz.allows_owner_only(&read_ctx("human:owner", true, false), Some(&err_rf)).is_err(),
                "{lbl} read error probe"
            );
        }
    }

    // 2. members_table == "store_members" (including " STORE_MEMBERS "): 0 duplicate limit=1
    //    store_members reads when empty, and still detects populated store_members via the
    //    canonical scan (including on case-sensitive in-memory reads).
    for tbl in ["store_members", " STORE_MEMBERS "] {
        let s = in_memory_store();
        ensure_members_table(&s);
        let mut doc = tiered_rbac_doc(None, false);
        doc["members_table"] = json!(tbl);
        put_policy(&s, &Caller::store(), POLICY_RBAC, doc).unwrap();
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let authz = eng.read_authorizer();

        let owner_ctx =
            make_raw_validate_ctx("human:owner", false, CommitPrivilege::Owner, None, None);
        let (cres, keys) = validate_commit_ctx_with_state(
            &eng,
            s.backend().clone(),
            &owner_ctx,
            &put_kind_op("o:1", "owner_doc", "human:owner"),
            |_| None,
        );
        assert!(cres.is_ok(), "empty tbl={tbl:?} commit: {cres:?}");
        assert_eq!(count_sm_limit1(&keys), 0, "empty tbl={tbl:?} commit keys: {keys:?}");
        assert_eq!(
            keys.iter().filter(|k| k.as_str() == "table:store_members?limit=10000").count(),
            1,
            "empty tbl={tbl:?} single scan: {keys:?}"
        );

        let queries = RefCell::new(Vec::new());
        let rec_rf = |req: StoreRead| {
            if let StoreRead::TableQuery { ref table, ref query } = req {
                queries.borrow_mut().push((table.clone(), query.limit));
            }
            s.backend().read(req)
        };
        assert_eq!(
            authz.allows_owner_only(&read_ctx("human:owner", true, false), Some(&rec_rf)),
            Ok(true),
            "empty tbl={tbl:?} read"
        );
        assert_eq!(
            *queries.borrow(),
            vec![("store_members".to_string(), Some(10_000))],
            "empty tbl={tbl:?} read queries"
        );

        // Populated store_members is still seen with 0 duplicate limit=1 reads.
        put_member_row(&s, "human:carol", "owner", "active");
        let (pop_c, pop_keys) = validate_commit_ctx_with_state(
            &eng,
            s.backend().clone(),
            &owner_ctx,
            &put_kind_op("c:1", "comment", "human:owner"),
            |_| None,
        );
        assert!(
            matches!(pop_c, Err(CommitError::PermissionDenied(ref m)) if m.contains("revoked")),
            "populated tbl={tbl:?} commit: {pop_c:?}"
        );
        assert_eq!(count_sm_limit1(&pop_keys), 0, "populated tbl={tbl:?} keys: {pop_keys:?}");
        queries.borrow_mut().clear();
        assert_eq!(
            authz.allows_owner_only(&read_ctx("human:owner", true, false), Some(&rec_rf)),
            Ok(false),
            "populated tbl={tbl:?} read"
        );
        assert_eq!(
            *queries.borrow(),
            vec![("store_members".to_string(), Some(10_000))],
            "populated tbl={tbl:?} read queries"
        );
    }

    // 3. Non-empty custom_members: 0 store_members probes (including for an unlisted agent that
    //    falls past resolve_role_from_member_rows into the tenancy check).
    {
        let s = in_memory_store();
        ensure_nullable_members_table(&s, "custom_members");
        put_row_in_table(&s, "custom_members", "human:alice", "owner", "active");
        let mut doc = tiered_rbac_doc(None, false);
        doc["members_table"] = json!("custom_members");
        put_policy(&s, &Caller::store(), POLICY_RBAC, doc).unwrap();
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let authz = eng.read_authorizer();

        for (who, is_h, op, want_ok) in [
            ("human:alice", true, put_kind_op("o:1", "owner_doc", "human:alice"), true),
            ("human:owner", true, put_kind_op("c:1", "comment", "human:owner"), false),
            ("agent:w1", false, put_kind_op("a:1", "agent_doc", "agent:w1"), true),
        ] {
            let ctx = make_raw_validate_ctx(who, false, CommitPrivilege::None, None, None);
            let (cres, keys) =
                validate_commit_ctx_with_state(&eng, s.backend().clone(), &ctx, &op, |_| None);
            assert_eq!(cres.is_ok(), want_ok, "custom non-empty {who}: {cres:?}");
            assert!(
                !keys.iter().any(|k| k.starts_with("table:store_members")),
                "custom non-empty {who} must not probe store_members: {keys:?}"
            );
            let queries = RefCell::new(Vec::new());
            let rec_rf = |req: StoreRead| {
                if let StoreRead::TableQuery { ref table, .. } = req {
                    queries.borrow_mut().push(table.clone());
                }
                s.backend().read(req)
            };
            let _ = authz.can_read_table(&read_ctx(who, is_h, false), "notes", Some(&rec_rf)).unwrap();
            assert!(
                !queries.borrow().iter().any(|t| t.trim().eq_ignore_ascii_case("store_members")),
                "custom non-empty {who} read queries: {:?}",
                *queries.borrow()
            );
        }
    }
}

#[test]
fn lease_validator_clamps_multi_user_admin_delete_lazily() {
    use impromptu_store::{lease_commit_validator, CommitPrivilege};

    let validator = lease_commit_validator();
    let req = Some(CommitProvenance::Request);
    let dir = Some(CommitProvenance::Directive);
    let req_pairs = [(req, None), (None, req), (dir, req), (req, dir)];
    let allow_pairs = [(dir, None), (None, dir), (dir, dir), (None, None)];
    let has_tenancy_read = |keys: &[String]| {
        keys.iter()
            .any(|k| k == "node:store:meta" || k.starts_with("table:store_members"))
    };
    let make_lease_store = |mode: &str| {
        let s = in_memory_store();
        match mode {
            "meta" => {
                s.set_multi_user(true).unwrap();
            }
            "members" => {
                ensure_members_table(&s);
                put_member_row(&s, "human:carol", "owner", "active");
            }
            "empty" => ensure_members_table(&s),
            "missing" => {}
            other => panic!("unexpected mode: {other}"),
        }
        put_node_as_store(
            &s,
            "lease:job:done",
            &[LEASE_NODE_KIND, LEASE_COMPLETED_TAG],
            "agent:w1",
            json!({
                "holder_principal": "agent:w1",
                "holder_boot_id": "",
                "fencing_token": 1,
                "acquired_at_ms": 500,
                "expires_at_ms": 0,
                "ttl_ms": DEFAULT_LEASE_TTL_MS,
                "completed_at_ms": 900
            }),
        );
        if matches!(mode, "missing" | "empty") {
            put_node_as_store(
                &s,
                "lease:job:active",
                &[LEASE_NODE_KIND],
                "human:owner",
                json!({
                    "holder_principal": "human:owner",
                    "holder_boot_id": "b1",
                    "fencing_token": 1,
                    "acquired_at_ms": 500,
                    "expires_at_ms": 500 + DEFAULT_LEASE_TTL_MS,
                    "ttl_ms": DEFAULT_LEASE_TTL_MS
                }),
            );
        }
        s
    };
    let del_op = |actor: &str| {
        [CommitOp::DeleteNode {
            id: "lease:job:done".to_string(),
            actor: actor.to_string(),
        }]
    };
    let run = |s: &Store, ctx: &impromptu_store::CommitValidateContext, ops: &[CommitOp]| {
        validate_with_recording_state(validator.as_ref(), s.backend().clone(), ctx, ops, |_| None)
    };

    // 1. MultiUser modes: ctx_mu = true (non-shared missing/empty), store:meta, populated store_members.
    for (mode, ctx_mu, shared) in [
        ("missing", true, false),
        ("empty", true, false),
        ("meta", false, true),
        ("meta", true, true),
        ("members", false, true),
        ("members", true, true),
    ] {
        let s = make_lease_store(mode);
        let lbl = format!("mode={mode} ctx_mu={ctx_mu}");

        // Owner + Request (via auth or meta provenance) denied for both default and non-default.
        for who in ["human:alice", "human:owner"] {
            for (ap, mp) in req_pairs {
                let ctx = make_raw_validate_ctx(who, ctx_mu, CommitPrivilege::Owner, ap, mp);
                let (res, keys) = run(&s, &ctx, &del_op(who));
                assert!(
                    matches!(res, Err(CommitError::PermissionDenied(ref m)) if m.contains("cannot delete lease")),
                    "{lbl} {who} owner+req ({ap:?},{mp:?}): {res:?}"
                );
                if ctx_mu {
                    assert!(!has_tenancy_read(&keys), "{lbl} {who} ({ap:?},{mp:?}): {keys:?}");
                }
            }
        }

        // Case variants of human:owner (even Owner + Directive) and human:owner Admin denied.
        for (who, priv_tier, ap) in [
            ("human:OWNER", CommitPrivilege::Owner, dir),
            ("human:OWNER", CommitPrivilege::Owner, None),
            ("HUMAN:OWNER", CommitPrivilege::Owner, dir),
            ("human:owner", CommitPrivilege::Admin, dir),
            ("human:owner", CommitPrivilege::Admin, req),
            ("human:owner", CommitPrivilege::Admin, None),
        ] {
            let ctx = make_raw_validate_ctx(who, ctx_mu, priv_tier, ap, None);
            let (res, keys) = run(&s, &ctx, &del_op(who));
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(ref m)) if m.contains("cannot delete lease")),
                "{lbl} {who} {priv_tier:?} {ap:?}: {res:?}"
            );
            if (ctx_mu && who != "human:owner") || who == "HUMAN:OWNER" {
                assert!(!has_tenancy_read(&keys), "{lbl} {who} {priv_tier:?}: {keys:?}");
            }
        }

        // Exact human:owner + Owner + Directive/None: denied when shared, allowed on non-shared
        // empty-roster store (legacy static owner).
        for (ap, mp) in allow_pairs {
            let ctx = make_raw_validate_ctx("human:owner", ctx_mu, CommitPrivilege::Owner, ap, mp);
            let (res, _) = run(&s, &ctx, &del_op("human:owner"));
            if shared {
                assert!(
                    matches!(res, Err(CommitError::PermissionDenied(ref m)) if m.contains("cannot delete lease")),
                    "{lbl} exact owner ({ap:?},{mp:?}): {res:?}"
                );
            } else {
                assert!(res.is_ok(), "{lbl} legacy exact owner ({ap:?},{mp:?}): {res:?}");
            }
        }

        // Non-default Admin + Request, non-default Owner + Directive/None, and Caller::store()
        // all succeed with 0 tenancy probes.
        for (ap, mp) in req_pairs {
            let actx = make_raw_validate_ctx("human:bob", ctx_mu, CommitPrivilege::Admin, ap, mp);
            let (res, keys) = run(&s, &actx, &del_op("human:bob"));
            assert!(res.is_ok(), "{lbl} admin+req ({ap:?},{mp:?}): {res:?}");
            assert!(!has_tenancy_read(&keys), "{lbl} admin+req keys: {keys:?}");
        }
        for (ap, mp) in allow_pairs {
            let octx = make_raw_validate_ctx("human:alice", ctx_mu, CommitPrivilege::Owner, ap, mp);
            let (res, keys) = run(&s, &octx, &del_op("human:alice"));
            assert!(res.is_ok(), "{lbl} owner ({ap:?},{mp:?}): {res:?}");
            assert!(!has_tenancy_read(&keys), "{lbl} owner keys: {keys:?}");
        }
        let mut sctx = make_validate_ctx(STORE_PRINCIPAL, ctx_mu, CommitPrivilege::None, req, None);
        sctx.caller = Caller::store();
        let (sres, skeys) = run(&s, &sctx, &del_op(STORE_PRINCIPAL));
        assert!(sres.is_ok(), "{lbl} store: {sres:?}");
        assert!(!has_tenancy_read(&skeys), "{lbl} store keys: {skeys:?}");
    }

    // 2. SingleUser (ctx_mu = false, missing/empty): human:owner and Owner + Request allowed;
    //    malformed store_members probe fails closed (for both ctx_mu = false and ctx_mu = true).
    for mode in ["missing", "empty"] {
        let s = make_lease_store(mode);
        for (who, priv_tier, ap, mp) in [
            ("human:owner", CommitPrivilege::Owner, dir, None),
            ("human:owner", CommitPrivilege::Owner, None, None),
            ("human:owner", CommitPrivilege::Owner, req, None),
            ("human:owner", CommitPrivilege::Admin, req, None),
            ("human:alice", CommitPrivilege::Owner, req, None),
            ("human:alice", CommitPrivilege::Owner, dir, req),
        ] {
            let ctx = make_raw_validate_ctx(who, false, priv_tier, ap, mp);
            let (res, _) = run(&s, &ctx, &del_op(who));
            assert!(res.is_ok(), "su {mode} {who} {priv_tier:?} ({ap:?},{mp:?}): {res:?}");
        }
        for (who, priv_tier, ap) in [
            ("human:alice", CommitPrivilege::Owner, dir),
            ("human:bob", CommitPrivilege::Admin, req),
        ] {
            let ctx = make_raw_validate_ctx(who, false, priv_tier, ap, None);
            let (res, keys) = run(&s, &ctx, &del_op(who));
            assert!(res.is_ok(), "su {mode} {who}: {res:?}");
            assert!(!has_tenancy_read(&keys), "su {mode} {who} keys: {keys:?}");
        }
        for (who, ctx_mu, ap) in [
            ("human:owner", false, dir),
            ("human:owner", true, dir),
            ("human:alice", false, req),
        ] {
            let ctx = make_raw_validate_ctx(who, ctx_mu, CommitPrivilege::Owner, ap, None);
            for bad in [json!({}), json!("bad"), serde_json::Value::Null, json!(11)] {
                let val = bad.clone();
                let (res, _) = validate_with_recording_state(
                    validator.as_ref(),
                    s.backend().clone(),
                    &ctx,
                    &del_op(who),
                    move |k| (k == "table:store_members?limit=1").then(|| Ok(Some(val.clone()))),
                );
                assert!(
                    matches!(res, Err(CommitError::Backend(_))),
                    "malformed {mode} {who} ctx_mu={ctx_mu} bad={bad}: {res:?}"
                );
            }
        }

        // 3. Acquire, renew, and release perform 0 tenancy probes even for human:owner with
        //    Owner + Directive/Request (ctx_mu false and true).
        let acquire_op = [CommitOp::PutNode {
            id: Some("lease:job:new".to_string()),
            tags: vec![LEASE_NODE_KIND.to_string()],
            owner: "human:owner".to_string(),
            body: json!({
                "holder_principal": "human:owner",
                "holder_boot_id": "b1",
                "fencing_token": 1,
                "acquired_at_ms": 1_000,
                "expires_at_ms": 1_000 + DEFAULT_LEASE_TTL_MS,
                "ttl_ms": DEFAULT_LEASE_TTL_MS
            }),
        }];
        let renew_op = [CommitOp::PatchNode {
            id: "lease:job:active".to_string(),
            patch: json!({ "expires_at_ms": 1_000 + DEFAULT_LEASE_TTL_MS }),
            actor: "human:owner".to_string(),
        }];
        let release_op = [CommitOp::PatchNode {
            id: "lease:job:active".to_string(),
            patch: json!({ "holder_boot_id": "", "expires_at_ms": 0 }),
            actor: "human:owner".to_string(),
        }];
        for ctx_mu in [false, true] {
            for ap in [dir, req] {
                let ctx =
                    make_raw_validate_ctx("human:owner", ctx_mu, CommitPrivilege::Owner, ap, None);
                for (op_lbl, ops) in [
                    ("acquire", &acquire_op[..]),
                    ("renew", &renew_op[..]),
                    ("release", &release_op[..]),
                ] {
                    let (res, keys) = run(&s, &ctx, ops);
                    assert!(res.is_ok(), "{mode} ctx_mu={ctx_mu} {ap:?} {op_lbl}: {res:?}");
                    assert!(
                        !has_tenancy_read(&keys),
                        "{mode} ctx_mu={ctx_mu} {ap:?} {op_lbl} keys: {keys:?}"
                    );
                }
            }
        }
    }

    // 4. Multi-lease delete batch probes store_members/store:meta at most once.
    {
        let s = make_lease_store("empty");
        put_node_as_store(
            &s,
            "lease:job:done2",
            &[LEASE_NODE_KIND, LEASE_COMPLETED_TAG],
            "agent:w1",
            json!({
                "holder_principal": "agent:w1",
                "holder_boot_id": "",
                "fencing_token": 1,
                "acquired_at_ms": 500,
                "expires_at_ms": 0,
                "ttl_ms": DEFAULT_LEASE_TTL_MS,
                "completed_at_ms": 900
            }),
        );
        let batch = [
            CommitOp::DeleteNode {
                id: "lease:job:done".to_string(),
                actor: "human:owner".to_string(),
            },
            CommitOp::DeleteNode {
                id: "lease:job:done2".to_string(),
                actor: "human:owner".to_string(),
            },
        ];
        let ctx = make_raw_validate_ctx("human:owner", true, CommitPrivilege::Owner, dir, None);
        let (res, keys) = run(&s, &ctx, &batch);
        assert!(res.is_ok(), "batch delete: {res:?}");
        assert_eq!(keys.iter().filter(|k| k.as_str() == "node:store:meta").count(), 1, "{keys:?}");
        assert_eq!(
            keys.iter().filter(|k| k.as_str() == "table:store_members?limit=1").count(),
            1,
            "{keys:?}"
        );
    }
}

fn seed_multi_user_system_store(mode: &str) -> Store {
    let sc = Caller::store();
    let store = match mode {
        "empty" => in_memory_store().with_protected_writes(ProtectedWrites::empty()),
        _ => in_memory_store(),
    };
    store.set_multi_user(true).unwrap();
    ensure_table(
        &store,
        "store_members",
        "principal",
        &[
            ("principal", ColType::Text),
            ("role", ColType::Text),
            ("status", ColType::Text),
        ],
    );
    for (p, r) in [
        ("human:alice", "owner"),
        ("human:alice2", "owner"),
        ("human:bob", "admin"),
        ("human:carol", "member"),
        ("human:guest1", "guest"),
    ] {
        store
            .commit_as(
                &sc,
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(p.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(p.into())),
                        ("role".into(), SqlVal::Text(r.into())),
                        ("status".into(), SqlVal::Text("active".into())),
                    ]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();
    }
    if mode == "replace_defaults" {
        put_policy(
            &store,
            &sc,
            POLICY_PROTECTED_WRITES,
            json!({
                "replace_defaults": true,
                "protected_node_id_prefixes": []
            }),
        )
        .unwrap();
    }
    store
}

fn system_node_mutation_ops(
    id: &str,
    put_tags: &[&str],
    body: serde_json::Value,
    patch: serde_json::Value,
    remove_tag: &str,
) -> [(&'static str, CommitOp); 5] {
    [
        (
            "PutNode",
            CommitOp::PutNode {
                id: Some(id.to_string()),
                tags: put_tags.iter().map(|t| (*t).to_string()).collect(),
                owner: OMITTED_ACTOR.to_string(),
                body,
            },
        ),
        (
            "PatchNode",
            CommitOp::PatchNode {
                id: id.to_string(),
                patch,
                actor: OMITTED_ACTOR.to_string(),
            },
        ),
        (
            "DeleteNode",
            CommitOp::DeleteNode {
                id: id.to_string(),
                actor: OMITTED_ACTOR.to_string(),
            },
        ),
        (
            "AddTags",
            CommitOp::AddTags {
                id: id.to_string(),
                tags: vec!["extra".to_string()],
                actor: OMITTED_ACTOR.to_string(),
            },
        ),
        (
            "RemoveTags",
            CommitOp::RemoveTags {
                id: id.to_string(),
                tags: vec![remove_tag.to_string()],
                actor: OMITTED_ACTOR.to_string(),
            },
        ),
    ]
}

#[test]
fn system_maintenance_protected_writes_matrix_and_readability() {
    use impromptu_store::is_store_maintenance_draining;

    const MAINT: &str = "system:maintenance";
    for pw in [ProtectedWrites::default(), ProtectedWrites::empty()] {
        assert!(pw.is_protected_node_id(MAINT));
        assert!(pw.is_protected_node_id(" system:maintenance "));
        assert!(!pw.is_protected_node_id("system:host_seal_key"));
        assert!(!pw.is_protected_node_id("system:cloud_health"));
        assert!(!pw.is_protected_node_id("system:other"));
    }

    let req_meta = || CommitMeta {
        provenance: Some(CommitProvenance::Request),
        ..Default::default()
    };
    let denied_callers: &[(&str, bool)] = &[
        ("human:bob", false),
        ("human:carol", false),
        ("human:guest1", false),
        ("human:alice", true), // Request-clamped Owner
        ("agent:lead", false),
        ("agent:worker", false),
        ("agent:alice--lead", false),
    ];

    for mode in ["default", "empty", "replace_defaults"] {
        let store = seed_multi_user_system_store(mode);
        let sc = Caller::store();
        let owner = Caller::new("human:alice");
        assert!(!is_store_maintenance_draining(&store));

        // Absent: all 5 ops (with no precondition and expected: 0 create-if-absent CAS) fail closed.
        for &(who, clamp_req) in denied_callers {
            let caller = Caller::new(who);
            for target in [MAINT, " system:maintenance "] {
                let cas0 = [Precondition::NodeVersion {
                    id: target.to_string(),
                    expected: 0,
                }];
                for pre in [&[][..], &cas0[..]] {
                    for (op_name, op) in system_node_mutation_ops(
                        target,
                        &["message", "channel:intake"],
                        json!({ "mode": "draining" }),
                        json!({ "mode": "draining" }),
                        "maintenance",
                    ) {
                        let meta = if clamp_req { req_meta() } else { CommitMeta::default() };
                        let err = store
                            .commit_with_meta(&caller, pre, &[op], meta)
                            .expect_err(&format!(
                                "{mode} absent {who} req={clamp_req} {op_name} {target:?} pre={}",
                                pre.len()
                            ));
                        assert!(
                            matches!(err, CommitError::PermissionDenied(_)),
                            "{mode} absent {who} req={clamp_req} {op_name} {target:?}: {err:?}"
                        );
                    }
                }
            }
        }
        assert!(!is_store_maintenance_draining(&store));
        assert!(store.node_get(MAINT).unwrap().is_none());

        // `store` creates draining node; denied callers cannot flip draining -> live or mutate it.
        store
            .commit_as(
                &sc,
                &[Precondition::NodeVersion {
                    id: MAINT.into(),
                    expected: 0,
                }],
                &[CommitOp::PutNode {
                    id: Some(MAINT.into()),
                    tags: vec!["state".into(), "maintenance".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "mode": "draining", "updated_at_ms": 1 }),
                }],
            )
            .unwrap();
        assert!(is_store_maintenance_draining(&store));

        for &(who, clamp_req) in denied_callers {
            let caller = Caller::new(who);
            for target in [MAINT, " system:maintenance "] {
                for (op_name, op) in system_node_mutation_ops(
                    target,
                    &["state", "maintenance"],
                    json!({ "mode": "live" }),
                    json!({ "mode": "live" }),
                    "maintenance",
                ) {
                    let meta = if clamp_req { req_meta() } else { CommitMeta::default() };
                    let err = store
                        .commit_with_meta(&caller, &[], &[op], meta)
                        .expect_err(&format!(
                            "{mode} draining {who} req={clamp_req} {op_name} {target:?}"
                        ));
                    assert!(
                        matches!(err, CommitError::PermissionDenied(_)),
                        "{mode} draining {who} req={clamp_req} {op_name} {target:?}: {err:?}"
                    );
                }
            }
        }
        assert!(is_store_maintenance_draining(&store));

        // Active MultiUser Owner flips draining -> live; denied callers cannot flip live -> draining.
        store
            .commit_as(
                &owner,
                &[Precondition::NodeVersion {
                    id: MAINT.into(),
                    expected: 1,
                }],
                &[CommitOp::PatchNode {
                    id: MAINT.into(),
                    patch: json!({ "mode": "live", "updated_at_ms": 2 }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .unwrap();
        assert!(!is_store_maintenance_draining(&store));

        for &(who, clamp_req) in denied_callers {
            let caller = Caller::new(who);
            let meta = if clamp_req { req_meta() } else { CommitMeta::default() };
            let err = store
                .commit_with_meta(
                    &caller,
                    &[],
                    &[CommitOp::PatchNode {
                        id: MAINT.into(),
                        patch: json!({ "mode": "draining" }),
                        actor: OMITTED_ACTOR.into(),
                    }],
                    meta,
                )
                .expect_err(&format!("{mode} live->draining {who} req={clamp_req}"));
            assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");
        }
        assert!(!is_store_maintenance_draining(&store));

        // Owner/Admin/Member/agent:* can still read system:maintenance via declarative read authz.
        let authz = store.declarative_policy_read_authorizer().unwrap();
        let node = store.node_get(MAINT).unwrap().unwrap();
        let be = store.backend();
        let read = |r: StoreRead| be.read(r);
        for who in ["human:alice", "human:bob", "human:carol", "agent:lead", "agent:worker"] {
            let ctx = ReadAuthContext {
                principal: who.into(),
                is_human: who.starts_with("human:"),
                multi_user: true,
            };
            assert_eq!(authz.can_read_node(&ctx, &node, Some(&read)), Ok(true), "{mode} {who}");
        }

        // system:cloud_health remains writable by agent:lead and human:alice.
        store
            .commit_as(
                &Caller::new("agent:lead"),
                &[],
                &[CommitOp::PutNode {
                    id: Some("system:cloud_health".into()),
                    tags: vec!["kind:system".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "ok": true }),
                }],
            )
            .unwrap();
        store
            .commit_as(
                &owner,
                &[],
                &[CommitOp::PatchNode {
                    id: "system:cloud_health".into(),
                    patch: json!({ "ok": false }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .unwrap();
    }

    // SingleUser parity: store and human:* succeed; agents fail closed.
    let su = in_memory_store();
    su.commit_as(
        &Caller::new("human:alice"),
        &[],
        &[CommitOp::PutNode {
            id: Some(MAINT.into()),
            tags: vec!["state".into(), "maintenance".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "mode": "draining" }),
        }],
    )
    .unwrap();
    assert!(is_store_maintenance_draining(&su));
    let err = su
        .commit_as(
            &Caller::new("agent:lead"),
            &[],
            &[CommitOp::PatchNode {
                id: MAINT.into(),
                patch: json!({ "mode": "live" }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");
    su.commit_as(
        &Caller::store(),
        &[],
        &[CommitOp::PatchNode {
            id: MAINT.into(),
            patch: json!({ "mode": "live" }),
            actor: OMITTED_ACTOR.into(),
        }],
    )
    .unwrap();
    assert!(!is_store_maintenance_draining(&su));
}

#[test]
fn system_host_seal_key_protected_writes_caller_and_tag_invariants() {
    use impromptu_store::policy::OPAQUE_PERMISSION_DENIED;
    use impromptu_store::{ReadAuthorizerHandle, SessionReadPolicy};
    use std::collections::BTreeSet;

    const SEAL: &str = "system:host_seal_key";
    let lead = Caller::new("agent:lead");
    let secret = [0x42u8; 32];
    let default_scope = || BTreeSet::from(["default".to_string()]);

    let store = seed_multi_user_system_store("default");
    let non_lead: &[(&str, bool)] = &[
        ("human:alice", true),
        ("human:alice2", true),
        (STORE_PRINCIPAL, true),
        ("human:bob", false),
        ("human:carol", false),
        ("human:guest1", false),
        ("agent:worker", false),
        ("agent:alice--lead", false),
    ];

    let scoped_tok = store
        .mint_scope_token(
            &secret,
            "agent:lead",
            default_scope(),
            default_scope(),
            store.backend().now_ms() + 60_000,
        )
        .unwrap();
    let scoped_lead = store.clone().with_scope_token(&secret, &scoped_tok).unwrap();

    // 1. Absent: deny all non-lead callers (incl. Owner, store) and scoped agent:lead across 5 ops.
    for &(who, is_priv) in non_lead {
        let caller = if who == STORE_PRINCIPAL {
            Caller::store()
        } else {
            Caller::new(who)
        };
        for target in [SEAL, " system:host_seal_key "] {
            let cas0 = [Precondition::NodeVersion {
                id: target.to_string(),
                expected: 0,
            }];
            for pre in [&[][..], &cas0[..]] {
                for (op_name, op) in system_node_mutation_ops(
                    target,
                    &["kind:system", "kind:host_seal_key", "visibility:owner_only"],
                    json!({ "key_id": "squat" }),
                    json!({ "key_id": "squat" }),
                    "visibility:owner_only",
                ) {
                    let err = store
                        .commit_as(&caller, pre, &[op])
                        .expect_err(&format!("absent {who} {op_name} {target:?} pre={}", pre.len()));
                    match err {
                        CommitError::PermissionDenied(msg) => {
                            if !is_priv {
                                assert_eq!(
                                    msg, OPAQUE_PERMISSION_DENIED,
                                    "absent {who} {op_name} {target:?} must be opaque"
                                );
                            }
                        }
                        other => panic!("absent {who} {op_name} {target:?}: {other:?}"),
                    }
                }
            }
        }
    }
    for target in [SEAL, " system:host_seal_key "] {
        let cas0 = [Precondition::NodeVersion {
            id: target.to_string(),
            expected: 0,
        }];
        for pre in [&[][..], &cas0[..]] {
            for (op_name, op) in system_node_mutation_ops(
                target,
                &["kind:system", "kind:host_seal_key", "visibility:owner_only"],
                json!({ "key_id": "scoped-squat" }),
                json!({ "key_id": "scoped-squat" }),
                "visibility:owner_only",
            ) {
                let err = scoped_lead
                    .commit_as(&lead, pre, &[op])
                    .expect_err(&format!("absent scoped lead {op_name} {target:?}"));
                assert!(
                    matches!(err, CommitError::PermissionDenied(_)),
                    "absent scoped lead {op_name} {target:?}: {err:?}"
                );
            }
        }
    }
    assert!(store.node_get(SEAL).unwrap().is_none());

    // 2. Absent agent:lead tag invariants: empty tags, missing owner_only, body-only,
    //    and missing/create-if-absent PatchNode all fail closed.
    for (label, tags, body) in [
        ("empty", vec![], json!({ "key_id": "k0" })),
        ("missing", vec!["kind:system".to_string()], json!({ "key_id": "k0" })),
        (
            "body-only",
            vec!["kind:system".to_string()],
            json!({ "key_id": "k0", "visibility": "owner_only" }),
        ),
        (
            "body-tags-only",
            vec!["kind:system".to_string()],
            json!({ "key_id": "k0", "tags": ["visibility:owner_only"] }),
        ),
        (
            "space-after-colon",
            vec!["visibility: owner_only".to_string()],
            json!({ "key_id": "k0" }),
        ),
        (
            "double-prefix",
            vec!["visibility:visibility:owner_only".to_string()],
            json!({ "key_id": "k0" }),
        ),
    ] {
        let err = store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutNode {
                    id: Some(SEAL.into()),
                    tags,
                    owner: OMITTED_ACTOR.into(),
                    body,
                }],
            )
            .expect_err(&format!("absent lead PutNode {label}"));
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{label}: {err:?}");
    }
    let cas0 = [Precondition::NodeVersion {
        id: SEAL.into(),
        expected: 0,
    }];
    for pre in [&[][..], &cas0[..]] {
        let err = store
            .commit_as(
                &lead,
                pre,
                &[CommitOp::PatchNode {
                    id: SEAL.into(),
                    patch: json!({ "key_id": "k0", "visibility": "owner_only" }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .expect_err(&format!("absent lead PatchNode pre={}", pre.len()));
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");
    }

    // 3. Unscoped agent:lead initial publish (v1).
    store
        .commit_as(
            &lead,
            &cas0,
            &[CommitOp::PutNode {
                id: Some(SEAL.into()),
                tags: vec![
                    "kind:system".into(),
                    "kind:host_seal_key".into(),
                    "visibility:owner_only".into(),
                ],
                owner: "agent:lead".into(),
                body: json!({ "key_id": "k1" }),
            }],
        )
        .unwrap();
    let v1 = store.node_get(SEAL).unwrap().unwrap();
    assert_eq!((v1.version, v1.owner.as_str()), (1, "agent:lead"));

    // 4. Present (v1): deny all non-lead callers (incl. multi-Owner OMITTED_ACTOR swap & store)
    //    and scoped agent:lead; verify OPAQUE_PERMISSION_DENIED parity with absent & authorizer.
    let authz_handle =
        ReadAuthorizerHandle::new(store.declarative_policy_read_authorizer().unwrap());
    for &(who, is_priv) in non_lead {
        let caller = if who == STORE_PRINCIPAL {
            Caller::store()
        } else {
            Caller::new(who)
        };
        for target in [SEAL, " system:host_seal_key "] {
            for (op_name, op) in system_node_mutation_ops(
                target,
                &["kind:system", "kind:host_seal_key", "visibility:owner_only"],
                json!({ "key_id": "swapped" }),
                json!({ "key_id": "swapped" }),
                "visibility:owner_only",
            ) {
                let err = store
                    .commit_as(&caller, &[], std::slice::from_ref(&op))
                    .expect_err(&format!("present {who} {op_name} {target:?}"));
                match err {
                    CommitError::PermissionDenied(msg) => {
                        if !is_priv {
                            assert_eq!(
                                msg, OPAQUE_PERMISSION_DENIED,
                                "present {who} {op_name} {target:?} must match absent opaque denial"
                            );
                        }
                    }
                    other => panic!("present {who} {op_name} {target:?}: {other:?}"),
                }
                if !is_priv && target == SEAL && op_name == "PutNode" {
                    let pol = SessionReadPolicy::Principal {
                        bound: who.to_string(),
                        is_human: who.starts_with("human:"),
                        restricted_tables: BTreeSet::new(),
                        multi_user: true,
                        authorizer: Some(authz_handle.clone()),
                    };
                    assert_eq!(
                        pol.authorize_commit_nodes(store.backend().as_ref(), &[], &[op]),
                        Err(CommitError::PermissionDenied(OPAQUE_PERMISSION_DENIED.to_string())),
                        "authorize_commit_nodes parity with authorizer for {who}"
                    );
                }
            }
        }
    }
    for target in [SEAL, " system:host_seal_key "] {
        for (op_name, op) in system_node_mutation_ops(
            target,
            &["kind:system", "kind:host_seal_key", "visibility:owner_only"],
            json!({ "key_id": "scoped-swap" }),
            json!({ "key_id": "scoped-swap" }),
            "kind:system",
        ) {
            let err = scoped_lead
                .commit_as(&lead, &[], &[op])
                .expect_err(&format!("present scoped lead {op_name} {target:?}"));
            assert!(
                matches!(err, CommitError::PermissionDenied(_)),
                "present scoped lead {op_name} {target:?}: {err:?}"
            );
        }
    }

    // 5. Present agent:lead: reject empty-tag PutNode, RemoveTags stripping owner_only variants,
    //    and intra-batch [DeleteNode, PatchNode].
    let err = store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::PutNode {
                id: Some(SEAL.into()),
                tags: vec![],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "key_id": "k-empty" }),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");
    for strip in [
        "visibility:owner_only",
        "visibility:owner-only",
        " VISIBILITY:OWNER_ONLY ",
        "  Visibility:Owner-Only\t",
        "visibility:owner only",
    ] {
        let err = store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::RemoveTags {
                    id: SEAL.into(),
                    tags: vec![strip.into()],
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .expect_err(&format!("RemoveTags {strip:?}"));
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{strip:?}: {err:?}");
    }
    let err = store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::DeleteNode {
                    id: SEAL.into(),
                    actor: OMITTED_ACTOR.into(),
                },
                CommitOp::PatchNode {
                    id: SEAL.into(),
                    patch: json!({ "key_id": "after-del" }),
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");
    assert_eq!(store.node_get(SEAL).unwrap().unwrap().body, json!({ "key_id": "k1" }));

    // 6. Unscoped agent:lead CAS rotation (v2, owner-only accepted), PatchNode (v3), DeleteNode,
    //    and intra-batch [PutNode(owner_only), PatchNode] succeed.
    store
        .commit_as(
            &lead,
            &[Precondition::NodeVersion {
                id: SEAL.into(),
                expected: 1,
            }],
            &[CommitOp::PutNode {
                id: Some(SEAL.into()),
                tags: vec!["kind:system".into(), "visibility:owner-only".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "key_id": "k2" }),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &lead,
            &[Precondition::NodeVersion {
                id: SEAL.into(),
                expected: 2,
            }],
            &[CommitOp::PatchNode {
                id: SEAL.into(),
                patch: json!({ "expires_at_ms": 999 }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap();
    let v3 = store.node_get(SEAL).unwrap().unwrap();
    assert_eq!(v3.version, 3);
    assert_eq!(v3.body, json!({ "key_id": "k2", "expires_at_ms": 999 }));
    store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::DeleteNode {
                id: SEAL.into(),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap();
    assert!(store.node_get(SEAL).unwrap().is_none());

    let fresh = in_memory_store().with_protected_writes(ProtectedWrites::empty());
    fresh
        .commit_as(
            &lead,
            &cas0,
            &[
                CommitOp::PutNode {
                    id: Some(SEAL.into()),
                    tags: vec!["kind:system".into(), "visibility:owner_only".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "key_id": "k-batch" }),
                },
                CommitOp::PatchNode {
                    id: SEAL.into(),
                    patch: json!({ "rotated": true }),
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
        .unwrap();
    assert_eq!(
        fresh.node_get(SEAL).unwrap().unwrap().body,
        json!({ "key_id": "k-batch", "rotated": true })
    );
    // SingleUser Owner is also denied on ProtectedWrites::empty().
    let err = fresh
        .commit_as(
            &Caller::new("human:owner"),
            &[],
            &[CommitOp::PatchNode {
                id: SEAL.into(),
                patch: json!({ "key_id": "hijack" }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");

    // 7. PatchNode on a pre-existing untagged system:host_seal_key (seeded via raw backend) fails.
    let untagged = in_memory_store();
    untagged
        .backend()
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some(SEAL.into()),
                tags: vec!["kind:system".into()],
                owner: "agent:lead".into(),
                body: json!({ "key_id": "legacy", "visibility": "owner_only" }),
            }],
        )
        .unwrap();
    let err = untagged
        .commit_as(
            &lead,
            &[],
            &[CommitOp::PatchNode {
                id: SEAL.into(),
                patch: json!({ "key_id": "legacy-2" }),
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");
}

fn assert_store_namespace_reserved_matrix(make_base: fn() -> Store, backend_label: &str) {
    use impromptu_store::policy::STORE_META_NODE_ID;

    const STORE_ONLY_IDS: [&str; 6] = [
        "store:owner_pin",
        "store:custom",
        "store:meta2",
        "store:meta:x",
        "store:",
        " store:owner_pin ",
    ];
    const STORE_ONLY_CANON: [&str; 5] = [
        "store:owner_pin",
        "store:custom",
        "store:meta2",
        "store:meta:x",
        "store:",
    ];
    const NON_STORE_CALLERS: [&str; 6] = [
        "human:alice",
        "human:bob",
        "human:carol",
        "human:guest1",
        "agent:lead",
        "agent:alice--bot",
    ];
    const RAW_NON_STORE_CALLERS: [&str; 2] = ["STORE", "system"];

    for pw in [ProtectedWrites::default(), ProtectedWrites::empty()] {
        assert!(pw.is_protected_node_id(STORE_META_NODE_ID));
        assert!(pw.is_protected_node_id(" store:meta "));
        assert!(pw.check_state_namespace(STORE_META_NODE_ID, "human:alice").is_ok());
        assert!(pw.check_state_namespace(" store:meta ", "agent:lead").is_ok());
        for id in STORE_ONLY_IDS {
            assert!(pw.is_protected_node_id(id), "{backend_label} protected {id:?}");
            assert!(pw.check_state_namespace(id, STORE_PRINCIPAL).is_ok(), "{id:?}");
            for who in ["human:owner", "human:alice", "agent:lead", "agent:alice--bot", "STORE", "system"] {
                let err = pw.check_state_namespace(id, who).unwrap_err();
                assert!(
                    matches!(err, CommitError::PermissionDenied(_)),
                    "{backend_label} {who} {id:?}: {err:?}"
                );
            }
        }
        for non_match in ["storefront:1", "my-store:1", "policy:store.settings"] {
            assert!(pw.check_state_namespace(non_match, "human:alice").is_ok(), "{non_match}");
            assert!(pw.check_state_namespace(non_match, "agent:lead").is_ok(), "{non_match}");
        }
        assert!(!pw.is_protected_node_id("storefront:1"));
        assert!(!pw.is_protected_node_id("my-store:1"));
        assert!(!pw.is_protected_tag("store:team-a"));
        assert!(!pw.is_protected_node_tag("store:team-a"));
    }

    let make_mode_store = |mode: &str, multi_user: bool| -> Store {
        let sc = Caller::store();
        let store = match mode {
            "empty" => make_base().with_protected_writes(ProtectedWrites::empty()),
            _ => make_base(),
        };
        if multi_user {
            store.set_multi_user(true).unwrap();
            ensure_table(
                &store,
                "store_members",
                "principal",
                &[
                    ("principal", ColType::Text),
                    ("role", ColType::Text),
                    ("status", ColType::Text),
                ],
            );
            for (p, r) in [
                ("human:alice", "owner"),
                ("human:bob", "admin"),
                ("human:carol", "member"),
                ("human:guest1", "guest"),
            ] {
                store
                    .commit_as(
                        &sc,
                        &[],
                        &[CommitOp::TablePut {
                            table: "store_members".into(),
                            pk: SqlVal::Text(p.into()),
                            values: BTreeMap::from([
                                ("principal".into(), SqlVal::Text(p.into())),
                                ("role".into(), SqlVal::Text(r.into())),
                                ("status".into(), SqlVal::Text("active".into())),
                            ]),
                            actor: OMITTED_ACTOR.into(),
                            silent: false,
                        }],
                    )
                    .unwrap();
            }
        }
        if mode == "replace_defaults" {
            put_policy(
                &store,
                &sc,
                POLICY_PROTECTED_WRITES,
                json!({
                    "replace_defaults": true,
                    "protected_node_id_prefixes": []
                }),
            )
            .unwrap();
        }
        store
    };

    let make_ops = |id: &str| -> Vec<(&'static str, CommitOp)> {
        let mut ops = system_node_mutation_ops(
            id,
            &["system", "auth:pin"],
            json!({ "owner_login": "attacker@example.com", "principal": "human:alice" }),
            json!({ "owner_login": "attacker@example.com" }),
            "auth:pin",
        )
        .to_vec();
        ops.push((
            "PutNode(cur.owner)",
            CommitOp::PutNode {
                id: Some(id.to_string()),
                tags: vec!["system".into(), "auth:pin".into()],
                owner: "human:alice".into(),
                body: json!({ "owner_login": "attacker@example.com", "principal": "human:alice" }),
            },
        ));
        ops
    };

    let empty_tags = std::collections::BTreeSet::new();
    for mode in ["default", "empty", "replace_defaults"] {
        let store = make_mode_store(mode, true);
        let sc = Caller::store();
        let owner = Caller::new("human:alice");
        let direct_pw = if mode == "empty" {
            ProtectedWrites::empty()
        } else {
            ProtectedWrites::default()
        };

        // Absent phase: record exact PermissionDenied errors across all 5 ops (+ cur.owner PutNode).
        let mut absent_errs: BTreeMap<(&str, &str, &str), CommitError> = BTreeMap::new();
        for who in NON_STORE_CALLERS {
            let caller = Caller::new(who);
            for target in STORE_ONLY_IDS {
                for (op_name, op) in make_ops(target) {
                    let err = store.commit_as(&caller, &[], &[op]).expect_err(&format!(
                        "{backend_label}/{mode} absent {who} {op_name} {target:?}"
                    ));
                    assert!(
                        matches!(err, CommitError::PermissionDenied(_)),
                        "{backend_label}/{mode} absent {who} {op_name} {target:?}: {err:?}"
                    );
                    absent_errs.insert((who, target, op_name), err);
                }
            }
        }
        // Raw "STORE" and "system" fail closed via ProtectedWrites::validate_commit_async too.
        let mut raw_absent_errs: BTreeMap<(&str, &str, &str), CommitError> = BTreeMap::new();
        for who in RAW_NON_STORE_CALLERS {
            for target in STORE_ONLY_IDS {
                for (op_name, op) in make_ops(target) {
                    let sf = impromptu_store::store_read_state_fn(store.backend().clone(), STORE_PRINCIPAL);
                    let err = poll_ready(direct_pw.validate_commit_async(
                        who,
                        &[],
                        &[op],
                        &empty_tags,
                        &Some(sf),
                    ))
                    .expect_err(&format!(
                        "{backend_label}/{mode} raw absent {who} {op_name} {target:?}"
                    ));
                    assert!(
                        matches!(err, CommitError::PermissionDenied(_)),
                        "{backend_label}/{mode} raw absent {who} {op_name} {target:?}: {err:?}"
                    );
                    raw_absent_errs.insert((who, target, op_name), err);
                }
            }
        }

        // Caller::store() inserts each node with owner "human:alice" (preserving first-owner claim).
        for id in STORE_ONLY_CANON {
            store
                .commit_as(
                    &sc,
                    &[Precondition::NodeVersion { id: id.into(), expected: 0 }],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec!["system".into(), "auth:pin".into()],
                        owner: "human:alice".into(),
                        body: json!({
                            "owner_login": "alice@example.com",
                            "principal": "human:alice",
                            "claimed_at_ms": 1,
                        }),
                    }],
                )
                .unwrap_or_else(|e| panic!("{backend_label}/{mode} store insert {id:?}: {e}"));
            assert_eq!(store.node_get(id).unwrap().unwrap().owner, "human:alice");
        }

        // Present phase: identical PermissionDenied error as absent, and zero node lookup of target.
        for who in NON_STORE_CALLERS {
            let caller = Caller::new(who);
            for target in STORE_ONLY_IDS {
                for (op_name, op) in make_ops(target) {
                    let err = store.commit_as(&caller, &[], &[op]).expect_err(&format!(
                        "{backend_label}/{mode} present {who} {op_name} {target:?}"
                    ));
                    assert_eq!(
                        err,
                        absent_errs[&(who, target, op_name)],
                        "{backend_label}/{mode} absent vs present {who} {op_name} {target:?}"
                    );
                }
            }
        }
        for who in RAW_NON_STORE_CALLERS {
            for target in STORE_ONLY_IDS {
                for (op_name, op) in make_ops(target) {
                    let sf = impromptu_store::store_read_state_fn(store.backend().clone(), STORE_PRINCIPAL);
                    let err = poll_ready(direct_pw.validate_commit_async(
                        who,
                        &[],
                        &[op],
                        &empty_tags,
                        &Some(sf),
                    ))
                    .expect_err(&format!(
                        "{backend_label}/{mode} raw present {who} {op_name} {target:?}"
                    ));
                    assert_eq!(
                        err,
                        raw_absent_errs[&(who, target, op_name)],
                        "{backend_label}/{mode} raw absent vs present {who} {op_name} {target:?}"
                    );
                }
            }
        }
        for who in ["human:alice", "human:carol", "agent:lead", "STORE", "system"] {
            for target in STORE_ONLY_IDS {
                let target_key = format!("node:{}", target.trim());
                for (op_name, op) in make_ops(target) {
                    let base_sf = impromptu_store::store_read_state_fn(
                        store.backend().clone(),
                        STORE_PRINCIPAL,
                    );
                    let keys = Arc::new(std::sync::Mutex::new(Vec::new()));
                    let keys_rec = Arc::clone(&keys);
                    let sf: StubStateFn = Arc::new(move |key: String| {
                        keys_rec.lock().unwrap().push(key.clone());
                        base_sf(key)
                    });
                    let err = poll_ready(direct_pw.validate_commit_async(
                        who,
                        &[],
                        &[op],
                        &empty_tags,
                        &Some(sf),
                    ))
                    .unwrap_err();
                    assert!(matches!(err, CommitError::PermissionDenied(_)));
                    let recorded = keys.lock().unwrap().clone();
                    assert!(
                        !recorded.iter().any(|k| k == &target_key),
                        "{backend_label}/{mode} {who} {op_name} {target:?} read target: {recorded:?}"
                    );
                }
            }
        }
        for id in STORE_ONLY_CANON {
            assert_eq!(store.node_get(id).unwrap().unwrap().version, 1, "{id}");
        }

        // Caller::store() can also patch and add/remove store-sourced tags on human-owned
        // store-only nodes, and create/delete store-owned store-only nodes (human-sourced tags on
        // `store:custom` remain protected from non-human DeleteNode by tag provenance).
        for op in [
            CommitOp::PatchNode {
                id: "store:custom".into(),
                patch: json!({ "v": 2 }),
                actor: OMITTED_ACTOR.into(),
            },
            CommitOp::AddTags {
                id: "store:custom".into(),
                tags: vec!["extra".into()],
                actor: OMITTED_ACTOR.into(),
            },
            CommitOp::RemoveTags {
                id: "store:custom".into(),
                tags: vec!["extra".into()],
                actor: OMITTED_ACTOR.into(),
            },
            CommitOp::PutNode {
                id: Some("store:ephemeral".into()),
                tags: vec!["system".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "v": 1 }),
            },
            CommitOp::DeleteNode {
                id: "store:ephemeral".into(),
                actor: OMITTED_ACTOR.into(),
            },
        ] {
            store.commit_as(&sc, &[], &[op]).unwrap();
        }

        // store:meta remains Owner/store-writable and denied to Admin/Member/Guest/agent:*.
        for allowed in [&owner, &sc] {
            store
                .commit_as(
                    allowed,
                    &[],
                    &[CommitOp::PatchNode {
                        id: STORE_META_NODE_ID.into(),
                        patch: json!({ "note": allowed.principal }),
                        actor: OMITTED_ACTOR.into(),
                    }],
                )
                .unwrap_or_else(|e| panic!("{backend_label}/{mode} store:meta {}: {e}", allowed.principal));
        }
        for denied in ["human:bob", "human:carol", "human:guest1", "agent:lead", "agent:alice--bot"] {
            let err = store
                .commit_as(
                    &Caller::new(denied),
                    &[],
                    &[CommitOp::PatchNode {
                        id: STORE_META_NODE_ID.into(),
                        patch: json!({ "note": denied }),
                        actor: OMITTED_ACTOR.into(),
                    }],
                )
                .expect_err(&format!("{backend_label}/{mode} store:meta {denied}"));
            assert!(matches!(err, CommitError::PermissionDenied(_)), "{err:?}");
        }

        // Non-matching IDs and `store:team-a` tags stay untouched.
        for (who, id) in [("agent:lead", "storefront:1"), ("human:carol", "my-store:1")] {
            store
                .commit_as(
                    &Caller::new(who),
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec!["note".into(), "store:team-a".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "ok": true }),
                    }],
                )
                .unwrap_or_else(|e| panic!("{backend_label}/{mode} {who} {id}: {e}"));
        }
        store
            .commit_as(
                &owner,
                &[],
                &[CommitOp::PutNode {
                    id: Some("policy:store.settings".into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "display_name": "Team" }),
                }],
            )
            .unwrap();

        // SingleUser human:owner is denied on all non-meta store:* nodes (absent & present),
        // including via Caller::raw("STORE") / Caller::raw("system"), while store:meta succeeds.
        let su = make_mode_store(mode, false);
        let su_owner = Caller::new("human:owner");
        let mut su_absent_errs: BTreeMap<(&str, &str, &str), CommitError> = BTreeMap::new();
        for present in [false, true] {
            if present {
                for id in STORE_ONLY_CANON {
                    su.commit_as(
                        &sc,
                        &[],
                        &[CommitOp::PutNode {
                            id: Some(id.into()),
                            tags: vec!["system".into(), "auth:pin".into()],
                            owner: "human:alice".into(),
                            body: json!({ "owner_login": "alice@example.com" }),
                        }],
                    )
                    .unwrap();
                }
            }
            for target in STORE_ONLY_IDS {
                for (op_name, op) in make_ops(target) {
                    for who in ["human:owner", "STORE", "system"] {
                        let caller = if who == "human:owner" {
                            su_owner.clone()
                        } else {
                            Caller::raw(who.to_string())
                        };
                        let err = su.commit_as(&caller, &[], std::slice::from_ref(&op)).expect_err(
                            &format!("{backend_label}/{mode} su present={present} {who} {op_name} {target:?}"),
                        );
                        assert!(
                            matches!(err, CommitError::PermissionDenied(_)),
                            "{backend_label}/{mode} su present={present} {who} {op_name} {target:?}: {err:?}"
                        );
                        if present {
                            assert_eq!(
                                err,
                                su_absent_errs[&(who, target, op_name)],
                                "{backend_label}/{mode} su absent vs present {who} {op_name} {target:?}"
                            );
                        } else {
                            su_absent_errs.insert((who, target, op_name), err);
                        }
                    }
                }
            }
        }
        su.commit_as(
            &su_owner,
            &[],
            &[CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["meta".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "profile": "personal" }),
            }],
        )
        .unwrap();

        // Ordinary canonical human commits keep 0 `store:meta` reads.
        let pw_check = ProtectedWrites::default();
        let base_sf = impromptu_store::store_read_state_fn(su.backend().clone(), "human:alice");
        let keys = Arc::new(std::sync::Mutex::new(Vec::new()));
        let keys_rec = Arc::clone(&keys);
        let sf: StubStateFn = Arc::new(move |key: String| {
            keys_rec.lock().unwrap().push(key.clone());
            base_sf(key)
        });
        let ordinary = [CommitOp::PutNode {
            id: Some("storefront:ordinary".into()),
            tags: vec!["note".into(), "store:team-a".into()],
            owner: "human:alice".into(),
            body: json!({ "ok": true }),
        }];
        poll_ready(pw_check.validate_commit_async("human:alice", &[], &ordinary, &empty_tags, &Some(sf)))
            .expect("ordinary human commit");
        let recorded = keys.lock().unwrap().clone();
        assert!(
            !recorded.iter().any(|k| k == "node:store:meta"),
            "{backend_label}/{mode} unexpected store:meta read: {recorded:?}"
        );
    }
}

#[test]
fn store_namespace_reserved_for_store_principal() {
    assert_store_namespace_reserved_matrix(in_memory_store, "memory");
}

#[cfg(feature = "sqlite")]
#[test]
fn store_namespace_reserved_for_store_principal_sqlite() {
    assert_store_namespace_reserved_matrix(
        || impromptu_store::open_sqlite_in_memory().unwrap(),
        "sqlite",
    );
}

fn assert_protected_writes_delegated_self_role_and_retained_tags(store: Store) {
    let owner = Caller::new("human:owner");
    let lead = Caller::new("agent:lead");

    put_policy(
        &store,
        &owner,
        POLICY_PROTECTED_WRITES,
        json!({
            "replace_defaults": false,
            "protected_node_tags": ["policy"],
            "protected_tag_prefixes": ["role:"],
            "delegable_tag_prefixes": ["role:"],
            "non_delegable_tags": ["role:owner", "role:admin", "role:editor"]
        }),
    )
    .expect("seed policy:protected_writes");

    let put_actor = |id: &str, tags: &[&str], body: serde_json::Value| CommitOp::PutNode {
        id: Some(id.to_string()),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: id.to_string(),
        body,
    };

    // Undelegated self-grant of `role:lead` is rejected.
    let err = store
        .commit_as(
            &lead,
            &[],
            &[put_actor("agent:lead", &["actor", "agent", "role:lead"], json!({ "v": 1 }))],
        )
        .expect_err("undelegated role:lead must fail");
    assert!(err.to_string().contains("role:lead"), "{err}");

    // Privileged non-delegable roles are rejected even when listed in `delegated_tags`.
    for priv_role in ["role:owner", "role:admin", "role:editor"] {
        let err = store
            .commit_with_delegated_tags(
                &lead,
                &[],
                &[put_actor("agent:lead", &["actor", "agent", priv_role], json!({ "v": 1 }))],
                vec![priv_role.to_string()],
            )
            .expect_err("non-delegable role must fail");
        assert!(err.to_string().contains(priv_role), "{err}");
    }

    // Delegated `role:lead` on another agent's node or a non-self node is rejected.
    store
        .commit_with_delegated_tags(
            &lead,
            &[],
            &[put_actor("agent:other", &["actor", "agent", "role:lead"], json!({ "v": 1 }))],
            vec!["role:lead".to_string()],
        )
        .expect_err("non-self delegated role:lead on agent:other must fail");
    let err = store
        .commit_with_delegated_tags(
            &lead,
            &[],
            &[CommitOp::PutNode {
                id: Some("note:other".to_string()),
                tags: vec!["note".to_string(), "role:lead".to_string()],
                owner: "agent:lead".to_string(),
                body: json!({ "v": 1 }),
            }],
            vec!["role:lead".to_string()],
        )
        .expect_err("non-self delegated role:lead on note:other must fail");
    assert!(err.to_string().contains("role:lead"), "{err}");

    // Host-authorized delegated `role:lead` on caller's own `agent:lead` node succeeds.
    store
        .commit_with_delegated_tags(
            &lead,
            &[],
            &[put_actor("agent:lead", &["actor", "agent", "role:lead"], json!({ "v": 1 }))],
            vec!["role:lead".to_string()],
        )
        .expect("host-delegated self role:lead must succeed");

    // Subsequent `PutNode` retaining `role:lead` (marking offline, then back online) succeeds
    // without re-supplying `delegated_tags`.
    store
        .commit_as(
            &lead,
            &[],
            &[put_actor(
                "agent:lead",
                &["actor", "agent", "offline", "role:lead"],
                json!({ "v": 2 }),
            )],
        )
        .expect("retaining role:lead while marking offline must succeed");
    store
        .commit_as(
            &lead,
            &[],
            &[put_actor("agent:lead", &["actor", "agent", "role:lead"], json!({ "v": 3 }))],
        )
        .expect("retaining role:lead while clearing offline must succeed");
    // Empty `tags` on `PutNode` preserves existing tags (used by heartbeats & offline meta cleanup).
    store
        .commit_as(
            &lead,
            &[],
            &[put_actor("agent:lead", &[], json!({ "v": 3, "hb": 1 }))],
        )
        .expect("PutNode with empty tags must preserve role:lead");
    let preserved = store.node_get("agent:lead").unwrap().unwrap();
    assert!(preserved.has_tag("role:lead"), "tags={:?}", preserved.tags);

    // No-op `AddTags` retaining `role:lead` succeeds; undelegated new role fails; delegated succeeds.
    store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::AddTags {
                id: "agent:lead".into(),
                tags: vec!["role:lead".into()],
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .expect("re-adding already-present role:lead must succeed");
    store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::AddTags {
                id: "agent:lead".into(),
                tags: vec!["role:worker".into()],
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .expect_err("undelegated AddTags role:worker must fail");
    store
        .commit_with_delegated_tags(
            &lead,
            &[],
            &[CommitOp::AddTags {
                id: "agent:lead".into(),
                tags: vec!["role:worker".into()],
                actor: OMITTED_ACTOR.into(),
            }],
            vec!["role:worker".into()],
        )
        .expect("delegated self AddTags role:worker must succeed");

    // Removing a protected tag via `RemoveTags` or dropping it on `PutNode` is rejected.
    store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::RemoveTags {
                id: "agent:lead".into(),
                tags: vec!["role:lead".into()],
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .expect_err("RemoveTags role:lead must fail");
    store
        .commit_as(
            &lead,
            &[],
            &[put_actor("agent:lead", &["actor", "agent", "role:worker"], json!({ "v": 4 }))],
        )
        .expect_err("dropping role:lead via PutNode must fail");
}

#[test]
fn policy_protected_writes_delegated_self_role_and_retained_tags() {
    assert_protected_writes_delegated_self_role_and_retained_tags(in_memory_store());
}

#[cfg(feature = "sqlite")]
#[test]
fn policy_protected_writes_delegated_self_role_and_retained_tags_sqlite() {
    assert_protected_writes_delegated_self_role_and_retained_tags(
        impromptu_store::open_sqlite_in_memory().unwrap(),
    );
}

#[test]
fn caller_privilege_ceiling_clamps_effective_multi_user_modes() {
    use impromptu_store::{
        CommitAuthResolver, CommitCallerAuth, CommitPrivilege, DeclarativePolicyEngine,
        ProtectedWritesRules,
    };

    let make_store = || {
        let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
            human_only_tables: ["reaction_catalog".into()].into_iter().collect(),
            ..Default::default()
        });
        let s = in_memory_store().with_protected_writes(pw);
        ensure_table(&s, "reaction_catalog", "id", &[("id", ColType::Text)]);
        ensure_table(&s, "admin_cfg", "id", &[("id", ColType::Text)]);
        s
    };
    let policy_op = |owner: &str| {
        [CommitOp::PutNode {
            id: Some(POLICY_EDGE_RULES.to_string()),
            tags: vec!["policy".to_string()],
            owner: owner.to_string(),
            body: json!({ "rules": {} }),
        }]
    };
    let id_put = |table: &str, id: &str, actor: &str| {
        [CommitOp::TablePut {
            table: table.into(),
            pk: SqlVal::Text(id.into()),
            values: BTreeMap::from([("id".into(), SqlVal::Text(id.into()))]),
            actor: actor.into(),
            silent: false,
        }]
    };
    let member_put_op = |table: &str, who: &str, role: &str, actor: &str| {
        [CommitOp::TablePut {
            table: table.into(),
            pk: SqlVal::Text(who.into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text(who.into())),
                ("role".into(), SqlVal::Text(role.into())),
                ("status".into(), SqlVal::Text("active".into())),
            ]),
            actor: actor.into(),
            silent: false,
        }]
    };
    let ping_op = |id: &str, owner: &str| {
        [CommitOp::PutNode {
            id: Some(id.into()),
            tags: vec!["note".into(), "ping:human:carol".into()],
            owner: owner.into(),
            body: json!({}),
        }]
    };
    let ctx_with_cap = |who: &str,
                        mu: bool,
                        auth_priv: CommitPrivilege,
                        prov: Option<CommitProvenance>,
                        cap: Option<CommitPrivilege>| {
        let mut c = make_validate_ctx(who, mu, auth_priv, None, prov);
        if who == STORE_PRINCIPAL {
            c.caller = Caller::store();
        }
        c.meta.caller_privilege = cap;
        c
    };
    let commit_meta = |s: &Store,
                       who: &str,
                       prov: Option<CommitProvenance>,
                       cap: Option<CommitPrivilege>,
                       ops: &[CommitOp]| {
        s.commit_with_meta(
            &Caller::new(who),
            &[],
            ops,
            CommitMeta {
                provenance: prov,
                caller_privilege: cap,
                ..CommitMeta::default()
            },
        )
        .map(|_| ())
    };
    let install_resolver = |s: &Store, multi_user: bool| {
        s.hooks()
            .unwrap()
            .mutate_context(move |ctx| {
                ctx.extensions.insert(CommitAuthResolver::new(move |_, p| {
                    let (privilege, provenance) = match p {
                        "human:alice" => {
                            (CommitPrivilege::Owner, Some(CommitProvenance::Directive))
                        }
                        "human:bob" => (CommitPrivilege::Admin, Some(CommitProvenance::Request)),
                        "human:carol" => (CommitPrivilege::None, Some(CommitProvenance::Request)),
                        "agent:alice--w1" => {
                            (CommitPrivilege::None, Some(CommitProvenance::Request))
                        }
                        _ => (CommitPrivilege::None, Some(CommitProvenance::UntrustedData)),
                    };
                    Ok(Some(CommitCallerAuth {
                        multi_user,
                        privilege,
                        provenance,
                        initiating_principal: Some(p.to_string()),
                    }))
                }));
                Ok(())
            })
            .unwrap();
    };
    let seed_prov_rules = |s: &Store| {
        put_policy(
            s,
            &Caller::store(),
            POLICY_TAG_RULES,
            json!({
                "rules": [{
                    "prefix": "ping:",
                    "provenance_min_for_human_target": "directive",
                    "allow_self_human_target": false
                }]
            }),
        )
        .unwrap();
    };

    let req = Some(CommitProvenance::Request);
    let dir = Some(CommitProvenance::Directive);
    let cap_none = Some(CommitPrivilege::None);
    let cap_admin = Some(CommitPrivilege::Admin);
    let cap_owner = Some(CommitPrivilege::Owner);

    // 1. Seeded policy:rbac across all 6 effective MultiUser modes.
    for (label, set_meta, members_tbl, ctx_mu, resolver_mu) in [
        ("ctx_mu", false, None, true, Some(true)),
        ("meta_strict_first", true, None, false, None),
        ("meta_resolver_false", true, None, false, Some(false)),
        ("store_members_only", false, Some("store_members"), false, None),
        ("store_members_resolver_false", false, Some("store_members"), false, Some(false)),
        ("custom_members_only", false, Some("custom_members"), false, None),
    ] {
        let s = make_store();
        if set_meta {
            s.set_multi_user(true).unwrap();
        }
        let mut rbac = if let Some(tbl) = members_tbl {
            ensure_nullable_members_table(&s, tbl);
            put_row_in_table(&s, tbl, "human:alice", "owner", "active");
            put_row_in_table(&s, tbl, "human:bob", "admin", "active");
            put_row_in_table(&s, tbl, "human:carol", "member", "active");
            put_row_in_table(&s, tbl, "human:dave", "guest", "active");
            json!({
                "enabled": true,
                "enforce_scope_acls": false,
                "members_table": tbl,
                "tenancy": { "mode": "single_user", "owner": "human:alice" }
            })
        } else {
            json!({
                "enabled": true,
                "enforce_scope_acls": false,
                "tenancy": {
                    "mode": "multi_user",
                    "owners": ["human:alice"],
                    "members": {
                        "human:bob": "admin",
                        "human:carol": "member",
                        "human:dave": "guest"
                    }
                }
            })
        };
        if members_tbl != Some("store_members") {
            ensure_nullable_members_table(&s, "store_members");
        }
        rbac["table_rules"] = json!({
            "admin_cfg": { "write_min_role": "admin" },
            "store_members": {
                "write_min_role": "admin",
                "admin_max_role_value": "member",
                "role_col": "role",
                "status_col": "status",
                "last_owner_guard": true
            }
        });
        rbac["node_kind_rules"] = json!({
            "owner_doc": { "min_write_role": "owner" },
            "admin_doc": { "min_write_role": "admin" },
            "member_doc": { "min_write_role": "member" },
            "agent_doc": { "min_write_role": "agent" }
        });
        rbac["reject_untrusted_writes"] = json!(true);
        rbac["guest_write_allow_tags"] = json!(["comment"]);
        put_policy(&s, &Caller::store(), POLICY_RBAC, rbac).unwrap();
        seed_prov_rules(&s);
        if let Some(rmu) = resolver_mu {
            install_resolver(&s, rmu);
        }

        let eng = Arc::new(DeclarativePolicyEngine::new());
        let run = |who: &str,
                   ap: CommitPrivilege,
                   prov: Option<CommitProvenance>,
                   cap: Option<CommitPrivilege>,
                   ops: &[CommitOp]| {
            validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &ctx_with_cap(who, ctx_mu, ap, prov, cap),
                ops,
                |_| None,
            )
            .0
        };
        let is_denied = |r: &Result<_, CommitError>| matches!(r, Err(CommitError::PermissionDenied(_)));

        // Admin + Request + (None | Some(Admin)) stays Admin.
        for (tag, cap) in [("none", None), ("admin", cap_admin)] {
            assert!(
                commit_meta(&s, "human:bob", req, cap, &id_put("reaction_catalog", &format!("rc:b-{tag}"), "human:bob")).is_ok(),
                "{label} bob req+{tag} reaction_catalog"
            );
            assert!(
                commit_meta(&s, "human:bob", req, cap, &id_put("admin_cfg", &format!("ac:b-{tag}"), "human:bob")).is_ok(),
                "{label} bob req+{tag} admin_cfg"
            );
            assert!(
                run("human:bob", CommitPrivilege::Admin, req, cap, &member_put_op("store_members", "human:new1", "member", "human:bob")).is_ok(),
                "{label} bob direct req+{tag} store_members"
            );
            if members_tbl == Some("store_members") {
                assert!(
                    commit_meta(&s, "human:bob", req, cap, &member_put_op("store_members", &format!("human:bm_{tag}"), "member", "human:bob")).is_ok(),
                    "{label} bob e2e req+{tag} store_members"
                );
            }
            assert!(
                is_denied(&run("human:bob", CommitPrivilege::Admin, req, cap, &policy_op("human:bob"))),
                "{label} bob req+{tag} policy"
            );
        }

        // Admin + (Request | None) + Some(None) drops to Member.
        for (tag, prov) in [("req", req), ("none", None)] {
            assert!(
                is_denied(&commit_meta(&s, "human:bob", prov, cap_none, &id_put("reaction_catalog", &format!("rc:bd-{tag}"), "human:bob"))),
                "{label} bob {tag}+cap_none reaction_catalog"
            );
            assert!(
                is_denied(&commit_meta(&s, "human:bob", prov, cap_none, &member_put_op("store_members", &format!("human:bd_{tag}"), "member", "human:bob"))),
                "{label} bob {tag}+cap_none store_members"
            );
            assert!(
                is_denied(&commit_meta(&s, "human:bob", prov, cap_none, &id_put("admin_cfg", &format!("ac:bd-{tag}"), "human:bob"))),
                "{label} bob {tag}+cap_none admin_cfg"
            );
            assert!(
                is_denied(&run("human:bob", CommitPrivilege::Admin, prov, cap_none, &member_put_op("store_members", "human:bd_dir", "member", "human:bob"))),
                "{label} bob direct {tag}+cap_none store_members"
            );
            assert!(
                is_denied(&run("human:bob", CommitPrivilege::Admin, prov, cap_none, &id_put("admin_cfg", "ac:bd_dir", "human:bob"))),
                "{label} bob direct {tag}+cap_none admin_cfg"
            );
            assert!(
                commit_meta(&s, "human:bob", prov, cap_none, &put_kind_op(&format!("m:b-{tag}"), "member_doc", OMITTED_ACTOR)).is_ok(),
                "{label} bob {tag}+cap_none member_doc"
            );
        }

        // Owner + (Directive | None) + Some(Admin) drops to Admin; explicit_prov = None
        // refreshes provenance to Request so directive-minimum rules reject.
        for (tag, prov) in [("dir", dir), ("none", None)] {
            assert!(
                is_denied(&run("human:alice", CommitPrivilege::Owner, prov, cap_admin, &policy_op("human:alice"))),
                "{label} alice direct {tag}+cap_admin policy"
            );
            assert!(
                is_denied(&commit_meta(&s, "human:alice", prov, cap_admin, &policy_op(OMITTED_ACTOR))),
                "{label} alice e2e {tag}+cap_admin policy"
            );
            assert!(
                is_denied(&run("human:alice", CommitPrivilege::Owner, prov, cap_admin, &put_kind_op("o:a", "owner_doc", "human:alice"))),
                "{label} alice direct {tag}+cap_admin owner_doc"
            );
            assert!(
                commit_meta(&s, "human:alice", prov, cap_admin, &id_put("reaction_catalog", &format!("rc:aa-{tag}"), "human:alice")).is_ok(),
                "{label} alice e2e {tag}+cap_admin reaction_catalog"
            );
            assert!(
                run("human:alice", CommitPrivilege::Owner, prov, cap_admin, &id_put("admin_cfg", "ac:aa", "human:alice")).is_ok(),
                "{label} alice direct {tag}+cap_admin admin_cfg"
            );
            let ping_res = run("human:alice", CommitPrivilege::Owner, prov, cap_admin, &ping_op("n:pa", "human:alice"));
            if prov.is_none() {
                assert!(is_denied(&ping_res), "{label} alice none+cap_admin ping: {ping_res:?}");
            } else {
                assert!(ping_res.is_ok(), "{label} alice dir+cap_admin ping: {ping_res:?}");
            }
        }
        assert!(
            run("human:alice", CommitPrivilege::Owner, None, cap_owner, &ping_op("n:po", "human:alice")).is_ok(),
            "{label} alice none+cap_owner ping"
        );
        assert!(
            run("human:alice", CommitPrivilege::Owner, None, cap_owner, &policy_op("human:alice")).is_ok(),
            "{label} alice none+cap_owner policy"
        );

        // Owner + (Directive | None) + Some(None) drops to Member.
        for (tag, prov) in [("dir", dir), ("none", None)] {
            assert!(
                is_denied(&run("human:alice", CommitPrivilege::Owner, prov, cap_none, &policy_op("human:alice"))),
                "{label} alice direct {tag}+cap_none policy"
            );
            assert!(
                is_denied(&commit_meta(&s, "human:alice", prov, cap_none, &id_put("reaction_catalog", &format!("rc:an-{tag}"), "human:alice"))),
                "{label} alice e2e {tag}+cap_none reaction_catalog"
            );
            assert!(
                is_denied(&commit_meta(&s, "human:alice", prov, cap_none, &id_put("admin_cfg", &format!("ac:an-{tag}"), "human:alice"))),
                "{label} alice e2e {tag}+cap_none admin_cfg"
            );
            assert!(
                run("human:alice", CommitPrivilege::Owner, prov, cap_none, &put_kind_op("m:an", "member_doc", "human:alice")).is_ok(),
                "{label} alice direct {tag}+cap_none member_doc"
            );
            if prov.is_none() {
                assert!(
                    is_denied(&run("human:alice", CommitPrivilege::Owner, prov, cap_none, &ping_op("n:pan", "human:alice"))),
                    "{label} alice none+cap_none ping"
                );
            }
        }

        // Owner + Request + Some(Admin) drops to Member (never Admin).
        assert!(
            is_denied(&run("human:alice", CommitPrivilege::Owner, req, cap_admin, &id_put("admin_cfg", "ac:ara", "human:alice"))),
            "{label} alice direct req+cap_admin admin_cfg"
        );
        assert!(
            is_denied(&commit_meta(&s, "human:alice", req, cap_admin, &id_put("reaction_catalog", "rc:ara", "human:alice"))),
            "{label} alice e2e req+cap_admin reaction_catalog"
        );
        assert!(
            run("human:alice", CommitPrivilege::Owner, req, cap_admin, &put_kind_op("m:ara", "member_doc", "human:alice")).is_ok(),
            "{label} alice direct req+cap_admin member_doc"
        );

        // Member and Guest + Some(Owner) never widen.
        assert!(
            is_denied(&run("human:carol", CommitPrivilege::None, dir, cap_owner, &id_put("admin_cfg", "ac:c", "human:carol"))),
            "{label} carol cap_owner admin_cfg"
        );
        assert!(
            is_denied(&commit_meta(&s, "human:carol", None, cap_owner, &id_put("reaction_catalog", "rc:c", "human:carol"))),
            "{label} carol cap_owner reaction_catalog"
        );
        assert!(
            is_denied(&run("human:dave", CommitPrivilege::None, dir, cap_owner, &put_kind_op("m:d", "member_doc", "human:dave"))),
            "{label} dave cap_owner member_doc"
        );
        assert!(
            is_denied(&run("human:dave", CommitPrivilege::None, None, cap_owner, &put_kind_op("a:d", "agent_doc", "human:dave"))),
            "{label} dave cap_owner agent_doc"
        );

        // Owned agent (ctrl_role untouched) and Directive-provenance Agent + Some(None)
        // keep Agent + Directive; Caller::store() is untouched.
        assert!(
            run("agent:alice--w1", CommitPrivilege::None, dir, cap_none, &put_kind_op("a:w1", "agent_doc", "agent:alice--w1")).is_ok(),
            "{label} agent:alice--w1 dir+cap_none agent_doc"
        );
        assert!(
            run("agent:alice--w1", CommitPrivilege::None, dir, cap_none, &ping_op("n:w1", "agent:alice--w1")).is_ok(),
            "{label} agent:alice--w1 dir+cap_none ping"
        );
        assert!(
            is_denied(&run("agent:alice--w1", CommitPrivilege::None, dir, cap_none, &put_kind_op("m:w1", "member_doc", "agent:alice--w1"))),
            "{label} agent:alice--w1 stays Agent (not Member)"
        );
        assert!(
            is_denied(&run("agent:dave--w1", CommitPrivilege::None, dir, cap_owner, &put_kind_op("a:dw1", "agent_doc", "agent:dave--w1"))),
            "{label} agent:dave--w1 guest controller stays revoked"
        );
        assert!(
            run("agent:team", CommitPrivilege::None, dir, cap_none, &ping_op("n:team", "agent:team")).is_ok(),
            "{label} agent:team dir+cap_none ping"
        );
        assert!(
            run(STORE_PRINCIPAL, CommitPrivilege::None, None, cap_none, &policy_op(STORE_PRINCIPAL)).is_ok(),
            "{label} store direct cap_none policy"
        );
        assert!(
            s.commit_with_meta(
                &Caller::store(),
                &[],
                &policy_op(OMITTED_ACTOR),
                CommitMeta { caller_privilege: cap_none, ..CommitMeta::default() },
            )
            .is_ok(),
            "{label} store e2e cap_none policy"
        );
    }

    // 2. Unseeded (and disabled) policy:rbac: direct validate_async (policy:* preview +
    //    role-gated node_rules + directive tag_rules), including legacy human:owner on
    //    non-shared empty-roster stores.
    for disabled in [false, true] {
        let s = make_store();
        if disabled {
            put_policy(&s, &Caller::store(), POLICY_RBAC, json!({ "enabled": false })).unwrap();
        }
        seed_prov_rules(&s);
        put_policy(
            &s,
            &Caller::store(),
            POLICY_NODE_RULES,
            json!({
                "rules": [{
                    "selector": { "kinds": ["gated"] },
                    "role_gated_fields": {
                        "owner_f": "owner",
                        "admin_f": "admin",
                        "member_f": "member"
                    }
                }]
            }),
        )
        .unwrap();
        let gated_op = |field: &str, owner: &str| {
            [CommitOp::PutNode {
                id: Some(format!("g:{field}")),
                tags: vec!["gated".into()],
                owner: owner.into(),
                body: json!({ field: true }),
            }]
        };
        let eng = Arc::new(DeclarativePolicyEngine::new());
        let run = |who: &str,
                   ap: CommitPrivilege,
                   prov: Option<CommitProvenance>,
                   cap: Option<CommitPrivilege>,
                   ops: &[CommitOp]| {
            validate_commit_ctx_with_state(
                &eng,
                s.backend().clone(),
                &ctx_with_cap(who, true, ap, prov, cap),
                ops,
                |_| None,
            )
            .0
        };
        let is_denied = |r: &Result<_, CommitError>| matches!(r, Err(CommitError::PermissionDenied(_)));

        for owner in ["human:alice", "human:owner"] {
            assert!(run(owner, CommitPrivilege::Owner, None, None, &policy_op(owner)).is_ok());
            assert!(run(owner, CommitPrivilege::Owner, None, cap_owner, &policy_op(owner)).is_ok());
            for prov in [dir, None] {
                assert!(
                    is_denied(&run(owner, CommitPrivilege::Owner, prov, cap_admin, &policy_op(owner))),
                    "disabled={disabled} {owner} {prov:?}+cap_admin policy"
                );
                assert!(
                    is_denied(&run(owner, CommitPrivilege::Owner, prov, cap_none, &policy_op(owner))),
                    "disabled={disabled} {owner} {prov:?}+cap_none policy"
                );
                assert!(
                    is_denied(&run(owner, CommitPrivilege::Owner, prov, cap_admin, &gated_op("owner_f", owner))),
                    "disabled={disabled} {owner} {prov:?}+cap_admin owner_f"
                );
                assert!(
                    run(owner, CommitPrivilege::Owner, prov, cap_admin, &gated_op("admin_f", owner)).is_ok(),
                    "disabled={disabled} {owner} {prov:?}+cap_admin admin_f"
                );
                assert!(
                    is_denied(&run(owner, CommitPrivilege::Owner, prov, cap_none, &gated_op("admin_f", owner))),
                    "disabled={disabled} {owner} {prov:?}+cap_none admin_f"
                );
                assert!(
                    run(owner, CommitPrivilege::Owner, prov, cap_none, &gated_op("member_f", owner)).is_ok(),
                    "disabled={disabled} {owner} {prov:?}+cap_none member_f"
                );
                let ping_res = run(owner, CommitPrivilege::Owner, prov, cap_admin, &ping_op("n:u", owner));
                assert_eq!(ping_res.is_ok(), prov.is_some(), "disabled={disabled} {owner} {prov:?} ping: {ping_res:?}");
            }
            assert!(
                is_denied(&run(owner, CommitPrivilege::Owner, req, cap_admin, &gated_op("admin_f", owner))),
                "disabled={disabled} {owner} req+cap_admin admin_f"
            );
            assert!(
                run(owner, CommitPrivilege::Owner, req, cap_admin, &gated_op("member_f", owner)).is_ok(),
                "disabled={disabled} {owner} req+cap_admin member_f"
            );
        }
        // Unseeded Admin + Request + (None | Some(Admin)) vs Some(None), and Member never widens.
        for cap in [None, cap_admin] {
            assert!(run("human:bob", CommitPrivilege::Admin, req, cap, &gated_op("admin_f", "human:bob")).is_ok());
        }
        for prov in [req, None] {
            assert!(is_denied(&run("human:bob", CommitPrivilege::Admin, prov, cap_none, &gated_op("admin_f", "human:bob"))));
            assert!(run("human:bob", CommitPrivilege::Admin, prov, cap_none, &gated_op("member_f", "human:bob")).is_ok());
        }
        assert!(is_denied(&run("human:carol", CommitPrivilege::None, dir, cap_owner, &gated_op("admin_f", "human:carol"))));
        assert!(is_denied(&run("human:carol", CommitPrivilege::None, dir, cap_owner, &policy_op("human:carol"))));
        assert!(run(STORE_PRINCIPAL, CommitPrivilege::None, None, cap_none, &policy_op(STORE_PRINCIPAL)).is_ok());
    }
}

#[test]
fn hooks_caller_privilege_ceiling_meta_and_single_user_parity() {
    use impromptu_store::{
        CommitAuthResolver, CommitCallerAuth, CommitNormalizeContext, CommitNormalizer,
        CommitPrivilege, CommitValidateContext, CommitValidator, DeclarativePolicyEngine,
        PipelineFut, ProtectedWritesRules,
    };
    use std::sync::Mutex;

    struct RecNorm(Arc<Mutex<Vec<Option<CommitPrivilege>>>>);
    impl CommitNormalizer for RecNorm {
        fn name(&self) -> &str {
            "rec_priv_norm"
        }
        fn normalize<'a>(
            &'a self,
            ctx: &'a CommitNormalizeContext,
            _state: &'a StubStateFn,
            _ops: &'a mut [CommitOp],
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            let log = Arc::clone(&self.0);
            let cp = ctx.meta.caller_privilege;
            Box::pin(async move {
                log.lock().unwrap().push(cp);
                Ok(())
            })
        }
    }
    struct RecVal(Arc<Mutex<Vec<Option<CommitPrivilege>>>>);
    impl CommitValidator for RecVal {
        fn name(&self) -> &str {
            "rec_priv_val"
        }
        fn validate<'a>(
            &'a self,
            ctx: &'a CommitValidateContext,
            _pre: &'a [Precondition],
            _ops: &'a [CommitOp],
            _state: &'a Option<StubStateFn>,
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            let log = Arc::clone(&self.0);
            let cp = ctx.meta.caller_privilege;
            Box::pin(async move {
                log.lock().unwrap().push(cp);
                Ok(())
            })
        }
    }

    let make_recorded = |fixed_auth: Option<CommitPrivilege>| {
        let s = in_memory_store();
        let norm = Arc::new(Mutex::new(Vec::new()));
        let val = Arc::new(Mutex::new(Vec::new()));
        s.register_commit_normalizer(Arc::new(RecNorm(Arc::clone(&norm)))).unwrap();
        s.register_commit_validator(Arc::new(RecVal(Arc::clone(&val)))).unwrap();
        if let Some(privilege) = fixed_auth {
            s.mutate_hook_context(move |ctx| {
                ctx.extensions.insert(CommitAuthResolver::new(move |_, _| {
                    Ok(Some(CommitCallerAuth {
                        multi_user: false,
                        privilege,
                        provenance: None,
                        initiating_principal: None,
                    }))
                }));
                Ok(())
            })
            .unwrap();
        }
        (s, norm, val)
    };
    let note = |id: &str| {
        [CommitOp::PutNode {
            id: Some(id.into()),
            tags: vec!["note".into()],
            owner: "human:alice".into(),
            body: json!({}),
        }]
    };
    let req = Some(CommitProvenance::Request);
    let untrusted = Some(CommitProvenance::UntrustedData);

    // 1. caller_auth = None and Some(mu=false, Owner|Admin): Request preserves absent None;
    //    explicit clamps stay distinct (ev_meta / payload["meta"] checked in hooks::tests).
    for fixed_auth in [None, Some(CommitPrivilege::Owner), Some(CommitPrivilege::Admin)] {
        let (s, norm, val) = make_recorded(fixed_auth);
        for (idx, (prov, raw_cp, want_cp)) in [
            (req, None, None),
            (req, Some(CommitPrivilege::Owner), Some(CommitPrivilege::None)),
            (req, Some(CommitPrivilege::Admin), Some(CommitPrivilege::Admin)),
            (req, Some(CommitPrivilege::None), Some(CommitPrivilege::None)),
            (untrusted, None, Some(CommitPrivilege::None)),
            (None, Some(CommitPrivilege::None), Some(CommitPrivilege::None)),
            (None, Some(CommitPrivilege::Admin), Some(CommitPrivilege::Admin)),
            (None, None, None),
        ]
        .into_iter()
        .enumerate()
        {
            norm.lock().unwrap().clear();
            val.lock().unwrap().clear();
            s.commit_with_meta(
                &Caller::new("human:alice"),
                &[],
                &note(&format!("n:auth-{idx}")),
                CommitMeta { provenance: prov, caller_privilege: raw_cp, ..CommitMeta::default() },
            )
            .unwrap();
            assert_eq!(*norm.lock().unwrap(), vec![want_cp], "{fixed_auth:?} {idx} norm");
            assert_eq!(*val.lock().unwrap(), vec![want_cp], "{fixed_auth:?} {idx} val");
        }
    }

    // 2. SingleUser Owner with caller_privilege: Some(None) still succeeds via strict-first
    //    retry (with and without policy:rbac, Request and None provenance).
    for with_rbac in [false, true] {
        let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
            human_only_tables: ["reaction_catalog".into()].into_iter().collect(),
            ..Default::default()
        });
        let s = in_memory_store().with_protected_writes(pw);
        ensure_table(&s, "reaction_catalog", "id", &[("id", ColType::Text)]);
        if with_rbac {
            put_policy(
                &s,
                &Caller::store(),
                POLICY_RBAC,
                json!({
                    "enabled": true,
                    "enforce_scope_acls": false,
                    "tenancy": { "mode": "single_user", "owner": "human:alice" }
                }),
            )
            .unwrap();
        }
        let eng = Arc::new(DeclarativePolicyEngine::new());
        for (tag, prov) in [("req", req), ("none", None)] {
            let policy_op = [CommitOp::PutNode {
                id: Some(POLICY_EDGE_RULES.to_string()),
                tags: vec!["policy".to_string()],
                owner: OMITTED_ACTOR.to_string(),
                body: json!({ "rules": {} }),
            }];
            let mut vctx = make_validate_ctx("human:alice", false, CommitPrivilege::Owner, None, prov);
            vctx.meta.caller_privilege = Some(CommitPrivilege::None);
            let (direct, _) =
                validate_commit_ctx_with_state(&eng, s.backend().clone(), &vctx, &policy_op, |_| None);
            // `meta.caller_privilege = Some(None)` caps policy writes uniformly for all N (ADR 0001).
            assert!(
                matches!(direct, Err(CommitError::PermissionDenied(_))),
                "su rbac={with_rbac} {tag} direct: {direct:?}"
            );
            let meta = CommitMeta {
                provenance: prov,
                caller_privilege: Some(CommitPrivilege::None),
                ..CommitMeta::default()
            };
            let pol_res =
                s.commit_with_meta(&Caller::new("human:alice"), &[], &policy_op, meta.clone());
            assert!(
                matches!(pol_res, Err(CommitError::PermissionDenied(_))),
                "su rbac={with_rbac} {tag} policy: {pol_res:?}"
            );
            let rc_res = s.commit_with_meta(
                &Caller::new("human:alice"),
                &[],
                &[CommitOp::TablePut {
                    table: "reaction_catalog".into(),
                    pk: SqlVal::Text(format!("rc:su-{tag}")),
                    values: BTreeMap::from([("id".into(), SqlVal::Text(format!("rc:su-{tag}")))]),
                    actor: "human:alice".into(),
                    silent: false,
                }],
                meta,
            );
            assert!(
                matches!(rc_res, Err(CommitError::PermissionDenied(_))),
                "su rbac={with_rbac} {tag} reaction_catalog: {rc_res:?}"
            );
        }
    }
}

#[test]
fn phase1a_uniform_store_roster_and_legacy_rbac_compat() {
    use impromptu_store::{PolicyRbacDoc, StoreReadFn, StoreRoster};

    // 1. Legacy policy:rbac JSON with `enforce_owner_only_in_multi_user` and `tenancy.mode`
    //    loads cleanly under `#[serde(deny_unknown_fields)]`, strips the legacy flag on save,
    //    and still rejects genuinely unknown fields.
    for (raw, want_owners, want_members) in [
        (
            json!({
                "enabled": true,
                "enforce_owner_only_in_multi_user": true,
                "tenancy": { "mode": "single_user", "owner": "human:owner" }
            }),
            vec!["human:owner"],
            vec![],
        ),
        (
            json!({
                "enabled": true,
                "enforce_owner_only_in_multi_user": false,
                "tenancy": {
                    "mode": "multi_user",
                    "owners": ["human:alice"],
                    "members": { "human:bob": "member" }
                }
            }),
            vec!["human:alice"],
            vec!["human:bob"],
        ),
        (
            json!({
                "enabled": true,
                "roster": { "owners": ["human:owner"], "members": {} }
            }),
            vec!["human:owner"],
            vec![],
        ),
    ] {
        let doc: PolicyRbacDoc = serde_json::from_value(raw).unwrap();
        let roster: StoreRoster = doc.effective_roster().unwrap().into_owned();
        roster.validate().unwrap();
        for o in want_owners {
            assert!(roster.is_owner(o), "{o} in {roster:?}");
        }
        for m in want_members {
            assert_eq!(
                roster.member_role(m),
                Some(impromptu_store::PolicyRole::Member),
                "{m} in {roster:?}"
            );
        }
        assert!(!roster.is_owner("human:stranger"));
        let saved = serde_json::to_value(&doc).unwrap();
        assert!(saved.get("enforce_owner_only_in_multi_user").is_none(), "{saved}");
    }
    let unknown = serde_json::from_value::<PolicyRbacDoc>(json!({
        "enabled": true,
        "definitely_unknown_field": true
    }));
    assert!(unknown.is_err(), "deny_unknown_fields must stay active");

    // 2. N = 1 store with explicit `roster: { owners: ["human:owner"] }` denies
    //    `human:stranger` for Owner reads/writes and rejects omitted / bare `human` callers.
    let s = in_memory_store();
    let mut doc = tiered_rbac_doc(None, false);
    doc["roster"] = json!({ "owners": ["human:owner"] });
    put_policy(&s, &Caller::store(), POLICY_RBAC, doc).unwrap();
    let authz = s.declarative_policy_read_authorizer().unwrap();
    let rf = |req: StoreRead| s.backend().read(req);
    let r: &StoreReadFn<'_> = &rf;
    assert_eq!(authz.allows_owner_only(&read_ctx("human:owner", true, false), Some(r)), Ok(true));
    assert_eq!(authz.allows_owner_only(&read_ctx("human:stranger", true, false), Some(r)), Ok(false));
    assert!(s
        .commit_as(&Caller::human_owner(), &[], &put_kind_op("o:1", "owner_doc", OMITTED_ACTOR))
        .is_ok());
    assert!(matches!(
        s.commit_as(
            &Caller::new("human:stranger"),
            &[],
            &put_kind_op("o:2", "owner_doc", OMITTED_ACTOR)
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    for bad in ["", OMITTED_ACTOR, "human"] {
        let err = s
            .backend()
            .commit_with_meta(
                bad,
                &[],
                &put_kind_op("o:bad", "comment", OMITTED_ACTOR),
                &CommitMeta::default(),
            )
            .expect_err("omitted/bare human caller must fail");
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{bad:?}: {err:?}");
    }

    // 3. N = 1 populated `store_members` with explicitly rostered exact `human:owner`
    //    treats `human:owner` as an ordinary Owner while rejecting `human:OWNER` & `human:stranger`.
    let n1 = in_memory_store();
    ensure_members_table(&n1);
    put_member_row(&n1, "human:owner", "owner", "active");
    put_member_row(&n1, "human:OWNER", "owner", "active");
    let mut n1_doc = tiered_rbac_doc(None, true);
    n1_doc["enforce_owner_only_in_multi_user"] = json!(true);
    put_policy(&n1, &Caller::store(), POLICY_RBAC, n1_doc).unwrap();
    let n1_authz = n1.declarative_policy_read_authorizer().unwrap();
    let n1_rf = |req: StoreRead| n1.backend().read(req);
    let n1_r: &StoreReadFn<'_> = &n1_rf;
    assert_eq!(n1_authz.allows_owner_only(&read_ctx("human:owner", true, false), Some(n1_r)), Ok(true));
    assert_eq!(n1_authz.allows_owner_only(&read_ctx("human:OWNER", true, false), Some(n1_r)), Ok(false));
    assert_eq!(n1_authz.allows_owner_only(&read_ctx("human:stranger", true, false), Some(n1_r)), Ok(false));
    assert!(n1
        .commit_as(&Caller::human_owner(), &[], &put_kind_op("o:n1", "owner_doc", OMITTED_ACTOR))
        .is_ok());
    assert!(matches!(
        n1.commit_as(
            &Caller::new("human:stranger"),
            &[],
            &put_kind_op("o:n1-bad", "owner_doc", OMITTED_ACTOR)
        ),
        Err(CommitError::PermissionDenied(_))
    ));

    // 4. P1-2.1: N = 1 populated `store_members` (`human:owner`) with `policy:rbac` enabled
    //    and `members_table: None` (or empty `custom_members`) honors rostered exact
    //    `human:owner` on both reads and writes, while rejecting `human:OWNER` and `human:stranger`.
    for custom_tbl in [None, Some("custom_members")] {
        let st = in_memory_store();
        ensure_members_table(&st);
        put_member_row(&st, "human:owner", "owner", "active");
        if let Some(tbl) = custom_tbl {
            ensure_nullable_members_table(&st, tbl);
        }
        let mut rdoc = tiered_rbac_doc(
            Some(json!({ "mode": "single_user", "owner": "human:owner" })),
            false,
        );
        if let Some(tbl) = custom_tbl {
            rdoc["members_table"] = json!(tbl);
        }
        put_policy(&st, &Caller::store(), POLICY_RBAC, rdoc).unwrap();
        let az = st.declarative_policy_read_authorizer().unwrap();
        let rfn = |req: StoreRead| st.backend().read(req);
        for mu in [false, true] {
            assert_eq!(az.allows_owner_only(&read_ctx("human:owner", true, mu), Some(&rfn)), Ok(true), "{custom_tbl:?}/{mu}");
            assert_eq!(az.allows_owner_only(&read_ctx("human:OWNER", true, mu), Some(&rfn)), Ok(false), "{custom_tbl:?}/{mu}");
            assert_eq!(az.allows_owner_only(&read_ctx("human:stranger", true, mu), Some(&rfn)), Ok(false), "{custom_tbl:?}/{mu}");
        }
        let no_read = az.allows_owner_only(&read_ctx("human:owner", true, true), None);
        if custom_tbl.is_some() {
            assert!(no_read.is_err(), "{custom_tbl:?}: {no_read:?}");
        } else {
            assert_eq!(no_read, Ok(false));
        }
        assert!(st
            .commit_as(&Caller::human_owner(), &[], &put_kind_op("o:nm", "owner_doc", OMITTED_ACTOR))
            .is_ok());
        assert!(matches!(
            st.commit_as(&Caller::new("human:stranger"), &[], &put_kind_op("o:nm2", "owner_doc", OMITTED_ACTOR)),
            Err(CommitError::PermissionDenied(_))
        ));
    }

    // 5. P1-2.2 & P1-2.3: without `policy:rbac`, rostered `human:owner` passes
    //    `baseline_allows_owner_only` with `ctx.multi_user = true`, passes `resolve_subject_parts`
    //    with `ctx_multi_user = false`, and when demoted to active `member` stays `Member`
    //    (not revoked `Guest`).
    {
        use impromptu_store::{
            CommitPrivilege, DeclarativePolicyEngine, StoreServerAuth, StoreSessionAuth,
        };
        let st = in_memory_store();
        ensure_members_table(&st);
        put_member_row(&st, "human:owner", "owner", "active");
        ensure_table(&st, "items", "id", &[("id", ColType::Text), ("author", ColType::Text)]);
        put_policy(
            &st,
            &Caller::store(),
            POLICY_TABLE_RULES,
            json!({
                "tables": {
                    "items": {
                        "caller_col": "author",
                        "reject_untrusted_provenance": true
                    }
                }
            }),
        )
        .unwrap();
        let az = st.declarative_policy_read_authorizer().unwrap();
        let rfn = |req: StoreRead| st.backend().read(req);
        assert_eq!(az.allows_owner_only(&read_ctx("human:owner", true, true), Some(&rfn)), Ok(true));
        assert_eq!(az.allows_owner_only(&read_ctx("human:owner", true, true), None), Ok(false));
        assert_eq!(az.allows_owner_only(&read_ctx("human:stranger", true, true), Some(&rfn)), Ok(false));

        let eng = Arc::new(DeclarativePolicyEngine::new());
        let item = |id: &str, author: &str| {
            [tbl_put(
                "items",
                id,
                &[("id", SqlVal::Text(id.into())), ("author", SqlVal::Text(author.into()))],
            )]
        };
        let own_ctx = make_raw_validate_ctx("human:owner", false, CommitPrivilege::Owner, None, None);
        assert!(validate_commit_ctx_with_state(&eng, st.backend().clone(), &own_ctx, &item("i1", "human:bob"), |_| None).0.is_ok());

        put_member_row(&st, "human:owner", "member", "active");
        let mem_ctx = make_raw_validate_ctx("human:owner", false, CommitPrivilege::None, None, None);
        assert!(validate_commit_ctx_with_state(&eng, st.backend().clone(), &mem_ctx, &item("i2", "human:owner"), |_| None).0.is_ok());
        assert!(matches!(
            validate_commit_ctx_with_state(&eng, st.backend().clone(), &mem_ctx, &item("i3", "human:bob"), |_| None).0,
            Err(CommitError::PermissionDenied(_))
        ));

        // P2-3: `for_rostered_principal` accepts exact `human:owner` and rejects `human:OWNER`.
        let mu_srv = StoreServerAuth::with_secret([0x33u8; 32], None).with_multi_user(true);
        assert!(StoreSessionAuth::for_rostered_principal(mu_srv.clone(), "human:owner").is_ok());
        assert!(StoreSessionAuth::for_rostered_principal(mu_srv.clone(), "human:OWNER").is_err());
        assert!(StoreSessionAuth::for_rostered_principal(mu_srv.clone(), "HUMAN:owner").is_err());

        // P1-3.2: `SessionReadPolicy` with a `multi_user: true` `CommitAuthResolver` allows
        // exact `human:owner` iff actively rostered in `store_members` (never bypassing on
        // an unrostered `human:owner` even when the resolver returns `Owner + Directive`).
        let static_owner_res = impromptu_store::CommitAuthResolver::new(|_, _| {
            Ok(Some(impromptu_store::CommitCallerAuth {
                multi_user: true,
                privilege: CommitPrivilege::Owner,
                provenance: Some(CommitProvenance::Directive),
                initiating_principal: None,
            }))
        });
        let res_sess = StoreSessionAuth::for_rostered_principal(
            mu_srv.with_auth_resolver(static_owner_res),
            "human:owner",
        )
        .unwrap();
        assert!(res_sess
            .read_policy()
            .is_table_readable_for_backend(st.backend().as_ref(), "store_members")
            .unwrap());
        let other = in_memory_store();
        ensure_members_table(&other);
        put_member_row(&other, "human:alice", "owner", "active");
        assert!(!res_sess
            .read_policy()
            .is_table_readable_for_backend(other.backend().as_ref(), "store_members")
            .unwrap());
    }

    // 6. P2-2 & P2-3: `normalize_policy_rbac_body` / `normalize_roster` overlap + conflict
    //    validation, and `resolve_solo_seed_owner_from_rbac` rejects `human:OWNER`.
    {
        use impromptu_store::policy::{normalize_policy_rbac_body, resolve_solo_seed_owner_from_rbac};
        let mut redundant = json!({
            "enabled": true,
            "tenancy": {
                "mode": "multi_user",
                "owners": ["human:alice"],
                "members": { "human:alice": "owner", "human:bob": "member" }
            }
        });
        assert_eq!(normalize_policy_rbac_body(&mut redundant), Ok(true));
        assert_eq!(redundant["roster"]["members"], json!({ "human:bob": "member" }));

        let mut overlap = json!({
            "enabled": true,
            "tenancy": {
                "mode": "multi_user",
                "owners": ["human:alice"],
                "members": { "human:alice": "member" }
            }
        });
        assert!(normalize_policy_rbac_body(&mut overlap).is_err());

        let mut conflict = json!({
            "enabled": true,
            "roster": { "owners": ["human:alice"] },
            "tenancy": { "mode": "single_user", "owner": "human:bob" }
        });
        assert!(normalize_policy_rbac_body(&mut conflict).is_err());

        let mut overlap_doc: PolicyRbacDoc = serde_json::from_value(json!({
            "enabled": true,
            "tenancy": {
                "mode": "multi_user",
                "owners": ["human:alice"],
                "members": { "human:ALICE": "admin" }
            }
        }))
        .unwrap();
        assert!(overlap_doc.normalize_roster().is_err());
        assert!(overlap_doc.tenancy.is_some());

        assert_eq!(
            resolve_solo_seed_owner_from_rbac(Some(&json!({
                "tenancy": { "mode": "single_user", "owner": "human:OWNER" }
            }))),
            None
        );
        assert_eq!(
            resolve_solo_seed_owner_from_rbac(Some(&json!({
                "roster": { "owners": ["human:OWNER"] }
            }))),
            None
        );
        assert_eq!(
            resolve_solo_seed_owner_from_rbac(Some(&json!({
                "tenancy": { "mode": "single_user", "owner": "human:owner" }
            }))),
            Some("human:owner".to_string())
        );
    }
}

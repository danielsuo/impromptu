//! End-to-end tests for the minimal, domain-free Scoped State primitive (`scope_id` envelope,
//! HMAC-SHA256 `ScopeToken` + strict child attenuation, monotonic per-scope `epoch` revocation,
//! and owner-protected per-scope `policy:*` nodes) with `MemoryBackend` and `SqliteBackend` parity.

use impromptu_store::policy::OPAQUE_PERMISSION_DENIED;
use impromptu_store::{
    compute_commit_request_hash, edge_scope_id, event_scope_id, is_scope_policy_node_id,
    is_strict_child_scope, mint_child_scope_token, mint_scope_token, node_scope_id,
    parse_scope_descriptor, parse_scope_policy_node_id, scope_descriptor_node_id, scope_id_tag,
    scope_policy_node_id, stamp_ops_for_caller, validate_scope_id, verify_scope_token,
    verify_scope_token_live, Caller, ClockFn, ColDef, ColSpec, ColType, CommitError, CommitMeta,
    CommitOp, CommitResult, EventQuery, EventsPageQuery, Filter, Handle, MemoryBackend, Node,
    NodePutReq, NodeQuery, NoopBackend, OrderBy, Precondition, ReadAuthContext, ReadAuthorizer,
    RowData, ScopeDescriptor, ScopeError, ScopePolicyNodeRef, ScopeTokenClaims, SqlVal, Store,
    StoreBackend, StoreExportRequest, StoreFileAction, StoreRead, StoreReadFn, StoreReadResult,
    StoreSubscription, TableQuery, TableSchema, TableSpec, WatchFilter, DEFAULT_SCOPE_ID,
    INITIAL_SCOPE_EPOCH, MAX_SCOPE_ID_LEN, OMITTED_ACTOR, SCOPE_ID_FIELD, SCOPE_TOKEN_PREFIX,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BASE_NOW_MS: i64 = 1_700_000_000_000;
const TTL_MS: i64 = 60_000;

fn secret_a() -> [u8; 32] {
    [0x41; 32]
}

fn secret_b() -> [u8; 32] {
    [0x42; 32]
}

fn scopes(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn epochs(items: &[(&str, u64)]) -> BTreeMap<String, u64> {
    items.iter().map(|(k, v)| ((*k).to_string(), *v)).collect()
}

fn make_stores() -> Vec<(&'static str, Store, Arc<AtomicI64>)> {
    let mem_now = Arc::new(AtomicI64::new(BASE_NOW_MS));
    let mem_clk_ref = Arc::clone(&mem_now);
    let mem_clk: ClockFn = Arc::new(move || mem_clk_ref.load(Ordering::SeqCst));
    let mem = Store::from_backend(Arc::new(MemoryBackend::new().with_clock(mem_clk)));

    #[cfg(feature = "sqlite")]
    let mut out = vec![("memory", mem, mem_now)];
    #[cfg(not(feature = "sqlite"))]
    let out = vec![("memory", mem, mem_now)];

    #[cfg(feature = "sqlite")]
    {
        let sq_now = Arc::new(AtomicI64::new(BASE_NOW_MS));
        let sq_clk_ref = Arc::clone(&sq_now);
        let sq_clk: ClockFn = Arc::new(move || sq_clk_ref.load(Ordering::SeqCst));
        let sq_be = impromptu_store::SqliteBackend::open_in_memory()
            .expect("open sqlite in memory")
            .with_clock(sq_clk);
        out.push(("sqlite", Store::from_backend(Arc::new(sq_be)), sq_now));
    }
    for (_, s, _) in &out {
        s.seed_owner("human:alice").unwrap();
    }
    out
}

fn put_req(id: &str, tags: &[&str], body: serde_json::Value) -> NodePutReq {
    NodePutReq {
        id: Some(id.to_string()),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        body,
        expected_version: None,
    }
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
fn scope_id_validation_and_descriptor_strictness() {
    for ok in ["default", "proj-a", "proj_1.v2", "proj-a/sub-1", "a/b/c"] {
        assert_eq!(validate_scope_id(ok).unwrap(), ok);
        assert_eq!(scope_id_tag(ok).unwrap(), format!("scope_id:{ok}"));
    }
    let too_long = "a".repeat(MAX_SCOPE_ID_LEN + 1);
    let too_deep = vec!["a"; 17].join("/");
    for bad in [
        "",
        " proj-a",
        "proj-a ",
        "Proj-A",
        "a:b",
        "/a",
        "a/",
        "a//b",
        ".",
        "..",
        "a/./b",
        "a/../b",
        "-a",
        "a-",
        "a/-b",
        "a/b-",
        "a b",
        "a$b",
        too_long.as_str(),
        too_deep.as_str(),
    ] {
        assert!(
            matches!(validate_scope_id(bad), Err(ScopeError::InvalidScopeId(_))),
            "expected invalid scope_id for {bad:?}"
        );
    }

    assert!(is_strict_child_scope("proj-a", "proj-a/sub"));
    assert!(is_strict_child_scope("proj-a", "proj-a/sub/leaf"));
    assert!(!is_strict_child_scope("proj-a", "proj-a"));
    assert!(!is_strict_child_scope("proj-a", "proj-a-2"));
    assert!(!is_strict_child_scope("proj-a", "proj-a/"));
    assert!(!is_strict_child_scope("proj-a", "proj-a/../proj-b"));

    assert_eq!(
        scope_descriptor_node_id("proj-a/sub").unwrap(),
        "policy:scope:proj-a/sub"
    );
    assert_eq!(
        scope_policy_node_id("proj-a/sub", "shell").unwrap(),
        "policy:scope:proj-a/sub:shell"
    );
    assert!(is_scope_policy_node_id("policy:scope:proj-a"));
    assert!(!is_scope_policy_node_id("policy:app.setting"));
    assert_eq!(
        parse_scope_policy_node_id("policy:scope:proj-a/sub"),
        Some(Ok(ScopePolicyNodeRef::Descriptor {
            scope_id: "proj-a/sub"
        }))
    );
    assert_eq!(
        parse_scope_policy_node_id("policy:scope:proj-a/sub:shell"),
        Some(Ok(ScopePolicyNodeRef::Package {
            scope_id: "proj-a/sub",
            key: "shell"
        }))
    );
    assert!(parse_scope_policy_node_id("policy:scope:").unwrap().is_err());
    assert!(parse_scope_policy_node_id("policy:scope:proj-a:")
        .unwrap()
        .is_err());
    assert_eq!(parse_scope_policy_node_id("policy:rbac"), None);

    let valid = parse_scope_descriptor(
        "proj-a",
        &json!({ "scope_id": "proj-a", "epoch": 1, "owner": "human:alice" }),
    )
    .unwrap();
    assert_eq!(
        valid,
        ScopeDescriptor {
            scope_id: "proj-a".into(),
            epoch: INITIAL_SCOPE_EPOCH,
            owner: "human:alice".into(),
        }
    );
    for bad_body in [
        json!({ "scope_id": "proj-a", "epoch": 1, "owner": "human:alice", "extra_state": true }),
        json!({ "scope_id": "proj-a", "epoch": 0, "owner": "human:alice" }),
        json!({ "scope_id": "proj-b", "epoch": 1, "owner": "human:alice" }),
        json!({ "scope_id": "proj-a", "epoch": 1, "owner": "agent:w1" }),
        json!({ "scope_id": "proj-a", "epoch": 1, "owner": "store" }),
        json!({ "scope_id": "proj-a", "epoch": 1, "owner": "human" }),
    ] {
        assert!(
            parse_scope_descriptor("proj-a", &bad_body).is_err(),
            "expected invalid descriptor for {bad_body}"
        );
    }
}

#[test]
fn unscoped_backward_compatibility_and_default_envelope() {
    for (name, store, _) in make_stores() {
        assert!(store.commit_normalizer_names().is_empty(), "{name}");
        let alice = Caller::human("alice").unwrap();
        let agent = Caller::agent("w1").unwrap();

        let n1 = store
            .node_put(&alice, put_req("u1", &["note"], json!({ "msg": "hi" })))
            .unwrap();
        let n2 = store
            .node_put(&alice, put_req("u2", &["note"], json!({ "msg": "yo" })))
            .unwrap();
        assert_eq!(n1.tags, vec!["note"], "{name}: zero tag mutation");
        assert_eq!(n1.body, json!({ "msg": "hi" }), "{name}: zero body mutation");
        assert_eq!(node_scope_id(&n1), DEFAULT_SCOPE_ID, "{name}");
        assert_eq!(node_scope_id(&n2), DEFAULT_SCOPE_ID, "{name}");

        let edge = store
            .edge_put_kind(&alice, "u1", &Handle::Node("u2".into()), "links")
            .unwrap();
        assert_eq!(edge_scope_id(&edge, store.backend().as_ref()).unwrap(), DEFAULT_SCOPE_ID);

        let ev = store
            .emit_event(&agent, "custom.ping", "u1", Some(json!({ "k": 1 })))
            .unwrap();
        assert!(ev.payload.get(SCOPE_ID_FIELD).is_none(), "{name}");

        for e in store.events_since(0, None).unwrap() {
            assert!(
                e.payload.get(SCOPE_ID_FIELD).is_none(),
                "{name}: unscoped event {} must not carry scope_id: {:?}",
                e.kind,
                e.payload
            );
            assert_eq!(
                event_scope_id(&e, store.backend().as_ref()).unwrap(),
                DEFAULT_SCOPE_ID,
                "{name}"
            );
        }

        // Unscoped non-declarative policy:* stays writable when no policy:scope:default exists.
        store
            .node_put(&agent, put_req("policy:app.setting", &["policy"], json!({ "v": 1 })))
            .unwrap();

        // Once policy:scope:default is registered, only its human owner may mutate policy:*.
        store
            .create_scope(&alice, DEFAULT_SCOPE_ID, "human:alice")
            .unwrap();
        assert!(store
            .node_put(&agent, put_req("policy:app.setting", &["policy"], json!({ "v": 2 })))
            .is_err());
        store
            .node_put(&alice, put_req("policy:app.setting", &["policy"], json!({ "v": 2 })))
            .unwrap();

        // Scoped reader for "default" sees unscoped rows; "proj-a"-only reader does not.
        let sec = secret_a();
        let def_tok = store
            .mint_scope_token(&sec, "agent:w1", scopes(&["default"]), scopes(&[]), BASE_NOW_MS + TTL_MS)
            .unwrap();
        let def_view = store.clone().with_scope_token(&sec, &def_tok).unwrap();
        assert!(def_view.node_get("u1").unwrap().is_some(), "{name}");
        assert_eq!(def_view.edge_list(Some("u1"), None).unwrap().len(), 1, "{name}");

        let a_tok = store
            .mint_scope_token(&sec, "agent:w1", scopes(&["proj-a"]), scopes(&[]), BASE_NOW_MS + TTL_MS)
            .unwrap();
        let a_view = store.clone().with_scope_token(&sec, &a_tok).unwrap();
        assert!(a_view.node_get("u1").unwrap().is_none(), "{name}");
        assert!(a_view.edge_list(Some("u1"), None).unwrap().is_empty(), "{name}");
        assert!(a_view.events_since(0, None).unwrap().is_empty(), "{name}");
    }
}

#[test]
fn token_signing_anti_forgery_and_strict_child_attenuation() {
    for (name, store, now) in make_stores() {
        let other_store = Store::from_backend(Arc::new(MemoryBackend::new()));
        let uid = store.sync_meta().unwrap().store_uid;
        let other_uid = other_store.sync_meta().unwrap().store_uid;
        let sec = secret_a();
        let wrong = secret_b();
        let alice = Caller::human("alice").unwrap();

        store.create_scope(&alice, "proj-a", "human:alice").unwrap();
        store.create_scope(&alice, "shared", "human:alice").unwrap();
        // Bump proj-a to epoch 2 so we can test epoch downgrade (2 -> 1) and child inheritance.
        store.bump_scope_epoch(&alice, "proj-a").unwrap();

        let parent_claims = ScopeTokenClaims {
            store_uid: uid.clone(),
            token_id: "tok-parent".into(),
            actor: "agent:lead".into(),
            read_scopes: scopes(&["proj-a", "shared"]),
            write_scopes: scopes(&["proj-a"]),
            epochs: epochs(&[("proj-a", 2), ("shared", 1)]),
            expires_at_ms: BASE_NOW_MS + TTL_MS,
        };
        let parent = mint_scope_token(&sec, &parent_claims).unwrap();
        assert!(parent.as_str().starts_with(SCOPE_TOKEN_PREFIX));
        let dbg = format!("{parent:?}");
        assert!(dbg.contains("<redacted>") && !dbg.contains(parent.as_str()), "{name}");

        let verified = verify_scope_token(&sec, &uid, parent.as_str(), BASE_NOW_MS).unwrap();
        assert_eq!(verified, parent);

        // Forged / malformed / wrong-secret / cross-store / expired tokens.
        assert!(matches!(
            verify_scope_token(&sec, &uid, "wt1.abc.def", BASE_NOW_MS),
            Err(ScopeError::MalformedToken(_))
        ));
        assert!(matches!(
            verify_scope_token(&sec, &uid, "st1.nodot", BASE_NOW_MS),
            Err(ScopeError::MalformedToken(_))
        ));
        let mut flipped = parent.as_str().to_string();
        let last = flipped.pop().unwrap();
        flipped.push(if last == '0' { '1' } else { '0' });
        assert_eq!(
            verify_scope_token(&sec, &uid, &flipped, BASE_NOW_MS),
            Err(ScopeError::InvalidSignature)
        );
        let wrong_tok = mint_scope_token(&wrong, &parent_claims).unwrap();
        assert_eq!(
            verify_scope_token(&sec, &uid, wrong_tok.as_str(), BASE_NOW_MS),
            Err(ScopeError::InvalidSignature)
        );
        assert_eq!(
            store.clone().with_scope_token(&sec, &wrong_tok).unwrap_err(),
            ScopeError::InvalidSignature
        );
        assert_eq!(
            verify_scope_token(&sec, &other_uid, parent.as_str(), BASE_NOW_MS),
            Err(ScopeError::InvalidSignature)
        );
        assert!(matches!(
            other_store.with_scope_token(&sec, &parent).unwrap_err(),
            ScopeError::StoreUidMismatch { .. }
        ));
        assert!(matches!(
            verify_scope_token(&sec, &uid, parent.as_str(), BASE_NOW_MS + TTL_MS),
            Err(ScopeError::Expired { .. })
        ));

        // Invalid claims: store/bare human actor, missing epoch, zero epoch, future epoch.
        for bad_actor in ["store", "human", "agent:", " agent:lead"] {
            let mut c = parent_claims.clone();
            c.actor = bad_actor.into();
            assert!(matches!(mint_scope_token(&sec, &c), Err(ScopeError::InvalidClaims(_))));
        }
        let mut missing_ep = parent_claims.clone();
        missing_ep.epochs.remove("shared");
        assert!(matches!(
            mint_scope_token(&sec, &missing_ep),
            Err(ScopeError::InvalidClaims(_))
        ));
        let mut zero_ep = parent_claims.clone();
        zero_ep.epochs.insert("proj-a".into(), 0);
        assert!(matches!(
            mint_scope_token(&sec, &zero_ep),
            Err(ScopeError::InvalidClaims(_))
        ));
        let mut future_ep = parent_claims.clone();
        future_ep.token_id = "tok-future".into();
        future_ep.epochs.insert("proj-a".into(), 99);
        let future_tok = mint_scope_token(&sec, &future_ep).unwrap();
        assert!(matches!(
            store.clone().with_scope_token(&sec, &future_tok).unwrap_err(),
            ScopeError::EpochRevoked {
                token_epoch: 99,
                current_epoch: 2,
                ..
            }
        ));

        // Valid child attenuation: narrowed read, strict '/' child write, inherits parent epoch.
        let child_claims = ScopeTokenClaims {
            store_uid: uid.clone(),
            token_id: "tok-child".into(),
            actor: "agent:worker".into(),
            read_scopes: scopes(&["proj-a"]),
            write_scopes: scopes(&["proj-a/sub"]),
            epochs: epochs(&[("proj-a", 2), ("proj-a/sub", 1)]),
            expires_at_ms: BASE_NOW_MS + TTL_MS / 2,
        };
        let child = mint_child_scope_token(&sec, &parent, &child_claims, BASE_NOW_MS).unwrap();
        assert_eq!(child.epoch_for("proj-a"), Some(2));
        assert_eq!(child.epoch_for("proj-a/sub"), Some(1));

        // Write-only strict '/' child omitting parent epoch still inherits proj-a=2 automatically.
        let wo_claims = ScopeTokenClaims {
            store_uid: uid.clone(),
            token_id: "tok-child-wo".into(),
            actor: "agent:worker".into(),
            read_scopes: scopes(&[]),
            write_scopes: scopes(&["proj-a/sub"]),
            epochs: epochs(&[("proj-a/sub", 1)]),
            expires_at_ms: BASE_NOW_MS + TTL_MS / 2,
        };
        let wo_child = mint_child_scope_token(&sec, &parent, &wo_claims, BASE_NOW_MS).unwrap();
        assert_eq!(wo_child.epoch_for("proj-a"), Some(2), "{name}");

        // Reject every attenuation violation.
        let mut widen_read = child_claims.clone();
        widen_read.read_scopes = scopes(&["proj-a", "proj-b"]);
        widen_read.epochs.insert("proj-b".into(), 1);
        assert!(matches!(
            mint_child_scope_token(&sec, &parent, &widen_read, BASE_NOW_MS),
            Err(ScopeError::AttenuationViolation(_))
        ));

        let mut widen_read_sub = child_claims.clone();
        widen_read_sub.read_scopes = scopes(&["proj-a/sub"]);
        assert!(matches!(
            mint_child_scope_token(&sec, &parent, &widen_read_sub, BASE_NOW_MS),
            Err(ScopeError::AttenuationViolation(_))
        ));

        for bad_w in ["shared", "proj-b", "proj-a-2"] {
            let mut widen_write = child_claims.clone();
            widen_write.write_scopes = scopes(&[bad_w]);
            widen_write.epochs.insert(bad_w.into(), 1);
            assert!(
                matches!(
                    mint_child_scope_token(&sec, &parent, &widen_write, BASE_NOW_MS),
                    Err(ScopeError::AttenuationViolation(_))
                ),
                "{name}: {bad_w}"
            );
        }

        let mut extend_exp = child_claims.clone();
        extend_exp.expires_at_ms = BASE_NOW_MS + TTL_MS + 1;
        assert!(matches!(
            mint_child_scope_token(&sec, &parent, &extend_exp, BASE_NOW_MS),
            Err(ScopeError::AttenuationViolation(_))
        ));

        let mut downgrade_ep = child_claims.clone();
        downgrade_ep.epochs.insert("proj-a".into(), 1);
        assert!(matches!(
            mint_child_scope_token(&sec, &parent, &downgrade_ep, BASE_NOW_MS),
            Err(ScopeError::AttenuationViolation(_))
        ));

        let mut same_id = child_claims.clone();
        same_id.token_id = "tok-parent".into();
        assert!(matches!(
            mint_child_scope_token(&sec, &parent, &same_id, BASE_NOW_MS),
            Err(ScopeError::AttenuationViolation(_))
        ));

        let mut cross_uid = child_claims.clone();
        cross_uid.store_uid = other_uid;
        assert!(matches!(
            mint_child_scope_token(&sec, &parent, &cross_uid, BASE_NOW_MS),
            Err(ScopeError::StoreUidMismatch { .. })
        ));

        let mut escalate_human = child_claims.clone();
        escalate_human.actor = "human:alice".into();
        assert!(matches!(
            mint_child_scope_token(&sec, &parent, &escalate_human, BASE_NOW_MS),
            Err(ScopeError::AttenuationViolation(_))
        ));

        assert!(matches!(
            mint_child_scope_token(&sec, &parent, &child_claims, BASE_NOW_MS + TTL_MS),
            Err(ScopeError::Expired { .. })
        ));
        assert_eq!(
            mint_child_scope_token(&wrong, &parent, &child_claims, BASE_NOW_MS),
            Err(ScopeError::InvalidSignature)
        );

        // Re-binding a scoped Store forbids widening, allows attenuation, and blocks caller spoof.
        let parent_view = store.clone().with_scope_token(&sec, &parent).unwrap();
        let child_view = parent_view.clone().with_scope_token(&sec, &child).unwrap();
        assert!(matches!(
            child_view.clone().with_scope_token(&sec, &parent).unwrap_err(),
            ScopeError::AttenuationViolation(_)
        ));
        assert!(matches!(
            parent_view.mint_scope_token(
                &sec,
                "agent:worker",
                scopes(&["proj-b"]),
                scopes(&[]),
                BASE_NOW_MS + 1000,
            ),
            Err(ScopeError::AttenuationViolation(_))
        ));
        let spoof_err = parent_view
            .commit_as(
                &alice,
                &[],
                &[CommitOp::EmitEvent {
                    kind: "x.y".into(),
                    actor: OMITTED_ACTOR.into(),
                    target: "t".into(),
                    payload: json!({}),
                }],
            )
            .unwrap_err();
        assert!(matches!(spoof_err, CommitError::PermissionDenied(_)), "{name}: {spoof_err:?}");

        // Write-only child can write into proj-a/sub, and is revoked when ancestor proj-a bumps!
        let wo_view = store.clone().with_scope_token(&sec, &wo_child).unwrap();
        let worker = Caller::agent("worker").unwrap();
        let sub_node = wo_view
            .node_put(&worker, put_req("sub-1", &["note"], json!({ "ok": true })))
            .unwrap();
        assert_eq!(node_scope_id(&sub_node), "proj-a/sub", "{name}");
        store.bump_scope_epoch(&alice, "proj-a").unwrap(); // 2 -> 3
        assert!(wo_view
            .node_put(&worker, put_req("sub-2", &["note"], json!({ "ok": false })))
            .is_err());

        // Live clock expiry invalidates an already-bound token.
        let fresh = store
            .mint_scope_token(
                &sec,
                "agent:worker",
                scopes(&["proj-a"]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + 500,
            )
            .unwrap();
        let fresh_view = store.clone().with_scope_token(&sec, &fresh).unwrap();
        assert!(fresh_view.node_query(NodeQuery::default()).is_ok(), "{name}");
        now.store(BASE_NOW_MS + 500, Ordering::SeqCst);
        assert!(fresh_view.node_query(NodeQuery::default()).is_err(), "{name}");
        assert!(fresh_view
            .node_put(&worker, put_req("late", &["note"], json!({})))
            .is_err());
    }
}

#[tokio::test]
async fn instant_epoch_revocation_across_all_surfaces() {
    for (name, store, _) in make_stores() {
        let sec = secret_a();
        let alice = Caller::human("alice").unwrap();
        let agent = Caller::agent("w1").unwrap();

        let d1 = store.create_scope(&alice, "proj-a", "human:alice").unwrap();
        assert_eq!(d1.epoch, 1, "{name}");

        let tok1 = store
            .mint_scope_token(
                &sec,
                "agent:w1",
                scopes(&["proj-a"]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        assert_eq!(tok1.epoch_for("proj-a"), Some(1));
        let pre = verify_scope_token_live(store.backend().as_ref(), &tok1).unwrap();
        assert_eq!(
            pre,
            vec![Precondition::NodeVersion {
                id: "policy:scope:proj-a".into(),
                expected: 1,
            }]
        );

        let v1 = store.clone().with_signed_scope_token(&sec, tok1.as_str()).unwrap();
        let mut live_sub = v1.subscribe_all().unwrap();

        let put_op = CommitOp::PutNode {
            id: Some("a-1".into()),
            tags: vec!["note".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "v": 1 }),
        };
        let r1 = v1
            .commit_with_meta(
                &agent,
                &[],
                std::slice::from_ref(&put_op),
                CommitMeta::with_client_op_id("op-a1"),
            )
            .unwrap();
        assert_eq!(r1.events[0].payload[SCOPE_ID_FIELD], json!("proj-a"), "{name}");
        assert!(v1.node_get("a-1").unwrap().is_some(), "{name}");

        let notif = tokio::time::timeout(Duration::from_secs(2), live_sub.recv())
            .await
            .expect("notification before bump")
            .expect("open subscription");
        assert_eq!(notif.head_seq, r1.head_seq, "{name}");

        // Owner bumps epoch 1 -> 2.
        let d2 = store.bump_scope_epoch(&alice, "proj-a").unwrap();
        assert_eq!(d2.epoch, 2, "{name}");

        // Already-open subscription closes immediately without forwarding the bump or later writes.
        let closed = tokio::time::timeout(Duration::from_secs(2), live_sub.recv())
            .await
            .expect("subscription closes promptly on epoch bump");
        assert_eq!(closed, None, "{name}: revoked subscription must close");

        // Every read, query, commit (including dedupe replay), and subscribe fails closed.
        assert!(v1.node_get("a-1").is_err(), "{name}");
        assert!(matches!(
            v1.get_scope("proj-a"),
            Err(ScopeError::EpochRevoked {
                token_epoch: 1,
                current_epoch: 2,
                ..
            })
        ));
        assert!(v1.node_query(NodeQuery::default()).is_err(), "{name}");
        assert!(v1.active_nodes_page(None, 10).is_err(), "{name}");
        assert!(v1.tag_counts(None).is_err(), "{name}");
        assert!(v1.edge_list(Some("a-1"), None).is_err(), "{name}");
        assert!(v1.events_since(0, None).is_err(), "{name}");
        assert!(v1.events_query(EventQuery::default()).is_err(), "{name}");
        assert!(
            v1.events_page(&EventsPageQuery {
                since_seq: 10,
                max_seq: Some(5),
                ..Default::default()
            })
            .is_err(),
            "{name}: even empty events_page fails closed"
        );
        assert!(v1
            .read_snapshot(vec![StoreRead::Node { id: "a-1".into() }])
            .is_err());
        assert!(matches!(
            v1.commit_with_meta(
                &agent,
                &[],
                std::slice::from_ref(&put_op),
                CommitMeta::with_client_op_id("op-a1"),
            ),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(v1
            .node_put(&agent, put_req("a-2", &["note"], json!({})))
            .is_err());
        assert!(v1.subscribe(&[Handle::Node("a-1".into())]).is_err(), "{name}");
        assert!(v1.subscribe_all().is_err(), "{name}");
        assert!(v1
            .subscribe_filtered(None, &WatchFilter::default().with_include_tags(["note"]))
            .is_err());
        assert!(matches!(
            store.clone().with_scope_token(&sec, &tok1).unwrap_err(),
            ScopeError::EpochRevoked { .. }
        ));

        // HookedStoreBackend::subscribe_all returns an immediately closed subscription.
        let mut be_sub = v1.as_hooked_backend().subscribe_all();
        assert_eq!(be_sub.recv().await, None, "{name}");

        // ScopeReadAuthorizer also fails closed on the stale epoch.
        let authz = v1.scope_read_authorizer().unwrap();
        let rctx = ReadAuthContext {
            principal: "agent:w1".into(),
            is_human: false,
        };
        let a1 = store.node_get("a-1").unwrap().unwrap();
        let read_fn: &StoreReadFn<'_> = &|r| store.backend().read(r);
        assert!(authz.can_read_node(&rctx, &a1, Some(read_fn)).is_err(), "{name}");
        assert!(authz.can_read_node(&rctx, &a1, None).is_err(), "{name}");

        // Fresh epoch = 2 token succeeds across read, write, events, and subscribe.
        let tok2 = store
            .mint_scope_token(
                &sec,
                "agent:w1",
                scopes(&["proj-a"]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        assert_eq!(tok2.epoch_for("proj-a"), Some(2));
        let v2 = store.clone().with_scope_token(&sec, &tok2).unwrap();
        let mut sub2 = v2.subscribe_all().unwrap();
        assert!(v2.node_get("a-1").unwrap().is_some(), "{name}");
        v2.node_put(&agent, put_req("a-2", &["note"], json!({ "v": 2 })))
            .unwrap();
        assert!(v2.events_since(0, None).unwrap().iter().any(|e| e.target == "a-2"));
        let n2 = tokio::time::timeout(Duration::from_secs(2), sub2.recv())
            .await
            .expect("epoch 2 notification");
        assert!(n2.is_some(), "{name}");

        // Epoch is strictly monotonic and descriptor cannot be deleted (even by owner or store).
        for who in [&alice, &Caller::store()] {
            let down_put = store.commit_as(
                who,
                &[],
                &[CommitOp::PutNode {
                    id: Some("policy:scope:proj-a".into()),
                    tags: vec!["policy".into(), "scope_id:proj-a".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "scope_id": "proj-a", "epoch": 1, "owner": "human:alice" }),
                }],
            );
            assert!(down_put.is_err(), "{name}: downgrade PutNode must fail for {who:?}");
            let down_patch = store.node_patch(who, "policy:scope:proj-a", json!({ "epoch": 1 }), None);
            assert!(down_patch.is_err(), "{name}: downgrade PatchNode must fail for {who:?}");
            let del = store.node_delete(who, "policy:scope:proj-a", None);
            assert!(del.is_err(), "{name}: DeleteNode descriptor must fail for {who:?}");
        }
    }
}

#[tokio::test]
async fn cross_scope_isolation_no_oracle_and_anti_escape() {
    for (name, store, _) in make_stores() {
        let sec = secret_a();
        let alice = Caller::human("alice").unwrap();
        let agent = Caller::agent("w1").unwrap();

        for s in ["proj-a", "shared", "proj-b"] {
            store.create_scope(&alice, s, "human:alice").unwrap();
        }

        let seed_view = |scope: &str| {
            let tok = store
                .mint_scope_token(
                    &sec,
                    "human:alice",
                    scopes(&[scope]),
                    scopes(&[scope]),
                    BASE_NOW_MS + TTL_MS,
                )
                .unwrap();
            store.clone().with_scope_token(&sec, &tok).unwrap()
        };
        let shared_admin = seed_view("shared");
        let b_admin = seed_view("proj-b");

        shared_admin
            .node_put(&alice, put_req("s1", &["doc"], json!({ "t": "shared-1" })))
            .unwrap();
        shared_admin
            .node_put(&alice, put_req("s2", &["doc"], json!({ "t": "shared-2" })))
            .unwrap();
        shared_admin
            .edge_put_kind(&alice, "s1", &Handle::Node("s2".into()), "refs")
            .unwrap();
        shared_admin
            .emit_event(&alice, "doc.note", "s1", Some(json!({ "msg": "public" })))
            .unwrap();

        b_admin
            .node_put(&alice, put_req("b1", &["doc", "secret-b"], json!({ "t": "top-secret" })))
            .unwrap();
        b_admin
            .node_put(&alice, put_req("b2", &["doc"], json!({ "t": "secret-2" })))
            .unwrap();
        b_admin
            .node_put(&alice, put_req("b-del", &["secret-del"], json!({})))
            .unwrap();
        b_admin.node_delete(&alice, "b-del", None).unwrap();
        let b_edge_res = b_admin
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutEdge {
                    actor: OMITTED_ACTOR.into(),
                    src: "b1".into(),
                    dst: Handle::Node("b2".into()),
                    kind: Some("refs".into()),
                }],
            )
            .unwrap();
        assert_eq!(b_edge_res.events[0].payload[SCOPE_ID_FIELD], json!("proj-b"), "{name}");
        b_admin
            .emit_event(&alice, "doc.note", "b1", Some(json!({ "msg": "hidden" })))
            .unwrap();

        // Caller with write: ["proj-a"], read: ["proj-a", "shared"].
        let tok = store
            .mint_scope_token(
                &sec,
                "agent:w1",
                scopes(&["proj-a", "shared"]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let view = store.clone().with_scope_token(&sec, &tok).unwrap();
        let mut sub = view.subscribe_all().unwrap();

        // Server-side stamping on write preserves body verbatim and stamps scope_id:proj-a tag.
        let a1 = view
            .node_put(&agent, put_req("a1", &["doc"], json!({ "t": "mine" })))
            .unwrap();
        assert_eq!(a1.tags, vec!["doc", "scope_id:proj-a"], "{name}");
        assert_eq!(a1.body, json!({ "t": "mine" }), "{name}");
        assert_eq!(node_scope_id(&a1), "proj-a");

        // Drain a1 notification.
        let _ = tokio::time::timeout(Duration::from_secs(2), sub.recv())
            .await
            .unwrap()
            .unwrap();

        // Updating with empty tags preserves existing tags; updating with new tags re-stamps.
        let a1_u1 = view
            .node_put(&agent, put_req("a1", &[], json!({ "t": "mine-2" })))
            .unwrap();
        assert_eq!(a1_u1.tags, vec!["doc", "scope_id:proj-a"], "{name}");
        let a1_u2 = view
            .node_put(&agent, put_req("a1", &["doc", "v2"], json!({ "t": "mine-3" })))
            .unwrap();
        assert_eq!(a1_u2.tags, vec!["doc", "scope_id:proj-a", "v2"], "{name}");

        // Create-if-absent PatchNode stamps scope_id:proj-a tag atomically.
        let a_patch = view
            .node_patch(&agent, "a-patched", json!({ "k": "v" }), Some(0))
            .unwrap();
        assert_eq!(a_patch.tags, vec!["scope_id:proj-a"], "{name}");
        assert_eq!(node_scope_id(&a_patch), "proj-a");

        // (a) Can read shared nodes, edges, events; can link proj-a -> shared (hidden from shared-only).
        assert!(view.node_get("s1").unwrap().is_some(), "{name}");
        assert_eq!(view.edge_list(Some("s1"), None).unwrap().len(), 1, "{name}");
        let a_to_s = view
            .edge_put_kind(&agent, "a1", &Handle::Node("s1".into()), "refs")
            .unwrap();
        assert_eq!(edge_scope_id(&a_to_s, store.backend().as_ref()).unwrap(), "proj-a");
        assert_eq!(
            view.edge_list(None, Some("node:s1")).unwrap().len(),
            1,
            "{name}"
        );
        assert!(
            shared_admin.edge_list(None, Some("node:s1")).unwrap().is_empty(),
            "{name}: shared-only reader must not see edge originating in proj-a"
        );
        // Drain pending proj-a notifications before testing proj-b silence.
        let mut sub_clean = view.subscribe_all().unwrap();

        // (b) Cannot write/update/patch/delete/tag/edge/emit into shared or proj-b.
        for forbidden in ["shared", "proj-b"] {
            assert!(view
                .node_put(
                    &agent,
                    put_req("new-x", &[&format!("scope_id:{forbidden}")], json!({}))
                )
                .is_err());
            assert!(view
                .node_put(&agent, put_req("new-x", &[], json!({ "scope_id": forbidden })))
                .is_err());
            assert!(view
                .emit_event(&agent, "doc.note", "t", Some(json!({ "scope_id": forbidden })))
                .is_err());
        }
        assert!(view.node_put(&agent, put_req("s1", &["doc"], json!({}))).is_err());
        assert!(view.node_patch(&agent, "s1", json!({ "t": "x" }), None).is_err());
        assert!(view.node_delete(&agent, "s1", None).is_err());
        assert!(view.node_add_tags(&agent, "s1", vec!["x".into()], None).is_err());
        assert!(view.node_remove_tags(&agent, "s1", vec!["doc".into()], None).is_err());
        assert!(view
            .edge_put_kind(&agent, "s1", &Handle::Node("a1".into()), "refs")
            .is_err());
        assert!(view
            .edge_delete_kind(&agent, "s1", &Handle::Node("s2".into()), "refs")
            .is_err());
        assert!(view.emit_event(&agent, "doc.note", "s1", Some(json!({}))).is_err());
        assert!(view.emit_event(&agent, "doc.note", "b1", Some(json!({}))).is_err());
        assert!(view.node_put(&agent, put_req("b1", &["doc"], json!({}))).is_err());

        // Indistinguishable opaque denial for out-of-scope b1 vs absent node.
        let del_b = view
            .commit_as(
                &agent,
                &[],
                &[CommitOp::DeleteNode {
                    id: "b1".into(),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .unwrap_err();
        let del_missing = view
            .commit_as(
                &agent,
                &[],
                &[CommitOp::DeleteNode {
                    id: "does-not-exist".into(),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .unwrap_err();
        assert_eq!(del_b, CommitError::PermissionDenied(OPAQUE_PERMISSION_DENIED.into()));
        assert_eq!(del_b, del_missing, "{name}");
        assert_eq!(
            view.node_patch(&agent, "b1", json!({ "x": 1 }), None).unwrap_err(),
            view.node_patch(&agent, "does-not-exist", json!({ "x": 1 }), None)
                .unwrap_err(),
            "{name}"
        );
        assert_eq!(
            view.edge_put_kind(&agent, "a1", &Handle::Node("b1".into()), "refs")
                .unwrap_err(),
            view.edge_put_kind(&agent, "a1", &Handle::Node("does-not-exist".into()), "refs")
                .unwrap_err(),
            "{name}"
        );

        // (c) Cannot see proj-b on get/query/tags/edges/events/snapshot/state_fn/subscribe.
        assert_eq!(view.node_get("b1").unwrap(), None, "{name}");
        assert_eq!(view.node_get("does-not-exist").unwrap(), None, "{name}");
        assert_eq!(view.get_scope("proj-b").unwrap(), None, "{name}");
        let docs = view
            .node_query(NodeQuery {
                tags: vec!["doc".into()],
                ..Default::default()
            })
            .unwrap();
        let doc_ids: BTreeSet<&str> = docs.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(doc_ids, BTreeSet::from(["a1", "s1", "s2"]), "{name}");
        let active_ids: BTreeSet<String> = view
            .active_nodes_page(None, 100)
            .unwrap()
            .into_iter()
            .map(|n| n.id)
            .collect();
        assert!(!active_ids.contains("b1") && !active_ids.contains("policy:scope:proj-b"));
        let tag_counts = view.tag_counts(None).unwrap();
        assert!(!tag_counts.iter().any(|tc| tc.tag == "secret-b" || tc.tag == "scope_id:proj-b"));
        assert_eq!(
            tag_counts.iter().find(|tc| tc.tag == "doc").unwrap().count,
            3,
            "{name}"
        );
        assert!(view.tag_entries(None, Some("secret-b"), None).unwrap().is_empty());
        assert!(view.edge_list(Some("b1"), None).unwrap().is_empty());
        assert!(view.as_hooked_backend().deleted_node_tags("b-del").is_none());

        let evs = view.events_since(0, None).unwrap();
        assert!(evs.iter().any(|e| e.target == "s1"), "{name}");
        assert!(
            !evs.iter().any(|e| e.payload.get(SCOPE_ID_FIELD) == Some(&json!("proj-b"))),
            "{name}"
        );
        let evs_desc = view
            .events_query(EventQuery {
                descending: true,
                omit_payload_body: true,
                ..Default::default()
            })
            .unwrap();
        assert!(!evs_desc
            .iter()
            .any(|e| e.payload.get(SCOPE_ID_FIELD) == Some(&json!("proj-b"))));
        let snap = view
            .read_snapshot(vec![
                StoreRead::Node { id: "b1".into() },
                StoreRead::Node { id: "s1".into() },
            ])
            .unwrap();
        assert_eq!(snap.results[0], StoreReadResult::Node(None));
        assert!(matches!(snap.results[1], StoreReadResult::Node(Some(_))));
        let sf = view.scoped_state_fn("agent:w1");
        assert_eq!(sf("node:b1".into()).await.unwrap(), None, "{name}");

        // Live subscribe: proj-b node/edge/event emit NOTHING; next proj-a event arrives alone.
        b_admin
            .node_put(&alice, put_req("b3", &["doc"], json!({})))
            .unwrap();
        b_admin
            .edge_put_kind(&alice, "b1", &Handle::Node("b3".into()), "refs")
            .unwrap();
        b_admin
            .emit_event(&alice, "doc.secret", "b3", Some(json!({})))
            .unwrap();
        let a_ev = view
            .emit_event(&agent, "doc.ping", "a1", Some(json!({ "ok": 1 })))
            .unwrap();
        assert_eq!(a_ev.payload[SCOPE_ID_FIELD], json!("proj-a"));
        let next_notif = tokio::time::timeout(Duration::from_secs(2), sub_clean.recv())
            .await
            .expect("proj-a notification")
            .expect("open");
        assert_eq!(next_notif.head_seq, a_ev.seq, "{name}: skipped all proj-b commits");
        assert!(
            !next_notif
                .matched_handles
                .contains(&Handle::Node("b3".into())),
            "{name}"
        );

        // (d) Anti-escape: cannot move a1 from proj-a to shared via any vector.
        assert!(view
            .node_put(&agent, put_req("a1", &["doc", "scope_id:shared"], json!({})))
            .is_err());
        assert!(view
            .node_put(&agent, put_req("a1", &["doc"], json!({ "scope_id": "shared" })))
            .is_err());
        assert!(view
            .node_patch(&agent, "a1", json!({ "scope_id": "shared" }), None)
            .is_err());
        assert!(view
            .node_patch(&agent, "a1", json!({ "scope_id": null }), None)
            .is_err());
        assert!(view
            .node_add_tags(&agent, "a1", vec!["scope_id:shared".into()], None)
            .is_err());
        assert!(view
            .node_remove_tags(&agent, "a1", vec!["scope_id:proj-a".into()], None)
            .is_err());

        for put_escape in [
            CommitOp::PutNode {
                id: Some("a1".into()),
                tags: vec!["doc".into(), "scope_id:shared".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("a1".into()),
                tags: vec!["doc".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "scope_id": "shared" }),
            },
        ] {
            let err = view
                .commit_as(
                    &agent,
                    &[],
                    &[
                        CommitOp::DeleteNode {
                            id: "a1".into(),
                            actor: OMITTED_ACTOR.into(),
                        },
                        put_escape,
                    ],
                )
                .unwrap_err();
            assert!(matches!(err, CommitError::PermissionDenied(_)), "{name}: {err:?}");
            assert_eq!(
                node_scope_id(&view.node_get("a1").unwrap().unwrap()),
                "proj-a",
                "{name}: atomic rollback keeps a1 in proj-a"
            );
        }

        // Unscoped Store also cannot strip/move a scope_id:-tagged node.
        assert!(store
            .node_remove_tags(&alice, "a1", vec!["scope_id:proj-a".into()], None)
            .is_err());
        assert!(store
            .node_patch(&alice, "a1", json!({ "scope_id": "shared" }), None)
            .is_err());
        assert!(store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::DeleteNode {
                        id: "a1".into(),
                        actor: OMITTED_ACTOR.into(),
                    },
                    CommitOp::PutNode {
                        id: Some("a1".into()),
                        tags: vec!["scope_id:shared".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({}),
                    },
                ],
            )
            .is_err());

        // Multi-write token: ambiguous implicit write fails; cross-commit Delete+Put cannot move scope.
        let multi_tok = store
            .mint_scope_token(
                &sec,
                "agent:w1",
                scopes(&["proj-a", "proj-b"]),
                scopes(&["proj-a", "proj-b"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let multi = store.clone().with_scope_token(&sec, &multi_tok).unwrap();
        assert!(matches!(
            multi.commit_as(
                &agent,
                &[],
                &[CommitOp::PutNode {
                    id: Some("ambig".into()),
                    tags: vec!["doc".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                }],
            ),
            Err(CommitError::Validation(_))
        ));
        assert!(multi.node_delete(&agent, "a1", None).unwrap());
        assert!(multi
            .node_put(&agent, put_req("a1", &["scope_id:proj-b"], json!({})))
            .is_err());

        // Unhooked scoped Store still enforces scope boundaries; global escape ops are denied.
        let unhooked = view.clone().without_hooks();
        assert!(unhooked
            .node_put(&agent, put_req("s1", &["doc"], json!({})))
            .is_err());
        assert!(view.export(StoreExportRequest::Manifest { include_blobs: false }).is_err());
        assert!(view.open_sibling("other.db").is_err());
        assert!(view.prune_events_through(1).is_err());
        assert!(view.drop_table("items").is_err());

        // Scoped table rows filter on scope_id column (unscoped tables default to "default").
        ensure_table(
            &store,
            "items",
            "id",
            &[("id", ColType::Text), ("scope_id", ColType::Text)],
        );
        for (id, sc) in [("i-a", "proj-a"), ("i-s", "shared"), ("i-b", "proj-b")] {
            store
                .commit_as(
                    &alice,
                    &[],
                    &[CommitOp::TablePut {
                        table: "items".into(),
                        pk: SqlVal::Text(id.into()),
                        values: BTreeMap::from([
                            ("id".into(), SqlVal::Text(id.into())),
                            ("scope_id".into(), SqlVal::Text(sc.into())),
                        ]),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    }],
                )
                .unwrap();
        }
        assert!(view.raw_table_get("items", SqlVal::Text("i-b".into())).unwrap().is_none());
        assert_eq!(view.raw_table_query("items", TableQuery::new()).unwrap().len(), 2);
        assert!(view
            .commit_as(
                &agent,
                &[],
                &[CommitOp::TablePut {
                    table: "items".into(),
                    pk: SqlVal::Text("i-s2".into()),
                    values: BTreeMap::from([
                        ("id".into(), SqlVal::Text("i-s2".into())),
                        ("scope_id".into(), SqlVal::Text("shared".into())),
                    ]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .is_err());
    }
}

#[test]
fn owner_protected_per_scope_policy_nodes_single_and_multi_user() {
    for (name, store, _) in make_stores() {
        let sec = secret_a();
        let alice = Caller::human("alice").unwrap();
        let bob = Caller::human("bob").unwrap();
        let agent = Caller::agent("w1").unwrap();

        store.create_scope(&alice, "proj-a", "human:alice").unwrap();
        let opaque = json!({
            "allow": ["ls", "cat"],
            "nested": { "arbitrary": [1, true, null, "unparsed"] }
        });
        let pol = store
            .put_scope_policy(&alice, "proj-a", "shell", opaque.clone())
            .unwrap();
        assert_eq!(pol.id, "policy:scope:proj-a:shell");
        assert_eq!(pol.body, opaque, "{name}: opaque policy JSON preserved verbatim");
        assert_eq!(node_scope_id(&pol), "proj-a");

        // Owner also writes a generic scoped policy:* node inside proj-a.
        store
            .node_put(
                &alice,
                put_req("policy:custom.a", &["policy", "scope_id:proj-a"], json!({ "x": 1 })),
            )
            .unwrap();

        // Non-owner agent with write: ["proj-a"] CAN read, CANNOT create/update/patch/delete/tag/bump.
        let agent_tok = store
            .mint_scope_token(
                &sec,
                "agent:w1",
                scopes(&["proj-a"]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let agent_view = store.clone().with_scope_token(&sec, &agent_tok).unwrap();
        assert_eq!(
            agent_view
                .get_scope_policy("proj-a", "shell")
                .unwrap()
                .unwrap()
                .body,
            opaque,
            "{name}"
        );
        assert!(agent_view.node_get("policy:custom.a").unwrap().is_some());

        for handle in [&agent_view, &store] {
            assert!(handle
                .put_scope_policy(&agent, "proj-a", "github", json!({ "repos": ["*"] }))
                .is_err());
            assert!(handle
                .put_scope_policy(&agent, "proj-a", "shell", json!({ "allow": ["rm"] }))
                .is_err());
            assert!(handle
                .node_patch(&agent, "policy:scope:proj-a:shell", json!({ "allow": [] }), None)
                .is_err());
            assert!(handle.delete_scope_policy(&agent, "proj-a", "shell").is_err());
            assert!(handle
                .node_add_tags(&agent, "policy:scope:proj-a:shell", vec!["extra".into()], None)
                .is_err());
            assert!(handle
                .node_remove_tags(&agent, "policy:scope:proj-a:shell", vec!["scope_id:proj-a".into()], None)
                .is_err());
            assert!(handle
                .node_put(
                    &agent,
                    put_req("policy:custom.a", &["policy", "scope_id:proj-a"], json!({ "x": 2 }))
                )
                .is_err());
            assert!(handle.bump_scope_epoch(&agent, "proj-a").is_err());
        }
        assert!(agent_view
            .node_put(&agent, put_req("policy:new.a", &["policy"], json!({})))
            .is_err());

        // Different human (even in single-user mode) cannot mutate alice's scope or hijack child.
        assert!(store
            .put_scope_policy(&bob, "proj-a", "shell", json!({}))
            .is_err());
        assert!(store.delete_scope_policy(&bob, "proj-a", "shell").is_err());
        assert!(store.bump_scope_epoch(&bob, "proj-a").is_err());
        assert!(store
            .create_scope(&bob, "proj-a/sub", "human:bob")
            .is_err());

        // Policy node cannot escape its scope via conflicting body.scope_id or tag.
        assert!(store
            .put_scope_policy(&alice, "proj-a", "shell", json!({ "scope_id": "shared" }))
            .is_err());

        // Verified owner CAN update/delete policy and bump epoch via a scoped handle too.
        let alice_tok = store
            .mint_scope_token(
                &sec,
                "human:alice",
                scopes(&["proj-a"]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let alice_view = store.clone().with_scope_token(&sec, &alice_tok).unwrap();
        alice_view
            .put_scope_policy(&alice, "proj-a", "shell", json!({ "allow": ["git"] }))
            .unwrap();
        assert!(alice_view.delete_scope_policy(&alice, "proj-a", "shell").unwrap());
        assert_eq!(alice_view.bump_scope_epoch(&alice, "proj-a").unwrap().epoch, 2);
        // Alice's own epoch=1 token is now also revoked.
        assert!(alice_view.get_scope("proj-a").is_err(), "{name}");
        store
            .create_scope(&alice, "proj-a/sub", "human:alice")
            .unwrap();

        // Multi-user store_members: bob is an active member, alice is store owner.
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
        for (p, role) in [("human:alice", "owner"), ("human:bob", "member")] {
            store
                .commit_as(
                    &Caller::store(),
                    &[],
                    &[CommitOp::TablePut {
                        table: "store_members".into(),
                        pk: SqlVal::Text(p.into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text(p.into())),
                            ("role".into(), SqlVal::Text(role.into())),
                            ("status".into(), SqlVal::Text("active".into())),
                            ("joined_at_ms".into(), SqlVal::Int(1)),
                            ("updated_at_ms".into(), SqlVal::Int(1)),
                        ]),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    }],
                )
                .unwrap();
        }

        // Non-owner member cannot squat a new top-level scope.
        assert!(store.create_scope(&bob, "proj-x", "human:bob").is_err(), "{name}");

        // Store owner creates proj-b owned by human:bob.
        store.create_scope(&alice, "proj-b", "human:bob").unwrap();
        store
            .put_scope_policy(&bob, "proj-b", "shell", json!({ "allow": ["pwd"] }))
            .unwrap();
        // Alice is not proj-b's owner, so she cannot write proj-b's policy or bump its epoch.
        assert!(store
            .put_scope_policy(&alice, "proj-b", "shell", json!({}))
            .is_err());
        assert!(store.bump_scope_epoch(&alice, "proj-b").is_err());
        // Bob can bump proj-b's epoch and delete his package policy.
        assert_eq!(store.bump_scope_epoch(&bob, "proj-b").unwrap().epoch, 2, "{name}");
        assert!(store.delete_scope_policy(&bob, "proj-b", "shell").unwrap(), "{name}");

        // Revoking bob via store_members status = "revoked" blocks policy writes and epoch bumps.
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::TablePatch {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:bob".into()),
                    fields: BTreeMap::from([("status".into(), SqlVal::Text("revoked".into()))]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();
        assert!(
            store
                .put_scope_policy(&bob, "proj-b", "shell", json!({ "allow": ["ls"] }))
                .is_err(),
            "{name}: revoked store_members row must block policy write"
        );
        assert!(
            store.bump_scope_epoch(&bob, "proj-b").is_err(),
            "{name}: revoked store_members row must block epoch bump"
        );

        // Restoring active status works, then revoking via the "disabled" node tag blocks again.
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::TablePatch {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:bob".into()),
                    fields: BTreeMap::from([("status".into(), SqlVal::Text("active".into()))]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();
        assert_eq!(store.bump_scope_epoch(&bob, "proj-b").unwrap().epoch, 3, "{name}");

        store
            .node_put(&Caller::store(), put_req("human:bob", &["human", "disabled"], json!({})))
            .unwrap();
        assert!(store
            .put_scope_policy(&bob, "proj-b", "shell", json!({ "allow": ["ls"] }))
            .is_err());
        assert!(store.bump_scope_epoch(&bob, "proj-b").is_err(), "{name}");
    }
}

#[tokio::test]
async fn table_events_are_stamped_and_isolated_across_put_patch_delete() {
    for (name, store, _) in make_stores() {
        let sec = secret_a();
        let alice = Caller::human("alice").unwrap();
        store.create_scope(&alice, "proj-a", "human:alice").unwrap();
        store.create_scope(&alice, "proj-b", "human:alice").unwrap();

        ensure_table(
            &store,
            "items",
            "id",
            &[
                ("id", ColType::Int),
                ("scope_id", ColType::Text),
                ("label", ColType::Text),
            ],
        );
        ensure_table(
            &store,
            "plain",
            "id",
            &[("id", ColType::Text), ("label", ColType::Text)],
        );

        let start_seq = store.events_since(0, None).unwrap().last().map_or(0, |e| e.seq);
        let def_tok = store
            .mint_scope_token(
                &sec,
                "agent:def",
                scopes(&[DEFAULT_SCOPE_ID]),
                scopes(&[]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let a_tok = store
            .mint_scope_token(
                &sec,
                "agent:a",
                scopes(&["proj-a"]),
                scopes(&[]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let def_view = store.clone().with_scope_token(&sec, &def_tok).unwrap();
        let a_view = store.clone().with_scope_token(&sec, &a_tok).unwrap();
        let mut def_sub = def_view.subscribe_all().unwrap();
        let mut a_sub = a_view.subscribe_all().unwrap();

        let put_item = |id: i64, sc: &str, label: &str| CommitOp::TablePut {
            table: "items".into(),
            pk: SqlVal::Int(id),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Int(id)),
                ("scope_id".into(), SqlVal::Text(sc.into())),
                ("label".into(), SqlVal::Text(label.into())),
            ]),
            actor: OMITTED_ACTOR.into(),
            silent: false,
        };
        let patch_item = |id: i64, label: &str| CommitOp::TablePatch {
            table: "items".into(),
            pk: SqlVal::Int(id),
            fields: BTreeMap::from([("label".into(), SqlVal::Text(label.into()))]),
            actor: OMITTED_ACTOR.into(),
            silent: false,
        };
        let del_item = |id: i64| CommitOp::TableDelete {
            table: "items".into(),
            pk: SqlVal::Int(id),
            actor: OMITTED_ACTOR.into(),
            silent: false,
        };

        // Emit proj-b put/patch/delete first (neither default nor proj-a may see them).
        store
            .commit_as(&alice, &[], &[put_item(2, "proj-b", "b1")])
            .unwrap();
        store.commit_as(&alice, &[], &[patch_item(2, "b2")]).unwrap();
        store.commit_as(&alice, &[], &[del_item(2)]).unwrap();

        // Emit proj-a put/patch/delete (only proj-a may see them).
        let ra_put = store
            .commit_as(&alice, &[], &[put_item(1, "proj-a", "a1")])
            .unwrap();
        let ra_patch = store.commit_as(&alice, &[], &[patch_item(1, "a2")]).unwrap();
        let ra_del = store.commit_as(&alice, &[], &[del_item(1)]).unwrap();

        // Emit unscoped plain table put/patch/delete (no scope_id stamped; only default sees them).
        let rp_put = store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::TablePut {
                    table: "plain".into(),
                    pk: SqlVal::Text("p1".into()),
                    values: BTreeMap::from([
                        ("id".into(), SqlVal::Text("p1".into())),
                        ("label".into(), SqlVal::Text("v1".into())),
                    ]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();
        let rp_patch = store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::TablePatch {
                    table: "plain".into(),
                    pk: SqlVal::Text("p1".into()),
                    fields: BTreeMap::from([("label".into(), SqlVal::Text("v2".into()))]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();
        let rp_del = store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::TableDelete {
                    table: "plain".into(),
                    pk: SqlVal::Text("p1".into()),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();
        for r in [&rp_put, &rp_patch, &rp_del] {
            assert!(
                r.events[0].payload.get(SCOPE_ID_FIELD).is_none(),
                "{name}: unscoped table event payload must stay untouched"
            );
        }

        let def_evs = def_view.events_since(start_seq, None).unwrap();
        let def_q = def_view
            .events_query(EventQuery {
                since_seq: start_seq,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(def_evs.len(), 3, "{name}: default sees only plain table events");
        assert_eq!(def_q.len(), 3, "{name}");
        assert!(def_evs.iter().all(|e| e.payload["table"] == json!("plain")), "{name}");

        let a_evs = a_view.events_since(start_seq, None).unwrap();
        let a_q = a_view
            .events_query(EventQuery {
                since_seq: start_seq,
                ..Default::default()
            })
            .unwrap();
        let a_kinds: Vec<&str> = a_evs.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(
            a_kinds,
            vec!["table.put", "table.patch", "table.deleted"],
            "{name}: proj-a sees its own put/patch/delete events"
        );
        assert_eq!(a_q.len(), 3, "{name}");
        for ev in &a_evs {
            assert_eq!(ev.payload[SCOPE_ID_FIELD], json!("proj-a"), "{name}");
            assert_eq!(ev.payload["pk"], json!("1"), "{name}");
            assert_eq!(event_scope_id(ev, store.backend().as_ref()).unwrap(), "proj-a", "{name}");
        }

        // Live subscriptions: first default notification starts at plain; proj-a only reports proj-a seqs.
        let def_n = tokio::time::timeout(Duration::from_secs(2), def_sub.recv())
            .await
            .expect("default notification")
            .expect("open default sub");
        assert!(
            def_n.head_seq >= rp_put.head_seq && def_n.head_seq <= rp_del.head_seq,
            "{name}: default sub leaked seq {}",
            def_n.head_seq
        );
        let a_n = tokio::time::timeout(Duration::from_secs(2), a_sub.recv())
            .await
            .expect("proj-a notification")
            .expect("open proj-a sub");
        assert!(
            a_n.head_seq >= ra_put.head_seq && a_n.head_seq <= ra_del.head_seq,
            "{name}: proj-a sub saw unexpected seq {}",
            a_n.head_seq
        );
        let mut last_a = a_n.head_seq;
        while last_a < ra_del.head_seq {
            let next = tokio::time::timeout(Duration::from_secs(2), a_sub.recv())
                .await
                .expect("next proj-a notification")
                .expect("open proj-a sub");
            assert!(
                next.head_seq >= ra_patch.head_seq && next.head_seq <= ra_del.head_seq,
                "{name}"
            );
            last_a = next.head_seq;
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(50), a_sub.recv())
                .await
                .is_err(),
            "{name}: proj-a sub must not wake on plain table events"
        );
    }
}

#[test]
fn unscoped_policy_node_cannot_escape_via_body_scope_id() {
    for (name, store, _) in make_stores() {
        let alice = Caller::human("alice").unwrap();
        let bob = Caller::human("bob").unwrap();
        store.seed_owner("human:bob").unwrap();
        store.create_scope(&alice, "proj-a", "human:alice").unwrap();
        store.create_scope(&bob, "proj-b", "human:bob").unwrap();

        // Conflicting tag and body.scope_id on fresh policy:* node is rejected.
        assert!(
            store
                .node_put(
                    &alice,
                    put_req("policy:y", &["scope_id:proj-a"], json!({ "scope_id": "proj-b" })),
                )
                .is_err(),
            "{name}"
        );

        // Alice creates a policy:* node scoped only via body.scope_id.
        store
            .node_put(
                &alice,
                put_req("policy:x", &[], json!({ "scope_id": "proj-a", "v": 1 })),
            )
            .unwrap();

        // Cross-scope injection and conflicting/clearing/resetting writes all fail.
        for bad_put in [
            put_req("policy:x", &["scope_id:proj-b"], json!({ "scope_id": "proj-b" })),
            put_req("policy:x", &[], json!({ "scope_id": "proj-b" })),
            put_req("policy:x", &["scope_id:proj-a"], json!({ "scope_id": "proj-b" })),
            put_req("policy:x", &[], json!({ "scope_id": null })),
            put_req("policy:x", &[], json!({ "scope_id": "default" })),
            put_req("policy:x", &[], json!({ "v": 2 })),
        ] {
            assert!(
                store.node_put(&alice, bad_put).is_err(),
                "{name}: policy:x PutNode scope escape must be rejected"
            );
        }
        for bad_patch in [
            json!({ "scope_id": "proj-b" }),
            json!({ "scope_id": null }),
            json!({ "scope_id": "default" }),
        ] {
            assert!(
                store.node_patch(&alice, "policy:x", bad_patch, None).is_err(),
                "{name}: policy:x PatchNode scope escape must be rejected"
            );
        }
        assert!(
            store
                .node_add_tags(&alice, "policy:x", vec!["scope_id:proj-b".into()], None)
                .is_err(),
            "{name}"
        );
        for recreate_body in [json!({ "scope_id": "proj-b" }), json!({ "v": 9 })] {
            assert!(
                store
                    .commit_as(
                        &alice,
                        &[],
                        &[
                            CommitOp::DeleteNode {
                                id: "policy:x".into(),
                                actor: OMITTED_ACTOR.into(),
                            },
                            CommitOp::PutNode {
                                id: Some("policy:x".into()),
                                tags: vec![],
                                owner: OMITTED_ACTOR.into(),
                                body: recreate_body,
                            },
                        ],
                    )
                    .is_err(),
                "{name}: same-batch policy:x DeleteNode+PutNode scope move must fail"
            );
        }

        // Same-scope updates preserving body.scope_id still succeed.
        store
            .node_patch(&alice, "policy:x", json!({ "v": 2 }), None)
            .unwrap();
        let updated = store
            .node_put(
                &alice,
                put_req("policy:x", &[], json!({ "scope_id": "proj-a", "v": 3 })),
            )
            .unwrap();
        assert_eq!(updated.body["v"], json!(3), "{name}");

        // Same-batch [PutNode(scope_id:proj-a), DeleteNode, PatchNode] with NodeVersion(0) fails.
        assert!(
            store
                .commit_as(
                    &alice,
                    &[Precondition::NodeVersion {
                        id: "cas-n".into(),
                        expected: 0,
                    }],
                    &[
                        CommitOp::PutNode {
                            id: Some("cas-n".into()),
                            tags: vec!["scope_id:proj-a".into()],
                            owner: OMITTED_ACTOR.into(),
                            body: json!({ "v": 1 }),
                        },
                        CommitOp::DeleteNode {
                            id: "cas-n".into(),
                            actor: OMITTED_ACTOR.into(),
                        },
                        CommitOp::PatchNode {
                            id: "cas-n".into(),
                            patch: json!({ "v": 2 }),
                            actor: OMITTED_ACTOR.into(),
                        },
                    ],
                )
                .is_err(),
            "{name}: create-if-absent PatchNode must not drop prior scope_id tag"
        );
    }
}

#[test]
fn file_action_and_commit_dedupe_enforce_scope_token() {
    for (name, store, _) in make_stores() {
        let sec = secret_a();
        let alice = Caller::human("alice").unwrap();
        let agent = Caller::agent("w1").unwrap();
        store.create_scope(&alice, "proj-a", "human:alice").unwrap();
        store.create_scope(&alice, "proj-b", "human:alice").unwrap();
        ensure_table(
            &store,
            "items",
            "id",
            &[("id", ColType::Text), ("scope_id", ColType::Text)],
        );

        let parent_tok = store
            .mint_scope_token(
                &sec,
                "agent:w1",
                scopes(&["proj-a", "proj-b"]),
                scopes(&["proj-a", "proj-b"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let parent_view = store.clone().with_scope_token(&sec, &parent_tok).unwrap();
        let narrow_tok = parent_view
            .mint_scope_token(
                &sec,
                "agent:w1",
                scopes(&["proj-a"]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let narrow_view = store.clone().with_scope_token(&sec, &narrow_tok).unwrap();
        let ro_tok = parent_view
            .mint_scope_token(
                &sec,
                "agent:w1",
                scopes(&["proj-a"]),
                scopes(&[]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let ro_view = store.clone().with_scope_token(&sec, &ro_tok).unwrap();

        // file_action is rejected on scope-bound handles (both Store methods and StoreBackend).
        if name == "memory" {
            store.file_write("shared/x", b"secret", true).unwrap();
        }
        for err in [
            ro_view.file_write("shared/x", b"hi", true).unwrap_err(),
            ro_view.file_read("shared/x").unwrap_err(),
            ro_view.file_exists("shared/x").unwrap_err(),
            ro_view.file_delete("shared/x").unwrap_err(),
            ro_view
                .as_hooked_backend()
                .file_action("shared/x", StoreFileAction::Exists)
                .unwrap_err(),
        ] {
            assert!(
                err.contains("file_action is unavailable on a scope-bound Store"),
                "{name}: unexpected file_action error: {err}"
            );
        }

        // Seed idempotent commits in proj-a, proj-b, a silent TableDelete, and another caller.
        let op_a = [CommitOp::PutNode {
            id: Some("da".into()),
            tags: vec!["scope_id:proj-a".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "v": 1 }),
        }];
        let op_b = [CommitOp::PutNode {
            id: Some("db".into()),
            tags: vec!["scope_id:proj-b".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "v": 2 }),
        }];
        let op_alice = [CommitOp::PutNode {
            id: Some("dalice".into()),
            tags: vec!["scope_id:proj-a".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "v": 3 }),
        }];
        parent_view
            .commit_with_meta(&agent, &[], &op_a, CommitMeta::with_client_op_id("op-a"))
            .unwrap();
        parent_view
            .commit_with_meta(&agent, &[], &op_b, CommitMeta::with_client_op_id("op-b"))
            .unwrap();
        store
            .commit_with_meta(&alice, &[], &op_alice, CommitMeta::with_client_op_id("op-alice"))
            .unwrap();
        parent_view
            .commit_as(
                &agent,
                &[],
                &[CommitOp::TablePut {
                    table: "items".into(),
                    pk: SqlVal::Text("sb".into()),
                    values: BTreeMap::from([
                        ("id".into(), SqlVal::Text("sb".into())),
                        ("scope_id".into(), SqlVal::Text("proj-b".into())),
                    ]),
                    actor: OMITTED_ACTOR.into(),
                    silent: true,
                }],
            )
            .unwrap();
        let op_silent_del = [CommitOp::TableDelete {
            table: "items".into(),
            pk: SqlVal::Text("sb".into()),
            actor: OMITTED_ACTOR.into(),
            silent: true,
        }];
        parent_view
            .commit_with_meta(
                &agent,
                &[],
                &op_silent_del,
                CommitMeta::with_client_op_id("op-sdel"),
            )
            .unwrap();

        let hash_for = |who: &str, ops: &[CommitOp]| {
            let stamped = stamp_ops_for_caller(who, ops);
            compute_commit_request_hash(&[], &stamped, None)
        };
        let hash_a = hash_for("agent:w1", &op_a);
        let hash_b = hash_for("agent:w1", &op_b);
        let hash_alice = hash_for("human:alice", &op_alice);

        // Matching actor + in-scope commit replays cleanly.
        assert!(
            parent_view
                .lookup_commit_dedupe(&agent, "op-a", &[], &op_a)
                .unwrap()
                .is_some(),
            "{name}"
        );
        assert!(
            parent_view
                .as_hooked_backend()
                .lookup_commit_dedupe("agent:w1", "op-a", &hash_a)
                .unwrap()
                .is_some(),
            "{name}"
        );

        // Cross-caller lookup is rejected on both Store and StoreBackend.
        assert!(
            parent_view
                .lookup_commit_dedupe(&alice, "op-alice", &[], &op_alice)
                .is_err(),
            "{name}"
        );
        assert!(
            parent_view
                .as_hooked_backend()
                .lookup_commit_dedupe("human:alice", "op-alice", &hash_alice)
                .is_err(),
            "{name}"
        );

        // Narrowed child token for the same actor can replay op-a, not op-b or silent delete.
        assert!(
            narrow_view
                .lookup_commit_dedupe(&agent, "op-a", &[], &op_a)
                .unwrap()
                .is_some(),
            "{name}"
        );
        assert!(
            narrow_view
                .lookup_commit_dedupe(&agent, "op-b", &[], &op_b)
                .is_err(),
            "{name}"
        );
        assert!(
            narrow_view
                .as_hooked_backend()
                .lookup_commit_dedupe("agent:w1", "op-b", &hash_b)
                .is_err(),
            "{name}"
        );
        assert!(
            narrow_view
                .commit_with_meta(&agent, &[], &op_b, CommitMeta::with_client_op_id("op-b"))
                .is_err(),
            "{name}: hooks dedupe must not replay out-of-scope commit"
        );
        assert!(
            narrow_view
                .lookup_commit_dedupe(&agent, "op-sdel", &[], &op_silent_del)
                .is_err(),
            "{name}: silent deleted_rows without TableDeleted event must fail closed"
        );

        // Read-only child token cannot replay a write commit in proj-a.
        assert!(
            ro_view
                .lookup_commit_dedupe(&agent, "op-a", &[], &op_a)
                .is_err(),
            "{name}"
        );
        assert!(
            ro_view
                .commit_with_meta(&agent, &[], &op_a, CommitMeta::with_client_op_id("op-a"))
                .is_err(),
            "{name}"
        );

        // After epoch bump, lookup_commit_dedupe, file_action, and re-binding to epoch=2 all fail.
        store.bump_scope_epoch(&alice, "proj-a").unwrap();
        assert!(
            parent_view
                .lookup_commit_dedupe(&agent, "op-a", &[], &op_a)
                .is_err(),
            "{name}"
        );
        assert!(
            parent_view
                .as_hooked_backend()
                .lookup_commit_dedupe("agent:w1", "op-a", &hash_a)
                .is_err(),
            "{name}"
        );
        assert!(parent_view.file_write("shared/x", b"hi", true).is_err(), "{name}");
        let fresh_child = store
            .mint_scope_token(
                &sec,
                "agent:w1",
                scopes(&["proj-a"]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        assert!(
            parent_view
                .clone()
                .with_signed_scope_token(&sec, fresh_child.as_str())
                .is_err(),
            "{name}: revoked handle must not re-bind to a newer-epoch child token"
        );
    }
}

#[test]
fn scoped_table_query_preserves_limits_and_pushes_down_scope_filter() {
    const COLS: &[ColDef] = &[
        ColDef::new("id", ColType::Text),
        ColDef::new("scope_id", ColType::Text),
    ];
    const SCHEMA: TableSchema = TableSchema {
        name: "bulk",
        primary_key: "id",
        columns: COLS,
        indexes: &[],
        versioned: true,
    };

    for (name, store, _) in make_stores() {
        let sec = secret_a();
        let alice = Caller::human("alice").unwrap();
        store.create_scope(&alice, "proj-a", "human:alice").unwrap();
        store.create_scope(&alice, "proj-b", "human:alice").unwrap();
        let spec = TableSpec::from(&SCHEMA);
        store.ensure_table_spec(&spec).unwrap();

        let mk_put = |id: String, sc: &str| CommitOp::TablePut {
            table: "bulk".into(),
            pk: SqlVal::Text(id.clone()),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Text(id)),
                ("scope_id".into(), SqlVal::Text(sc.into())),
            ]),
            actor: OMITTED_ACTOR.into(),
            silent: true,
        };

        // Insert 500 proj-b rows sorting ahead of 600 proj-a rows.
        let mut ops: Vec<CommitOp> = (0..500)
            .map(|i| mk_put(format!("0-b-{i:05}"), "proj-b"))
            .collect();
        ops.extend((0..600).map(|i| mk_put(format!("9-a-{i:05}"), "proj-a")));
        store.commit_as(&alice, &[], &ops).unwrap();

        let a_tok = store
            .mint_scope_token(
                &sec,
                "agent:a",
                scopes(&["proj-a"]),
                scopes(&[]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let a_view = store.clone().with_scope_token(&sec, &a_tok).unwrap();

        // limit(10) sees 10 proj-a rows past 500 leading proj-b rows; limit(1000) returns all 600.
        assert_eq!(
            a_view
                .raw_table_query("bulk", TableQuery::new().limit(10))
                .unwrap()
                .len(),
            10,
            "{name}"
        );
        assert_eq!(
            a_view
                .raw_table_query("bulk", TableQuery::new().limit(1000))
                .unwrap()
                .len(),
            600,
            "{name}"
        );
        match a_view
            .try_read_table_spec(
                &spec,
                StoreRead::TableQuery {
                    table: "bulk".into(),
                    query: TableQuery::new().limit(1000),
                },
            )
            .unwrap()
        {
            Some(StoreReadResult::TableRows(rows)) => assert_eq!(rows.len(), 600, "{name}"),
            other => panic!("{name}: unexpected try_read_table_spec result: {other:?}"),
        }
        match a_view
            .as_hooked_backend()
            .try_read_table(
                &SCHEMA,
                StoreRead::TableQuery {
                    table: "bulk".into(),
                    query: TableQuery::new().limit(1000),
                },
            )
            .unwrap()
        {
            Some(StoreReadResult::TableRows(rows)) => assert_eq!(rows.len(), 600, "{name}"),
            other => panic!("{name}: unexpected try_read_table result: {other:?}"),
        }

        // Push past the 5000 backend cap (5005 leading proj-b rows) to exercise FilterOp::In re-query.
        let more_b: Vec<CommitOp> = (500..5005)
            .map(|i| mk_put(format!("0-b-{i:05}"), "proj-b"))
            .collect();
        store.commit_as(&alice, &[], &more_b).unwrap();
        assert_eq!(
            a_view
                .raw_table_query("bulk", TableQuery::new().limit(10))
                .unwrap()
                .len(),
            10,
            "{name}: must push down FilterOp::In past 5000 leading out-of-scope rows"
        );
        assert_eq!(
            a_view
                .raw_table_query("bulk", TableQuery::new().limit(1000))
                .unwrap()
                .len(),
            600,
            "{name}"
        );

        // Empty read_scopes returns empty rows early.
        let empty_tok = store
            .mint_scope_token(
                &sec,
                "agent:wo",
                scopes(&[]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let empty_view = store.clone().with_scope_token(&sec, &empty_tok).unwrap();
        assert!(empty_view.raw_table_query("bulk", TableQuery::new()).unwrap().is_empty());
        match empty_view
            .try_read_table_spec(
                &spec,
                StoreRead::TableQuery {
                    table: "bulk".into(),
                    query: TableQuery::new(),
                },
            )
            .unwrap()
        {
            Some(StoreReadResult::TableRows(rows)) => assert!(rows.is_empty(), "{name}"),
            other => panic!("{name}: unexpected empty try_read_table_spec result: {other:?}"),
        }
    }
}

#[tokio::test]
async fn scoped_oracle_parity_table_staging_deleted_policy_and_idle_expiry() {
    for (name, store, _) in make_stores() {
        let sec = secret_a();
        let alice = Caller::human("alice").unwrap();
        let agent = Caller::agent("w1").unwrap();
        store.create_scope(&alice, "proj-a", "human:alice").unwrap();
        store.create_scope(&alice, "proj-b", "human:alice").unwrap();
        store
            .node_put(&alice, put_req("b1", &["scope_id:proj-b"], json!({})))
            .unwrap();
        ensure_table(
            &store,
            "items",
            "id",
            &[
                ("id", ColType::Text),
                ("scope_id", ColType::Text),
                ("label", ColType::Text),
            ],
        );
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::TablePut {
                    table: "items".into(),
                    pk: SqlVal::Text("rb".into()),
                    values: BTreeMap::from([
                        ("id".into(), SqlVal::Text("rb".into())),
                        ("scope_id".into(), SqlVal::Text("proj-b".into())),
                        ("label".into(), SqlVal::Text("v1".into())),
                    ]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();

        let a_tok = store
            .mint_scope_token(
                &sec,
                "agent:w1",
                scopes(&["proj-a"]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let a_view = store.clone().with_scope_token(&sec, &a_tok).unwrap();
        let opaque = CommitError::PermissionDenied(OPAQUE_PERMISSION_DENIED.to_string());

        // AddTags with invalid scope_id tag: identical opaque error for absent vs proj-b.
        for id in ["missing", "b1"] {
            let err = a_view
                .commit_as(
                    &agent,
                    &[],
                    &[CommitOp::AddTags {
                        id: id.into(),
                        tags: vec!["scope_id:bad:id".into()],
                        actor: OMITTED_ACTOR.into(),
                    }],
                )
                .unwrap_err();
            assert_eq!(err, opaque, "{name}: AddTags oracle parity for {id}");
        }

        // TablePatch / TableDelete: identical opaque error for absent vs proj-b.
        for id in ["missing", "rb"] {
            let patch_err = a_view
                .commit_as(
                    &agent,
                    &[],
                    &[CommitOp::TablePatch {
                        table: "items".into(),
                        pk: SqlVal::Text(id.into()),
                        fields: BTreeMap::from([("label".into(), SqlVal::Text("x".into()))]),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    }],
                )
                .unwrap_err();
            let del_err = a_view
                .commit_as(
                    &agent,
                    &[],
                    &[CommitOp::TableDelete {
                        table: "items".into(),
                        pk: SqlVal::Text(id.into()),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    }],
                )
                .unwrap_err();
            assert_eq!(patch_err, opaque, "{name}: TablePatch oracle parity for {id}");
            assert_eq!(del_err, opaque, "{name}: TableDelete oracle parity for {id}");
        }

        // Precondition::NodeVersion / TableVersion with expected > 0: identical for absent vs proj-b.
        let dummy_put = [CommitOp::PutNode {
            id: Some("probe".into()),
            tags: vec![],
            owner: OMITTED_ACTOR.into(),
            body: json!({}),
        }];
        for id in ["missing", "b1"] {
            let err = a_view
                .commit_as(
                    &agent,
                    &[Precondition::NodeVersion {
                        id: id.into(),
                        expected: 1,
                    }],
                    &dummy_put,
                )
                .unwrap_err();
            assert_eq!(err, opaque, "{name}: NodeVersion oracle parity for {id}");
        }
        for id in ["missing", "rb"] {
            let err = a_view
                .commit_as(
                    &agent,
                    &[Precondition::TableVersion {
                        table: "items".into(),
                        pk: SqlVal::Text(id.into()),
                        expected: 1,
                    }],
                    &dummy_put,
                )
                .unwrap_err();
            assert_eq!(err, opaque, "{name}: TableVersion oracle parity for {id}");
        }

        // Same-batch table staging: [TablePut(proj-a), TablePatch] succeeds; cross-scope move fails.
        let mk_row = |id: &str, sc: &str, label: &str| CommitOp::TablePut {
            table: "items".into(),
            pk: SqlVal::Text(id.into()),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Text(id.into())),
                ("scope_id".into(), SqlVal::Text(sc.into())),
                ("label".into(), SqlVal::Text(label.into())),
            ]),
            actor: OMITTED_ACTOR.into(),
            silent: false,
        };
        a_view
            .commit_as(
                &agent,
                &[],
                &[
                    mk_row("ra", "proj-a", "v1"),
                    CommitOp::TablePatch {
                        table: "items".into(),
                        pk: SqlVal::Text("ra".into()),
                        fields: BTreeMap::from([("label".into(), SqlVal::Text("v2".into()))]),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    },
                ],
            )
            .unwrap();
        let ab_tok = store
            .mint_scope_token(
                &sec,
                "agent:w1",
                scopes(&["proj-a", "proj-b"]),
                scopes(&["proj-a", "proj-b"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let ab_view = store.clone().with_scope_token(&sec, &ab_tok).unwrap();
        assert!(
            ab_view
                .commit_as(
                    &agent,
                    &[],
                    &[mk_row("rm", "proj-a", "v1"), mk_row("rm", "proj-b", "v2")],
                )
                .is_err(),
            "{name}: same-batch TablePut scope move must fail"
        );
        assert!(
            ab_view
                .commit_as(
                    &agent,
                    &[],
                    &[
                        mk_row("rm2", "proj-a", "v1"),
                        CommitOp::TableDelete {
                            table: "items".into(),
                            pk: SqlVal::Text("rm2".into()),
                            actor: OMITTED_ACTOR.into(),
                            silent: false,
                        },
                        mk_row("rm2", "proj-b", "v2"),
                    ],
                )
                .is_err(),
            "{name}: same-batch TablePut+Delete+Put scope move must fail"
        );

        // Deleted untagged policy:scope:proj-a:shell can be inspected and re-created by scoped owner.
        store
            .node_put(&alice, put_req("policy:scope:proj-a:shell", &[], json!({ "v": 1 })))
            .unwrap();
        assert!(store.delete_scope_policy(&alice, "proj-a", "shell").unwrap());
        let alice_tok = store
            .mint_scope_token(
                &sec,
                "human:alice",
                scopes(&["proj-a"]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let alice_view = store.clone().with_scope_token(&sec, &alice_tok).unwrap();
        assert!(
            alice_view
                .as_hooked_backend()
                .deleted_node_tags("policy:scope:proj-a:shell")
                .is_some(),
            "{name}"
        );
        alice_view
            .put_scope_policy(&alice, "proj-a", "shell", json!({ "v": 2 }))
            .unwrap();
    }

    // node_scope_id lowercases tags and validates like resolve_node_scope_strict.
    let mk_node = |tags: &[&str], body: serde_json::Value| Node {
        id: "n".into(),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: "human:alice".into(),
        body,
        version: 1,
        updated_at: 0,
        deleted: false,
    };
    assert_eq!(node_scope_id(&mk_node(&["SCOPE_ID:PROJ-A"], json!({}))), "proj-a");
    assert_eq!(node_scope_id(&mk_node(&["scope_id:bad:id"], json!({}))), DEFAULT_SCOPE_ID);
    assert_eq!(node_scope_id(&mk_node(&[], json!({ "scope_id": "thread:t1" }))), DEFAULT_SCOPE_ID);

    // Idle scoped subscription closes on wall-clock token expiry without any new event.
    let live_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let sec = secret_a();
    let short_tok = live_store
        .mint_scope_token(
            &sec,
            "agent:w1",
            scopes(&["proj-a"]),
            scopes(&[]),
            live_store.now_ms() + 250,
        )
        .unwrap();
    let live_view = live_store.with_scope_token(&sec, &short_tok).unwrap();
    let mut sub = live_view.subscribe_all().unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(5), sub.recv())
        .await
        .expect("idle subscription must close on expiry");
    assert!(closed.is_none());
}

fn row_ids(rows: &[RowData]) -> Vec<String> {
    rows.iter()
        .map(|r| match r.columns.get("id") {
            Some(SqlVal::Text(s)) => s.clone(),
            other => panic!("expected text id, got {other:?}"),
        })
        .collect()
}

fn table_put_op(table: &str, id: &str, values: Vec<(&str, SqlVal)>) -> CommitOp {
    let mut map = BTreeMap::from([("id".to_string(), SqlVal::Text(id.to_string()))]);
    for (k, v) in values {
        map.insert(k.to_string(), v);
    }
    CommitOp::TablePut {
        table: table.to_string(),
        pk: SqlVal::Text(id.to_string()),
        values: map,
        actor: OMITTED_ACTOR.into(),
        silent: true,
    }
}

fn mint_view(store: &Store, sec: &[u8; 32], read: &[&str], write: &[&str]) -> Store {
    let tok = store
        .mint_scope_token(sec, "agent:w1", scopes(read), scopes(write), BASE_NOW_MS + TTL_MS)
        .unwrap();
    store.clone().with_scope_token(sec, &tok).unwrap()
}

#[derive(Clone)]
enum ProbeOverride {
    Pass,
    WrapBackendDisplay,
    Err(String),
    Result(StoreReadResult),
}

struct ProbeSpyBackend {
    inner: Arc<dyn StoreBackend>,
    probe_override: Mutex<ProbeOverride>,
    table_reads: AtomicUsize,
    try_reads: AtomicUsize,
}

impl ProbeSpyBackend {
    fn new(inner: Arc<dyn StoreBackend>) -> Self {
        Self {
            inner,
            probe_override: Mutex::new(ProbeOverride::Pass),
            table_reads: AtomicUsize::new(0),
            try_reads: AtomicUsize::new(0),
        }
    }

    fn reset_counts(&self) {
        self.table_reads.store(0, Ordering::SeqCst);
        self.try_reads.store(0, Ordering::SeqCst);
    }

    fn set_override(&self, ov: ProbeOverride) {
        *self.probe_override.lock().unwrap() = ov;
        self.reset_counts();
    }
}

impl StoreBackend for ProbeSpyBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }

    fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
        self.inner.commit(pre, ops)
    }

    fn commit_with_meta(
        &self,
        actor: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.inner.commit_with_meta(actor, pre, ops, meta)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        if matches!(req, StoreRead::TableGet { .. } | StoreRead::TableQuery { .. }) {
            self.table_reads.fetch_add(1, Ordering::SeqCst);
        }
        if matches!(req, StoreRead::TableQuery { .. }) {
            match self.probe_override.lock().unwrap().clone() {
                ProbeOverride::Pass => {}
                ProbeOverride::WrapBackendDisplay => {
                    return self
                        .inner
                        .read(req)
                        .map_err(|e| CommitError::Backend(e).to_string());
                }
                ProbeOverride::Err(e) => return Err(e),
                ProbeOverride::Result(res) => return Ok(res),
            }
        }
        self.inner.read(req)
    }

    fn try_read_table(
        &self,
        schema: &TableSchema,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.try_reads.fetch_add(1, Ordering::SeqCst);
        self.inner.try_read_table(schema, req)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.try_reads.fetch_add(1, Ordering::SeqCst);
        self.inner.try_read_table_spec(spec, req)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }

    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }
}

#[test]
fn scoped_try_read_table_blocks_omitted_scope_id_bypass() {
    const OMIT_COLS: &[ColDef] = &[
        ColDef::new("id", ColType::Text),
        ColDef::new("secret", ColType::Text),
    ];
    const OMIT_SCHEMA: TableSchema = TableSchema {
        name: "secrets",
        primary_key: "id",
        columns: OMIT_COLS,
        indexes: &[],
        versioned: true,
    };

    for (name, store, _) in make_stores() {
        let sec = secret_a();
        let alice = Caller::human("alice").unwrap();
        store.create_scope(&alice, "proj-a", "human:alice").unwrap();
        store.create_scope(&alice, "proj-b", "human:alice").unwrap();

        let full_spec = TableSpec::new(
            "secrets",
            "id",
            vec![
                ColSpec::new("id", ColType::Text),
                ColSpec::nullable("scope_id", ColType::Text),
                ColSpec::new("secret", ColType::Text),
            ],
        )
        .with_versioned(true);
        store.ensure_table_spec(&full_spec).unwrap();

        let mut ops: Vec<CommitOp> = (0..10)
            .map(|i| {
                table_put_op(
                    "secrets",
                    &format!("0-b-{i:02}"),
                    vec![
                        ("scope_id", SqlVal::Text("proj-b".into())),
                        ("secret", SqlVal::Text(format!("hidden-{i}"))),
                    ],
                )
            })
            .collect();
        for (id, scope_val, secret) in [
            ("r-a", SqlVal::Text("proj-a".into()), "sec-a"),
            ("r-b", SqlVal::Text("proj-b".into()), "sec-b"),
            ("r-bad", SqlVal::Text("BAD".into()), "sec-bad"),
            ("r-def", SqlVal::Text("default".into()), "sec-def"),
            ("r-empty", SqlVal::Text(String::new()), "sec-empty"),
            ("r-null", SqlVal::Null, "sec-null"),
            ("r-thread", SqlVal::Text("thread:t1".into()), "sec-thread"),
        ] {
            ops.push(table_put_op(
                "secrets",
                id,
                vec![
                    ("scope_id", scope_val),
                    ("secret", SqlVal::Text(secret.into())),
                ],
            ));
        }
        store.commit_as(&alice, &[], &ops).unwrap();

        let omit_spec = TableSpec::from(&OMIT_SCHEMA);
        let all_ids = ["r-a", "r-b", "r-bad", "r-def", "r-empty", "r-null", "r-thread"];
        for (read_scopes, expected) in [
            (&["default"][..], &["r-def", "r-thread"][..]),
            (&["default", "proj-a"][..], &["r-a", "r-def", "r-thread"][..]),
        ] {
            let view = mint_view(&store, &sec, read_scopes, &[]);
            let hooked = view.as_hooked_backend();
            let q_req = || StoreRead::TableQuery {
                table: "secrets".into(),
                query: TableQuery::new().limit(5),
            };
            for (label, res) in [
                ("spec", view.try_read_table_spec(&omit_spec, q_req()).unwrap()),
                ("schema", hooked.try_read_table(&OMIT_SCHEMA, q_req()).unwrap()),
            ] {
                let Some(StoreReadResult::TableRows(rows)) = res else {
                    panic!("{name}/{label}/{read_scopes:?}: unexpected {res:?}");
                };
                assert_eq!(row_ids(&rows), expected, "{name}/{label}/{read_scopes:?}");
                for row in &rows {
                    assert!(
                        !row.columns.contains_key(SCOPE_ID_FIELD),
                        "{name}/{label}: scope_id must be stripped"
                    );
                    assert!(row.columns.contains_key("secret"));
                }
            }

            for id in all_ids {
                let g_req = || StoreRead::TableGet {
                    table: "secrets".into(),
                    pk: SqlVal::Text(id.into()),
                };
                for (label, res) in [
                    ("spec", view.try_read_table_spec(&omit_spec, g_req()).unwrap()),
                    ("schema", hooked.try_read_table(&OMIT_SCHEMA, g_req()).unwrap()),
                ] {
                    let Some(StoreReadResult::TableRow(row)) = res else {
                        panic!("{name}/{label}/{id}: unexpected {res:?}");
                    };
                    if expected.contains(&id) {
                        let row = row.unwrap_or_else(|| panic!("{name}/{label}: missing {id}"));
                        assert!(!row.columns.contains_key(SCOPE_ID_FIELD));
                        assert_eq!(row.columns.get("id"), Some(&SqlVal::Text(id.into())));
                    } else {
                        assert!(row.is_none(), "{name}/{label}: leaked {id} for {read_scopes:?}");
                    }
                }
            }

            // Filtering or ordering on omitted scope_id is rejected before augmentation.
            for bad_q in [
                TableQuery::new().filter(Filter::eq("scope_id", "default")),
                TableQuery::new().order_by(OrderBy::asc("scope_id")),
            ] {
                let req = StoreRead::TableQuery {
                    table: "secrets".into(),
                    query: bad_q,
                };
                assert!(
                    view.try_read_table_spec(&omit_spec, req.clone()).is_err(),
                    "{name}: spec query on omitted scope_id must fail"
                );
                assert!(
                    hooked.try_read_table(&OMIT_SCHEMA, req).is_err(),
                    "{name}: schema query on omitted scope_id must fail"
                );
            }
        }
    }
}

#[test]
fn scoped_try_read_table_unscoped_absent_noop_and_validation() {
    const PLAIN_COLS: &[ColDef] = &[
        ColDef::new("id", ColType::Text),
        ColDef::nullable("note", ColType::Text),
    ];
    const PLAIN_SCHEMA: TableSchema = TableSchema {
        name: "plain",
        primary_key: "id",
        columns: PLAIN_COLS,
        indexes: &[],
        versioned: true,
    };

    for (name, raw_store, _) in make_stores() {
        let spy = Arc::new(ProbeSpyBackend::new(Arc::clone(raw_store.backend())));
        let store = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>);
        store.seed_owner("human:alice").unwrap();
        let sec = secret_a();
        let alice = Caller::human("alice").unwrap();
        store.create_scope(&alice, "proj-a", "human:alice").unwrap();

        let plain_spec = TableSpec::from(&PLAIN_SCHEMA);
        store.ensure_table_spec(&plain_spec).unwrap();
        store
            .commit_as(
                &alice,
                &[],
                &[
                    table_put_op("plain", "p1", vec![("note", SqlVal::Null)]),
                    table_put_op("plain", "p2", vec![("note", SqlVal::Text("not-an-int".into()))]),
                ],
            )
            .unwrap();

        let def_view = mint_view(&store, &sec, &["default"], &[]);
        let def_hooked = def_view.as_hooked_backend();
        let a_view = mint_view(&store, &sec, &["proj-a"], &[]);
        let empty_view = mint_view(&store, &sec, &[], &["proj-a"]);

        // Truly unscoped table remains readable for ["default"] via TableGet and TableQuery.
        for (label, res) in [
            (
                "spec",
                def_view
                    .try_read_table_spec(
                        &plain_spec,
                        StoreRead::TableGet {
                            table: "plain".into(),
                            pk: SqlVal::Text("p1".into()),
                        },
                    )
                    .unwrap(),
            ),
            (
                "schema",
                def_hooked
                    .try_read_table(
                        &PLAIN_SCHEMA,
                        StoreRead::TableGet {
                            table: "plain".into(),
                            pk: SqlVal::Text("p1".into()),
                        },
                    )
                    .unwrap(),
            ),
        ] {
            let Some(StoreReadResult::TableRow(Some(row))) = res else {
                panic!("{name}/{label}: expected p1, got {res:?}");
            };
            assert_eq!(row.columns.get("note"), Some(&SqlVal::Null));
            assert!(!row.columns.contains_key(SCOPE_ID_FIELD));
        }
        for (label, res) in [
            (
                "spec",
                def_view
                    .try_read_table_spec(
                        &plain_spec,
                        StoreRead::TableQuery {
                            table: "plain".into(),
                            query: TableQuery::new(),
                        },
                    )
                    .unwrap(),
            ),
            (
                "schema",
                def_hooked
                    .try_read_table(
                        &PLAIN_SCHEMA,
                        StoreRead::TableQuery {
                            table: "plain".into(),
                            query: TableQuery::new(),
                        },
                    )
                    .unwrap(),
            ),
        ] {
            let Some(StoreReadResult::TableRows(rows)) = res else {
                panic!("{name}/{label}: expected rows, got {res:?}");
            };
            assert_eq!(row_ids(&rows), ["p1", "p2"], "{name}/{label}");
        }

        // ["proj-a"] and empty read_scopes get empty with 0 backend table reads, even with
        // mismatched column type/nullability on existing rows.
        let mismatched_spec = TableSpec::new(
            "plain",
            "id",
            vec![
                ColSpec::new("id", ColType::Text),
                ColSpec::new("note", ColType::Int),
            ],
        )
        .with_versioned(true);
        let mismatched_nontext_scope = TableSpec::new(
            "plain",
            "id",
            vec![
                ColSpec::new("id", ColType::Text),
                ColSpec::new("note", ColType::Int),
                ColSpec::new("scope_id", ColType::Int),
            ],
        )
        .with_versioned(true);
        let declared_scope_spec = TableSpec::new(
            "plain",
            "id",
            vec![
                ColSpec::new("id", ColType::Text),
                ColSpec::nullable("note", ColType::Text),
                ColSpec::new("scope_id", ColType::Text),
            ],
        )
        .with_versioned(true);

        for (label, view, spec) in [
            ("proj-a/plain", &a_view, &plain_spec),
            ("proj-a/mismatch", &a_view, &mismatched_spec),
            ("empty/plain", &empty_view, &plain_spec),
            ("empty/mismatch", &empty_view, &mismatched_spec),
            ("empty/declared", &empty_view, &declared_scope_spec),
            ("default/nontext-spec", &def_view, &mismatched_nontext_scope),
        ] {
            for pk in ["p1", "p2"] {
                spy.reset_counts();
                let got = view
                    .try_read_table_spec(
                        spec,
                        StoreRead::TableGet {
                            table: "plain".into(),
                            pk: SqlVal::Text(pk.into()),
                        },
                    )
                    .unwrap();
                assert_eq!(got, Some(StoreReadResult::TableRow(None)), "{name}/{label}/{pk}");
                assert_eq!(spy.table_reads.load(Ordering::SeqCst), 0, "{name}/{label}/{pk}");
                assert_eq!(spy.try_reads.load(Ordering::SeqCst), 0, "{name}/{label}/{pk}");
            }
            spy.reset_counts();
            let got = view
                .try_read_table_spec(
                    spec,
                    StoreRead::TableQuery {
                        table: "plain".into(),
                        query: TableQuery::new(),
                    },
                )
                .unwrap();
            assert_eq!(got, Some(StoreReadResult::TableRows(Vec::new())), "{name}/{label}");
            assert_eq!(spy.table_reads.load(Ordering::SeqCst), 0, "{name}/{label}");
            assert_eq!(spy.try_reads.load(Ordering::SeqCst), 0, "{name}/{label}");
        }

        // Caller declaring scope_id: Text on a table lacking scope_id returns empty without
        // calling try_read_table_spec.
        for (label, view) in [("default", &def_view), ("proj-a", &a_view)] {
            spy.reset_counts();
            assert_eq!(
                view.try_read_table_spec(
                    &declared_scope_spec,
                    StoreRead::TableGet {
                        table: "plain".into(),
                        pk: SqlVal::Text("p1".into()),
                    },
                )
                .unwrap(),
                Some(StoreReadResult::TableRow(None)),
                "{name}/{label}"
            );
            assert_eq!(spy.try_reads.load(Ordering::SeqCst), 0, "{name}/{label}");
            spy.reset_counts();
            assert_eq!(
                view.try_read_table_spec(
                    &declared_scope_spec,
                    StoreRead::TableQuery {
                        table: "plain".into(),
                        query: TableQuery::new(),
                    },
                )
                .unwrap(),
                Some(StoreReadResult::TableRows(Vec::new())),
                "{name}/{label}"
            );
            assert_eq!(spy.try_reads.load(Ordering::SeqCst), 0, "{name}/{label}");
        }

        // Absent table returns Ok(None) on ["default"] and on ["proj-a"] with declared scope_id.
        let absent_omit = TableSpec::new("missing_tbl", "id", vec![ColSpec::new("id", ColType::Text)]);
        let absent_scoped = TableSpec::new(
            "missing_tbl",
            "id",
            vec![
                ColSpec::new("id", ColType::Text),
                ColSpec::new("scope_id", ColType::Text),
            ],
        );
        for (label, view, spec) in [
            ("default/omit", &def_view, &absent_omit),
            ("default/scoped", &def_view, &absent_scoped),
            ("proj-a/scoped", &a_view, &absent_scoped),
        ] {
            for req in [
                StoreRead::TableGet {
                    table: "missing_tbl".into(),
                    pk: SqlVal::Text("k1".into()),
                },
                StoreRead::TableQuery {
                    table: "missing_tbl".into(),
                    query: TableQuery::new(),
                },
            ] {
                spy.reset_counts();
                assert_eq!(view.try_read_table_spec(spec, req).unwrap(), None, "{name}/{label}");
                assert_eq!(spy.try_reads.load(Ordering::SeqCst), 0, "{name}/{label}");
            }
        }

        // Invalid spec, mismatched req table, non-table req, invalid pk, and invalid query
        // fail before short-circuiting even for empty read_scopes and ["proj-a"].
        let invalid_spec = TableSpec::new("plain", "missing_pk", vec![ColSpec::new("id", ColType::Text)]);
        for (label, view) in [("default", &def_view), ("proj-a", &a_view), ("empty", &empty_view)] {
            for (case, spec, req) in [
                (
                    "invalid_spec",
                    &invalid_spec,
                    StoreRead::TableQuery {
                        table: "plain".into(),
                        query: TableQuery::new(),
                    },
                ),
                (
                    "mismatch_table",
                    &plain_spec,
                    StoreRead::TableQuery {
                        table: "other".into(),
                        query: TableQuery::new(),
                    },
                ),
                ("non_table", &plain_spec, StoreRead::HeadSeq),
                (
                    "invalid_pk_type",
                    &plain_spec,
                    StoreRead::TableGet {
                        table: "plain".into(),
                        pk: SqlVal::Int(7),
                    },
                ),
                (
                    "invalid_pk_empty",
                    &plain_spec,
                    StoreRead::TableGet {
                        table: "plain".into(),
                        pk: SqlVal::Text("   ".into()),
                    },
                ),
                (
                    "invalid_query_col",
                    &plain_spec,
                    StoreRead::TableQuery {
                        table: "plain".into(),
                        query: TableQuery::new().filter(Filter::eq("nope", "x")),
                    },
                ),
            ] {
                spy.reset_counts();
                assert!(
                    view.try_read_table_spec(spec, req).is_err(),
                    "{name}/{label}/{case} must return Err"
                );
                assert_eq!(spy.table_reads.load(Ordering::SeqCst), 0, "{name}/{label}/{case}");
                assert_eq!(spy.try_reads.load(Ordering::SeqCst), 0, "{name}/{label}/{case}");
            }
        }
    }

    // NoopBackend probe yields Ok(TableRows([])) and try_read_table_spec returns Ok(None).
    let noop_store = Store::from_backend(Arc::new(
        NoopBackend::new().with_clock(Arc::new(|| BASE_NOW_MS)),
    ));
    let sec = secret_a();
    let noop_def = mint_view(&noop_store, &sec, &["default"], &[]);
    let noop_a = mint_view(&noop_store, &sec, &["proj-a"], &[]);
    let plain_spec = TableSpec::from(&PLAIN_SCHEMA);
    let scoped_spec = TableSpec::new(
        "plain",
        "id",
        vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("scope_id", ColType::Text),
        ],
    );
    for (view, spec) in [(&noop_def, &plain_spec), (&noop_a, &scoped_spec)] {
        assert_eq!(
            view.try_read_table_spec(
                spec,
                StoreRead::TableGet {
                    table: "plain".into(),
                    pk: SqlVal::Text("p1".into()),
                },
            )
            .unwrap(),
            None
        );
        assert_eq!(
            view.try_read_table_spec(
                spec,
                StoreRead::TableQuery {
                    table: "plain".into(),
                    query: TableQuery::new(),
                },
            )
            .unwrap(),
            None
        );
    }
}

#[test]
fn scoped_try_read_table_nontext_scope_id_and_probe_errors_fail_closed() {
    for (name, store, _) in make_stores() {
        let sec = secret_a();
        let alice = Caller::human("alice").unwrap();
        let view = mint_view(&store, &sec, &["true", "123", "default"], &[]);

        for (tbl, ty, rows) in [
            (
                "int_scoped",
                ColType::Int,
                vec![("r1", SqlVal::Int(123)), ("r2", SqlVal::Int(1))],
            ),
            (
                "json_scoped",
                ColType::Json,
                vec![
                    ("r1", SqlVal::Json(json!(true))),
                    ("r2", SqlVal::Json(json!(123))),
                ],
            ),
        ] {
            ensure_table(
                &store,
                tbl,
                "id",
                &[("id", ColType::Text), ("scope_id", ty), ("val", ColType::Text)],
            );
            let ops: Vec<CommitOp> = rows
                .into_iter()
                .map(|(id, sv)| {
                    table_put_op(
                        tbl,
                        id,
                        vec![("scope_id", sv), ("val", SqlVal::Text("secret".into()))],
                    )
                })
                .collect();
            store.commit_as(&alice, &[], &ops).unwrap();

            let omit_spec = TableSpec::new(
                tbl,
                "id",
                vec![ColSpec::new("id", ColType::Text), ColSpec::new("val", ColType::Text)],
            )
            .with_versioned(true);
            let retyped_spec = TableSpec::new(
                tbl,
                "id",
                vec![
                    ColSpec::new("id", ColType::Text),
                    ColSpec::new("scope_id", ColType::Text),
                    ColSpec::new("val", ColType::Text),
                ],
            )
            .with_versioned(true);
            for (kind, spec) in [("omit", &omit_spec), ("retyped", &retyped_spec)] {
                assert_eq!(
                    view.try_read_table_spec(
                        spec,
                        StoreRead::TableGet {
                            table: tbl.into(),
                            pk: SqlVal::Text("r1".into()),
                        },
                    )
                    .unwrap(),
                    Some(StoreReadResult::TableRow(None)),
                    "{name}/{tbl}/{kind}: TableGet"
                );
                assert_eq!(
                    view.try_read_table_spec(
                        spec,
                        StoreRead::TableQuery {
                            table: tbl.into(),
                            query: TableQuery::new(),
                        },
                    )
                    .unwrap(),
                    Some(StoreReadResult::TableRows(Vec::new())),
                    "{name}/{tbl}/{kind}: TableQuery"
                );
            }
        }
    }

    // Probe error classification via wrapping StoreBackend.
    let mem = Arc::new(MemoryBackend::new().with_clock(Arc::new(|| BASE_NOW_MS)));
    let spy = Arc::new(ProbeSpyBackend::new(mem));
    let store = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>);
    let sec = secret_a();
    let alice = Caller::human("alice").unwrap();
    ensure_table(&store, "unscoped", "id", &[("id", ColType::Text), ("val", ColType::Text)]);
    store
        .commit_as(&alice, &[], &[table_put_op("unscoped", "u1", vec![("val", SqlVal::Text("ok".into()))])])
        .unwrap();
    let unscoped_spec = TableSpec::new(
        "unscoped",
        "id",
        vec![ColSpec::new("id", ColType::Text), ColSpec::new("val", ColType::Text)],
    )
    .with_versioned(true);
    let view = mint_view(&store, &sec, &["default"], &[]);

    spy.set_override(ProbeOverride::WrapBackendDisplay);
    let Some(StoreReadResult::TableRows(rows)) = view
        .try_read_table_spec(
            &unscoped_spec,
            StoreRead::TableQuery {
                table: "unscoped".into(),
                query: TableQuery::new(),
            },
        )
        .unwrap()
    else {
        panic!("expected TableRows for wrapped unknown-column probe");
    };
    assert_eq!(row_ids(&rows), ["u1"]);
    assert_eq!(spy.table_reads.load(Ordering::SeqCst), 1);
    assert_eq!(spy.try_reads.load(Ordering::SeqCst), 1);

    for (tbl, ty) in [
        ("t_int", ColType::Int),
        ("t_real", ColType::Real),
        ("t_bool", ColType::Bool),
        ("t_blob", ColType::Blob),
        ("t_json", ColType::Json),
    ] {
        ensure_table(&store, tbl, "id", &[("id", ColType::Text), ("scope_id", ty)]);
        let spec = TableSpec::new(tbl, "id", vec![ColSpec::new("id", ColType::Text)])
            .with_versioned(true);
        spy.set_override(ProbeOverride::WrapBackendDisplay);
        assert_eq!(
            view.try_read_table_spec(
                &spec,
                StoreRead::TableQuery {
                    table: tbl.into(),
                    query: TableQuery::new(),
                },
            )
            .unwrap(),
            Some(StoreReadResult::TableRows(Vec::new())),
            "{tbl}: wrapped non-Text probe"
        );
        assert_eq!(spy.try_reads.load(Ordering::SeqCst), 0, "{tbl}");

        spy.set_override(ProbeOverride::WrapBackendDisplay);
        assert_eq!(
            view.try_read_table_spec(
                &spec,
                StoreRead::TableGet {
                    table: tbl.into(),
                    pk: SqlVal::Text("k".into()),
                },
            )
            .unwrap(),
            Some(StoreReadResult::TableRow(None)),
            "{tbl}: wrapped non-Text TableGet probe"
        );
        assert_eq!(spy.try_reads.load(Ordering::SeqCst), 0, "{tbl}");
    }

    let unknown_msg = "filter references unknown column 'scope_id' on 'unscoped'";
    let missing_msg = "table 'unscoped' is not registered; call ensure_table first";
    let nontext_msg = "column 'scope_id' expects Int, got Text(\"\")";
    for bad_err in [
        format!("permission denied: {unknown_msg}"),
        format!("permission denied: {missing_msg}"),
        format!("PERMISSION DENIED: {nontext_msg}"),
        format!("permission denied {missing_msg}"),
        format!("E_PERMISSION_DENIED: {unknown_msg}"),
        format!("e_permission_denied: {missing_msg}"),
        format!("E_PERMISSION_DENIED: {nontext_msg}"),
        format!("E_UNAUTHORIZED: {unknown_msg}"),
        format!("e_unauthorized: {missing_msg}"),
        format!("E_UNAUTHORIZED: {nontext_msg}"),
        "filter references unknown column 'scope_id' on 'other_table'".to_string(),
        "filter references unknown column 'other_col' on 'unscoped'".to_string(),
        "column 'scope_id' expects Text, got Int(1)".to_string(),
        "column 'other' expects Int, got Text(\"\")".to_string(),
        format!("transient io error: {unknown_msg}"),
        "disk I/O error: connection reset".to_string(),
    ] {
        spy.set_override(ProbeOverride::Err(bad_err.clone()));
        let err = view
            .try_read_table_spec(
                &unscoped_spec,
                StoreRead::TableQuery {
                    table: "unscoped".into(),
                    query: TableQuery::new(),
                },
            )
            .expect_err(&format!("must fail closed on: {bad_err}"));
        assert_eq!(err, bad_err);
        assert_eq!(spy.try_reads.load(Ordering::SeqCst), 0, "{bad_err}");
    }

    for unexpected in [
        StoreReadResult::TableRow(None),
        StoreReadResult::TableRows(vec![RowData::default()]),
        StoreReadResult::HeadSeq(0),
        StoreReadResult::Nodes(Vec::new()),
    ] {
        spy.set_override(ProbeOverride::Result(unexpected.clone()));
        assert!(
            view.try_read_table_spec(
                &unscoped_spec,
                StoreRead::TableQuery {
                    table: "unscoped".into(),
                    query: TableQuery::new(),
                },
            )
            .is_err(),
            "must fail closed on unexpected variant: {unexpected:?}"
        );
        assert_eq!(spy.try_reads.load(Ordering::SeqCst), 0, "{unexpected:?}");
    }
}

#[cfg(feature = "sqlite")]
#[test]
fn scoped_try_read_table_sqlite_refreshes_peer_added_scope_id_and_preserves_json() {
    let dir = impromptu_store::EphemeralStoreDir::allocate().expect("ephemeral dir");
    let clk: ClockFn = Arc::new(|| BASE_NOW_MS);
    let be_a = Arc::new(
        impromptu_store::SqliteBackend::open(dir.db_path())
            .expect("open handle A")
            .with_clock(Arc::clone(&clk)),
    );
    let be_b = Arc::new(
        impromptu_store::SqliteBackend::open(dir.db_path())
            .expect("open handle B")
            .with_clock(clk),
    );
    let store_a = Store::from_backend(be_a);
    let store_b = Store::from_backend(be_b);
    let alice = Caller::human("alice").unwrap();
    let sec = secret_a();

    let v1_spec = TableSpec::new(
        "items",
        "id",
        vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("meta", ColType::Json),
            ColSpec::new("secret", ColType::Text),
        ],
    )
    .with_versioned(true);
    store_a.ensure_table_spec(&v1_spec).unwrap();
    store_a
        .commit_as(
            &alice,
            &[],
            &[table_put_op(
                "items",
                "r-legacy",
                vec![
                    ("meta", SqlVal::Json(json!({ "k": 0 }))),
                    ("secret", SqlVal::Text("legacy".into())),
                ],
            )],
        )
        .unwrap();
    assert_eq!(store_a.raw_table_query("items", TableQuery::new()).unwrap().len(), 1);

    let v2_spec = TableSpec::new(
        "items",
        "id",
        vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("meta", ColType::Json),
            ColSpec::new("secret", ColType::Text),
            ColSpec::nullable("scope_id", ColType::Text),
        ],
    )
    .with_versioned(true);
    store_b.ensure_table_spec(&v2_spec).unwrap();
    store_b
        .commit_as(
            &alice,
            &[],
            &[
                table_put_op(
                    "items",
                    "r-b",
                    vec![
                        ("meta", SqlVal::Json(json!({ "k": 1 }))),
                        ("secret", SqlVal::Text("hidden".into())),
                        ("scope_id", SqlVal::Text("proj-b".into())),
                    ],
                ),
                table_put_op(
                    "items",
                    "r-def",
                    vec![
                        ("meta", SqlVal::Json(json!({ "k": 2 }))),
                        ("secret", SqlVal::Text("visible".into())),
                        ("scope_id", SqlVal::Text("default".into())),
                    ],
                ),
                table_put_op(
                    "items",
                    "r-null",
                    vec![
                        ("meta", SqlVal::Json(json!({ "k": 3 }))),
                        ("secret", SqlVal::Text("null-scope".into())),
                        ("scope_id", SqlVal::Null),
                    ],
                ),
            ],
        )
        .unwrap();

    let def_view_a = mint_view(&store_a, &sec, &["default"], &[]);
    let Some(StoreReadResult::TableRows(rows)) = def_view_a
        .try_read_table_spec(
            &v1_spec,
            StoreRead::TableQuery {
                table: "items".into(),
                query: TableQuery::new(),
            },
        )
        .unwrap()
    else {
        panic!("expected TableRows");
    };
    assert_eq!(row_ids(&rows), ["r-def"]);
    assert!(!rows[0].columns.contains_key(SCOPE_ID_FIELD));
    assert_eq!(rows[0].columns.get("meta"), Some(&SqlVal::Json(json!({ "k": 2 }))));

    for hidden in ["r-b", "r-null", "r-legacy"] {
        assert_eq!(
            def_view_a
                .try_read_table_spec(
                    &v1_spec,
                    StoreRead::TableGet {
                        table: "items".into(),
                        pk: SqlVal::Text(hidden.into()),
                    },
                )
                .unwrap(),
            Some(StoreReadResult::TableRow(None)),
            "must hide {hidden}"
        );
    }

    // Handle A's cached TableSpec retains ColType::Json for `meta` on raw backend reads.
    let cached_rows = store_a.raw_table_query("items", TableQuery::new()).unwrap();
    let def_row = cached_rows
        .iter()
        .find(|r| r.columns.get("id") == Some(&SqlVal::Text("r-def".into())))
        .expect("r-def in raw query");
    assert_eq!(def_row.columns.get("meta"), Some(&SqlVal::Json(json!({ "k": 2 }))));
    assert_eq!(def_row.columns.get("scope_id"), Some(&SqlVal::Text("default".into())));

    // Peer drop on a cached unscoped table clears the stale entry and returns Ok(None).
    let drop_spec = TableSpec::new("ephem", "id", vec![ColSpec::new("id", ColType::Text)]);
    store_a.ensure_table_spec(&drop_spec).unwrap();
    assert!(store_b.drop_table("ephem").unwrap());
    let drop_err = store_a
        .read(StoreRead::TableQuery {
            table: "ephem".into(),
            query: TableQuery::new().filter(Filter::eq("scope_id", "")),
        })
        .expect_err("dropped table must report not registered");
    assert!(drop_err.contains("is not registered"), "got: {drop_err}");
    assert_eq!(
        def_view_a
            .try_read_table_spec(
                &drop_spec,
                StoreRead::TableQuery {
                    table: "ephem".into(),
                    query: TableQuery::new(),
                },
            )
            .unwrap(),
        None
    );
}

#[test]
fn scope_read_authorizer_can_read_target_covers_all_targeted_reads_iteratively() {
    let nte = |id: Option<&str>, tag: Option<&str>| StoreRead::NodeTagEntries {
        id: id.map(str::to_string),
        tag: tag.map(str::to_string),
        before_ts: None,
        before_id: None,
        limit: Some(10),
    };
    let drop_iteratively = |root: StoreRead| {
        let mut stack = vec![root];
        while let Some(cur) = stack.pop() {
            if let StoreRead::Snapshot { reads } = cur {
                stack.extend(reads);
            }
        }
    };

    for (name, store, now) in make_stores() {
        let sec = secret_a();
        let alice = Caller::human("alice").unwrap();
        store.create_scope(&alice, "proj-a", "human:alice").unwrap();
        store.create_scope(&alice, "proj-b", "human:alice").unwrap();
        store
            .node_put(
                &alice,
                put_req(
                    "policy:scope:proj-a:shell",
                    &["policy", "scope_id:proj-a"],
                    json!({ "allow": true }),
                ),
            )
            .unwrap();
        store
            .node_put(
                &alice,
                put_req(
                    "policy:scope:proj-b:shell",
                    &["policy", "scope_id:proj-b"],
                    json!({ "allow": false }),
                ),
            )
            .unwrap();
        store
            .node_put(
                &alice,
                put_req("note:b-live", &["note", "scope_id:proj-b"], json!({ "secret": true })),
            )
            .unwrap();

        let tok = store
            .mint_scope_token(
                &sec,
                "agent:w1",
                scopes(&["proj-a"]),
                BTreeSet::new(),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let scoped = store.clone().with_scope_token(&sec, &tok).unwrap();
        let authz = scoped.scope_read_authorizer().expect("scope authorizer");
        let rctx = ReadAuthContext {
            principal: "agent:w1".into(),
            is_human: false,
        };

        let check_counted = |ctx: &ReadAuthContext, req: &StoreRead| {
            let calls = AtomicUsize::new(0);
            let seen = Mutex::new(Vec::new());
            let read_fn = |r: StoreRead| {
                calls.fetch_add(1, Ordering::SeqCst);
                seen.lock().unwrap().push(r.clone());
                store.backend().read(r)
            };
            let res = authz.can_read_target(ctx, req, &read_fn);
            (res, calls.load(Ordering::SeqCst), seen.into_inner().unwrap())
        };
        let assert_single_epoch_read = |calls: usize, seen: &[StoreRead], label: &str| {
            assert_eq!(calls, 1, "{name} {label}: expected 1 live epoch read, got {seen:?}");
            assert_eq!(
                seen,
                &[StoreRead::Node {
                    id: "policy:scope:proj-a".into(),
                }],
                "{name} {label}: must only read policy:scope:proj-a descriptor"
            );
        };

        let denied_ids = [
            "policy:scope:proj-b",
            "policy:scope:proj-b:shell",
            "policy:scope:BAD",
            "policy:scope:",
            "node:policy:scope:proj-b",
            "node:policy:scope:proj-b:shell",
            "node:policy:scope:BAD",
            "node:policy:scope:",
            "  policy:scope:proj-b  ",
            "  policy:scope:proj-b:shell\t",
            "  node:policy:scope:proj-b  ",
            "  policy:scope:BAD ",
            " policy:scope: ",
        ];
        for id in denied_ids {
            let reqs = [
                ("Node", StoreRead::Node { id: id.into() }),
                ("NodeTagEntries", nte(Some(id), Some("policy"))),
                (
                    "Edges.src",
                    StoreRead::Edges {
                        src: Some(id.into()),
                        dst: Some("policy:scope:proj-a".into()),
                        kind: None,
                    },
                ),
                (
                    "Edges.dst",
                    StoreRead::Edges {
                        src: Some("note:b-live".into()),
                        dst: Some(id.into()),
                        kind: None,
                    },
                ),
                (
                    "Snapshot.mixed",
                    StoreRead::Snapshot {
                        reads: vec![
                            StoreRead::Node {
                                id: "policy:scope:proj-a".into(),
                            },
                            nte(Some("note:b-live"), None),
                            StoreRead::Node { id: id.into() },
                        ],
                    },
                ),
                (
                    "Snapshot.nested",
                    StoreRead::Snapshot {
                        reads: vec![
                            StoreRead::Node {
                                id: "policy:scope:proj-a:shell".into(),
                            },
                            StoreRead::Snapshot {
                                reads: vec![
                                    nte(Some("   "), None),
                                    StoreRead::Snapshot {
                                        reads: vec![nte(Some(id), None)],
                                    },
                                ],
                            },
                            StoreRead::Node {
                                id: "note:absent".into(),
                            },
                        ],
                    },
                ),
            ];
            for (kind, req) in reqs {
                let (res, calls, seen) = check_counted(&rctx, &req);
                assert_eq!(res, Ok(false), "{name} {kind}({id:?}) must be denied");
                assert_single_epoch_read(calls, &seen, &format!("{kind}({id:?})"));
            }
        }

        let allowed_ids = [
            "policy:scope:proj-a",
            "policy:scope:proj-a:shell",
            "node:policy:scope:proj-a",
            "  node:policy:scope:proj-a:shell  ",
            "policy:rbac",
            "note:b-live",
            "node:note:b-live",
            "note:absent",
            "node:",
            "",
            "   ",
        ];
        for id in allowed_ids {
            let reqs = [
                ("Node", StoreRead::Node { id: id.into() }),
                ("NodeTagEntries", nte(Some(id), None)),
                (
                    "Edges.both",
                    StoreRead::Edges {
                        src: Some(id.into()),
                        dst: Some("note:b-live".into()),
                        kind: None,
                    },
                ),
            ];
            for (kind, req) in reqs {
                let (res, calls, seen) = check_counted(&rctx, &req);
                assert_eq!(res, Ok(true), "{name} {kind}({id:?}) must be allowed");
                assert_single_epoch_read(calls, &seen, &format!("{kind}({id:?})"));
            }
        }
        let allowed_batch = StoreRead::Snapshot {
            reads: vec![
                nte(None, None),
                nte(None, Some("note")),
                nte(Some(""), Some("note")),
                nte(Some("   "), Some("note")),
                StoreRead::Edges {
                    src: None,
                    dst: None,
                    kind: None,
                },
                StoreRead::Snapshot {
                    reads: vec![
                        StoreRead::Node {
                            id: "policy:scope:proj-a".into(),
                        },
                        StoreRead::Node {
                            id: "note:b-live".into(),
                        },
                        nte(Some("policy:scope:proj-a:shell"), None),
                    ],
                },
            ],
        };
        let (res, calls, seen) = check_counted(&rctx, &allowed_batch);
        assert_eq!(res, Ok(true), "{name} allowed nested snapshot");
        assert_single_epoch_read(calls, &seen, "allowed nested snapshot");

        // Deeply nested Snapshot (past typical recursive stack depth) without overflow.
        for (leaf, want, label) in [
            (nte(Some("node:policy:scope:proj-b:shell"), None), false, "deep-denied"),
            (StoreRead::Node { id: "note:b-live".into() }, true, "deep-allowed"),
        ] {
            let mut deep = leaf;
            for _ in 0..20_000 {
                deep = StoreRead::Snapshot { reads: vec![deep] };
            }
            let (res, calls, seen) = check_counted(&rctx, &deep);
            drop_iteratively(deep);
            assert_eq!(res, Ok(want), "{name} {label}");
            assert_single_epoch_read(calls, &seen, label);
        }

        // Actor mismatch, expiry, and bumped epoch still fail closed.
        let wrong_ctx = ReadAuthContext {
            principal: "agent:w2".into(),
            is_human: false,
        };
        let (res, calls, _) = check_counted(&wrong_ctx, &nte(None, None));
        assert!(res.is_err(), "{name}: actor mismatch must fail closed");
        assert_eq!(calls, 0, "{name}: actor mismatch rejects before reading");

        now.store(BASE_NOW_MS + TTL_MS + 1, Ordering::SeqCst);
        let (res, calls, _) = check_counted(&rctx, &nte(None, None));
        assert!(res.is_err(), "{name}: expired token must fail closed");
        assert_eq!(calls, 0, "{name}: expiry rejects before reading");

        now.store(BASE_NOW_MS, Ordering::SeqCst);
        store.bump_scope_epoch(&alice, "proj-a").unwrap();
        let (res, calls, seen) = check_counted(&rctx, &allowed_batch);
        assert!(res.is_err(), "{name}: bumped epoch must fail closed");
        assert_single_epoch_read(calls, &seen, "bumped epoch");
    }
}

struct CountingProxyBackend {
    inner: Arc<dyn StoreBackend>,
    remote_rpc: bool,
    commits: AtomicUsize,
    ensures: AtomicUsize,
    tag_overrides: Mutex<BTreeMap<String, Vec<String>>>,
}

impl CountingProxyBackend {
    fn new(inner: Arc<dyn StoreBackend>, remote_rpc: bool) -> Self {
        Self {
            inner,
            remote_rpc,
            commits: AtomicUsize::new(0),
            ensures: AtomicUsize::new(0),
            tag_overrides: Mutex::new(BTreeMap::new()),
        }
    }

    fn reset(&self) {
        self.commits.store(0, Ordering::SeqCst);
        self.ensures.store(0, Ordering::SeqCst);
    }

    fn commits(&self) -> usize {
        self.commits.load(Ordering::SeqCst)
    }

    fn ensures(&self) -> usize {
        self.ensures.load(Ordering::SeqCst)
    }

    fn set_raw_tags(&self, id: &str, tags: Vec<String>) {
        self.tag_overrides.lock().unwrap().insert(id.to_string(), tags);
    }
}

impl StoreBackend for CountingProxyBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.ensures.fetch_add(1, Ordering::SeqCst);
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.ensures.fetch_add(1, Ordering::SeqCst);
        self.inner.ensure_table_spec(spec)
    }

    fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
        self.commits.fetch_add(1, Ordering::SeqCst);
        self.inner.commit(pre, ops)
    }

    fn commit_as_caller(
        &self,
        caller: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        self.commits.fetch_add(1, Ordering::SeqCst);
        self.inner.commit_as_caller(caller, pre, ops, delegated_tags)
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.commits.fetch_add(1, Ordering::SeqCst);
        self.inner.commit_with_meta(caller, pre, ops, meta)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        let mut res = self.inner.read(req)?;
        if let StoreReadResult::Node(Some(ref mut node)) = res {
            if let Some(tags) = self.tag_overrides.lock().unwrap().get(&node.id) {
                node.tags = tags.clone();
            }
        }
        Ok(res)
    }

    fn try_read_table(
        &self,
        schema: &TableSchema,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.inner.try_read_table(schema, req)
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

    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }

    fn is_remote_rpc(&self) -> bool {
        self.remote_rpc
    }

    fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
        self.inner.deleted_node_tags(id)
    }
}

fn control_plane_node_ops(
    target: &str,
    tags: &[&str],
    body: serde_json::Value,
    patch: serde_json::Value,
    remove_tag: &str,
) -> Vec<(&'static str, CommitOp)> {
    vec![
        (
            "PutNode",
            CommitOp::PutNode {
                id: Some(target.to_string()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                owner: OMITTED_ACTOR.into(),
                body,
            },
        ),
        (
            "PatchNode",
            CommitOp::PatchNode {
                id: target.to_string(),
                patch,
                actor: OMITTED_ACTOR.into(),
            },
        ),
        (
            "DeleteNode",
            CommitOp::DeleteNode {
                id: target.to_string(),
                actor: OMITTED_ACTOR.into(),
            },
        ),
        (
            "AddTags",
            CommitOp::AddTags {
                id: target.to_string(),
                tags: vec!["extra".into()],
                actor: OMITTED_ACTOR.into(),
            },
        ),
        (
            "RemoveTags",
            CommitOp::RemoveTags {
                id: target.to_string(),
                tags: vec![remove_tag.to_string()],
                actor: OMITTED_ACTOR.into(),
            },
        ),
    ]
}

struct NodeOpSpec<'a> {
    raw_id: &'a str,
    tags: &'a [&'a str],
    body: &'a serde_json::Value,
    patch: &'a serde_json::Value,
    remove_tag: &'a str,
}

fn assert_all_node_ops_opaque_denied(
    label: &str,
    view: &Store,
    caller: &Caller,
    spec: &NodeOpSpec<'_>,
    counter: &CountingProxyBackend,
) {
    let want = CommitError::PermissionDenied(OPAQUE_PERMISSION_DENIED.to_string());
    let padded = format!(" {} ", spec.raw_id);
    for target in [spec.raw_id, padded.as_str()] {
        let cas0 = [Precondition::NodeVersion {
            id: target.to_string(),
            expected: 0,
        }];
        let cas1 = [Precondition::NodeVersion {
            id: target.to_string(),
            expected: 1,
        }];
        for (pre_label, pre) in [("none", &[][..]), ("cas0", &cas0[..]), ("cas1", &cas1[..])] {
            for (op_name, op) in control_plane_node_ops(
                target,
                spec.tags,
                spec.body.clone(),
                spec.patch.clone(),
                spec.remove_tag,
            ) {
                counter.reset();
                let err = view.commit_as(caller, pre, &[op]).expect_err(&format!(
                    "{label} {op_name} {target:?} pre={pre_label} must fail"
                ));
                assert_eq!(
                    err, want,
                    "{label} {op_name} {target:?} pre={pre_label}"
                );
                assert_eq!(
                    counter.commits(),
                    0,
                    "{label} {op_name} {target:?} pre={pre_label}: 0 forwarded commits"
                );
            }
        }
    }
}

#[test]
fn scoped_tokens_block_global_control_plane_nodes_across_hooked_unhooked_and_remote_rpc() {
    use impromptu_store::policy::{PolicyDocBundle, ALL_POLICY_NODE_IDS, STORE_META_NODE_ID};

    const SEAL: &str = "system:host_seal_key";
    const MAINT: &str = "system:maintenance";
    const STORE_ONLY: [&str; 3] = ["store:owner_pin", "store:meta2", "store:"];
    let default_docs = PolicyDocBundle::default().to_raw_docs().unwrap();
    let mut owner_targets: Vec<&str> = vec![STORE_META_NODE_ID, MAINT, SEAL];
    owner_targets.extend_from_slice(&STORE_ONLY);
    owner_targets.extend_from_slice(&ALL_POLICY_NODE_IDS);
    assert_eq!(ALL_POLICY_NODE_IDS.len(), 8);

    for (name, base_store, now) in make_stores() {
        let sec = secret_a();
        let alice = Caller::human("alice").unwrap();
        let bob = Caller::human("bob").unwrap();
        let lead = Caller::agent("lead").unwrap();

        let raw_counter = Arc::new(CountingProxyBackend::new(
            Arc::clone(base_store.backend()),
            false,
        ));
        let hooked = Store::from_backend(Arc::clone(&raw_counter) as Arc<dyn StoreBackend>);
        hooked.seed_owner("human:alice").unwrap();
        let unhooked =
            Store::from_backend_unhooked(Arc::clone(&raw_counter) as Arc<dyn StoreBackend>);
        let remote_counter =
            Arc::new(CountingProxyBackend::new(hooked.as_hooked_backend(), true));
        let remote =
            Store::from_backend_unhooked(Arc::clone(&remote_counter) as Arc<dyn StoreBackend>);
        assert!(hooked.hooks().is_some());
        assert!(unhooked.hooks().is_none());
        assert!(remote.hooks().is_none());
        assert!(remote.backend().is_remote_rpc());

        hooked.create_scope(&alice, "proj-a", "human:alice").unwrap();
        hooked
            .create_scope(&alice, DEFAULT_SCOPE_ID, "human:alice")
            .unwrap();

        let modes: [(&str, &Store, &CountingProxyBackend); 3] = [
            ("hooked", &hooked, raw_counter.as_ref()),
            ("unhooked", &unhooked, raw_counter.as_ref()),
            ("remote_rpc", &remote, remote_counter.as_ref()),
        ];

        for phase in ["absent", "present"] {
            if phase == "present" {
                // Unscoped agent:lead (with visibility:owner_only) and unscoped Owner succeed.
                remote
                    .commit_as(
                        &lead,
                        &[Precondition::NodeVersion {
                            id: SEAL.into(),
                            expected: 0,
                        }],
                        &[CommitOp::PutNode {
                            id: Some(SEAL.into()),
                            tags: vec![
                                "kind:system".into(),
                                "kind:host_seal_key".into(),
                                "visibility:owner_only".into(),
                            ],
                            owner: OMITTED_ACTOR.into(),
                            body: json!({ "key_id": "k1" }),
                        }],
                    )
                    .expect("unscoped agent:lead publishes host_seal_key");
                let mut seed_ops = vec![
                    CommitOp::PutNode {
                        id: Some(STORE_META_NODE_ID.into()),
                        tags: vec!["kind:policy".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "profile": "personal" }),
                    },
                    CommitOp::PutNode {
                        id: Some(MAINT.into()),
                        tags: vec!["kind:system".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "draining": false }),
                    },
                ];
                for pid in ALL_POLICY_NODE_IDS {
                    seed_ops.push(CommitOp::PutNode {
                        id: Some(pid.into()),
                        tags: vec!["policy".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: default_docs[pid].clone(),
                    });
                }
                remote
                    .commit_as(&alice, &[], &seed_ops)
                    .expect("unscoped owner seeds global control-plane nodes");
                let store_only_ops: Vec<CommitOp> = STORE_ONLY
                    .iter()
                    .map(|id| CommitOp::PutNode {
                        id: Some((*id).into()),
                        tags: vec!["system".into()],
                        owner: "human:alice".into(),
                        body: json!({ "owner_login": "alice@example.com" }),
                    })
                    .collect();
                hooked
                    .commit_as(&Caller::store(), &[], &store_only_ops)
                    .expect("store principal seeds store-only control-plane nodes");
            }

            let head_before = hooked.head_seq().unwrap();
            for scope in ["proj-a", DEFAULT_SCOPE_ID] {
                let lead_tok = hooked
                    .mint_scope_token(
                        &sec,
                        "agent:lead",
                        scopes(&[scope]),
                        scopes(&[scope]),
                        BASE_NOW_MS + TTL_MS,
                    )
                    .unwrap();
                let owner_tok = hooked
                    .mint_scope_token(
                        &sec,
                        "human:alice",
                        scopes(&[scope]),
                        scopes(&[scope]),
                        BASE_NOW_MS + TTL_MS,
                    )
                    .unwrap();

                for (mode, handle, counter) in modes {
                    let lead_view = handle
                        .clone()
                        .with_signed_scope_token(&sec, lead_tok.as_str())
                        .unwrap();
                    let label = format!("{name}/{phase}/{scope}/{mode}/lead");
                    let seal_body = json!({ "key_id": "scoped" });
                    assert_all_node_ops_opaque_denied(
                        &label,
                        &lead_view,
                        &lead,
                        &NodeOpSpec {
                            raw_id: SEAL,
                            tags: &["kind:system", "kind:host_seal_key", "visibility:owner_only"],
                            body: &seal_body,
                            patch: &seal_body,
                            remove_tag: "kind:system",
                        },
                        counter,
                    );
                    let store_only_body = json!({ "owner_login": "scoped@example.com" });
                    for nid in STORE_ONLY {
                        assert_all_node_ops_opaque_denied(
                            &label,
                            &lead_view,
                            &lead,
                            &NodeOpSpec {
                                raw_id: nid,
                                tags: &["system"],
                                body: &store_only_body,
                                patch: &store_only_body,
                                remove_tag: "system",
                            },
                            counter,
                        );
                    }

                    let owner_view = handle
                        .clone()
                        .with_signed_scope_token(&sec, owner_tok.as_str())
                        .unwrap();
                    for &nid in &owner_targets {
                        let (tags, body, patch, rm): (&[&str], _, _, &str) = if nid == SEAL {
                            (
                                &["kind:system", "visibility:owner_only"],
                                json!({ "key_id": "scoped" }),
                                json!({ "key_id": "scoped" }),
                                "kind:system",
                            )
                        } else if nid == STORE_META_NODE_ID {
                            (
                                &["kind:policy"],
                                json!({ "profile": "personal" }),
                                json!({ "profile": "personal" }),
                                "kind:policy",
                            )
                        } else if nid == MAINT {
                            (
                                &["kind:system"],
                                json!({ "draining": true }),
                                json!({ "draining": true }),
                                "kind:system",
                            )
                        } else if STORE_ONLY.contains(&nid) {
                            (
                                &["system"],
                                json!({ "owner_login": "scoped@example.com" }),
                                json!({ "owner_login": "scoped@example.com" }),
                                "system",
                            )
                        } else {
                            (
                                &["policy"],
                                default_docs[nid].clone(),
                                json!({}),
                                "policy",
                            )
                        };
                        let label = format!("{name}/{phase}/{scope}/{mode}/owner");
                        assert_all_node_ops_opaque_denied(
                            &label,
                            &owner_view,
                            &alice,
                            &NodeOpSpec {
                                raw_id: nid,
                                tags,
                                body: &body,
                                patch: &patch,
                                remove_tag: rm,
                            },
                            counter,
                        );
                    }
                }
            }
            assert_eq!(hooked.head_seq().unwrap(), head_before, "{name}/{phase}: 0 writes");
        }

        // Scoped Owner writes to policy:scope:proj-a:pkg, policy:app.setting, system:cloud_health,
        // and policy:scope:proj-a (monotonic epoch bump) still succeed; also verify actor mismatch,
        // expiry, and epoch revocation take precedence over OPAQUE_PERMISSION_DENIED.
        let owner_tok = hooked
            .mint_scope_token(
                &sec,
                "human:alice",
                scopes(&["proj-a"]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let lead_tok = hooked
            .mint_scope_token(
                &sec,
                "agent:lead",
                scopes(&["proj-a"]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let views: Vec<(&str, Store, &CountingProxyBackend)> = modes
            .iter()
            .map(|(m, h, c)| {
                (
                    *m,
                    (*h).clone()
                        .with_signed_scope_token(&sec, owner_tok.as_str())
                        .unwrap(),
                    *c,
                )
            })
            .collect();

        let cp_op = CommitOp::PutNode {
            id: Some(MAINT.into()),
            tags: vec!["kind:system".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "draining": true }),
        };
        let want_mismatch: CommitError = ScopeError::ActorMismatch {
            token_actor: "human:alice".into(),
            caller: "human:bob".into(),
        }
        .into();
        for (mode, view, counter) in &views {
            counter.reset();
            assert_eq!(
                view.commit_as(&bob, &[], std::slice::from_ref(&cp_op)).unwrap_err(),
                want_mismatch,
                "{name}/{mode}: actor mismatch precedence"
            );
            assert_eq!(counter.commits(), 0);
        }

        let expired_now = BASE_NOW_MS + TTL_MS + 1;
        now.store(expired_now, Ordering::SeqCst);
        let want_expired: CommitError = ScopeError::Expired {
            expires_at_ms: BASE_NOW_MS + TTL_MS,
            now_ms: expired_now,
        }
        .into();
        for (mode, view, counter) in &views {
            counter.reset();
            assert_eq!(
                view.commit_as(&alice, &[], std::slice::from_ref(&cp_op)).unwrap_err(),
                want_expired,
                "{name}/{mode}: expiry precedence"
            );
            assert_eq!(
                view.commit_as(&bob, &[], std::slice::from_ref(&cp_op)).unwrap_err(),
                want_mismatch,
                "{name}/{mode}: actor mismatch precedes expiry"
            );
            assert_eq!(counter.commits(), 0);
        }
        now.store(BASE_NOW_MS, Ordering::SeqCst);

        // Allowed scoped writes on remote_rpc (and hooked for policy:scope:proj-a:pkg).
        let remote_owner = remote
            .clone()
            .with_signed_scope_token(&sec, owner_tok.as_str())
            .unwrap();
        let remote_lead = remote
            .clone()
            .with_signed_scope_token(&sec, lead_tok.as_str())
            .unwrap();
        remote_owner
            .put_scope_policy(&alice, "proj-a", "pkg", json!({ "ok": true }))
            .expect("scoped owner writes policy:scope:proj-a:pkg");
        remote_owner
            .node_put(
                &alice,
                put_req("policy:app.setting", &["policy"], json!({ "v": 1 })),
            )
            .expect("scoped owner writes policy:app.setting");
        remote_lead
            .node_put(
                &lead,
                put_req("system:cloud_health", &["kind:system"], json!({ "ok": true })),
            )
            .expect("scoped non-guest writes system:cloud_health");
        assert_eq!(
            remote_owner.bump_scope_epoch(&alice, "proj-a").unwrap().epoch,
            2,
            "{name}: scoped owner updates policy:scope:proj-a"
        );

        let want_revoked: CommitError = ScopeError::EpochRevoked {
            scope_id: "proj-a".into(),
            token_epoch: 1,
            current_epoch: 2,
        }
        .into();
        for (mode, view, counter) in &views {
            counter.reset();
            assert_eq!(
                view.commit_as(&alice, &[], std::slice::from_ref(&cp_op)).unwrap_err(),
                want_revoked,
                "{name}/{mode}: epoch revocation precedence"
            );
            assert_eq!(counter.commits(), 0);
        }
    }
}

const TEST_MEMBER_COLS: &[ColDef] = &[
    ColDef::new("principal", ColType::Text),
    ColDef::new("role", ColType::Text),
    ColDef::new("status", ColType::Text),
];

struct TestStoreMemberRec {
    principal: String,
    role: String,
    status: String,
}

impl impromptu_store::StoreRecord for TestStoreMemberRec {
    const SCHEMA: TableSchema = TableSchema {
        name: "store_members",
        primary_key: "principal",
        columns: TEST_MEMBER_COLS,
        indexes: &[],
        versioned: true,
    };

    fn primary_key_val(&self) -> SqlVal {
        SqlVal::Text(self.principal.clone())
    }

    fn to_columns(&self) -> Result<BTreeMap<String, SqlVal>, String> {
        Ok(BTreeMap::from([
            ("principal".into(), SqlVal::Text(self.principal.clone())),
            ("role".into(), SqlVal::Text(self.role.clone())),
            ("status".into(), SqlVal::Text(self.status.clone())),
        ]))
    }

    fn from_row(row: &RowData) -> Result<Self, String> {
        let get = |k: &str| match row.columns.get(k) {
            Some(SqlVal::Text(s)) => Ok(s.clone()),
            other => Err(format!("missing text {k}: {other:?}")),
        };
        Ok(Self {
            principal: get("principal")?,
            role: get("role")?,
            status: get("status")?,
        })
    }
}

struct TestPaddedStoreMemberRec;

impl impromptu_store::StoreRecord for TestPaddedStoreMemberRec {
    const SCHEMA: TableSchema = TableSchema {
        name: " STORE_MEMBERS ",
        primary_key: "principal",
        columns: TEST_MEMBER_COLS,
        indexes: &[],
        versioned: true,
    };

    fn primary_key_val(&self) -> SqlVal {
        SqlVal::Text(String::new())
    }

    fn to_columns(&self) -> Result<BTreeMap<String, SqlVal>, String> {
        Ok(BTreeMap::new())
    }

    fn from_row(_row: &RowData) -> Result<Self, String> {
        Ok(Self)
    }
}

#[test]
fn scoped_tokens_block_store_members_writes_and_ensure_table() {
    use impromptu_store::{StoreRecord, PERMISSION_DENIED_PREFIX};

    const NORMAL_COLS: &[ColDef] = &[
        ColDef::new("id", ColType::Text),
        ColDef::new("scope_id", ColType::Text),
    ];
    const NORMAL_SCHEMA: TableSchema = TableSchema {
        name: "scoped_notes",
        primary_key: "id",
        columns: NORMAL_COLS,
        indexes: &[],
        versioned: true,
    };

    let want = CommitError::PermissionDenied(OPAQUE_PERMISSION_DENIED.to_string());
    let sm_spec = TableSpec::from(&TestStoreMemberRec::SCHEMA);
    let sm_padded_spec = TableSpec::from(&TestPaddedStoreMemberRec::SCHEMA);
    let sm_with_scope = TableSpec::new(
        "store_members",
        "principal",
        vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
            ColSpec::nullable("scope_id", ColType::Text),
        ],
    )
    .with_versioned(true);

    for (name, base_store, now) in make_stores() {
        let sec = secret_a();
        let alice = Caller::human("alice").unwrap();
        let bob = Caller::human("bob").unwrap();

        let raw_counter = Arc::new(CountingProxyBackend::new(
            Arc::clone(base_store.backend()),
            false,
        ));
        let hooked = Store::from_backend(Arc::clone(&raw_counter) as Arc<dyn StoreBackend>);
        hooked.seed_owner("human:alice").unwrap();
        let unhooked =
            Store::from_backend_unhooked(Arc::clone(&raw_counter) as Arc<dyn StoreBackend>);
        let remote_counter =
            Arc::new(CountingProxyBackend::new(hooked.as_hooked_backend(), true));
        let remote =
            Store::from_backend_unhooked(Arc::clone(&remote_counter) as Arc<dyn StoreBackend>);

        hooked.create_scope(&alice, "proj-a", "human:alice").unwrap();
        hooked
            .create_scope(&alice, DEFAULT_SCOPE_ID, "human:alice")
            .unwrap();

        let modes: [(&str, &Store, &CountingProxyBackend); 3] = [
            ("hooked", &hooked, raw_counter.as_ref()),
            ("unhooked", &unhooked, raw_counter.as_ref()),
            ("remote_rpc", &remote, remote_counter.as_ref()),
        ];

        // SingleUser scoped agent and Owner cannot ensure store_members or " STORE_MEMBERS "
        // via ensure_table, ensure_table_spec, ensure_record_table, or HookedStoreBackend.
        for actor in ["agent:w1", "human:alice"] {
            for scope in ["proj-a", DEFAULT_SCOPE_ID] {
                let tok = hooked
                    .mint_scope_token(
                        &sec,
                        actor,
                        scopes(&[scope]),
                        scopes(&[scope]),
                        BASE_NOW_MS + TTL_MS,
                    )
                    .unwrap();
                for (mode, handle, counter) in modes {
                    let view = handle.clone().with_scope_token(&sec, &tok).unwrap();
                    let hb = view.as_hooked_backend();
                    counter.reset();
                    for (call, res) in [
                        ("ensure_table", view.ensure_table(&TestStoreMemberRec::SCHEMA)),
                        (
                            "ensure_table.padded",
                            view.ensure_table(&TestPaddedStoreMemberRec::SCHEMA),
                        ),
                        ("ensure_table_spec", view.ensure_table_spec(&sm_spec)),
                        ("ensure_table_spec.padded", view.ensure_table_spec(&sm_padded_spec)),
                        ("ensure_table_spec.scoped", view.ensure_table_spec(&sm_with_scope)),
                        ("ensure_record_table", view.ensure_record_table::<TestStoreMemberRec>()),
                        (
                            "ensure_record_table.padded",
                            view.ensure_record_table::<TestPaddedStoreMemberRec>(),
                        ),
                        ("hooked_be.ensure_table", hb.ensure_table(&TestStoreMemberRec::SCHEMA)),
                        (
                            "hooked_be.ensure_table.padded",
                            hb.ensure_table(&TestPaddedStoreMemberRec::SCHEMA),
                        ),
                        ("hooked_be.ensure_table_spec", hb.ensure_table_spec(&sm_spec)),
                        (
                            "hooked_be.ensure_table_spec.padded",
                            hb.ensure_table_spec(&sm_padded_spec),
                        ),
                    ] {
                        let err = res.expect_err(&format!("{name}/{actor}/{scope}/{mode}/{call}"));
                        assert!(
                            err.starts_with(PERMISSION_DENIED_PREFIX),
                            "{name}/{actor}/{scope}/{mode}/{call}: {err}"
                        );
                    }
                    assert_eq!(counter.ensures(), 0, "{name}/{actor}/{scope}/{mode}: 0 DDL");
                    assert!(view
                        .try_table_get::<TestStoreMemberRec>("human:nobody")
                        .unwrap()
                        .is_none());
                    assert_eq!(counter.ensures(), 0, "try_table_get stays DDL-free");
                }
            }
        }

        // Normal scoped table still succeeds on a scope-bound handle.
        let proj_tok = hooked
            .mint_scope_token(
                &sec,
                "human:alice",
                scopes(&["proj-a"]),
                scopes(&["proj-a"]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let proj_view = hooked.clone().with_scope_token(&sec, &proj_tok).unwrap();
        proj_view.ensure_table(&NORMAL_SCHEMA).unwrap();
        assert!(
            matches!(
                hooked
                    .try_read_table_spec(
                        &sm_spec,
                        StoreRead::TableQuery {
                            table: "store_members".into(),
                            query: TableQuery::new(),
                        },
                    )
                    .unwrap(),
                Some(StoreReadResult::TableRows(ref rows)) if rows.len() == 1
            ),
            "{name}: store_members contains only pre-seeded owner"
        );

        // Unscoped handle ensures canonical store_members (no scope_id column), seeds alice,
        // and verifies DDL-free try_table_* and default-scoped store_members reads stay intact.
        hooked.ensure_table_spec(&sm_spec).unwrap();
        hooked
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:alice".into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text("human:alice".into())),
                        ("role".into(), SqlVal::Text("owner".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                        ("joined_at_ms".into(), SqlVal::Int(1)),
                        ("updated_at_ms".into(), SqlVal::Int(1)),
                    ]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
            .unwrap();
        let def_tok = hooked
            .mint_scope_token(
                &sec,
                "human:alice",
                scopes(&[DEFAULT_SCOPE_ID]),
                scopes(&[DEFAULT_SCOPE_ID]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let def_view = hooked.clone().with_scope_token(&sec, &def_tok).unwrap();
        raw_counter.reset();
        let got = def_view
            .try_table_get::<TestStoreMemberRec>("human:alice")
            .unwrap()
            .expect("default-scoped try_table_get reads alice on canonical store_members");
        assert_eq!(got.role, "owner");
        let rows = def_view
            .read(StoreRead::TableQuery {
                table: "store_members".into(),
                query: TableQuery::new(),
            })
            .unwrap();
        assert!(matches!(rows, StoreReadResult::TableRows(r) if r.len() == 1));
        assert_eq!(raw_counter.ensures(), 0);

        // Even after an unscoped handle adds a scope_id column and seeds scoped rows, scoped
        // writes fail and default-scoped reads of scope_id = "default" stay intact.
        hooked.ensure_table_spec(&sm_with_scope).unwrap();
        hooked
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    CommitOp::TablePut {
                        table: "store_members".into(),
                        pk: SqlVal::Text("human:alice".into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text("human:alice".into())),
                            ("role".into(), SqlVal::Text("owner".into())),
                            ("status".into(), SqlVal::Text("active".into())),
                            ("scope_id".into(), SqlVal::Text(DEFAULT_SCOPE_ID.into())),
                            ("joined_at_ms".into(), SqlVal::Int(1)),
                            ("updated_at_ms".into(), SqlVal::Int(1)),
                        ]),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    },
                    CommitOp::TablePut {
                        table: "store_members".into(),
                        pk: SqlVal::Text("human:carol".into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text("human:carol".into())),
                            ("role".into(), SqlVal::Text("member".into())),
                            ("status".into(), SqlVal::Text("active".into())),
                            ("scope_id".into(), SqlVal::Text("proj-a".into())),
                            ("joined_at_ms".into(), SqlVal::Int(1)),
                            ("updated_at_ms".into(), SqlVal::Int(1)),
                        ]),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    },
                ],
            )
            .unwrap();

        let head_before = hooked.head_seq().unwrap();
        for scope in ["proj-a", DEFAULT_SCOPE_ID] {
            let tok = hooked
                .mint_scope_token(
                    &sec,
                    "human:alice",
                    scopes(&[scope]),
                    scopes(&[scope]),
                    BASE_NOW_MS + TTL_MS,
                )
                .unwrap();
            for (mode, handle, counter) in modes {
                let view = handle.clone().with_scope_token(&sec, &tok).unwrap();
                for tbl in ["store_members", " STORE_MEMBERS "] {
                    let ops = [
                        (
                            "TablePut",
                            CommitOp::TablePut {
                                table: tbl.into(),
                                pk: SqlVal::Text("human:eve".into()),
                                values: BTreeMap::from([
                                    ("principal".into(), SqlVal::Text("human:eve".into())),
                                    ("role".into(), SqlVal::Text("owner".into())),
                                    ("status".into(), SqlVal::Text("active".into())),
                                    ("scope_id".into(), SqlVal::Text("proj-a".into())),
                                ]),
                                actor: OMITTED_ACTOR.into(),
                                silent: false,
                            },
                        ),
                        (
                            "TablePatch",
                            CommitOp::TablePatch {
                                table: tbl.into(),
                                pk: SqlVal::Text("human:carol".into()),
                                fields: BTreeMap::from([
                                    ("role".into(), SqlVal::Text("owner".into())),
                                    ("scope_id".into(), SqlVal::Text("proj-a".into())),
                                ]),
                                actor: OMITTED_ACTOR.into(),
                                silent: false,
                            },
                        ),
                        (
                            "TableDelete",
                            CommitOp::TableDelete {
                                table: tbl.into(),
                                pk: SqlVal::Text("human:carol".into()),
                                actor: OMITTED_ACTOR.into(),
                                silent: false,
                            },
                        ),
                    ];
                    for (op_name, op) in ops {
                        counter.reset();
                        let err = view.commit_as(&alice, &[], &[op]).expect_err(&format!(
                            "{name}/{scope}/{mode}/{tbl:?}/{op_name}"
                        ));
                        assert_eq!(err, want, "{name}/{scope}/{mode}/{tbl:?}/{op_name}");
                        assert_eq!(counter.commits(), 0);
                    }
                }
                // Precedence on padded table name as well (actor mismatch & expiry).
                let padded_del = CommitOp::TableDelete {
                    table: " STORE_MEMBERS ".into(),
                    pk: SqlVal::Text("human:carol".into()),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                };
                assert_eq!(
                    view.commit_as(&bob, &[], std::slice::from_ref(&padded_del))
                        .unwrap_err(),
                    CommitError::from(ScopeError::ActorMismatch {
                        token_actor: "human:alice".into(),
                        caller: "human:bob".into(),
                    }),
                    "{name}/{scope}/{mode}: actor mismatch on padded store_members"
                );
                now.store(BASE_NOW_MS + TTL_MS + 1, Ordering::SeqCst);
                assert_eq!(
                    view.commit_as(&alice, &[], std::slice::from_ref(&padded_del))
                        .unwrap_err(),
                    CommitError::from(ScopeError::Expired {
                        expires_at_ms: BASE_NOW_MS + TTL_MS,
                        now_ms: BASE_NOW_MS + TTL_MS + 1,
                    }),
                    "{name}/{scope}/{mode}: expiry on padded store_members"
                );
                now.store(BASE_NOW_MS, Ordering::SeqCst);
            }
        }
        assert_eq!(hooked.head_seq().unwrap(), head_before, "{name}: 0 writes");

        // DDL-free try_table_* and default-scoped store_members reads remain unchanged.
        let def_tok = hooked
            .mint_scope_token(
                &sec,
                "human:alice",
                scopes(&[DEFAULT_SCOPE_ID]),
                scopes(&[DEFAULT_SCOPE_ID]),
                BASE_NOW_MS + TTL_MS,
            )
            .unwrap();
        let def_view = hooked.clone().with_scope_token(&sec, &def_tok).unwrap();
        raw_counter.reset();
        let got = def_view
            .try_table_get::<TestStoreMemberRec>("human:alice")
            .unwrap()
            .expect("default-scoped try_table_get reads alice");
        assert_eq!(got.role, "owner");
        assert_eq!(raw_counter.ensures(), 0);
        let rows = def_view
            .read(StoreRead::TableQuery {
                table: "store_members".into(),
                query: TableQuery::new(),
            })
            .unwrap();
        assert!(matches!(rows, StoreReadResult::TableRows(r) if r.len() == 1));
    }
}

#[test]
fn empty_roster_multi_user_scoped_scope_policy_owner_checks() {
    use impromptu_store::PERMISSION_DENIED_PREFIX;

    for empty_table in [false, true] {
        for (name, base_store, _) in make_stores() {
            let sec = secret_a();
            let owner = Caller::human("owner").unwrap();
            let owner_upper = Caller::raw("human:OWNER");
            let alice = Caller::human("alice").unwrap();
            let bob = Caller::human("bob").unwrap();
            let gary = Caller::human("gary").unwrap();
            let gina = Caller::human("gina").unwrap();
            let dana = Caller::human("dana").unwrap();

            let proxy = Arc::new(CountingProxyBackend::new(
                Arc::clone(base_store.backend()),
                false,
            ));
            let store = Store::from_backend(Arc::clone(&proxy) as Arc<dyn StoreBackend>);
            let remote_proxy =
                Arc::new(CountingProxyBackend::new(store.as_hooked_backend(), true));
            let remote =
                Store::from_backend_unhooked(Arc::clone(&remote_proxy) as Arc<dyn StoreBackend>);

            base_store.backend().commit(&[], &[CommitOp::TableDelete { table: "store_members".into(), pk: SqlVal::Text("human:alice".into()), actor: "store".into(), silent: false }]).unwrap();
            // ADR 0001: unrostered human:owner fails closed on scoped policy:scope:* writes.
            store.create_scope(&Caller::store(), "su-scope", "human:owner").unwrap();
            let su_tok = store
                .mint_scope_token(
                    &sec,
                    "human:owner",
                    scopes(&["su-scope"]),
                    scopes(&["su-scope"]),
                    BASE_NOW_MS + TTL_MS,
                )
                .unwrap();
            assert!(store
                .clone()
                .with_scope_token(&sec, &su_tok)
                .unwrap()
                .put_scope_policy(&owner, "su-scope", "pkg", json!({ "su": true }))
                .is_err());

            // Seed actor nodes and scopes owned by human:owner, human:OWNER, guest, member, untagged.
            for (id, tags) in [
                ("human:owner", vec!["role:owner"]),
                ("human:OWNER", vec!["role:owner"]),
                ("human:alice", vec!["role:owner"]),
                ("human:bob", vec!["role:member"]),
                ("human:gary", vec!["role:guest"]),
                ("human:gina", vec![" Role:Guest "]),
                ("human:dana", vec!["note"]),
            ] {
                store
                    .node_put(&Caller::store(), put_req(id, &tags, json!({})))
                    .unwrap();
            }
            // Also inject an unnormalized mixed-case/padded tag directly on read for human:gina.
            proxy.set_raw_tags("human:gina", vec!["  RoLe:GuEsT \t".into()]);

            store.create_scope(&Caller::store(), "own-a", "human:owner").unwrap();
            store.create_scope(&Caller::store(), "own-u", "human:OWNER").unwrap();
            store.create_scope(&Caller::store(), "guest-a", "human:gary").unwrap();
            store.create_scope(&Caller::store(), "guest-b", "human:gina").unwrap();
            store.create_scope(&Caller::store(), "bob-a", "human:bob").unwrap();
            store.create_scope(&Caller::store(), "dana-a", "human:dana").unwrap();
            store.create_scope(&Caller::store(), "alice-a", "human:alice").unwrap();

            if empty_table {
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
            }

            // HUMAN:OWNER cannot even be minted as a canonical ScopeToken actor.
            assert!(matches!(
                store.mint_scope_token(
                    &sec,
                    "HUMAN:OWNER",
                    scopes(&["own-a"]),
                    scopes(&["own-a"]),
                    BASE_NOW_MS + TTL_MS,
                ),
                Err(ScopeError::InvalidClaims(_))
            ));

            // human:owner and human:OWNER fail both with desc.is_some() and desc.is_none(),
            // including before forwarding on remote_rpc (where prepare_commit_caller_and_ops is
            // skipped, exercising check_human_scope_owner_sync directly).
            for (who, caller, scope_with_desc) in [
                ("human:OWNER", &owner_upper, "own-u"),
            ] {
                for scope in [scope_with_desc, "no-desc-owner"] {
                    let tok = store
                        .mint_scope_token(
                            &sec,
                            who,
                            scopes(&[scope]),
                            scopes(&[scope]),
                            BASE_NOW_MS + TTL_MS,
                        )
                        .unwrap();
                    for (mode, handle, counter) in [
                        ("hooked", &store, proxy.as_ref()),
                        ("remote_rpc", &remote, remote_proxy.as_ref()),
                    ] {
                        let view = handle.clone().with_scope_token(&sec, &tok).unwrap();
                        counter.reset();
                        let err = view
                            .put_scope_policy(caller, scope, "pkg", json!({ "x": 1 }))
                            .expect_err(&format!(
                                "{name}/empty={empty_table}/{mode}/{who}/{scope}"
                            ));
                        match err {
                            CommitError::PermissionDenied(ref msg) => {
                                assert!(msg.starts_with(PERMISSION_DENIED_PREFIX), "{msg}");
                                if mode == "remote_rpc" {
                                    assert!(
                                        msg.contains("cannot modify"),
                                        "{name}/empty={empty_table}/{who}/{scope}: {msg}"
                                    );
                                }
                            }
                            other => panic!("{name}/{mode}/{who}/{scope}: {other:?}"),
                        }
                        assert_eq!(counter.commits(), 0, "{name}/{mode}/{who}/{scope}");
                    }
                }
            }

            // role:guest-tagged desc.owner (normalized and raw mixed-case/padded) fails with
            // OwnerRequired for both desc.is_some() and desc.is_none() (incl. child scope).
            for (who, caller, scope_with_desc, child_scope) in [
                ("human:gary", &gary, "guest-a", "guest-a/sub"),
                ("human:gina", &gina, "guest-b", "guest-b/sub"),
            ] {
                for scope in [scope_with_desc, child_scope] {
                    let tok = store
                        .mint_scope_token(
                            &sec,
                            who,
                            scopes(&[scope]),
                            scopes(&[scope]),
                            BASE_NOW_MS + TTL_MS,
                        )
                        .unwrap();
                    for (mode, handle, counter) in [
                        ("hooked", &store, proxy.as_ref()),
                        ("remote_rpc", &remote, remote_proxy.as_ref()),
                    ] {
                        let view = handle.clone().with_scope_token(&sec, &tok).unwrap();
                        counter.reset();
                        let err = view
                            .put_scope_policy(caller, scope, "pkg", json!({ "x": 1 }))
                            .expect_err(&format!(
                                "{name}/empty={empty_table}/{mode}/{who}/{scope}"
                            ));
                        assert!(
                            matches!(&err, CommitError::PermissionDenied(m) if m.starts_with(PERMISSION_DENIED_PREFIX) && m.contains("cannot modify")),
                            "{name}/empty={empty_table}/{mode}/{who}/{scope}: {err:?}"
                        );
                        assert_eq!(counter.commits(), 0, "{name}/{mode}/{who}/{scope}");
                    }
                }
            }

            // Active role:owner human:alice (desc and no-desc), role:member human:bob, and
            // untagged human:dana desc.owner succeed.
            for (who, caller, scope) in [
                ("human:alice", &alice, "alice-a"),
                ("human:alice", &alice, "alice-new"),
                ("human:bob", &bob, "bob-a"),
                ("human:dana", &dana, "dana-a"),
            ] {
                let tok = store
                    .mint_scope_token(
                        &sec,
                        who,
                        scopes(&[scope]),
                        scopes(&[scope]),
                        BASE_NOW_MS + TTL_MS,
                    )
                    .unwrap();
                store
                    .clone()
                    .with_scope_token(&sec, &tok)
                    .unwrap()
                    .put_scope_policy(caller, scope, "pkg", json!({ "ok": true }))
                    .unwrap_or_else(|e| {
                        panic!("{name}/empty={empty_table}/{who}/{scope} should succeed: {e:?}")
                    });
            }

            // Populated store_members: active Member desc.owner with stale role:guest tag follows
            // store_members and succeeds.
            if !empty_table {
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
            }
            store
                .commit_as(
                    &Caller::store(),
                    &[],
                    &[CommitOp::TablePut {
                        table: "store_members".into(),
                        pk: SqlVal::Text("human:gary".into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text("human:gary".into())),
                            ("role".into(), SqlVal::Text("member".into())),
                            ("status".into(), SqlVal::Text("active".into())),
                            ("joined_at_ms".into(), SqlVal::Int(1)),
                            ("updated_at_ms".into(), SqlVal::Int(1)),
                        ]),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    }],
                )
                .unwrap();
            let gary_tok = store
                .mint_scope_token(
                    &sec,
                    "human:gary",
                    scopes(&["guest-a"]),
                    scopes(&["guest-a"]),
                    BASE_NOW_MS + TTL_MS,
                )
                .unwrap();
            store
                .clone()
                .with_scope_token(&sec, &gary_tok)
                .unwrap()
                .put_scope_policy(&gary, "guest-a", "pkg", json!({ "member": true }))
                .expect("active Member in store_members overrides stale role:guest node tag");
        }
    }
}

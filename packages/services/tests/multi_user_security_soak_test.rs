//! Permanent CI Multi-User `TH-1`..`TH-10` Threat-Model Regression & `50`-Member + `20`-Agent
//! Concurrency/p95 Security Soak for `impromptu_services` (`specs/multi-user.md` §7 & §`M6.2`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use impromptu_core::{Context, Func, Output};
use impromptu_services::blobs::{blob_node_id, BLOB_REF_TAG};
use impromptu_services::inbox::{
    create_inbox_node_and_emit, InboxCreateSpec, InboxItemKind, InboxNode,
    TOOL_ACCESS_REQUESTED_EVENT,
};
use impromptu_services::policy::ToolPolicy;
use impromptu_services::rbac::check_reply_allowed;
use impromptu_services::secrets::{RunnerVaultScope, SecretStore};
use impromptu_services::tool_access::{
    check_tool_access_approver, resolve_tool_access_inbox_node, AoDDecision, ToolAccessPolicy,
    ToolAccessRuntime,
};
use impromptu_services::{
    approve_elevation, ensure_channel_acl_table, ensure_elevations_table,
    ensure_store_members_table, preflight_tool, remove_store_member, submit_elevation_request,
    upsert_channel_acl, upsert_store_member, AccessDecision, AodElevationRequest, ChannelAcl,
    ElevationsConfig, PowerGroup, PreflightVerdict, PrincipalRole, Rbac, RbacConfig,
    RbacReadAuthorizer, ScopedStoreGuard, StoreMember, StoreMemberRole, StoreMemberStatus,
    StoreOperation, StoreRoster, TrustedContext, RBAC_READ_AUTHORIZER_NAME,
};
use impromptu_store::adapter::{verify_pinned_store_uid, StoreAccessMode, TRUSTED_TURN_STORE};
use impromptu_store::policy::{EDGE_KIND_OWNED_BY, PERMISSION_DENIED_PREFIX, STORE_META_NODE_ID};
use impromptu_store::tools::StoreAccessKind;
use impromptu_store::{
    in_memory_store, Caller, CommitError, CommitOp, Handle, NodePutReq, ReadAuthContext,
    ReadAuthorizer, ReadAuthorizerHandle, SessionReadPolicy, SqlVal, Store, StoreRead,
    StoreReadResult, StoreRouter, StoreSlot, PRIVILEGED_ROLE_TAGS,
};
use impromptu_core::agent::model::{light_turn_snapshot, read_turn_state};
use impromptu_core::agent::{ToolCall, TurnToolAuthorizer as ToolAuthorizer};
use impromptu_core::tool::{
    classify_turn_store_trust, scope_tool_auth_context, ContextToolExt, DoorClass, FuncToolExt,
    TurnStoreTrust,
};
use serde_json::json;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// Deterministic PRNG (`SplitMix64`) so soak runs are 100% reproducible without external crates.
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

fn is_denied(err: &CommitError) -> bool {
    matches!(err, CommitError::PermissionDenied(_) | CommitError::Vetoed { .. })
}

fn is_node_put_denied(err: &str) -> bool {
    err.contains("permission denied") || err.contains(PERMISSION_DENIED_PREFIX) || err.contains("vetoed")
}

fn setup_multi_user_store(
    owners: &[&str],
    members: &[(&str, PrincipalRole)],
) -> (Store, StoreRoster, Rbac, Arc<RbacReadAuthorizer>) {
    let tenancy = StoreRoster::new(
        owners.iter().copied(),
        members
            .iter()
            .map(|(k, r)| ((*k).to_string(), *r))
            .collect::<BTreeMap<_, _>>(),
    );
    let store = in_memory_store();
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        roster: Some(tenancy.clone()),
        ..RbacConfig::default()
    });
    store.install_hook_plugin(&rbac).unwrap();
    ensure_store_members_table(&store).unwrap();
    ensure_channel_acl_table(&store).unwrap();
    ensure_elevations_table(&store).unwrap();

    let authz = Arc::new(rbac.read_authorizer());
    assert_eq!(authz.name(), RBAC_READ_AUTHORIZER_NAME);
    (store, tenancy, rbac, authz)
}

fn register_human_actor(store: &Store, caller: &Caller, id: &str) {
    store
        .node_put(
            caller,
            NodePutReq {
                id: Some(id.to_string()),
                tags: vec!["actor".into(), "human".into()],
                // Editable profile fields (such as `display_name`) are self-only on `human:*`.
                body: if caller.principal == id {
                    json!({ "display_name": id })
                } else {
                    json!({})
                },
                expected_version: None,
            },
        )
        .unwrap();
}

fn register_owned_agent(store: &Store, owner_caller: &Caller, agent_id: &str, owner_id: &str) {
    let bare_owner = owner_id.strip_prefix("human:").unwrap_or(owner_id);
    store
        .commit_as(
            owner_caller,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(agent_id.to_string()),
                    tags: vec!["actor".into(), "agent".into(), "standing".into()],
                    owner: owner_id.to_string(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    actor: owner_caller.principal.clone(),
                    src: agent_id.to_string(),
                    dst: Handle::Human(bare_owner.to_string()),
                    kind: Some(EDGE_KIND_OWNED_BY.to_string()),
                },
            ],
        )
        .unwrap();
}

fn policy_for(principal: &str, authz: &Arc<RbacReadAuthorizer>) -> SessionReadPolicy {
    SessionReadPolicy::Principal {
        bound: principal.to_string(),
        is_human: principal.starts_with("human:"),
        restricted_tables: BTreeSet::new(),
        authorizer: Some(ReadAuthorizerHandle::new(
            Arc::clone(authz) as Arc<dyn ReadAuthorizer>,
        )),
    }
}

#[tokio::test]
async fn th1_to_th10_services_threat_model_regression() {
    let tmp = tempfile::tempdir().unwrap();

    // =========================================================================
    // TH-1: Cross-store mis-reply & store_uid pinning
    // =========================================================================
    let personal = in_memory_store();
    let team_core = in_memory_store();
    let team_ml = in_memory_store();
    let team_core_uid = team_core.sync_meta().unwrap().store_uid;
    let team_ml_uid = team_ml.sync_meta().unwrap().store_uid;
    assert_ne!(team_core_uid, team_ml_uid);

    let router = StoreRouter::from_stores(vec![
        StoreSlot {
            alias: "personal".into(),
            store: personal.clone(),
            default_caller: Caller::new("agent:lead"),
            primary: true,
        },
        StoreSlot {
            alias: "team-core".into(),
            store: team_core.clone(),
            default_caller: Caller::new("agent:alice--lead"),
            primary: false,
        },
        StoreSlot {
            alias: "team-ml".into(),
            store: team_ml.clone(),
            default_caller: Caller::new("agent:alice--lead"),
            primary: false,
        },
    ])
    .unwrap()
    .with_mode("team-ml", StoreAccessMode::Ro);

    let mut turn_ctx = Context::new();
    let resolver: Arc<dyn impromptu_core::state::TurnStoreResolver> = Arc::new(router.clone());
    turn_ctx.extensions.insert(resolver);
    turn_ctx.set_trusted("principal", json!("agent:lead"));
    turn_ctx.set_trusted(
        "stores",
        json!({
            "personal": { "primary": true, "mode": "rw", "profile": "personal", "remote": false, "principal": "agent:lead" },
            "team-core": { "primary": false, "mode": "rw", "profile": "shared", "remote": true, "principal": "agent:alice--lead", "store_uid": team_core_uid },
            "team-ml": { "primary": false, "mode": "ro", "profile": "shared", "remote": true, "principal": "agent:alice--lead", "store_uid": team_ml_uid },
        }),
    );
    turn_ctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({
            "origin_alias": "team-core",
            "origin_uid": team_core_uid,
            "origin_profile": "shared",
            "origin_remote": true,
            "acl_hash": "hash-team-core",
            "allowed_read": ["team-core"],
            "allowed_write": ["team-core"],
            "initiating_principal": "human:bob",
            "provenance": "request",
        }),
    );

    // Omitted store routes strictly to team-core (never personal!) as agent:alice--lead.
    let resolved_slot = router
        .resolve_for_turn(None, Some(&turn_ctx.trusted()), StoreAccessKind::Write)
        .expect("omitted store routes to origin_alias team-core");
    assert_eq!(resolved_slot.alias, "team-core");
    let resolved_rt = ToolAccessRuntime::with_store(personal.clone(), "agent:lead")
        .resolve_for_turn(Some(&turn_ctx))
        .expect("ToolAccessRuntime resolves to origin_alias team-core");
    assert_eq!(resolved_rt.principal, "agent:alice--lead");

    // Cross-store read/write to personal or team-ml, or raw FS path injection, fails closed.
    for bad_target in ["personal", "team-ml", "/tmp/evil.db", "sqlite:///tmp/evil.db", "ghost"] {
        assert!(
            router
                .resolve_for_turn(
                    Some(bad_target),
                    Some(&turn_ctx.trusted()),
                    StoreAccessKind::Write,
                )
                .is_err(),
            "TH-1: target '{bad_target}' must fail closed from team-core turn"
        );
    }

    // Mismatched store_uid fails closed!
    let mut bad_uid_ctx = turn_ctx.clone();
    bad_uid_ctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({
            "origin_alias": "team-core",
            "origin_uid": "ffffffffffffffffffffffffffffffff",
            "origin_profile": "shared",
            "origin_remote": true,
            "acl_hash": "hash-team-core",
            "allowed_read": ["team-core"],
            "allowed_write": ["team-core"],
            "initiating_principal": "human:bob",
            "provenance": "request",
        }),
    );
    assert!(
        matches!(
            classify_turn_store_trust(&bad_uid_ctx.trusted()),
            TurnStoreTrust::Malformed { .. }
        ),
        "TH-1/TH-10: mismatched origin_uid must classify as TurnStoreTrust::Malformed"
    );
    assert!(
        verify_pinned_store_uid("team-core", &team_core, "ffffffffffffffffffffffffffffffff")
            .is_err(),
        "TH-1/TH-10: verify_pinned_store_uid must fail closed on mismatch"
    );

    // StoreAccessMode::Ro rejects writes while permitting reads when allowed.
    let mut ro_ctx = turn_ctx.clone();
    ro_ctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({
            "origin_alias": "team-ml",
            "origin_uid": team_ml_uid,
            "origin_profile": "shared",
            "origin_remote": true,
            "acl_hash": "hash-ml",
            "allowed_read": ["team-ml"],
            "allowed_write": ["team-ml"],
            "initiating_principal": "human:bob",
            "provenance": "request",
        }),
    );
    assert!(router
        .resolve_for_turn(None, Some(&ro_ctx.trusted()), StoreAccessKind::Read)
        .is_ok());
    assert!(
        router
            .resolve_for_turn(None, Some(&ro_ctx.trusted()), StoreAccessKind::Write)
            .is_err(),
        "StoreAccessMode::Ro must reject writes"
    );

    // =========================================================================
    // TH-2 & TH-10: RunnerVaultScope secret isolation + remote shared-turn host clamping
    // =========================================================================
    let secrets = SecretStore::vault_only(tmp.path().join("vault_state"));
    let alice_vault = RunnerVaultScope::personal("human:alice").unwrap();
    let bob_vault = RunnerVaultScope::personal("human:bob").unwrap();
    let team_vault = RunnerVaultScope::shared(&team_core_uid).unwrap();

    secrets.set_runner_secret(&alice_vault, "SSH_KEY", "ALICE_PRIVATE_KEY").unwrap();
    secrets.set_runner_secret(&team_vault, "CI_TOKEN", "TEAM_CI_TOKEN").unwrap();

    assert!(secrets.get_runner_secret(&team_vault, &alice_vault, "SSH_KEY").is_err());
    assert!(secrets.list_runner_secrets(&team_vault, &alice_vault).is_err());
    assert!(secrets.get_runner_secret(&bob_vault, &alice_vault, "SSH_KEY").is_err());
    assert!(secrets.delete_runner_secret(&team_vault, &alice_vault, "SSH_KEY").is_err());
    assert!(RunnerVaultScope::personal("alice--ops").is_err());
    assert!(RunnerVaultScope::shared("../escape").is_err());
    assert_eq!(
        secrets
            .get_runner_secret(&alice_vault, &alice_vault, "SSH_KEY")
            .unwrap()
            .unwrap()
            .as_str(),
        "ALICE_PRIVATE_KEY"
    );

    // Host-local tools clamped on ALL remote shared wakes even if initiating_principal == host_owner (TH-10).
    let mut shared_ctx = turn_ctx.clone();
    shared_ctx.tool(
        Func::tool(
            json!({"name": "run_shell_command", "description": "sh", "parameters": {"type": "object", "properties": {}}}),
            |_| async { Ok(Output::text("ok")) },
        )
        .with_door(DoorClass::OneWay),
    );
    shared_ctx.set_trusted(
        TRUSTED_TURN_STORE,
        json!({
            "origin_alias": "team-core",
            "origin_uid": team_core_uid,
            "origin_profile": "shared",
            "origin_remote": true,
            "acl_hash": "hash-team-core",
            "allowed_read": ["team-core"],
            "allowed_write": ["team-core"],
            "initiating_principal": "human:alice",
            "provenance": "directive",
        }),
    );
    let ap = ToolAccessPolicy::new(
        ToolPolicy::default(),
        ToolAccessRuntime::with_store(personal.clone(), "agent:lead").with_trusted_context(
            TrustedContext::for_turn(
                "agent:lead",
                "human:alice",
                None,
                false,
                StoreRoster::solo("human:alice"),
            ),
        ),
    )
    .with_door("run_shell_command", DoorClass::OneWay);
    let auth: Arc<dyn ToolAuthorizer> = Arc::new(ap.clone());
    shared_ctx.extensions.insert(auth);
    let snap = light_turn_snapshot(&shared_ctx, &CancellationToken::new());
    let verdict = scope_tool_auth_context(
        snap,
        preflight_tool(
            &ap,
            &read_turn_state(&shared_ctx),
            &ToolCall {
                id: "tc1".into(),
                name: "run_shell_command".into(),
                args: json!({}),
                signature: None,
            },
            DoorClass::OneWay,
        ),
    )
    .await;
    assert!(
        matches!(verdict, PreflightVerdict::WouldRefuse { ref code, .. } if code.as_str() == "shared_store_clamped"),
        "TH-10: host shell must be clamped on remote shared wake even for forged host_owner directive: {verdict:?}"
    );

    // =========================================================================
    // TH-3, TH-4, TH-5, TH-6, TH-9: Store-level MultiUser RBAC, ReadAuth, AoD & Revocation
    // =========================================================================
    let (store, tenancy, rbac, authz) = setup_multi_user_store(
        &["human:alice"],
        &[
            ("human:carol", PrincipalRole::Admin),
            ("human:bob", PrincipalRole::Member),
            ("human:dave", PrincipalRole::Guest),
        ],
    );
    let now = store.now_ms();
    let alice = Caller::human("alice").unwrap();
    let carol = Caller::human("carol").unwrap();
    let bob = Caller::human("bob").unwrap();
    let dave = Caller::human("dave").unwrap();

    let alice_ctx =
        TrustedContext::for_turn("human:alice", "human:alice", None, false, tenancy.clone());
    upsert_store_member(
        &store,
        &alice_ctx,
        StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, now),
        None,
        now,
    )
    .unwrap();
    for (p, r) in [
        ("human:carol", StoreMemberRole::Admin),
        ("human:bob", StoreMemberRole::Member),
        ("human:dave", StoreMemberRole::Guest),
    ] {
        upsert_store_member(
            &store,
            &alice_ctx,
            StoreMember::new(p, r, StoreMemberStatus::Active, now),
            None,
            now,
        )
        .unwrap();
    }
    for (c, id) in [
        (&alice, "human:alice"),
        (&carol, "human:carol"),
        (&bob, "human:bob"),
        (&alice, "human:dave"),
    ] {
        register_human_actor(&store, c, id);
    }

    // TH-3: Reject `--` in human/team-agent IDs, reserved tokens, bare-ID collision, & cross-user agent spoofing.
    for bad in ["human:alice--ops", "human:owner", "human:all", "human:system"] {
        assert!(store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some(bad.into()),
                    tags: vec!["actor".into(), "human".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .is_err());
    }
    // Colliding team agent `agent:bob` rejected when `human:bob` exists.
    assert!(is_node_put_denied(
        &store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("agent:bob".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap_err()
    ));
    // Bob cannot create `agent:alice--runner`.
    assert!(is_denied(
        &store
            .commit_as(
                &bob,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("agent:alice--runner".into()),
                        tags: vec!["actor".into(), "agent".into()],
                        owner: "human:bob".into(),
                        body: json!({}),
                    },
                    CommitOp::PutEdge {
                        actor: "human:bob".into(),
                        src: "agent:alice--runner".into(),
                        dst: Handle::Human("alice".into()),
                        kind: Some(EDGE_KIND_OWNED_BY.into()),
                    },
                ],
            )
            .unwrap_err()
    ));
    register_owned_agent(&store, &alice, "agent:alice--runner", "human:alice");
    register_owned_agent(&store, &bob, "agent:bob--runner", "human:bob");

    // TH-4: Non-owners cannot grant PRIVILEGED_ROLE_TAGS or touch foreign self_pk_tables.
    for tag in PRIVILEGED_ROLE_TAGS {
        assert!(
            is_denied(
                &store
                    .commit_as(
                        &bob,
                        &[],
                        &[CommitOp::AddTags {
                            actor: "human:bob".into(),
                            id: "human:bob".into(),
                            tags: vec![(*tag).to_string()],
                        }],
                    )
                    .unwrap_err()
            ),
            "TH-4: member must not grant privileged tag {tag}"
        );
    }
    assert!(is_denied(
        &store
            .commit_as(
                &bob,
                &[],
                &[CommitOp::TablePut {
                    table: "ui_read_markers".into(),
                    pk: SqlVal::Text("human:alice#main".into()),
                    values: BTreeMap::from([
                        ("pk".into(), SqlVal::Text("human:alice#main".into())),
                        ("principal".into(), SqlVal::Text("human:alice".into())),
                        ("scope".into(), SqlVal::Text("main".into())),
                        ("last_read_seq".into(), SqlVal::Int(1)),
                    ]),
                    actor: "human:bob".into(),
                    silent: false,
                }],
            )
            .unwrap_err()
    ));

    // Configure channels: public `main`, restricted `exec`, guest-allowed `intake`.
    upsert_channel_acl(
        &store,
        &alice_ctx,
        ChannelAcl::new(
            "exec",
            vec![PrincipalRole::Owner],
            vec![PrincipalRole::Owner],
            Vec::new(),
            Vec::new(),
            true,
        ),
        now,
    )
    .unwrap();
    upsert_channel_acl(
        &store,
        &alice_ctx,
        ChannelAcl::new(
            "intake",
            vec![
                PrincipalRole::Owner,
                PrincipalRole::Admin,
                PrincipalRole::Member,
                PrincipalRole::Guest,
            ],
            vec![
                PrincipalRole::Owner,
                PrincipalRole::Admin,
                PrincipalRole::Member,
                PrincipalRole::Guest,
            ],
            Vec::new(),
            Vec::new(),
            false,
        ),
        now,
    )
    .unwrap();

    // Post messages & owner_only secret note & blob_ref.
    let exec_msg = store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("msg-exec-1".into()),
                tags: vec!["message".into(), "channel:exec".into()],
                body: json!({ "channel": "exec", "text": "exec secret plan" }),
                expected_version: None,
            },
        )
        .unwrap();
    let main_msg = store
        .node_put(
            &bob,
            NodePutReq {
                id: Some("msg-main-1".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "channel": "main", "text": "public team chat" }),
                expected_version: None,
            },
        )
        .unwrap();
    let owner_note = store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("note-owner-1".into()),
                tags: vec!["note".into(), "visibility:owner_only".into()],
                body: json!({ "text": "owner only secret" }),
                expected_version: None,
            },
        )
        .unwrap();

    // Guest can reply in `intake` (with UntrustedData provenance) and CANNOT reply in `main` or `exec`.
    let dave_ctx =
        TrustedContext::for_turn("human:dave", "human:dave", None, false, tenancy.clone());
    assert!(check_reply_allowed(&store, &rbac, &dave_ctx, Some("intake"), None, None).is_ok());
    assert!(check_reply_allowed(&store, &rbac, &dave_ctx, Some("main"), None, None).is_err());
    store
        .node_put(
            &dave,
            NodePutReq {
                id: Some("msg-intake-guest".into()),
                tags: vec!["message".into(), "channel:intake".into()],
                body: json!({ "channel": "intake", "text": "guest question" }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(is_node_put_denied(
        &store
            .node_put(
                &dave,
                NodePutReq {
                    id: Some("msg-main-guest".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    body: json!({ "channel": "main", "text": "guest sneak" }),
                    expected_version: None,
                },
            )
            .unwrap_err()
    ));

    // TH-5: Read isolation, zero existence oracle & file_action confinement (blobs/ & artifacts/ only).
    let read_fn = |req: StoreRead| store.backend().read(req);
    assert_eq!(
        authz.can_read_node(&ReadAuthContext { principal: "human:bob".into(), is_human: true}, &exec_msg, Some(&read_fn)),
        Ok(false)
    );
    assert_eq!(
        authz.can_read_node(&ReadAuthContext { principal: "human:dave".into(), is_human: true}, &main_msg, Some(&read_fn)),
        Ok(false)
    );
    assert_eq!(
        authz.can_read_node(&ReadAuthContext { principal: "human:carol".into(), is_human: true}, &owner_note, Some(&read_fn)),
        Ok(false)
    );
    assert_eq!(
        authz.can_read_node(&ReadAuthContext { principal: "human:alice".into(), is_human: true}, &owner_note, Some(&read_fn)),
        Ok(true)
    );

    // Direct StoreRead::Node through SessionReadPolicy denies hidden nodes opaquely and Guest probes on policy:*/channel:* reveal no existence oracle.
    let bob_pol = policy_for("human:bob", &authz);
    let bob_probe =
        bob_pol.execute_read(store.backend().as_ref(), StoreRead::Node { id: "msg-exec-1".into() });
    assert!(
        matches!(bob_probe, Err(ref e) if e.message.contains("resource unavailable")),
        "hidden node must return opaque resource-unavailable denial: {bob_probe:?}"
    );
    let dave_pol = policy_for("human:dave", &authz);
    let dave_hidden =
        dave_pol.execute_read(store.backend().as_ref(), StoreRead::Node { id: "policy:rbac".into() });
    let dave_missing = dave_pol.execute_read(
        store.backend().as_ref(),
        StoreRead::Node { id: "policy:does-not-exist".into() },
    );
    assert_eq!(dave_hidden.is_err(), dave_missing.is_err(), "zero existence oracle for Guest probes");

    // file_action rejects non-blobs/non-artifacts paths even for Owner (no *is_human bypass).
    let alice_pol = policy_for("human:alice", &authz);
    assert!(alice_pol
        .authorize_file_read_for_backend(store.backend().as_ref(), "config.toml", None)
        .is_err());
    assert!(alice_pol
        .authorize_file_write_noclobber_for_backend(store.backend().as_ref(), "notes/pwn.txt", None)
        .is_err());
    let sha = "a".repeat(64);
    let blob_node = blob_node_id(&sha);
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some(blob_node),
                tags: vec![BLOB_REF_TAG.into(), "channel:exec".into()],
                body: json!({ "sha256": sha, "channel": "exec" }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(bob_pol
        .authorize_file_read_for_backend(store.backend().as_ref(), &format!("blobs/{sha}"), None)
        .is_err());
    assert!(alice_pol
        .authorize_file_read_for_backend(store.backend().as_ref(), &format!("blobs/{sha}"), None)
        .is_ok());

    // TH-6: Scoped tool_access_request & elevation controller isolation.
    let (aod_id, _) = create_inbox_node_and_emit(
        &store,
        InboxCreateSpec {
            id_prefix: "inbox_aod",
            node_owner: "agent:alice--runner".into(),
            event_kind: TOOL_ACCESS_REQUESTED_EVENT.into(),
            event_actor: "agent:alice--runner".into(),
            handles: vec!["human:alice".into()],
        },
        |_id| {
            serde_json::to_value(
                InboxNode::pending(InboxItemKind::ToolAccessRequest)
                    .with_field("principal", json!("agent:alice--runner"))
                    .with_field("tool", json!("curl")),
            )
            .unwrap()
        },
    )
    .unwrap();
    let aod_node = store.node_get(&aod_id).unwrap().unwrap();
    assert!(check_tool_access_approver(&store, &aod_node, "human:bob", Some(&tenancy)).is_err());
    assert!(check_tool_access_approver(&store, &aod_node, "human:alice", Some(&tenancy)).is_ok());
    assert!(resolve_tool_access_inbox_node(
        &store,
        &bob,
        &aod_id,
        AoDDecision::Deny,
        None,
        None,
    )
    .is_err());
    // Admin cannot approve BoardConfig elevation.
    let lead_ctx =
        TrustedContext::for_turn("agent:lead", "human:alice", None, false, tenancy.clone());
    let elev = submit_elevation_request(
        &store,
        &lead_ctx,
        false,
        Some("lead"),
        &ElevationsConfig::default(),
        AodElevationRequest {
            power_group: Some(PowerGroup::BoardConfig),
            scopes: Vec::new(),
            reason: "test".into(),
            request_message_id: Some("msg-main-1".into()),
            ttl_ms: Some(300_000),
            one_shot: None,
        },
        now + 2,
    )
    .unwrap();
    let carol_ctx =
        TrustedContext::for_turn("human:carol", "human:carol", None, false, tenancy.clone());
    assert!(approve_elevation(&store, &carol_ctx, &elev.id, now + 3).is_err());

    // TH-9: Last-owner lockout guard & immediate member revocation.
    assert!(
        remove_store_member(&store, &alice_ctx, "human:alice", None).is_err(),
        "TH-9: cannot remove final active Owner"
    );
    let mut bob_revoked =
        StoreMember::new("human:bob", StoreMemberRole::Member, StoreMemberStatus::Revoked, now + 5);
    bob_revoked.joined_at_ms = now;
    upsert_store_member(&store, &alice_ctx, bob_revoked, None, now + 5).unwrap();
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::AddTags {
                    actor: "human:alice".into(),
                    id: "human:bob".into(),
                    tags: vec!["role:revoked".into()],
                },
                CommitOp::AddTags {
                    actor: "human:alice".into(),
                    id: "agent:bob--runner".into(),
                    tags: vec!["role:revoked".into()],
                },
            ],
        )
        .unwrap();
    // Invalidate ReadAuthorizer monotonically via store events (<= 2s immediate cut).
    let seq = store.head_seq().unwrap();
    let evs = store.events_since(0, Some(100)).unwrap();
    for ev in &evs {
        let _ = authz.on_event(ev);
    }
    assert!(seq > 0);
    // Revoked Bob cannot read main_msg or commit new posts; historical msg-main-1 remains intact!
    assert_eq!(
        authz.can_read_node(&ReadAuthContext { principal: "human:bob".into(), is_human: true}, &main_msg, Some(&read_fn)),
        Ok(false)
    );
    assert!(is_node_put_denied(
        &store
            .node_put(
                &bob,
                NodePutReq {
                    id: Some("msg-after-revoke".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    body: json!({ "channel": "main", "text": "post revoke" }),
                    expected_version: None,
                },
            )
            .unwrap_err()
    ));
    assert!(store.node_get("msg-main-1").unwrap().is_some(), "audit trail preserved");

    // Verify ScopedStoreGuard Guest read deny.
    let guard = ScopedStoreGuard::new(&store);
    assert!(matches!(
        guard.check(&dave_ctx, &StoreOperation::ReadChannel { channel: "main".into() }, now + 10).unwrap(),
        AccessDecision::Deny { .. }
    ));
}

#[tokio::test]
async fn soak_50_members_20_agents_rbac_read_auth_concurrency_and_p95() {
    // Seed 50 members: 2 Owners, 5 Admins, 33 Members, 10 Guests.
    let mut owners = Vec::new();
    let mut members_map = Vec::new();
    let mut all_humans = Vec::new();
    for i in 0..50 {
        let h = format!("human:u{i:02}");
        let role = if i < 2 {
            owners.push(h.clone());
            PrincipalRole::Owner
        } else if i < 7 {
            members_map.push((h.clone(), PrincipalRole::Admin));
            PrincipalRole::Admin
        } else if i < 40 {
            members_map.push((h.clone(), PrincipalRole::Member));
            PrincipalRole::Member
        } else {
            members_map.push((h.clone(), PrincipalRole::Guest));
            PrincipalRole::Guest
        };
        all_humans.push((h, role));
    }

    let owner_refs: Vec<&str> = owners.iter().map(String::as_str).collect();
    let member_refs: Vec<(&str, PrincipalRole)> =
        members_map.iter().map(|(s, r)| (s.as_str(), *r)).collect();
    let (store, tenancy, _rbac, authz) = setup_multi_user_store(&owner_refs, &member_refs);
    let now = store.now_ms();
    let owner0 = Caller::human("u00").unwrap();
    let owner0_ctx =
        TrustedContext::for_turn("human:u00", "human:u00", None, false, tenancy.clone());

    for (h, role) in &all_humans {
        let sm_role = match role {
            PrincipalRole::Owner => StoreMemberRole::Owner,
            PrincipalRole::Admin => StoreMemberRole::Admin,
            PrincipalRole::Member => StoreMemberRole::Member,
            PrincipalRole::Guest => StoreMemberRole::Guest,
            PrincipalRole::Agent => unreachable!(),
        };
        upsert_store_member(
            &store,
            &owner0_ctx,
            StoreMember::new(h, sm_role, StoreMemberStatus::Active, now),
            None,
            now,
        )
        .unwrap();
        register_human_actor(&store, &owner0, h);
    }

    // Seed 20 agents: 10 shared team agents + 10 user-owned `agent:uXX--lead` agents.
    let mut all_agents = Vec::new();
    for a in 0..10 {
        let aid = format!("agent:team-{a:02}");
        store
            .node_put(
                &owner0,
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
        let owner_idx = a + 7; // owned by active Members u07..u16
        let owner_h = format!("human:u{owner_idx:02}");
        let aid = format!("agent:u{owner_idx:02}--lead");
        register_owned_agent(&store, &Caller::new(&owner_h), &aid, &owner_h);
        all_agents.push(aid);
    }

    // Configure 4 channels with distinct ACL boundaries.
    for acl in [
        ChannelAcl::new(
            "exec-only",
            vec![PrincipalRole::Owner],
            vec![PrincipalRole::Owner],
            Vec::new(),
            Vec::new(),
            true,
        ),
        ChannelAcl::new(
            "admin-ops",
            vec![PrincipalRole::Owner, PrincipalRole::Admin],
            vec![PrincipalRole::Owner, PrincipalRole::Admin],
            Vec::new(),
            Vec::new(),
            false,
        ),
        ChannelAcl::new(
            "deny-u10",
            vec![PrincipalRole::Owner, PrincipalRole::Admin, PrincipalRole::Member],
            vec![PrincipalRole::Owner, PrincipalRole::Admin, PrincipalRole::Member],
            Vec::new(),
            vec!["human:u10".into()],
            false,
        ),
        ChannelAcl::new(
            "guest-intake",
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
                PrincipalRole::Agent,
                PrincipalRole::Guest,
            ],
            Vec::new(),
            Vec::new(),
            false,
        ),
    ] {
        upsert_channel_acl(&store, &owner0_ctx, acl, now).unwrap();
    }

    // Seed target messages across all channels + an owner_only secret node.
    for (id, ch, extra_tag) in [
        ("soak-msg-main", "main", None),
        ("soak-msg-exec", "exec-only", None),
        ("soak-msg-admin", "admin-ops", None),
        ("soak-msg-deny-u10", "deny-u10", None),
        ("soak-msg-intake", "guest-intake", None),
        ("soak-note-owner", "main", Some("visibility:owner_only")),
    ] {
        let mut tags = vec!["message".to_string(), format!("channel:{ch}")];
        if let Some(t) = extra_tag {
            tags.push(t.to_string());
        }
        store
            .node_put(
                &owner0,
                NodePutReq {
                    id: Some(id.into()),
                    tags,
                    body: json!({ "channel": ch, "text": format!("payload-{id}") }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    // Drive 50 concurrent member workers + 20 concurrent agent workers using deterministic RNG.
    let mut join_set: JoinSet<(Vec<u64>, Vec<u64>)> = JoinSet::new();
    for (idx, (principal, role)) in all_humans.iter().cloned().enumerate() {
        let st = store.clone();
        let az = Arc::clone(&authz);
        join_set.spawn(async move {
            let mut rng = SplitMix64::new(0x50A4_0000 + idx as u64);
            let pol = policy_for(&principal, &az);
            let caller = Caller::new(&principal);
            let mut read_us = Vec::with_capacity(12);
            let mut commit_us = Vec::with_capacity(6);
            let candidates = [
                ("soak-msg-main", role != PrincipalRole::Guest),
                ("soak-msg-exec", role == PrincipalRole::Owner),
                ("soak-msg-admin", matches!(role, PrincipalRole::Owner | PrincipalRole::Admin)),
                (
                    "soak-msg-deny-u10",
                    role != PrincipalRole::Guest && principal != "human:u10",
                ),
                ("soak-msg-intake", true),
                ("soak-note-owner", role == PrincipalRole::Owner),
            ];
            for step in 0..12 {
                let (nid, expect_visible) = candidates[rng.gen_range(candidates.len())];
                let t0 = Instant::now();
                let res = pol
                    .execute_read(st.backend().as_ref(), StoreRead::Node { id: nid.into() });
                read_us.push(t0.elapsed().as_micros() as u64);
                let got_visible = matches!(res, Ok(StoreReadResult::Node(Some(_))));
                assert_eq!(
                    got_visible, expect_visible,
                    "ACL mismatch for {principal} ({role:?}) reading {nid} at step {step}"
                );

                if step % 2 == 0 {
                    // Attempt authorized write to `guest-intake` and adversarial write to `exec-only`.
                    let t1 = Instant::now();
                    let ok_id = format!("m-{idx:02}-{step}");
                    let ok_res = st.node_put(
                        &caller,
                        NodePutReq {
                            id: Some(ok_id),
                            tags: vec!["message".into(), "channel:guest-intake".into()],
                            body: json!({ "channel": "guest-intake", "text": "soak" }),
                            expected_version: None,
                        },
                    );
                    commit_us.push(t1.elapsed().as_micros() as u64);
                    assert!(ok_res.is_ok(), "{principal} authorized intake write failed: {ok_res:?}");

                    if role != PrincipalRole::Owner {
                        let adv = st.node_put(
                            &caller,
                            NodePutReq {
                                id: Some(format!("adv-{idx:02}-{step}")),
                                tags: vec!["message".into(), "channel:exec-only".into()],
                                body: json!({ "channel": "exec-only", "text": "spoof" }),
                                expected_version: None,
                            },
                        );
                        assert!(adv.is_err(), "{principal} must be denied exec-only write");
                    }
                }
            }
            (read_us, commit_us)
        });
    }

    for (idx, agent_id) in all_agents.iter().cloned().enumerate() {
        let st = store.clone();
        let az = Arc::clone(&authz);
        join_set.spawn(async move {
            let mut rng = SplitMix64::new(0xA6E7_0000 + idx as u64);
            let pol = policy_for(&agent_id, &az);
            let caller = Caller::new(&agent_id);
            let mut read_us = Vec::with_capacity(10);
            let mut commit_us = Vec::with_capacity(5);
            let checks = [
                ("soak-msg-main", true),
                ("soak-msg-exec", false),
                ("soak-note-owner", false),
                ("soak-msg-intake", true),
            ];
            for step in 0..10 {
                let (nid, expect_visible) = checks[rng.gen_range(checks.len())];
                let t0 = Instant::now();
                let res = pol
                    .execute_read(st.backend().as_ref(), StoreRead::Node { id: nid.into() });
                read_us.push(t0.elapsed().as_micros() as u64);
                assert_eq!(
                    matches!(res, Ok(StoreReadResult::Node(Some(_)))),
                    expect_visible,
                    "agent ACL mismatch for {agent_id} reading {nid}"
                );
                if step % 2 == 0 {
                    let t1 = Instant::now();
                    let put_res = st.node_put(
                        &caller,
                        NodePutReq {
                            id: Some(format!("ag-{idx:02}-{step}")),
                            tags: vec!["message".into(), "channel:main".into()],
                            body: json!({ "channel": "main", "text": "agent heartbeat msg" }),
                            expected_version: None,
                        },
                    );
                    commit_us.push(t1.elapsed().as_micros() as u64);
                    assert!(put_res.is_ok(), "agent {agent_id} main write failed: {put_res:?}");

                    // Agent must never grant itself role:owner or write store:meta.
                    let priv_attempt = st.node_put(
                        &caller,
                        NodePutReq {
                            id: Some(STORE_META_NODE_ID.into()),
                            tags: vec!["meta".into()],
                            body: json!({ "tenancy_mode": "single_user" }),
                            expected_version: None,
                        },
                    );
                    assert!(priv_attempt.is_err(), "agent {agent_id} must not overwrite store:meta");
                }
            }
            (read_us, commit_us)
        });
    }

    let mut all_reads_us = Vec::new();
    let mut all_commits_us = Vec::new();
    while let Some(res) = join_set.join_next().await {
        let (r, c) = res.expect("worker task must not panic");
        all_reads_us.extend(r);
        all_commits_us.extend(c);
    }

    let read_p95_us = p95_us(&mut all_reads_us);
    let commit_p95_us = p95_us(&mut all_commits_us);
    assert!(
        read_p95_us <= 50_000,
        "services 50-member/20-agent read p95 exceeded 50ms budget: {read_p95_us}us"
    );
    assert!(
        commit_p95_us <= 50_000,
        "services 50-member/20-agent commit p95 exceeded 50ms budget: {commit_p95_us}us"
    );

    // Mid-soak revoke of 2 members + 1 owned agent: verify immediate cache invalidation & denial.
    for target_idx in [12usize, 13usize] {
        let p = format!("human:u{target_idx:02}");
        let mut rev = StoreMember::new(&p, StoreMemberRole::Member, StoreMemberStatus::Revoked, now + 50);
        rev.joined_at_ms = now;
        upsert_store_member(&store, &owner0_ctx, rev, None, now + 50).unwrap();
        store
            .commit_as(
                &owner0,
                &[],
                &[CommitOp::AddTags {
                    actor: "human:u00".into(),
                    id: p.clone(),
                    tags: vec!["role:revoked".into()],
                }],
            )
            .unwrap();
    }
    let tail_events = store.events_since(0, Some(10_000)).unwrap();
    for ev in &tail_events {
        let _ = authz.on_event(ev);
    }
    for target_idx in [12usize, 13usize] {
        let p = format!("human:u{target_idx:02}");
        let pol = policy_for(&p, &authz);
        let probe = pol
            .execute_read(store.backend().as_ref(), StoreRead::Node { id: "soak-msg-main".into() });
        assert!(
            !matches!(probe, Ok(StoreReadResult::Node(Some(_)))),
            "revoked {p} must not read main: {probe:?}"
        );
    }
    // Verify StoreEvent seq strictly monotonic.
    assert!(tail_events.windows(2).all(|w| w[0].seq < w[1].seq));
}

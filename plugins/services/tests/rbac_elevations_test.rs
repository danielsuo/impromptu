//! Behavioral tests for multi-tenant RBAC, instruction provenance, persisted channel ACLs,
//! `ScopedStoreGuard`, and audited time-boxed `Elevation` grants in `impromptu_services`.

use impromptu_turn::FuncToolExt;
use impromptu_core::{Func, Output};
use impromptu_turn::{DoorClass, TurnState as State, ToolCall};
use impromptu_services::RuntimeGrantQuery;
use impromptu_services::tool_access::{
    grant_tool_access, sync_tools_into_store, GrantToolAccessReq, ToolGrantEffect,
    ToolProjectionSpec,
};
use impromptu_services::{
    approve_elevation, drop_elevation, has_active_elevation, list_elevations, rbac_runtime_allow,
    request_elevation, sweep_expired_elevations, upsert_channel_acl, ChannelAcl, ElevationRequest,
    ElevationStatus, InstructionProvenance, PowerGroup, PrincipalRole, ScopedStoreGuard,
    StoreOperation, TenancyMode, TrustedContext, ELEVATION_APPROVED_EVENT, ELEVATION_DROPPED_EVENT,
    ELEVATION_EXPIRED_EVENT, ELEVATION_REQUESTED_EVENT, MAX_ELEVATION_TTL_MS,
};
use impromptu_store::{human_caller, store_caller};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn trusted_context_derives_provenance_and_blocks_owner_spoofing() {
    // 1. SingleUser mode: only owner gets Directive; all others downgrade to UntrustedData.
    let single = TenancyMode::single_user("alice");
    let owner_ctx = TrustedContext::for_turn("alice", "alice", Some("general".into()), false, single.clone());
    assert_eq!(owner_ctx.provenance(), InstructionProvenance::Directive);
    assert_eq!(owner_ctx.effective_role(), PrincipalRole::Owner);
    assert!(owner_ctx.is_owner_directive());

    // Even if acting_principal is "alice" (the owner!), an initiating non-owner or quoted
    // untrusted source MUST NOT grant Owner authority.
    let spoofed_single =
        TrustedContext::for_turn("alice", "mallory", Some("general".into()), false, single.clone());
    assert_eq!(spoofed_single.provenance(), InstructionProvenance::UntrustedData);
    assert_eq!(spoofed_single.effective_role(), PrincipalRole::Guest);
    assert!(!spoofed_single.is_owner_directive());
    assert!(!spoofed_single.has_owner_provenance());

    let quoted_owner =
        TrustedContext::for_turn("alice", "alice", Some("general".into()), true, single);
    assert_eq!(quoted_owner.provenance(), InstructionProvenance::UntrustedData);
    assert_eq!(quoted_owner.effective_role(), PrincipalRole::Guest);
    assert!(!quoted_owner.is_owner_directive());

    // 2. MultiUser mode: owner -> Directive; non-owner member -> Request; acting owner under
    //    member Request MUST clamp below Owner.
    let mut members = BTreeMap::new();
    members.insert("bob".into(), PrincipalRole::Member);
    members.insert("carol".into(), PrincipalRole::Admin);
    let multi = TenancyMode::multi_user(["alice"], members);

    let bob_req = TrustedContext::for_turn("bob", "bob", Some("eng".into()), false, multi.clone());
    assert_eq!(bob_req.provenance(), InstructionProvenance::Request);
    assert_eq!(bob_req.effective_role(), PrincipalRole::Member);
    assert!(!bob_req.is_owner_directive());

    let acting_owner_on_bob_req =
        TrustedContext::for_turn("alice", "bob", Some("eng".into()), false, multi.clone());
    assert_eq!(acting_owner_on_bob_req.provenance(), InstructionProvenance::Request);
    assert_eq!(acting_owner_on_bob_req.effective_role(), PrincipalRole::Member);
    assert!(!acting_owner_on_bob_req.is_owner_directive());
    assert!(!acting_owner_on_bob_req.has_owner_provenance());

    // Agent acting on owner directive keeps Agent least-privilege role with owner provenance.
    let worker_on_owner =
        TrustedContext::for_turn("agent:worker1", "alice", Some("eng".into()), false, multi);
    assert_eq!(worker_on_owner.provenance(), InstructionProvenance::Directive);
    assert_eq!(worker_on_owner.effective_role(), PrincipalRole::Agent);
    assert!(!worker_on_owner.is_owner_directive());
    assert!(worker_on_owner.has_owner_provenance());
}

#[test]
fn channel_acls_and_scoped_store_guard_enforce_deny_wins_and_owner_only_write() {
    let store = impromptu_store::in_memory_store();
    let now_ms = 1_750_000_000_000i64;
    let mut members = BTreeMap::new();
    members.insert("bob".into(), PrincipalRole::Member);
    members.insert("eve".into(), PrincipalRole::Member);
    let tenancy = TenancyMode::multi_user(["alice"], members);

    let alice = TrustedContext::for_turn("alice", "alice", Some("general".into()), false, tenancy.clone());
    let bob = TrustedContext::for_turn("bob", "bob", Some("general".into()), false, tenancy.clone());
    let eve = TrustedContext::for_turn("eve", "eve", Some("general".into()), false, tenancy.clone());
    let worker = TrustedContext::for_turn("agent:w1", "alice", Some("general".into()), false, tenancy.clone());
    let untrusted = TrustedContext::for_turn("agent:w1", "alice", Some("general".into()), true, tenancy);

    // Non-owner cannot mutate channel ACLs.
    let acl = ChannelAcl::new(
        "general",
        vec![PrincipalRole::Member, PrincipalRole::Agent],
        vec![PrincipalRole::Member],
        vec!["eve".into()],
        vec!["eve".into()], // explicit deny beats allow!
        true,
    );
    assert!(upsert_channel_acl(&store, &bob, acl.clone(), now_ms).is_err());
    upsert_channel_acl(&store, &alice, acl, now_ms).unwrap();

    let guard = ScopedStoreGuard::new(&store);
    // Owner can write owner_only channel; bob & agent cannot.
    assert!(guard.check(&alice, &StoreOperation::WriteChannel { channel: "general".into() }, now_ms).unwrap().is_allowed());
    assert!(!guard.check(&bob, &StoreOperation::WriteChannel { channel: "general".into() }, now_ms).unwrap().is_allowed());
    assert!(!guard.check(&worker, &StoreOperation::WriteChannel { channel: "general".into() }, now_ms).unwrap().is_allowed());
    // Bob & worker can read; eve is explicitly denied (deny beats allow); untrusted cannot read/write.
    assert!(guard.check(&bob, &StoreOperation::ReadChannel { channel: "general".into() }, now_ms).unwrap().is_allowed());
    assert!(guard.check(&worker, &StoreOperation::ReadChannel { channel: "general".into() }, now_ms).unwrap().is_allowed());
    assert!(!guard.check(&eve, &StoreOperation::ReadChannel { channel: "general".into() }, now_ms).unwrap().is_allowed());
    assert!(!guard.check(&untrusted, &StoreOperation::WriteNode { kind: "task".into() }, now_ms).unwrap().is_allowed());
    // Roster & board config mutations are denied to worker by default.
    assert!(!guard.check(&worker, &StoreOperation::ManageAgents, now_ms).unwrap().is_allowed());
    assert!(!guard.check(&worker, &StoreOperation::ManageBoardConfig, now_ms).unwrap().is_allowed());
}

#[test]
fn elevation_lifecycle_audit_events_expiry_drop_and_tool_policy_precedence() {
    let store = impromptu_store::in_memory_store();
    let now_ms = store.now_ms();
    let mut members = BTreeMap::new();
    members.insert("bob".into(), PrincipalRole::Member);
    let tenancy = TenancyMode::multi_user(["alice"], members);

    let alice = TrustedContext::for_turn("alice", "alice", None, false, tenancy.clone());
    let bob = TrustedContext::for_turn("bob", "bob", None, false, tenancy.clone());
    let worker = TrustedContext::for_turn("agent:lead", "alice", None, false, tenancy.clone());
    let untrusted = TrustedContext::for_turn("agent:lead", "alice", None, true, tenancy);

    // 1. Untrusted provenance and invalid TTLs are rejected.
    assert!(request_elevation(
        &store,
        &untrusted,
        ElevationRequest {
            power_group: PowerGroup::ShellAndFiles,
            scopes: vec![],
            reason: "bad".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .is_err());
    assert!(request_elevation(
        &store,
        &worker,
        ElevationRequest {
            power_group: PowerGroup::ShellAndFiles,
            scopes: vec![],
            reason: "too long".into(),
            ttl_ms: MAX_ELEVATION_TTL_MS + 1,
        },
        now_ms,
    )
    .is_err());

    // 2. Worker requests ShellAndFiles elevation -> Pending; non-owner bob cannot approve.
    let el = request_elevation(
        &store,
        &worker,
        ElevationRequest {
            power_group: PowerGroup::ShellAndFiles,
            scopes: vec!["run_shell_command".into(), "edit_file".into()],
            reason: "run diagnostics".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .unwrap();
    assert_eq!(el.parsed_status(), Some(ElevationStatus::Pending));
    assert!(!has_active_elevation(&store, &worker, &PowerGroup::ShellAndFiles, Some("run_shell_command"), now_ms).unwrap());
    assert!(approve_elevation(&store, &bob, &el.id, now_ms).is_err());

    // 3. Owner approves -> Active with expires_at = now_ms + 60_000.
    let active = approve_elevation(&store, &alice, &el.id, now_ms).unwrap();
    assert_eq!(active.parsed_status(), Some(ElevationStatus::Active));
    assert_eq!(active.expires_at, Some(now_ms + 60_000));
    assert!(has_active_elevation(&store, &worker, &PowerGroup::ShellAndFiles, Some("run_shell_command"), now_ms + 1_000).unwrap());

    // Seed a Tier 3 owner-only tool in the catalog so Tier 3 immutability is verified live.
    let mut f_tier3 = Func::tool(
        json!({"name": "grant_tool_access", "description": "tier 3 tool"}),
        |_| async { Ok(Output::text("ok")) },
    );
    f_tier3 = f_tier3.with_door(DoorClass::OneWay);
    sync_tools_into_store(
        &store,
        &store_caller(),
        &[ToolProjectionSpec::from_func(&f_tier3, Some("services")).with_tier3(true)],
    )
    .unwrap();

    // 4. RuntimeAllowFn unlocks scoped tool via active elevation, STILL blocks Tier 3, STILL
    //    blocks tainted non-Read calls, and STILL lets explicit Deny ToolGrant beat Elevation!
    let allow_fn = rbac_runtime_allow(store.clone(), worker.clone());
    let clean_app = State::default();
    let tainted_app = State { tainted: true, ..Default::default() };

    let shell_call = ToolCall {
        id: "c1".into(),
        name: "run_shell_command".into(),
        args: json!({}),
        signature: None,
    };
    let shell_q = RuntimeGrantQuery {
        call: &shell_call,
        door: DoorClass::TwoWay,
        resource: None,
        app: &clean_app,
    };
    assert!(allow_fn(&shell_q), "active ShellAndFiles elevation must unlock run_shell_command");

    let tainted_q = RuntimeGrantQuery {
        call: &shell_call,
        door: DoorClass::TwoWay,
        resource: None,
        app: &tainted_app,
    };
    assert!(!allow_fn(&tainted_q), "tainted app state must clamp non-Read doors even with elevation");

    let tier3_call = ToolCall {
        id: "c2".into(),
        name: "grant_tool_access".into(),
        args: json!({}),
        signature: None,
    };
    let tier3_q = RuntimeGrantQuery {
        call: &tier3_call,
        door: DoorClass::OneWay,
        resource: None,
        app: &clean_app,
    };
    assert!(!allow_fn(&tier3_q), "Tier 3 owner-only tool must never unlock via elevation");

    // Explicit Deny ToolGrant beats active Elevation.
    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            id: Some("deny-shell".into()),
            principal: "agent:lead".into(),
            scope: "tool:run_shell_command".into(),
            target: None,
            effect: Some(ToolGrantEffect::Deny),
            reason: Some("freeze shell".into()),
            ttl_ms: None,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!allow_fn(&shell_q), "explicit Deny ToolGrant must beat active Elevation");

    // 5. Expiry revokes access automatically at expires_at and sweep persists Expired + event.
    let after_exp = now_ms + 60_000;
    assert!(!has_active_elevation(&store, &worker, &PowerGroup::ShellAndFiles, Some("run_shell_command"), after_exp).unwrap());
    let listed_expired = list_elevations(&store, Some(ElevationStatus::Expired), after_exp).unwrap();
    assert_eq!(listed_expired.len(), 1);
    let swept = sweep_expired_elevations(&store, after_exp).unwrap();
    assert_eq!(swept, vec![el.id.clone()]);

    // 6. Early drop flow: RosterAdmin elevation unlocks ScopedStoreGuard::ManageAgents until dropped.
    let el2 = request_elevation(
        &store,
        &worker,
        ElevationRequest {
            power_group: PowerGroup::RosterAdmin,
            scopes: vec![],
            reason: "retire idle worker".into(),
            ttl_ms: 120_000,
        },
        now_ms,
    )
    .unwrap();
    approve_elevation(&store, &alice, &el2.id, now_ms).unwrap();
    let guard = ScopedStoreGuard::new(&store);
    assert!(guard.check(&worker, &StoreOperation::ManageAgents, now_ms + 100).unwrap().is_allowed());

    // Non-holder non-owner bob cannot drop; holder worker CAN drop early.
    assert!(drop_elevation(&store, &bob, &el2.id, "nope", now_ms + 200).is_err());
    let dropped = drop_elevation(&store, &worker, &el2.id, "finished early", now_ms + 200).unwrap();
    assert_eq!(dropped.parsed_status(), Some(ElevationStatus::Dropped));
    assert!(!guard.check(&worker, &StoreOperation::ManageAgents, now_ms + 300).unwrap().is_allowed());

    // 7. Verify all 4 lifecycle audit events were atomically recorded in Store.
    let events = store.events_since(0, Some(100)).unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    assert!(kinds.contains(&ELEVATION_REQUESTED_EVENT));
    assert!(kinds.contains(&ELEVATION_APPROVED_EVENT));
    assert!(kinds.contains(&ELEVATION_EXPIRED_EVENT));
    assert!(kinds.contains(&ELEVATION_DROPPED_EVENT));
}

#[test]
fn security_regressions_scope_narrowing_custom_owner_confused_deputy_whitespace_and_fail_closed() {
    use impromptu_services::Elevation;

    let store = impromptu_store::in_memory_store();
    let now_ms = store.now_ms();
    let mut members = BTreeMap::new();
    members.insert("bob".into(), PrincipalRole::Member);
    members.insert("carol".into(), PrincipalRole::Admin);
    members.insert("eve".into(), PrincipalRole::Member);
    members.insert("worker_ops".into(), PrincipalRole::Member);
    let tenancy = TenancyMode::multi_user(["alice"], members);

    let alice = TrustedContext::for_turn("alice", "alice", None, false, tenancy.clone());
    let carol = TrustedContext::for_turn("carol", "carol", None, false, tenancy.clone());
    let worker_for_alice = TrustedContext::for_turn("agent:lead", "alice", None, false, tenancy.clone());
    let worker_for_bob = TrustedContext::for_turn("agent:lead", "bob", None, false, tenancy.clone());

    // [P0 #1] `scopes` on KanbanWrites CANNOT widen into `run_shell_command`.
    let widened_el = request_elevation(
        &store,
        &worker_for_alice,
        ElevationRequest {
            power_group: PowerGroup::KanbanWrites,
            scopes: vec!["run_shell_command".into()],
            reason: "attempt scope widening".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .unwrap();
    let active_widened = approve_elevation(&store, &alice, &widened_el.id, now_ms).unwrap();
    assert!(
        !active_widened.covers_tool("run_shell_command"),
        "scopes must only narrow a PowerGroup, never widen KanbanWrites into run_shell_command"
    );

    // [P0 #2] PowerGroup::Custom(_) requires Owner approval (non-owner Admin cannot approve).
    assert!(PowerGroup::Custom("run_shell_command".into()).requires_owner_approval());
    let custom_el = request_elevation(
        &store,
        &worker_for_alice,
        ElevationRequest {
            power_group: PowerGroup::Custom("run_shell_command".into()),
            scopes: vec![],
            reason: "custom tool".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .unwrap();
    assert!(
        approve_elevation(&store, &carol, &custom_el.id, now_ms).is_err(),
        "non-owner Admin must NOT approve PowerGroup::Custom(_)"
    );

    // [P0 #3] Confused-deputy protection: Alice's approved ShellAndFiles elevation on agent:lead
    //         MUST NOT unlock run_shell_command or Store writes on Bob's Request turn!
    let shell_el = request_elevation(
        &store,
        &worker_for_alice,
        ElevationRequest {
            power_group: PowerGroup::ShellAndFiles,
            scopes: vec!["run_shell_command".into()],
            reason: "alice diagnostics".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .unwrap();
    approve_elevation(&store, &alice, &shell_el.id, now_ms).unwrap();

    let clean_app = State::default();
    let shell_call = ToolCall {
        id: "c9".into(),
        name: "run_shell_command".into(),
        args: json!({}),
        signature: None,
    };
    let shell_q = RuntimeGrantQuery {
        call: &shell_call,
        door: DoorClass::TwoWay,
        resource: None,
        app: &clean_app,
    };
    assert!(rbac_runtime_allow(store.clone(), worker_for_alice.clone())(&shell_q));
    assert!(
        !rbac_runtime_allow(store.clone(), worker_for_bob.clone())(&shell_q),
        "Bob-initiated turn on agent:lead must NOT hijack Alice's ShellAndFiles elevation"
    );
    assert!(
        !has_active_elevation(&store, &worker_for_bob, &PowerGroup::KanbanWrites, Some("task"), now_ms).unwrap(),
        "Bob-initiated turn must NOT hijack Alice's KanbanWrites elevation"
    );
    let guard = ScopedStoreGuard::new(&store);
    assert!(
        !guard.check(&worker_for_bob, &StoreOperation::WriteNode { kind: "task".into() }, now_ms).unwrap().is_allowed(),
        "ScopedStoreGuard must deny Bob-initiated WriteNode using Alice's elevation"
    );

    // [P0 #4] Whitespace-padded denied principal cannot bypass ChannelAcl deny_principals.
    let acl = ChannelAcl::new(
        "eng",
        vec![PrincipalRole::Member],
        vec![PrincipalRole::Member],
        vec![],
        vec!["eve".into()],
        false,
    );
    upsert_channel_acl(&store, &alice, acl, now_ms).unwrap();
    let padded_eve = TrustedContext::for_turn(" eve ", " eve ", Some("eng".into()), false, tenancy.clone());
    assert_eq!(padded_eve.acting_principal(), "eve");
    assert_eq!(padded_eve.initiating_principal(), "eve");
    assert!(
        !guard.check(&padded_eve, &StoreOperation::WriteChannel { channel: "eng".into() }, now_ms).unwrap().is_allowed(),
        "whitespace-padded denied principal must remain denied"
    );

    // [P1 #5] Fail-closed parsing on corrupted deny_principals, scopes, and unknown status.
    let mut bad_acl = ChannelAcl::new("bad", vec![PrincipalRole::Member], vec![PrincipalRole::Member], vec![], vec![], false);
    bad_acl.deny_principals = json!("corrupted-not-an-array");
    assert!(!bad_acl.allows_read(&worker_for_alice), "corrupted deny_principals must fail closed");
    assert!(!bad_acl.allows_write(&alice), "corrupted deny_principals must fail closed");

    let corrupted_el = Elevation {
        id: "el-corrupt".into(),
        principal: "agent:lead".into(),
        initiating_principal: "alice".into(),
        power_group: "shell_and_files".into(),
        scopes: json!("not-an-array"),
        reason: "corrupt".into(),
        status: "bogus_status".into(),
        ttl_ms: 60_000,
        requested_by: "agent:lead".into(),
        approved_by: Some("alice".into()),
        dropped_by: None,
        drop_reason: None,
        request_message_id: None,
        target_host: None,
        one_shot_action: None,
        created_at: now_ms,
        approved_at: Some(now_ms),
        expires_at: Some(now_ms + 60_000),
        dropped_at: None,
        consumed_at: None,
    };
    assert_eq!(corrupted_el.parsed_status(), None);
    assert!(!corrupted_el.is_effective_at(now_ms));
    assert!(!corrupted_el.covers_scope(Some("run_shell_command")));
    assert!(!corrupted_el.covers_tool("run_shell_command"));

    // [P2 #6] MultiUser human member named "worker_ops" keeps Member role instead of Agent.
    let worker_ops = TrustedContext::for_turn("worker_ops", "worker_ops", None, false, tenancy);
    assert_eq!(worker_ops.effective_role(), PrincipalRole::Member);
}

#[tokio::test]
async fn preflight_respects_trusted_context_and_elevations_with_live_parity() {
    use impromptu_services::ToolPolicy;
    use impromptu_services::tool_access::{
        preflight_tool, PreflightRefusalCode, PreflightVerdict, ToolAccessPolicy,
        ToolAccessRuntime,
    };

    // Fresh Store without `ensure_elevations_table` works purely read-only with 0 Store mutations.
    let fresh_store = impromptu_store::in_memory_store();
    let tenancy = TenancyMode::single_user("alice");
    let worker_ctx =
        TrustedContext::for_turn("agent:worker", "alice", Some("impromptu".into()), false, tenancy.clone());
    let untrusted_ctx =
        TrustedContext::for_turn("agent:worker", "mallory", Some("general".into()), true, tenancy.clone());

    let shell_call = ToolCall {
        id: "e1".into(),
        name: "run_shell_command".into(),
        args: json!({"command": "cargo test"}),
        signature: None,
    };
    let edit_call = ToolCall {
        id: "e2".into(),
        name: "edit_file".into(),
        args: json!({"path": "src/lib.rs"}),
        signature: None,
    };

    let head_fresh = fresh_store.head_seq().unwrap();
    let worker_pol = ToolAccessPolicy::new(
        ToolPolicy::default().with_max_door(DoorClass::Read),
        ToolAccessRuntime::from_trusted_context(fresh_store.clone(), worker_ctx.clone()),
    );
    let refused = preflight_tool(&worker_pol, &State::default(), &shell_call, DoorClass::OneWay).await;
    assert_eq!(fresh_store.head_seq().unwrap(), head_fresh);
    assert_eq!(fresh_store.events_since(0, None).unwrap().len(), 0);
    assert!(matches!(
        &refused,
        PreflightVerdict::WouldRefuse {
            code: PreflightRefusalCode::MaxDoorExceeded,
            required_power_group: Some(PowerGroup::ShellAndFiles),
            missing_elevation: Some(el),
            ..
        } if el == "shell_and_files"
    ));
    assert!(worker_pol
        .check_call_live(&State::default(), &shell_call, DoorClass::OneWay)
        .await
        .is_err());

    // UntrustedData provenance refuses non-Read even on permissive ToolPolicy::default().
    let untrusted_pol = ToolAccessPolicy::new(
        ToolPolicy::default(),
        ToolAccessRuntime::from_trusted_context(fresh_store.clone(), untrusted_ctx),
    );
    let untrusted_v = preflight_tool(&untrusted_pol, &State::default(), &edit_call, DoorClass::TwoWay).await;
    assert!(matches!(
        untrusted_v,
        PreflightVerdict::WouldRefuse {
            code: PreflightRefusalCode::UntrustedProvenance,
            required_power_group: Some(PowerGroup::ShellAndFiles),
            missing_elevation: None,
            ..
        }
    ));
    assert!(untrusted_pol
        .check_call_live(&State::default(), &edit_call, DoorClass::TwoWay)
        .await
        .is_err());

    // Narrow-scoped active elevation for `edit_file` unlocks `edit_file`, while `run_shell_command`
    // still reports missing scope-level elevation (`shell_and_files:run_shell_command`).
    let now_ms = fresh_store.now_ms();
    let el = request_elevation(
        &fresh_store,
        &worker_ctx,
        ElevationRequest {
            power_group: PowerGroup::ShellAndFiles,
            scopes: vec!["edit_file".into()],
            reason: "edit only".into(),
            ttl_ms: 30_000,
        },
        now_ms,
    )
    .unwrap();
    // Pending elevation does not unlock.
    assert!(worker_pol
        .preflight_tool(&State::default(), &edit_call, DoorClass::TwoWay)
        .await
        .is_refused());

    let owner_ctx = TrustedContext::for_turn("alice", "alice", None, false, tenancy);
    approve_elevation(&fresh_store, &owner_ctx, &el.id, now_ms).unwrap();

    assert_eq!(
        worker_pol
            .preflight_tool(&State::default(), &edit_call, DoorClass::TwoWay)
            .await,
        PreflightVerdict::Allowed
    );
    assert!(worker_pol
        .check_call_live(&State::default(), &edit_call, DoorClass::TwoWay)
        .await
        .is_ok());

    let narrow_shell_v = worker_pol
        .preflight_tool(&State::default(), &shell_call, DoorClass::OneWay)
        .await;
    assert!(matches!(
        &narrow_shell_v,
        PreflightVerdict::WouldRefuse {
            code: PreflightRefusalCode::MaxDoorExceeded,
            required_power_group: Some(PowerGroup::ShellAndFiles),
            missing_elevation: Some(m),
            ..
        } if m == "shell_and_files:run_shell_command"
    ));
    assert!(worker_pol
        .check_call_live(&State::default(), &shell_call, DoorClass::OneWay)
        .await
        .is_err());

    // After elevation expires (deterministic `now_ms`), preflight and live both refuse again.
    let expired_pol = ToolAccessPolicy::new(
        ToolPolicy::default().with_max_door(DoorClass::Read),
        ToolAccessRuntime::from_trusted_context(fresh_store.clone(), worker_ctx)
            .with_now_ms(el.created_at + 120_000),
    );
    assert!(expired_pol
        .preflight_tool(&State::default(), &edit_call, DoorClass::TwoWay)
        .await
        .is_refused());
}

#[tokio::test]
async fn tool_policy_and_store_rbac_plugin_matrix_and_operator_only_boundary() {
    use impromptu_core::{Context, Event, Input, Plugin, StateFn};
    use impromptu_services::{
        Rbac, RbacConfig, ToolPolicy, ToolPolicyConfig, RBAC_PLUGIN_NAME, RBAC_STATE_AGENT_GLOB,
        RBAC_STATE_ELEV_GLOB, RBAC_STATE_HUMAN_GLOB, STATE_POLICY_TAINT, TOOL_POLICY_NAME,
    };
    use impromptu_store::{Caller, CommitOp, NodePutReq, Store};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    // 1. `ToolPolicy` (`impl core::Plugin`): default-on enforces door/deny, tracks
    //    `state["policy.taint"]` across `tool.done` -> `tool.call`, honors active `node:elev:*`
    //    (but NEVER on tainted turns or explicit deny), and disabling via operator
    //    `[plugins.tool_policy] enabled = false` leaves underlying capability tools 100% live.
    let kv: Arc<Mutex<BTreeMap<String, serde_json::Value>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    kv.lock().unwrap().insert(
        "node:elev:grant-1".into(),
        json!({
            "id": "elev:grant-1",
            "tags": ["kind:elevation", "status:active"],
            "body": {
                "status": "active",
                "tools": ["edit_file"],
                "expires_at_ms": 2_000_000_i64,
            }
        }),
    );
    let kv_read = Arc::clone(&kv);
    let sf: StateFn = Arc::new(move |k: String| {
        let v = kv_read.lock().unwrap().get(&k).cloned();
        Box::pin(async move { Ok(v) })
    });

    let mut ctx = Context::new();
    let policy = ToolPolicy::default()
        .with_max_door(DoorClass::Read)
        .deny(["rm_rf"]);
    ctx.install(&policy).unwrap();
    let tp_fn = ctx
        .funcs
        .iter()
        .find(|f| f.name == TOOL_POLICY_NAME)
        .expect("tool_policy func registered");
    assert_eq!(tp_fn.meta["scope"], json!("agent"));

    // Read allowed; TwoWay blocked without elevation; TwoWay granted with active `node:elev:grant-1`;
    // expired elevation and explicit deny remain blocked.
    tp_fn
        .invoke(
            Input::new(
                TOOL_POLICY_NAME,
                Event::new(
                    "tool.call",
                    json!({"name": "read_file", "args": {"path": "a.txt"}, "door": "read"}),
                ),
                1,
            ),
            Some(sf.clone()),
        )
        .await
        .expect("read_file allowed");
    assert!(tp_fn
        .invoke(
            Input::new(
                TOOL_POLICY_NAME,
                Event::new(
                    "tool.call",
                    json!({"name": "edit_file", "args": {"path": "a.txt"}, "door": "two_way"}),
                ),
                2,
            ),
            Some(sf.clone()),
        )
        .await
        .is_err());
    tp_fn
        .invoke(
            Input::new(
                TOOL_POLICY_NAME,
                Event::new(
                    "tool.call",
                    json!({
                        "name": "edit_file",
                        "args": {"path": "a.txt"},
                        "door": "two_way",
                        "elevation_id": "grant-1",
                        "now_ms": 1_000_000_i64,
                    }),
                ),
                3,
            ),
            Some(sf.clone()),
        )
        .await
        .expect("active elevation unlocks non-tainted non-denied edit_file");
    assert!(
        tp_fn
            .invoke(
                Input::new(
                    TOOL_POLICY_NAME,
                    Event::new(
                        "tool.call",
                        json!({
                            "name": "edit_file",
                            "args": {"path": "a.txt"},
                            "door": "two_way",
                            "elevation_id": "grant-1",
                            "now_ms": 3_000_000_i64,
                        }),
                    ),
                    4,
                ),
                Some(sf.clone()),
            )
            .await
            .is_err(),
        "expired elevation must be rejected"
    );
    assert!(
        tp_fn
            .invoke(
                Input::new(
                    TOOL_POLICY_NAME,
                    Event::new(
                        "tool.call",
                        json!({
                            "name": "rm_rf",
                            "args": {},
                            "door": "one_way",
                            "elevation_id": "grant-1",
                            "now_ms": 1_000_000_i64,
                        }),
                    ),
                    5,
                ),
                Some(sf.clone()),
            )
            .await
            .is_err(),
        "explicit deny is non-escalatable"
    );

    // Tainting `tool.done` writes `state["policy.taint"]`, after which even active elevations
    // cannot unlock `edit_file` or loosen `ToolPolicy`.
    let td_out = tp_fn
        .invoke(
            Input::new(
                TOOL_POLICY_NAME,
                Event::new("tool.done", json!({"name": "web_fetch", "taint": true})),
                6,
            ),
            Some(sf.clone()),
        )
        .await
        .unwrap();
    let taint_val = td_out.state_patch[STATE_POLICY_TAINT].clone().unwrap();
    kv.lock()
        .unwrap()
        .insert(STATE_POLICY_TAINT.into(), taint_val);
    assert!(
        tp_fn
            .invoke(
                Input::new(
                    TOOL_POLICY_NAME,
                    Event::new(
                        "tool.call",
                        json!({
                            "name": "edit_file",
                            "args": {"path": "a.txt"},
                            "door": "two_way",
                            "elevation_id": "grant-1",
                            "now_ms": 1_000_000_i64,
                        }),
                    ),
                    7,
                ),
                Some(sf.clone()),
            )
            .await
            .is_err(),
        "tainted turn must block TwoWay even with active elevation"
    );

    // Operator `[plugins.tool_policy] enabled = false` disables `tool_policy` cleanly while a
    // child `clamp_with` can never disable an active parent policy.
    let tmp = tempfile::tempdir().unwrap();
    let cfg_off = tmp.path().join("off.toml");
    std::fs::write(&cfg_off, "[plugins.tool_policy]\nenabled = false\n").unwrap();
    let _schema_check = ToolPolicyConfig::default();
    let disabled = policy.clone().apply_config_path(Some(&cfg_off)).unwrap();
    assert!(!disabled.enabled);
    assert!(policy.clamp_with(&disabled).enabled, "clamp_with must never disable active policy");
    let mut ctx_off = Context::new();
    ctx_off.install(&disabled).unwrap();
    assert!(!ctx_off.funcs.iter().any(|f| f.name == TOOL_POLICY_NAME));
    disabled
        .check_call_with_door(
            &State::default(),
            &ToolCall {
                id: "tc1".into(),
                name: "rm_rf".into(),
                args: json!({}),
                signature: None,
            },
            DoorClass::OneWay,
        )
        .await
        .expect("operator-disabled tool_policy permits capability call");

    // 2. Store-scope `Rbac` (`impl core::Plugin`, `on: ["store.commit.before"]`):
    let store = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()))
        .ensure_hooks("mem")
        .unwrap();
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::single_user("alice")),
        enforce_channel_acls: true,
        protected_kinds: vec!["release_gate".into()],
        ..RbacConfig::default()
    });
    store
        .mutate_hook_context(|hctx| {
            Plugin::register(&rbac, hctx)?;
            let f = hctx.funcs.iter().find(|f| f.name == RBAC_PLUGIN_NAME).unwrap();
            assert_eq!(f.meta["scope"], json!("store"));
            assert_eq!(f.meta["requires"], json!(["store"]));
            assert!(f.meta.get("emits").is_none());
            assert_eq!(
                f.meta["state_keys"]["reads"],
                json!([RBAC_STATE_HUMAN_GLOB, RBAC_STATE_AGENT_GLOB, RBAC_STATE_ELEV_GLOB])
            );
            Ok(())
        })
        .unwrap();

    // Owner (`human:alice`) can write human, policy, active elevation, and channel_acl nodes.
    let owner = Caller::new("human:alice");
    let worker = Caller::new("agent:w1");
    let guest = Caller::new("human:mallory");
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("channel_acl:ops".into()),
                tags: vec!["kind:channel_acl".into()],
                body: json!({
                    "write_principals": ["agent:ops_bot"],
                    "deny_principals": ["agent:banned"],
                    "owner_only_write": false,
                }),
                expected_version: None,
            },
        )
        .expect("owner writes channel_acl:ops");

    // Non-human worker: normal work nodes succeed, but modifying `human:*`, `policy:*` (trying to
    // disable rbac!), self-approving `elev:*`, writing restricted `channel:ops`, or writing
    // `kind:release_gate` without elevation all fail closed with permission_denied.
    store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("note:1".into()),
                tags: vec!["note".into()],
                body: json!({"text": "normal work"}),
                expected_version: None,
            },
        )
        .expect("worker writes ordinary note");
    assert!(store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("human:evil".into()),
                tags: vec!["actor".into(), "human".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .is_err());
    assert!(store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("policy:rbac".into()),
                tags: vec!["kind:policy".into()],
                body: json!({"enabled": false}),
                expected_version: None,
            },
        )
        .is_err());
    // Pending elevation request is allowed; self-activating `status:active` is vetoed!
    store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("elev:req-1".into()),
                tags: vec!["kind:elevation".into(), "status:pending".into()],
                body: json!({"status": "pending", "principal": "agent:w1"}),
                expected_version: None,
            },
        )
        .expect("worker may file pending elevation request");
    assert!(store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("elev:self-approve".into()),
                tags: vec!["kind:elevation".into(), "status:active".into()],
                body: json!({"status": "active", "principal": "agent:w1"}),
                expected_version: None,
            },
        )
        .is_err());
    assert!(store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("msg:ops-1".into()),
                tags: vec!["message".into(), "channel:ops".into()],
                body: json!({"text": "unauthorized"}),
                expected_version: None,
            },
        )
        .is_err());
    assert!(
        store
            .node_put(
                &guest,
                NodePutReq {
                    id: Some("note:guest".into()),
                    tags: vec!["note".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .is_err(),
        "unknown human guest cannot write in SingleUser tenancy"
    );

    // Tainted commit is rejected even from an agent or owner.
    let store_state_fn = store.scoped_state_fn("human:alice");
    let tainted_err = rbac
        .validate_commit(
            "human:alice",
            &[CommitOp::PutNode {
                id: Some("note:tainted".into()),
                tags: vec!["note".into()],
                owner: "human:alice".into(),
                body: json!({}),
            }],
            &json!({"tainted": true}),
            &Some(store_state_fn.clone()),
        )
        .await
        .unwrap_err();
    assert!(tainted_err.contains("tainted"), "got: {tainted_err}");

    // Owner grants active `elev:ops-grant` (`channels_admin` for `ops`); worker succeeds with it!
    let far_future = store.now_ms() + 600_000;
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("elev:ops-grant".into()),
                tags: vec!["kind:elevation".into(), "status:active".into()],
                body: json!({
                    "status": "active",
                    "principal": "agent:w1",
                    "power_group": "channels_admin",
                    "scopes": ["ops"],
                    "expires_at_ms": far_future,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    rbac.validate_commit(
        "agent:w1",
        &[CommitOp::PutNode {
            id: Some("msg:ops-ok".into()),
            tags: vec!["message".into(), "channel:ops".into()],
            owner: "agent:w1".into(),
            body: json!({"text": "elevated"}),
        }],
        &json!({"elevation_id": "ops-grant"}),
        &Some(store.scoped_state_fn("agent:w1")),
    )
    .await
    .expect("active owner-approved channels_admin elevation allows channel:ops write");

    // Operator `[plugins.rbac] enabled = false` detaches `rbac` while Store remains 100% live.
    let rbac_off_cfg = tmp.path().join("rbac_off.toml");
    std::fs::write(&rbac_off_cfg, "[plugins.rbac]\nenabled = false\n").unwrap();
    let rbac_off = Rbac::from_config_path(Some(&rbac_off_cfg)).unwrap();
    store
        .mutate_hook_context(|hctx| Plugin::register(&rbac_off, hctx))
        .unwrap();
    store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("msg:ops-unrestricted".into()),
                tags: vec!["message".into(), "channel:ops".into()],
                body: json!({"text": "operator disabled rbac"}),
                expected_version: None,
            },
        )
        .expect("Store capability remains 100% functional when operator disables rbac");
}

#[tokio::test]
async fn r1_p1_oop_impromptu_rbac_authoritative_store_tag_strip_and_clock_rewind() {
    use impromptu_core::StateFn;
    use impromptu_core::plugin::resolve_bare_plugin_exe;
    use impromptu_services::rbac::{Rbac, RbacConfig};
    use impromptu_store::{
        Caller, CommitOp, NodePutReq, RpcStoreOpener, StoreOpener, StoreTarget,
    };
    use serde_json::json;
    use std::sync::Arc;

    // 1. Forged `meta["now_ms"]` cannot rewind wall clock to revive an expired `node:elev:*` grant;
    //    deterministic tests use `validate_commit_at(..., now_ms)` explicitly.
    let rbac = Rbac::new(RbacConfig {
        protected_kinds: vec!["secret".into()],
        ..RbacConfig::default()
    });
    let expired_elev = json!({
        "id": "elev:expired1",
        "tags": ["kind:elevation", "status:active"],
        "deleted": false,
        "body": {
            "status": "active",
            "principal": "agent:w1",
            "power_group": "secret",
            "expires_at": 1_000
        }
    });
    let sf: StateFn = Arc::new(move |key: String| {
        let v = if key == "node:elev:expired1" {
            Some(expired_elev.clone())
        } else {
            None
        };
        Box::pin(async move { Ok(v) })
    });
    let secret_op = vec![CommitOp::PutNode {
        id: Some("doc:s1".into()),
        tags: vec!["kind:secret".into()],
        owner: "agent:w1".into(),
        body: json!({"v": 1}),
    }];
    let rewind_err = rbac
        .validate_commit(
            "agent:w1",
            &secret_op,
            &json!({ "elevation_id": "elev:expired1", "now_ms": 500 }),
            &Some(sf.clone()),
        )
        .await
        .expect_err("forged meta[now_ms] MUST NOT revive an expired elevation grant");
    assert!(rewind_err.contains("permission denied: rbac:"), "got: {rewind_err}");
    // Explicit deterministic clock `validate_commit_at(..., 500)` grants before expiry (1_000) and
    // denies at/after expiry (1_001).
    rbac.validate_commit_at(
        "agent:w1",
        &secret_op,
        &json!({ "elevation_id": "elev:expired1" }),
        &Some(sf.clone()),
        500,
    )
    .await
    .expect("validate_commit_at grants before expiry");
    assert!(rbac
        .validate_commit_at(
            "agent:w1",
            &secret_op,
            &json!({ "elevation_id": "elev:expired1" }),
            &Some(sf),
            1_001,
        )
        .await
        .is_err());

    // 2. Authoritative OOP `impromptu-store` loads `impromptu-rbac` (`plugins/services/plugin.toml`,
    //    `scope = "store"`) and enforces `[plugins.rbac]` on every remote RPC commit —
    //    including blocking `PutNode` tag-stripping overwrites on existing protected-kind,
    //    restricted-channel, and existing pending elevation nodes!
    let tmp = tempfile::tempdir().unwrap();
    let rbac_bin = std::env::var_os("CARGO_BIN_EXE_impromptu-rbac")
        .map(std::path::PathBuf::from)
        .or_else(|| resolve_bare_plugin_exe("impromptu-rbac"))
        .expect("resolve impromptu-rbac binary");
    let bundle_dir = tmp.path().join("rbac_bundle");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    let manifest_txt = include_str!("../plugin.toml").replace(
        "cmd = [\"impromptu-rbac\"]",
        &format!("cmd = [\"{}\"]", rbac_bin.display()),
    );
    let bundle_manifest = bundle_dir.join("plugin.toml");
    std::fs::write(&bundle_manifest, manifest_txt).unwrap();

    let cfg_path = tmp.path().join("oop_rbac.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.rbac]\nenabled = true\ngrant_manifest = true\nprotected_kinds = [\"vault\"]\n",
            bundle_manifest.display()
        ),
    )
    .unwrap();

    let db_path = tmp.path().join("oop_rbac.db");
    let db_c = db_path.clone();
    let cfg_c = cfg_path.clone();
    let oop_store = tokio::task::spawn_blocking(move || {
        RpcStoreOpener::from_config_path(Some(&cfg_c))?
            .open(&StoreTarget::Sqlite(db_c))
    })
    .await
    .unwrap()
    .expect("open authoritative OOP impromptu-store with impromptu-rbac");
    assert!(
        oop_store.hooks().is_none(),
        "client Store must be a pure OOP RpcBackend with server-side rbac enforcement"
    );

    let owner = Caller::new("human:owner");
    let worker = Caller::new("agent:w1");

    let run_oob = oop_store.clone();
    tokio::task::spawn_blocking(move || {
        // Bootstrap owner (promoting human:alice as owner too), protected `kind:vault` node, and
        // owner-only channel + post.
        run_oob
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("human:alice".into()),
                    tags: vec!["kind:human".into(), "role:owner".into()],
                    body: json!({"name": "Alice"}),
                    expected_version: None,
                },
            )
            .unwrap();
        let owner = Caller::new("human:alice");
        run_oob
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("vault:key1".into()),
                    tags: vec!["kind:vault".into()],
                    body: json!({"secret": "top"}),
                    expected_version: None,
                },
            )
            .unwrap();
        run_oob
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("channel_acl:exec".into()),
                    tags: vec!["kind:channel_acl".into()],
                    body: json!({"owner_only_write": true}),
                    expected_version: None,
                },
            )
            .unwrap();
        run_oob
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("msg:exec1".into()),
                    tags: vec!["message".into(), "channel:exec".into()],
                    body: json!({"text": "owner directive"}),
                    expected_version: None,
                },
            )
            .unwrap();

        // Worker is denied creating `kind:vault` on authoritative OOP store.
        let e1 = run_oob
            .node_put(
                &worker,
                NodePutReq {
                    id: Some("vault:new".into()),
                    tags: vec!["kind:vault".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .expect_err("OOP rbac must block non-owner creating kind:vault");
        assert!(e1.contains("rbac"), "unexpected err: {e1}");

        // Both worker AND non-owner human (`human:bob`, who bypasses `ProtectedWrites`) are denied
        // overwriting existing `vault:key1` by stripping `kind:vault`!
        let bob = Caller::new("human:bob");
        for who in [&worker, &bob] {
            let e2 = run_oob
                .node_put(
                    who,
                    NodePutReq {
                        id: Some("vault:key1".into()),
                        tags: vec!["kind:note".into()],
                        body: json!({"secret": "clobbered"}),
                        expected_version: None,
                    },
                )
                .expect_err("OOP rbac must block overwriting existing protected node by stripping tag");
            assert!(
                e2.contains("permission denied"),
                "unexpected err for {}: {e2}",
                who.principal
            );
            if who.principal == "human:bob" {
                assert!(e2.contains("rbac"), "OOP rbac itself must reject human:bob tag strip: {e2}");
            }
        }

        // Both worker AND non-owner human are denied overwriting existing `msg:exec1` by stripping `channel:exec`!
        for who in [&worker, &bob] {
            let e3 = run_oob
                .node_put(
                    who,
                    NodePutReq {
                        id: Some("msg:exec1".into()),
                        tags: vec!["message".into(), "channel:public".into()],
                        body: json!({"text": "tampered"}),
                        expected_version: None,
                    },
                )
                .expect_err("OOP rbac must block overwriting restricted-channel node by stripping channel tag");
            assert!(e3.contains("permission denied"), "unexpected err for {}: {e3}", who.principal);
            if who.principal == "human:bob" {
                assert!(e3.contains("rbac"), "OOP rbac itself must reject human:bob channel strip: {e3}");
            }
        }

        // Worker may file a brand-new `status:pending` elevation request, and CANNOT overwrite it.
        run_oob
            .node_put(
                &worker,
                NodePutReq {
                    id: Some("elev:req1".into()),
                    tags: vec!["kind:elevation".into(), "status:pending".into()],
                    body: json!({"status": "pending", "requester": "agent:w1"}),
                    expected_version: None,
                },
            )
            .expect("new status:pending elevation request allowed");
        let e4 = run_oob
            .node_put(
                &worker,
                NodePutReq {
                    id: Some("elev:req1".into()),
                    tags: vec!["kind:elevation".into(), "status:pending".into()],
                    body: json!({"status": "pending", "requester": "agent:spoof"}),
                    expected_version: None,
                },
            )
            .expect_err("OOP rbac must block overwriting existing elevation node");
        assert!(e4.contains("rbac"), "unexpected err: {e4}");

        // Unprotected worker write still succeeds.
        run_oob
            .node_put(
                &worker,
                NodePutReq {
                    id: Some("note:ok".into()),
                    tags: vec!["kind:note".into()],
                    body: json!({"text": "hello"}),
                    expected_version: None,
                },
            )
            .expect("ordinary worker note succeeds");
    })
    .await
    .unwrap();
    drop(oop_store);

    // 3. Operator `[plugins.rbac] enabled = false` detaches `impromptu-rbac` on OOP store too.
    let off_cfg = tmp.path().join("oop_rbac_off.toml");
    std::fs::write(
        &off_cfg,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.rbac]\nenabled = false\ngrant_manifest = true\nprotected_kinds = [\"vault\"]\n",
            bundle_manifest.display()
        ),
    )
    .unwrap();
    let db_off = tmp.path().join("oop_rbac_off.db");
    tokio::task::spawn_blocking(move || {
        let s = RpcStoreOpener::from_config_path(Some(&off_cfg))
            .unwrap()
            .open(&StoreTarget::Sqlite(db_off))
            .unwrap();
        s.node_put(
            &Caller::new("agent:w1"),
            NodePutReq {
                id: Some("vault:allowed_when_off".into()),
                tags: vec!["kind:vault".into()],
                body: json!({"ok": true}),
                expected_version: None,
            },
        )
        .expect("OOP store allows kind:vault when operator sets [plugins.rbac] enabled = false");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn roster_admin_elevation_and_tier3_tool_authorizer_enforce_least_privilege() {
    use impromptu_core::Plugin;
    use impromptu_turn::ToolAuthorizer;
    use impromptu_services::ToolPolicy;
    use impromptu_services::tool_access::{
        ensure_tool_grant_table, new_session_grant_cache, ToolAccessPolicy, ToolAccessRuntime,
    };
    use impromptu_services::{Rbac, RbacConfig};
    use impromptu_store::{Caller, CommitOp, MemoryBackend, Store};
    use std::sync::Arc;

    let store = Store::from_backend(Arc::new(MemoryBackend::new()))
        .ensure_hooks("mem")
        .unwrap();
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::single_user("human:owner")),
        ..RbacConfig::default()
    });
    store.mutate_hook_context(|hctx| rbac.register(hctx)).unwrap();

    let owner = Caller::new("human:owner");
    let worker = Caller::new("agent:worker1");
    let now_ms = store.now_ms();
    let tenancy = TenancyMode::single_user("human:owner");
    let owner_tctx =
        TrustedContext::for_turn("human:owner", "human:owner", None, false, tenancy.clone());
    let lead_tctx =
        TrustedContext::for_turn("agent:lead", "human:owner", None, false, tenancy.clone());

    ensure_tool_grant_table(&store).unwrap();
    let mk_spec = |name: &str, door: DoorClass, tier3: bool| {
        let mut f = Func::tool(json!({"type": "object"}), |_| async move { Ok(Output::default()) })
            .with_door(door);
        f.name = name.into();
        ToolProjectionSpec::from_func(&f, None).with_tier3(tier3)
    };
    let specs: Vec<ToolProjectionSpec> = vec![
        mk_spec("read_file", DoorClass::Read, false),
        mk_spec("agent_spawn", DoorClass::OneWay, true),
        mk_spec("agent_start", DoorClass::OneWay, true),
        mk_spec("agent_stop", DoorClass::OneWay, true),
        mk_spec("agent_reload", DoorClass::OneWay, true),
        mk_spec("agent_upsert", DoorClass::OneWay, true),
        mk_spec("model_swap", DoorClass::OneWay, true),
    ];
    sync_tools_into_store(&store, &owner, &specs).unwrap();

    // 1. Store Rbac: non-owner agent cannot emit agent.* / model.swap or PutActor/DeleteActor without RosterAdmin.
    for ev_kind in [
        "agent.spawn",
        "agent.start",
        "agent.stop",
        "agent.delete",
        "agent.reload",
        "model.swap",
    ] {
        let err = store
            .emit_event(&worker, ev_kind, "supervisor:lead", Some(json!({"principal": "w2"})))
            .expect_err("unprivileged agent control event must be rejected");
        assert!(err.contains("permission denied"), "{ev_kind}: {err}");
    }
    let put_err = store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:worker1".into()),
                tags: vec!["actor".into(), "agent".into()],
                owner: "agent:worker1".into(),
                body: json!({"spec": {"model": "spoof"}}),
            }],
        )
        .expect_err("unprivileged PutActor with model spec must be rejected");
    assert!(put_err.to_string().contains("permission denied"), "{put_err}");

    // Putting delegated_tags in untrusted node body.meta must NOT bypass Rbac.
    assert!(
        store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::PutNode {
                    id: Some("agent:worker1".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: "agent:worker1".into(),
                    body: json!({
                        "spec": {},
                        "meta": { "delegated_tags": ["role:worker"] }
                    }),
                }],
            )
            .is_err(),
        "body.meta.delegated_tags must never grant host startup privilege"
    );

    // Host-delegated startup registration via commit_with_delegated_tags (preserving spec) succeeds.
    store
        .commit_with_delegated_tags(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:worker1".into()),
                tags: vec!["actor".into(), "agent".into(), "role:worker".into()],
                owner: "agent:worker1".into(),
                body: json!({ "spec": {} }),
            }],
            vec!["role:worker".into()],
        )
        .expect("host-delegated startup registration allowed");

    // 2. Granting RosterAdmin elevation unlocks RosterAdmin in elevations table AND Rbac validate_commit (when cited), and dropping it locks them back.
    let el = request_elevation(
        &store,
        &lead_tctx,
        ElevationRequest {
            power_group: PowerGroup::RosterAdmin,
            scopes: vec![],
            reason: "spawn team".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .unwrap();
    approve_elevation(&store, &owner_tctx, &el.id, now_ms).unwrap();
    assert!(
        has_active_elevation(&store, &lead_tctx, &PowerGroup::RosterAdmin, None, now_ms).unwrap(),
        "approved RosterAdmin elevation must be active"
    );
    drop_elevation(&store, &owner_tctx, &el.id, "done", now_ms + 1_000).unwrap();
    assert!(
        !has_active_elevation(&store, &lead_tctx, &PowerGroup::RosterAdmin, None, now_ms + 1_000)
            .unwrap(),
        "dropped RosterAdmin elevation must fail closed immediately"
    );

    store
        .node_put(
            &owner,
            impromptu_store::NodePutReq {
                id: Some("elev:roster-1".into()),
                tags: vec!["kind:elevation".into(), "status:active".into()],
                body: json!({
                    "status": "active",
                    "principal": "agent:lead",
                    "power_group": "roster_admin",
                    "expires_at_ms": now_ms + 600_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    rbac.validate_commit(
        "agent:lead",
        &[CommitOp::EmitEvent {
            kind: "agent.spawn".into(),
            actor: "agent:lead".into(),
            target: "supervisor:lead".into(),
            payload: json!({"principal": "w2"}),
        }],
        &json!({"elevation_id": "roster-1"}),
        &Some(store.scoped_state_fn("agent:lead")),
    )
    .await
    .expect("active RosterAdmin elevation node unlocks agent.spawn in Rbac");
    store
        .node_put(
            &owner,
            impromptu_store::NodePutReq {
                id: Some("elev:roster-1".into()),
                tags: vec!["kind:elevation".into(), "status:dropped".into()],
                body: json!({
                    "status": "dropped",
                    "principal": "agent:lead",
                    "power_group": "roster_admin",
                    "expires_at_ms": now_ms + 600_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(
        rbac.validate_commit(
            "agent:lead",
            &[CommitOp::EmitEvent {
                kind: "agent.spawn".into(),
                actor: "agent:lead".into(),
                target: "supervisor:lead".into(),
                payload: json!({"principal": "w3"}),
            }],
            &json!({"elevation_id": "roster-1"}),
            &Some(store.scoped_state_fn("agent:lead")),
        )
        .await
        .is_err(),
        "dropped RosterAdmin elevation node must fail closed immediately"
    );

    // 3. ToolAuthorizer hides and blocks Tier-3 tools for agents EVEN with allow=["*"] + ToolGrant
    //    when no active RosterAdmin elevation exists; owner-approved RosterAdmin unlocks them
    //    (unless tainted, UntrustedData, or dropped/expired).
    let cache = new_session_grant_cache();
    let permissive = ToolPolicy {
        allow: vec!["*".into()],
        require_one_way_confirmation: false,
        ..ToolPolicy::default()
    };
    grant_tool_access(
        &store,
        &human_caller(),
        GrantToolAccessReq {
            principal: "agent:lead".into(),
            scope: "tool:agent_spawn".into(),
            effect: Some(ToolGrantEffect::Allow),
            ttl_ms: Some(60_000),
            ..Default::default()
        },
    )
    .unwrap();

    let lead_rt = ToolAccessRuntime::with_store(store.clone(), "agent:lead")
        .with_session_grants(cache.clone())
        .with_trusted_context(lead_tctx.clone())
        .with_now_ms(now_ms)
        .with_tool_specs(specs.clone());
    let lead_auth = ToolAccessPolicy::new(permissive.clone(), lead_rt.clone());

    let turn_state = State {
        tool_specs: specs
            .iter()
            .map(|s| json!({"name": s.name}))
            .collect(),
        ..State::default()
    };
    let doors = BTreeMap::new();
    let visible = lead_auth.filter_tool_names(&turn_state, &doors).unwrap_or_default();
    assert!(visible.iter().any(|n| n == "read_file"));
    for tier3 in [
        "agent_spawn",
        "agent_start",
        "agent_stop",
        "agent_reload",
        "agent_upsert",
        "model_swap",
    ] {
        assert!(
            !visible.iter().any(|n| n == tier3),
            "Tier-3 tool {tier3} must be hidden from un-elevated agent tool_decls: {visible:?}"
        );
        let call = ToolCall {
            id: "1".into(),
            name: tier3.into(),
            args: json!({}),
            signature: None,
        };
        let err = lead_auth
            .check_call(&turn_state, &call, DoorClass::OneWay)
            .await
            .expect_err("Tier-3 tool must refuse un-elevated agent execution even with ToolGrant");
        assert!(
            err.contains("permission denied") || err.contains("owner"),
            "{tier3}: {err}"
        );
    }

    // Owner-approved RosterAdmin elevation unlocks Tier-3 RosterAdmin tools for non-tainted Directive turn.
    let el2 = request_elevation(
        &store,
        &lead_tctx,
        ElevationRequest {
            power_group: PowerGroup::RosterAdmin,
            scopes: vec![],
            reason: "test tool tier3 gate".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .unwrap();
    approve_elevation(&store, &owner_tctx, &el2.id, now_ms).unwrap();
    let elev_visible = lead_auth.filter_tool_names(&turn_state, &doors).unwrap_or_default();
    assert!(elev_visible.iter().any(|n| n == "agent_spawn"), "{elev_visible:?}");
    lead_auth
        .check_call(
            &turn_state,
            &ToolCall { id: "e1".into(), name: "agent_spawn".into(), args: json!({}), signature: None },
            DoorClass::OneWay,
        )
        .await
        .expect("owner-approved RosterAdmin elevation unlocks agent_spawn");

    // UntrustedData provenance must STILL refuse Tier-3 tools even with active RosterAdmin elevation.
    let untrusted_lead_tctx =
        TrustedContext::for_turn("agent:lead", "human:owner", None, true, tenancy);
    let untrusted_auth = ToolAccessPolicy::new(
        permissive.clone(),
        lead_rt.clone().with_trusted_context(untrusted_lead_tctx),
    );
    assert!(
        untrusted_auth
            .check_call(
                &turn_state,
                &ToolCall { id: "e2".into(), name: "agent_spawn".into(), args: json!({}), signature: None },
                DoorClass::OneWay,
            )
            .await
            .is_err(),
        "UntrustedData turn must refuse Tier-3 tools even with RosterAdmin"
    );

    // Dropping the RosterAdmin elevation immediately locks Tier-3 tools back down.
    drop_elevation(&store, &owner_tctx, &el2.id, "done", now_ms + 1_000).unwrap();
    assert!(
        lead_auth
            .check_call(
                &turn_state,
                &ToolCall { id: "e3".into(), name: "agent_spawn".into(), args: json!({}), signature: None },
                DoorClass::OneWay,
            )
            .await
            .is_err(),
        "dropped RosterAdmin elevation must refuse agent_spawn immediately"
    );
    // Past TTL must also refuse even if status wasn't swept.
    let expired_auth = ToolAccessPolicy::new(
        permissive.clone(),
        lead_rt.with_now_ms(now_ms + 120_000),
    );
    assert!(
        expired_auth
            .check_call(
                &turn_state,
                &ToolCall { id: "e4".into(), name: "agent_spawn".into(), args: json!({}), signature: None },
                DoorClass::OneWay,
            )
            .await
            .is_err()
    );

    // Owner turn sees and can invoke Tier-3 tools (unless tainted).
    let owner_rt = ToolAccessRuntime::with_store(store.clone(), "human:owner")
        .with_session_grants(cache)
        .with_trusted_context(owner_tctx)
        .with_tool_specs(specs);
    let owner_auth = ToolAccessPolicy::new(permissive, owner_rt);
    let owner_visible = owner_auth.filter_tool_names(&turn_state, &doors).unwrap_or_default();
    assert!(owner_visible.iter().any(|n| n == "agent_spawn"));
    assert!(owner_visible.iter().any(|n| n == "model_swap"));
    owner_auth
        .check_call(
            &turn_state,
            &ToolCall { id: "2".into(), name: "agent_spawn".into(), args: json!({}), signature: None },
            DoorClass::OneWay,
        )
        .await
        .expect("owner turn allowed Tier-3 tool");
    let tainted_state = State { tainted: true, ..turn_state };
    assert!(
        !owner_auth
            .filter_tool_names(&tainted_state, &doors)
            .unwrap_or_default()
            .iter()
            .any(|n| n == "agent_spawn"),
        "tainted turn must hide Tier-3 tools even for owner"
    );
    assert!(
        owner_auth
            .check_call(
                &tainted_state,
                &ToolCall { id: "3".into(), name: "agent_spawn".into(), args: json!({}), signature: None },
                DoorClass::OneWay,
            )
            .await
            .is_err(),
        "tainted turn must refuse Tier-3 tools even for owner"
    );
}

#[test]
fn multi_user_tenancy_clamps_owners_members_and_rejects_spoofed_delegation() {
    use std::collections::{BTreeMap, BTreeSet};

    let store = impromptu_store::in_memory_store();
    let mut members = BTreeMap::new();
    members.insert("human:bob".into(), PrincipalRole::Admin);
    members.insert("human:carol".into(), PrincipalRole::Member);
    let tenancy = TenancyMode::MultiUser {
        owners: BTreeSet::from(["human:alice".into()]),
        members,
    };

    // Only listed owners get Directive + Owner role.
    let alice_ctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, tenancy.clone());
    assert_eq!(alice_ctx.provenance(), InstructionProvenance::Directive);
    assert_eq!(alice_ctx.effective_role(), PrincipalRole::Owner);

    // Non-owner human member gets Request (never Owner), even when listed as Admin.
    let bob_ctx = TrustedContext::for_turn("human:bob", "human:bob", None, false, tenancy.clone());
    assert_eq!(bob_ctx.provenance(), InstructionProvenance::Request);
    assert_eq!(bob_ctx.effective_role(), PrincipalRole::Member);

    // Delegated agent acting on behalf of non-owner human cannot gain Owner/Admin.
    let delegated_bob =
        TrustedContext::for_turn("agent:worker1", "human:bob", None, false, tenancy.clone());
    assert_eq!(delegated_bob.provenance(), InstructionProvenance::Request);
    assert_eq!(delegated_bob.effective_role(), PrincipalRole::Agent);

    let guard = ScopedStoreGuard::new(&store);
    assert!(guard.check(&alice_ctx, &StoreOperation::ManageAgents, 1_000).unwrap().is_allowed());
    assert!(!guard.check(&bob_ctx, &StoreOperation::ManageAgents, 1_000).unwrap().is_allowed());
    assert!(!guard.check(&bob_ctx, &StoreOperation::ManageBoardConfig, 1_000).unwrap().is_allowed());
    assert!(guard.check(&bob_ctx, &StoreOperation::ReadNode { kind: "task".into() }, 1_000).unwrap().is_allowed());
    assert!(!guard.check(&delegated_bob, &StoreOperation::ManageAgents, 1_000).unwrap().is_allowed());
}

#[tokio::test]
async fn rbac_blocks_elevations_tool_grants_channel_acls_and_model_state_for_non_owners() {
    use impromptu_core::Plugin;
    use impromptu_services::tool_access::ensure_tool_grant_table;
    use impromptu_services::{Rbac, RbacConfig};
    use impromptu_store::{Caller, CommitOp, MemoryBackend, NodePutReq, SqlVal, Store};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let store = Store::from_backend(Arc::new(MemoryBackend::new()))
        .ensure_hooks("mem")
        .unwrap();
    impromptu_services::elevations::ensure_elevations_table(&store).unwrap();
    ensure_tool_grant_table(&store).unwrap();
    impromptu_services::rbac::ensure_channel_acl_table(&store).unwrap();

    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::single_user("human:owner")),
        ..RbacConfig::default()
    });
    store.mutate_hook_context(|hctx| rbac.register(hctx)).unwrap();

    let worker = Caller::new("agent:worker1");
    let worker_tctx = TrustedContext::for_turn(
        "agent:worker1",
        "human:owner",
        None,
        false,
        TenancyMode::single_user("human:owner"),
    );
    let owner_tctx = TrustedContext::for_turn(
        "human:owner",
        "human:owner",
        None,
        false,
        TenancyMode::single_user("human:owner"),
    );

    // 1. Non-owner agent cannot self-escalate via CommitOp::TablePut on `elevations` with status="active".
    let mut active_fields = BTreeMap::new();
    active_fields.insert("id".into(), SqlVal::Text("elev-forged".into()));
    active_fields.insert("principal".into(), SqlVal::Text("agent:worker1".into()));
    active_fields.insert("initiating_principal".into(), SqlVal::Text("human:owner".into()));
    active_fields.insert("power_group".into(), SqlVal::Text("roster_admin".into()));
    active_fields.insert("scopes".into(), SqlVal::Json(json!([])));
    active_fields.insert("reason".into(), SqlVal::Text("forged".into()));
    active_fields.insert("status".into(), SqlVal::Text("active".into()));
    active_fields.insert("ttl_ms".into(), SqlVal::Int(60_000));
    active_fields.insert("requested_by".into(), SqlVal::Text("agent:worker1".into()));
    active_fields.insert("approved_by".into(), SqlVal::Text("human:owner".into()));
    active_fields.insert("created_at".into(), SqlVal::Int(1));
    active_fields.insert("approved_at".into(), SqlVal::Int(1));
    active_fields.insert("expires_at".into(), SqlVal::Int(i64::MAX / 2));

    assert!(
        store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::TablePut {
                    table: "elevations".into(),
                    pk: SqlVal::Text("elev-forged".into()),
                    actor: "agent:worker1".into(),
                    values: active_fields,
                    silent: false,
                }],
            )
            .is_err(),
        "agent must NOT be allowed to TablePut an active elevation"
    );

    // Non-owner cannot emit elevation.approved or mutate tool_grants / channel_acls.
    assert!(store
        .emit_event(&worker, "elevation.approved", "elev-forged", None)
        .is_err());
    assert!(store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::TableDelete {
                table: "elevations".into(),
                pk: SqlVal::Text("elev-forged".into()),
                actor: "agent:worker1".into(),
                silent: false,
            }],
        )
        .is_err());
    assert!(store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::TablePut {
                table: "tool_grants".into(),
                pk: SqlVal::Text("tg-1".into()),
                actor: "agent:worker1".into(),
                values: BTreeMap::from([("id".into(), SqlVal::Text("tg-1".into()))]),
                silent: false,
            }],
        )
        .is_err());
    assert!(store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::TablePut {
                table: "channel_acls".into(),
                pk: SqlVal::Text("general".into()),
                actor: "agent:worker1".into(),
                values: BTreeMap::from([("channel".into(), SqlVal::Text("general".into()))]),
                silent: false,
            }],
        )
        .is_err());

    // Legitimate request_elevation -> approve_elevation -> drop_elevation & sweep_expired_elevations work.
    let now_ms = 1_000_000;
    let el = request_elevation(
        &store,
        &worker_tctx,
        ElevationRequest {
            power_group: PowerGroup::KanbanWrites,
            scopes: vec!["task".into()],
            reason: "legit".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .expect("request_elevation pending insert allowed for agent");
    approve_elevation(&store, &owner_tctx, &el.id, now_ms).unwrap();
    let dropped = drop_elevation(&store, &worker_tctx, &el.id, "done", now_ms + 1_000)
        .expect("agent may drop its own elevation");
    assert_eq!(dropped.status, "dropped");

    let el2 = request_elevation(
        &store,
        &worker_tctx,
        ElevationRequest {
            power_group: PowerGroup::KanbanWrites,
            scopes: vec!["task".into()],
            reason: "expire-test".into(),
            ttl_ms: 1_000,
        },
        now_ms,
    )
    .unwrap();
    approve_elevation(&store, &owner_tctx, &el2.id, now_ms).unwrap();
    let expired = sweep_expired_elevations(&store, now_ms + 5_000)
        .expect("system sweeper must succeed with Rbac attached");
    assert_eq!(expired, vec![el2.id]);

    // 2. Non-owner agent cannot self-switch model via state:agent:<self>:{models.active,model_hint,models.branch,models.virtual.*} nodes,
    //    while quota state remains writable.
    for suffix in ["models.active", "model_hint", "models.branch", "models.virtual.v1"] {
        let id = format!("state:agent:worker1:{suffix}");
        assert!(
            store
                .node_put(
                    &worker,
                    NodePutReq {
                        id: Some(id.clone()),
                        tags: vec!["state".into()],
                        body: json!({"model": "m2"}),
                        expected_version: None,
                    },
                )
                .is_err(),
            "agent must NOT be allowed to overwrite {id}"
        );
    }
    store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("state:agent:worker1:quota.mark.m1".into()),
                tags: vec!["state".into()],
                body: json!({"ok": true}),
                expected_version: None,
            },
        )
        .expect("quota state remains writable by agent");
}

#[tokio::test]
async fn rbac_protected_root_approvals_enforces_roles_origins_and_core_owner_only() {
    use impromptu_core::Plugin;
    use impromptu_services::{register_services_graph_schemas, Rbac, RbacConfig};
    use impromptu_store::{
        Caller, CommitOp, MemoryBackend, NodeKind, NodePutReq, NodeSchema, Store, OMITTED_ACTOR,
        PERMISSION_DENIED_PREFIX,
    };
    use std::sync::Arc;

    const POLICY_ID: &str = "policy:flywheel.protected_root_approvals";

    let store = Store::from_backend(Arc::new(MemoryBackend::new()))
        .ensure_hooks("mem-protected-roots")
        .unwrap();
    store
        .register_graph_schemas(|reg| {
            register_services_graph_schemas(reg)?;
            for kind in ["actor", "task", "message", "note"] {
                reg.register_node(NodeSchema::new(NodeKind::new(kind)?))?;
            }
            reg.enforce_registered_schemas = true;
            Ok(())
        })
        .unwrap();
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::multi_user(
            ["human:alice"],
            BTreeMap::from([
                ("human:carol".into(), PrincipalRole::Admin),
                ("human:bob".into(), PrincipalRole::Member),
            ]),
        )),
        enforce_channel_acls: true,
        ..RbacConfig::default()
    });
    store
        .mutate_hook_context(|hctx| Plugin::register(&rbac, hctx))
        .unwrap();

    let owner = Caller::new("human:alice");
    let admin = Caller::new("human:carol");
    let member = Caller::new("human:bob");
    let guest = Caller::new("human:mallory");
    let lead = Caller::new("agent:lead");
    let lead_revoked = Caller::new("agent:lead-revoked");
    let lead_worker = Caller::new("agent:lead-worker");
    let lead_fork = Caller::new("agent:lead-f-1");
    let pm = Caller::new("agent:pm-task-1");
    let worker = Caller::new("agent:worker-1");
    let reviewer = Caller::new("agent:reviewer-1");

    let seed_actor = |id: &str, tags: &[&str]| {
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
    };
    seed_actor("agent:lead", &["actor", "agent", "role:lead"]);
    seed_actor(
        "agent:lead-revoked",
        &["actor", "agent", "role:lead", "status:suspended"],
    );
    seed_actor(
        "agent:lead-worker",
        &["actor", "agent", "role:lead", "role:worker"],
    );
    seed_actor(
        "agent:lead-f-1",
        &["actor", "agent", "role:lead", "ephemeral", "fork_of:lead"],
    );
    seed_actor("agent:pm-task-1", &["actor", "agent", "role:pm"]);
    seed_actor("agent:worker-1", &["actor", "agent", "role:worker"]);
    seed_actor("agent:reviewer-1", &["actor", "agent", "role:reviewer"]);
    // Even if a Member carries a `role:admin` tag on their own human node, tenancy governs Admin.
    seed_actor("human:bob", &["kind:human", "role:admin"]);

    // Seed human message, agent message, non-message human note, and deleted human message.
    for (caller, id, tag) in [
        (&owner, "msg-human-1", "message"),
        (&owner, "msg-human-2", "message"),
        (&owner, "msg-deleted", "message"),
        (&owner, "note-human", "note"),
        (&lead, "msg-agent", "message"),
    ] {
        store
            .node_put(
                caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec![tag.into()],
                    body: json!({"body": "ok"}),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::DeleteNode {
                id: "msg-deleted".into(),
                actor: "human:alice".into(),
            }],
        )
        .unwrap();

    for (id, origin) in [
        ("task-imp-1", Some("msg-human-1")),
        ("task-imp-2", Some("msg-human-2")),
        ("task-core-1", Some("msg-human-1")),
        ("task-missing-origin", Some("msg-does-not-exist")),
        ("task-deleted-origin", Some("msg-deleted")),
        ("task-agent-origin", Some("msg-agent")),
        ("task-note-origin", Some("note-human")),
        ("task-no-origin", None),
    ] {
        let mut body = json!({"title": id, "status": "approved"});
        if let Some(om) = origin {
            body["origin_message_id"] = json!(om);
        }
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:approved".into()],
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let grant = |task_id: &str, origin: &str, roots: &[&str], granted_by: &str| {
        json!({
            "task_id": task_id,
            "origin_message_id": origin,
            "roots": roots,
            "granted_by": granted_by,
        })
    };
    let put_policy = |caller: &Caller, tags: &[&str], body: serde_json::Value| {
        store.node_put(
            caller,
            NodePutReq {
                id: Some(POLICY_ID.into()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                body,
                expected_version: None,
            },
        )
    };
    let assert_denied = |label: &str, res: Result<impromptu_store::Node, String>| {
        let err = res.expect_err(&format!("{label}: expected denial"));
        assert!(
            err.contains(PERMISSION_DENIED_PREFIX),
            "{label}: expected permission denied, got: {err}"
        );
    };

    // 1. Workers, reviewers, pm, suspended lead, dual lead+worker, Member (even with role:admin
    //    tag), Guest, and store/system are all denied (403 / permission denied).
    for (label, caller, who) in [
        ("worker", &worker, "agent:worker-1"),
        ("reviewer", &reviewer, "agent:reviewer-1"),
        ("pm", &pm, "agent:pm-task-1"),
        ("revoked-lead", &lead_revoked, "agent:lead-revoked"),
        ("lead-worker", &lead_worker, "agent:lead-worker"),
        ("ephemeral-lead-fork", &lead_fork, "agent:lead-f-1"),
        ("member-with-admin-tag", &member, "human:bob"),
        ("guest", &guest, "human:mallory"),
        ("store", &store_caller(), "store"),
    ] {
        assert_denied(
            label,
            put_policy(
                caller,
                &["kind:policy"],
                json!({"grants": [grant("task-imp-1", "msg-human-1", &["imp"], who)]}),
            ),
        );
    }
    let sf = store.scoped_state_fn("system");
    let sys_err = rbac
        .validate_commit(
            "system",
            &[CommitOp::PutNode {
                id: Some(POLICY_ID.into()),
                tags: vec!["kind:policy".into()],
                owner: "system".into(),
                body: json!({"grants": [grant("task-imp-1", "msg-human-1", &["imp"], "system")]}),
            }],
            &serde_json::Value::Null,
            &Some(sf),
        )
        .await
        .expect_err("system must not write protected_root_approvals");
    assert!(sys_err.starts_with(PERMISSION_DENIED_PREFIX), "{sys_err}");

    // 2. Missing StateFn fails closed even for lead/owner.
    let no_state_err = rbac
        .validate_commit(
            "human:alice",
            &[CommitOp::PutNode {
                id: Some(POLICY_ID.into()),
                tags: vec!["kind:policy".into()],
                owner: "human:alice".into(),
                body: json!({"grants": [grant("task-imp-1", "msg-human-1", &["imp"], "human:alice")]}),
            }],
            &serde_json::Value::Null,
            &None,
        )
        .await
        .expect_err("missing state must fail closed");
    assert!(no_state_err.starts_with(PERMISSION_DENIED_PREFIX), "{no_state_err}");

    // 3. Invalid origin_message_id, mismatched task origin, spoofed granted_by, malformed schema,
    //    extra tags, and `core` grants by lead/admin are all rejected.
    for (label, body) in [
        (
            "missing-origin",
            json!({"grants": [grant("task-missing-origin", "msg-does-not-exist", &["imp"], "agent:lead")]}),
        ),
        (
            "deleted-origin",
            json!({"grants": [grant("task-deleted-origin", "msg-deleted", &["imp"], "agent:lead")]}),
        ),
        (
            "agent-origin",
            json!({"grants": [grant("task-agent-origin", "msg-agent", &["imp"], "agent:lead")]}),
        ),
        (
            "note-origin",
            json!({"grants": [grant("task-note-origin", "note-human", &["imp"], "agent:lead")]}),
        ),
        (
            "task-no-origin",
            json!({"grants": [grant("task-no-origin", "msg-human-1", &["imp"], "agent:lead")]}),
        ),
        (
            "mismatched-task-origin",
            json!({"grants": [grant("task-imp-1", "msg-human-2", &["imp"], "agent:lead")]}),
        ),
        (
            "missing-task",
            json!({"grants": [grant("task-nope", "msg-human-1", &["imp"], "agent:lead")]}),
        ),
        (
            "non-task-node",
            json!({"grants": [grant("note-human", "msg-human-1", &["imp"], "agent:lead")]}),
        ),
        (
            "spoofed-granted-by",
            json!({"grants": [grant("task-imp-1", "msg-human-1", &["imp"], "human:alice")]}),
        ),
        (
            "lead-core",
            json!({"grants": [grant("task-core-1", "msg-human-1", &["core"], "agent:lead")]}),
        ),
        (
            "lead-imp-and-core",
            json!({"grants": [grant("task-core-1", "msg-human-1", &["imp", "core"], "agent:lead")]}),
        ),
        (
            "empty-roots",
            json!({"grants": [grant("task-imp-1", "msg-human-1", &[], "agent:lead")]}),
        ),
        (
            "duplicate-roots",
            json!({"grants": [grant("task-imp-1", "msg-human-1", &["imp", "imp"], "agent:lead")]}),
        ),
        (
            "unknown-root",
            json!({"grants": [grant("task-imp-1", "msg-human-1", &["plugins"], "agent:lead")]}),
        ),
        (
            "duplicate-task-id",
            json!({"grants": [
                grant("task-imp-1", "msg-human-1", &["imp"], "agent:lead"),
                grant("task-imp-1", "msg-human-1", &["imp"], "agent:lead"),
            ]}),
        ),
        (
            "unknown-field",
            json!({"extra": true, "grants": [grant("task-imp-1", "msg-human-1", &["imp"], "agent:lead")]}),
        ),
        (
            "bad-schema-version",
            json!({"schema_version": 2, "grants": [grant("task-imp-1", "msg-human-1", &["imp"], "agent:lead")]}),
        ),
        (
            "wildcard-task",
            json!({"grants": [grant("task-*", "msg-human-1", &["imp"], "agent:lead")]}),
        ),
    ] {
        assert_denied(label, put_policy(&lead, &["kind:policy"], body));
    }
    assert_denied(
        "admin-core",
        put_policy(
            &admin,
            &["kind:policy"],
            json!({"grants": [grant("task-core-1", "msg-human-1", &["core"], "human:carol")]}),
        ),
    );
    assert_denied(
        "owner-agent-origin",
        put_policy(
            &owner,
            &["kind:policy"],
            json!({"grants": [grant("task-agent-origin", "msg-agent", &["imp"], "human:alice")]}),
        ),
    );
    assert_denied(
        "extra-tag",
        put_policy(
            &lead,
            &["kind:policy", "channel:ops"],
            json!({"grants": [grant("task-imp-1", "msg-human-1", &["imp"], "agent:lead")]}),
        ),
    );
    // Lead still cannot write sibling policy:* nodes.
    assert_denied(
        "lead-other-policy",
        store.node_put(
            &lead,
            NodePutReq {
                id: Some("policy:rbac".into()),
                tags: vec!["kind:policy".into()],
                body: json!({"enabled": false}),
                expected_version: None,
            },
        ),
    );

    // 4. Same-batch task mutation alongside grant and multi-op Put+Patch escalation are denied.
    let same_batch_err = store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PatchNode {
                    id: "task-imp-1".into(),
                    patch: json!({"origin_message_id": "msg-agent"}),
                    actor: "agent:lead".into(),
                },
                CommitOp::PutNode {
                    id: Some(POLICY_ID.into()),
                    tags: vec!["kind:policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({"grants": [grant("task-imp-1", "msg-human-1", &["imp"], "agent:lead")]}),
                },
            ],
        )
        .expect_err("same-batch task mutation must be rejected");
    let same_batch_msg = String::from(same_batch_err);
    assert!(
        same_batch_msg.contains(PERMISSION_DENIED_PREFIX),
        "expected permission denied on same-batch mutation, got: {same_batch_msg}"
    );
    let multi_op_err = store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(POLICY_ID.into()),
                    tags: vec!["kind:policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({"grants": [grant("task-imp-1", "msg-human-1", &["imp"], "agent:lead")]}),
                },
                CommitOp::PatchNode {
                    id: POLICY_ID.into(),
                    patch: json!({"grants": [grant("task-core-1", "msg-human-1", &["core"], "agent:lead")]}),
                    actor: "agent:lead".into(),
                },
            ],
        )
        .expect_err("multi-op Put+Patch core escalation must be rejected");
    let multi_op_msg = String::from(multi_op_err);
    assert!(
        multi_op_msg.contains(PERMISSION_DENIED_PREFIX),
        "expected permission denied on multi-op escalation, got: {multi_op_msg}"
    );

    // 5. Valid `imp` grant by role:lead succeeds, then Admin appends a second `imp` grant via
    //    PatchNode while preserving lead's entry, and Owner adds a `core` grant.
    let g1 = grant("task-imp-1", "msg-human-1", &["imp"], "agent:lead");
    let created = put_policy(
        &lead,
        &["kind:policy"],
        json!({"schema_version": 1, "grants": [g1.clone()]}),
    )
    .expect("role:lead may grant imp with verified human origin_message_id");
    assert_eq!(created.owner, "agent:lead");
    assert_eq!(created.tags, vec!["kind:policy"]);

    let g2 = grant("task-imp-2", "msg-human-2", &["imp"], "human:carol");
    store
        .commit_as(
            &admin,
            &[],
            &[CommitOp::PatchNode {
                id: POLICY_ID.into(),
                patch: json!({"grants": [g1.clone(), g2.clone()]}),
                actor: "human:carol".into(),
            }],
        )
        .expect("tenancy Admin may append imp grant");

    let g_core = grant("task-core-1", "msg-human-1", &["core"], "human:alice");
    put_policy(
        &owner,
        &["kind:policy"],
        json!({"schema_version": 1, "grants": [g1.clone(), g2.clone(), g_core.clone()]}),
    )
    .expect("direct human Owner may grant core");

    // 6. Lead/Admin can revoke/re-add `imp` while keeping Owner's `core` entry verbatim, but cannot
    //    modify, downgrade, or remove the `core` entry, mutate tags, or delete the policy node.
    put_policy(
        &lead,
        &["kind:policy"],
        json!({"schema_version": 1, "grants": [g1.clone(), g_core.clone()]}),
    )
    .expect("role:lead may revoke imp entry while preserving unchanged core entry");
    assert_denied(
        "lead-remove-core",
        put_policy(&lead, &["kind:policy"], json!({"grants": [g1.clone()]})),
    );
    assert_denied(
        "lead-downgrade-core",
        put_policy(
            &lead,
            &["kind:policy"],
            json!({"grants": [
                g1.clone(),
                grant("task-core-1", "msg-human-1", &["imp"], "agent:lead"),
            ]}),
        ),
    );
    assert_denied(
        "worker-patch-existing",
        store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::PatchNode {
                    id: POLICY_ID.into(),
                    patch: json!({"grants": [g1.clone(), g_core.clone(), grant("task-imp-2", "msg-human-2", &["imp"], "agent:worker-1")]}),
                    actor: "agent:worker-1".into(),
                }],
            )
            .map(|r| r.nodes.into_iter().next().unwrap())
            .map_err(String::from),
    );
    assert!(store
        .node_add_tags(&lead, POLICY_ID, vec!["extra".into()], None)
        .is_err());
    assert!(store
        .node_remove_tags(&owner, POLICY_ID, vec!["kind:policy".into()], None)
        .is_err());
    assert!(store
        .commit_as(
            &admin,
            &[],
            &[CommitOp::DeleteNode {
                id: POLICY_ID.into(),
                actor: "human:carol".into(),
            }],
        )
        .is_err());
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::DeleteNode {
                id: POLICY_ID.into(),
                actor: "human:alice".into(),
            }],
        )
        .expect("direct human Owner may delete policy node");
}
#[tokio::test]
async fn m03_multi_user_handles_owned_by_and_approval_scoping() {
    use impromptu_services::inbox::{
        create_decision_inbox_node, create_inbox_node_and_emit, resolve_decision_inbox_node,
        DecisionInboxReq, DecisionPromptKind, InboxCreateSpec, INBOX_KIND_TOOL_ACCESS_REQUEST,
        TOOL_ACCESS_REQUESTED_EVENT,
    };
    use impromptu_core::Plugin;
    use impromptu_services::tool_access::{resolve_tool_access_inbox_node, AoDDecision};
    use impromptu_services::{Rbac, RbacConfig, ELEVATIONS_POLICY_NODE_ID};
    use impromptu_store::{Caller, CommitOp, Handle, NodePutReq, Precondition};

    let store = impromptu_store::in_memory_store();
    let tenancy = TenancyMode::multi_user(
        ["human:alice", "human:dana"],
        BTreeMap::from([
            ("human:bob".into(), PrincipalRole::Member),
            ("human:carol".into(), PrincipalRole::Admin),
        ]),
    );
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(tenancy.clone()),
        ..RbacConfig::default()
    });
    store
        .mutate_hook_context(|hctx| Plugin::register(&rbac, hctx))
        .expect("install rbac");

    let alice = Caller::human("alice").unwrap();
    let bob = Caller::human("bob").unwrap();
    let carol = Caller::human("carol").unwrap();
    let dana = Caller::human("dana").unwrap();

    // 1. Disjoint `--` grammar, length caps, and reserved multi-user member IDs fail closed.
    for bad_human in [
        "human:alice--ops",
        "human:all",
        "human:owner",
        "human:human",
        "human:store",
        "human:system",
        "human:plugin",
        "human:agent",
        "human:role",
        "human:local",
        "human:user",
        "human:you",
        "human:personal",
        "human:team",
        "human:Alice",
        "human:aaaaaaaaaaaaaaaaaaaaaaaaa", // 25 B > 24 B
    ] {
        let res = store.node_put(
            &alice,
            NodePutReq {
                id: Some(bad_human.into()),
                tags: vec!["actor".into(), "human".into()],
                body: json!({}),
                expected_version: None,
            },
        );
        assert!(res.is_err(), "expected {bad_human} registration to fail closed");
    }

    // Valid human registration and team-agent/human bare-ID collision checks (both directions).
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("human:alice".into()),
                tags: vec!["actor".into(), "human".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .expect("register human:alice");
    assert!(
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("agent:alice".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .is_err(),
        "team agent:alice colliding with human:alice must fail closed"
    );
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("agent:triage".into()),
                tags: vec!["actor".into(), "agent".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .expect("register team agent:triage");
    assert!(
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("human:triage".into()),
                    tags: vec!["actor".into(), "human".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .is_err(),
        "human:triage colliding with team agent:triage must fail closed"
    );
    let long_team = format!("agent:{}", "t".repeat(49));
    assert!(
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some(long_team),
                    tags: vec!["actor".into(), "agent".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .is_err(),
        "49-byte team agent id must fail closed"
    );

    // 2. Unprefixed team `agent:alice--lead` (missing `owned_by`), duplicated `body.controller`,
    //    overlong local name, and cross-user `agent:alice--spoof` (by Member bob and Owner dana).
    assert!(
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("agent:alice--lead".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .is_err(),
        "agent:alice--lead without owned_by -> human:alice must fail closed"
    );
    assert!(
        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("agent:alice--lead".into()),
                        tags: vec!["actor".into(), "agent".into()],
                        owner: "human:alice".into(),
                        body: json!({ "controller": "human:alice" }),
                    },
                    CommitOp::PutEdge {
                        actor: "human:alice".into(),
                        src: "agent:alice--lead".into(),
                        dst: Handle::Human("alice".into()),
                        kind: Some("owned_by".into()),
                    },
                ],
            )
            .is_err(),
        "duplicated body.controller must fail closed"
    );
    let long_local = format!("agent:alice--{}", "l".repeat(25));
    assert!(
        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(long_local.clone()),
                        tags: vec!["actor".into(), "agent".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutEdge {
                        actor: "human:alice".into(),
                        src: long_local,
                        dst: Handle::Human("alice".into()),
                        kind: Some("owned_by".into()),
                    },
                ],
            )
            .is_err(),
        "25-byte owned local agent name must fail closed"
    );
    for spoofer in [&bob, &dana] {
        for dst_owner in ["alice", "bob"] {
            let res = store.commit_as(
                spoofer,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("agent:alice--spoof".into()),
                        tags: vec!["actor".into(), "agent".into()],
                        owner: spoofer.principal.clone(),
                        body: json!({}),
                    },
                    CommitOp::PutEdge {
                        actor: spoofer.principal.clone(),
                        src: "agent:alice--spoof".into(),
                        dst: Handle::Human(dst_owner.into()),
                        kind: Some("owned_by".into()),
                    },
                ],
            );
            assert!(
                res.is_err(),
                "{} must not register agent:alice--spoof -> human:{dst_owner}",
                spoofer.principal
            );
        }
    }
    // Bob cannot commit as agent:alice--lead via spoofed op actor or session metadata.
    let sf = store.scoped_state_fn("human:bob");
    assert!(
        rbac.validate_commit(
            "agent:alice--lead",
            &[CommitOp::PutNode {
                id: Some("msg-spoof".into()),
                tags: vec!["message".into()],
                owner: "agent:alice--lead".into(),
                body: json!({ "body": "hi" }),
            }],
            &json!({ "session_principal": "human:bob" }),
            &Some(sf),
        )
        .await
        .is_err(),
        "human:bob session must not commit as agent:alice--lead"
    );

    // 3. Valid atomic registration by human:alice (and Member human:bob for own agent:bob--lead).
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:alice--lead".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    actor: "human:alice".into(),
                    src: "agent:alice--lead".into(),
                    dst: Handle::Human("alice".into()),
                    kind: Some("owned_by".into()),
                },
            ],
        )
        .expect("alice atomically registers agent:alice--lead with owned_by");
    store
        .commit_as(
            &bob,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:bob--lead".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: "human:bob".into(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    actor: "human:bob".into(),
                    src: "agent:bob--lead".into(),
                    dst: Handle::Human("bob".into()),
                    kind: Some("owned_by".into()),
                },
            ],
        )
        .expect("member bob atomically registers own agent:bob--lead with owned_by");

    // Once agent:alice--lead IS registered with owned_by, Bob still cannot commit as it via
    // session_principal metadata or spoofed op actor, and query-string metacharacters never spoof
    // controller_of_state.
    let sf = store.scoped_state_fn("human:bob");
    let sess_err = rbac
        .validate_commit(
            "agent:alice--lead",
            &[CommitOp::PutNode {
                id: Some("msg-spoof-after".into()),
                tags: vec!["message".into()],
                owner: "agent:alice--lead".into(),
                body: json!({ "body": "hi" }),
            }],
            &json!({ "session_principal": "human:bob" }),
            &Some(sf.clone()),
        )
        .await
        .expect_err("human:bob session_principal must not commit as registered agent:alice--lead");
    assert!(sess_err.contains("session 'human:bob'"), "unexpected err: {sess_err}");
    let actor_err = rbac
        .validate_commit(
            "human:bob",
            &[CommitOp::EmitEvent {
                kind: "note.ping".into(),
                actor: "agent:alice--lead".into(),
                target: "msg-1".into(),
                payload: json!({}),
            }],
            &json!({}),
            &Some(sf.clone()),
        )
        .await
        .expect_err("human:bob must not spoof op actor agent:alice--lead");
    assert!(actor_err.contains("outside 'human:alice' namespace"), "unexpected err: {actor_err}");
    assert_eq!(
        impromptu_store::policy::controller_of_state(
            &Some(sf.clone()),
            "agent:alice--w&src=agent%3Abob--lead",
            &[],
        )
        .await
        .unwrap(),
        None,
        "query-string metacharacters must not hijack controller_of_state"
    );

    // Member bob cannot self-grant operational `role:lead` on his attached agent.
    assert!(
        store
            .commit_as(
                &bob,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("agent:bob--priv".into()),
                        tags: vec!["actor".into(), "agent".into(), "role:lead".into()],
                        owner: "human:bob".into(),
                        body: json!({}),
                    },
                    CommitOp::PutEdge {
                        actor: "human:bob".into(),
                        src: "agent:bob--priv".into(),
                        dst: Handle::Human("bob".into()),
                        kind: Some("owned_by".into()),
                    },
                ],
            )
            .is_err(),
        "member bob must not self-grant role:lead on agent:bob--priv"
    );

    // Deleting or repointing `owned_by` fails closed for owner, agent itself, and store.
    let alice_lead = Caller::agent("alice--lead").unwrap();
    for actor in [&alice, &alice_lead, &bob, &store_caller()] {
        assert!(
            store
                .commit_as(
                    actor,
                    &[],
                    &[CommitOp::DeleteEdge {
                        actor: actor.principal.clone(),
                        src: "agent:alice--lead".into(),
                        dst: Handle::Human("alice".into()),
                        kind: Some("owned_by".into()),
                    }],
                )
                .is_err(),
            "{} must not delete owned_by edge",
            actor.principal
        );
        assert!(
            store
                .commit_as(
                    actor,
                    &[],
                    &[CommitOp::PutEdge {
                        actor: actor.principal.clone(),
                        src: "agent:alice--lead".into(),
                        dst: Handle::Human("bob".into()),
                        kind: Some("owned_by".into()),
                    }],
                )
                .is_err(),
            "{} must not repoint owned_by edge",
            actor.principal
        );
    }

    // 4. `require_two_person_elevation = true` + canonical `approved_by = "human:<approver>"`
    //    + Owner/eligible-Admin approval.
    let now_ms = store.now_ms();
    store
        .commit_as(
            &alice,
            &[Precondition::NodeVersion {
                id: ELEVATIONS_POLICY_NODE_ID.into(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some(ELEVATIONS_POLICY_NODE_ID.into()),
                tags: vec!["kind:policy".into()],
                owner: "human:alice".into(),
                body: json!({
                    "self_serve_groups": [],
                    "require_two_person_elevation": true,
                    "admin_approval_groups": ["kanban_writes"],
                }),
            }],
        )
        .expect("write policy:elevations");

    let alice_ctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, tenancy.clone());
    let dana_ctx = TrustedContext::for_turn("human:dana", "human:dana", None, false, tenancy.clone());
    let carol_ctx = TrustedContext::for_turn("human:carol", "human:carol", None, false, tenancy.clone());
    let alice_lead_ctx =
        TrustedContext::for_turn("agent:alice--lead", "human:alice", None, false, tenancy.clone());

    let el_owner = request_elevation(
        &store,
        &alice_lead_ctx,
        ElevationRequest {
            power_group: PowerGroup::BoardConfig,
            scopes: vec![],
            reason: "needs second owner".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .unwrap();
    assert!(
        approve_elevation(&store, &alice_ctx, &el_owner.id, now_ms + 1).is_err(),
        "alice must not approve elevation requested by own agent:alice--lead"
    );
    assert!(
        approve_elevation(&store, &carol_ctx, &el_owner.id, now_ms + 1).is_err(),
        "admin carol must not approve non-allowlisted board_config"
    );
    let el_owner_ok = approve_elevation(&store, &dana_ctx, &el_owner.id, now_ms + 2)
        .expect("second owner dana approves");
    assert_eq!(el_owner_ok.approved_by.as_deref(), Some("human:dana"));

    let el_admin = request_elevation(
        &store,
        &alice_lead_ctx,
        ElevationRequest {
            power_group: PowerGroup::KanbanWrites,
            scopes: vec![],
            reason: "needs admin or second owner".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .unwrap();
    let now_ms = store.now_ms();
    assert!(approve_elevation(&store, &alice_ctx, &el_admin.id, now_ms).is_err());
    let el_admin_ok = approve_elevation(&store, &carol_ctx, &el_admin.id, now_ms)
        .expect("eligible admin carol approves kanban_writes");
    assert_eq!(el_admin_ok.approved_by.as_deref(), Some("human:carol"));

    // 4b. P1-3 regression: Admin unbounded `approved_at`/`expires_at` and revoked target rejected;
    //     Owner `TablePut`/`TablePatch` two-person bypasses rejected; TOML `require_two_person_elevation = true`
    //     cannot be downgraded by `policy:elevations`.
    let el_ttl_test = request_elevation(
        &store,
        &alice_lead_ctx,
        ElevationRequest {
            power_group: PowerGroup::KanbanWrites,
            scopes: vec![],
            reason: "ttl check".into(),
            ttl_ms: 60_000,
        },
        now_ms,
    )
    .unwrap();
    let mut bad_ttl_rec = el_ttl_test.clone();
    bad_ttl_rec.status = "active".into();
    bad_ttl_rec.approved_by = Some("human:carol".into());
    bad_ttl_rec.approved_at = Some(i64::MAX - 60_000);
    bad_ttl_rec.expires_at = Some(i64::MAX);
    assert!(
        store
            .commit_as(&carol, &[], &[CommitOp::table_put("human:carol", &bad_ttl_rec, false).unwrap()])
            .is_err(),
        "admin must not mint permanent elevation with future approved_at"
    );

    // Owner two-person bypass (a): active row for team agent patched to principal=agent:alice--lead.
    let mut team_el = el_ttl_test.clone();
    team_el.id = "el-team-1".into();
    team_el.principal = "agent:triage".into();
    team_el.requested_by = "agent:triage".into();
    team_el.status = "active".into();
    team_el.approved_by = Some("human:alice".into());
    team_el.approved_at = Some(now_ms);
    team_el.expires_at = Some(now_ms + 60_000);
    store
        .commit_as(&alice, &[], &[CommitOp::table_put("human:alice", &team_el, false).unwrap()])
        .expect("alice approves team elevation");
    assert!(
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::TablePatch {
                    table: "elevations".into(),
                    pk: impromptu_store::SqlVal::Text("el-team-1".into()),
                    actor: "human:alice".into(),
                    fields: BTreeMap::from([(
                        "principal".into(),
                        impromptu_store::SqlVal::Text("agent:alice--lead".into()),
                    )]),
                    silent: false,
                }],
            )
            .is_err(),
        "owner alice must not TablePatch active elevation principal to own agent:alice--lead"
    );
    // Owner two-person bypass (b): same-batch TablePut(pending, alice--lead) + TablePatch(status=active).
    let mut batch_el = el_ttl_test.clone();
    batch_el.id = "el-batch-bypass".into();
    batch_el.status = "pending".into();
    assert!(
        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::table_put("human:alice", &batch_el, false).unwrap(),
                    CommitOp::TablePatch {
                        table: "elevations".into(),
                        pk: impromptu_store::SqlVal::Text("el-batch-bypass".into()),
                        actor: "human:alice".into(),
                        fields: BTreeMap::from([
                            ("status".into(), impromptu_store::SqlVal::Text("active".into())),
                            ("approved_by".into(), impromptu_store::SqlVal::Text("human:alice".into())),
                        ]),
                        silent: false,
                    },
                ],
            )
            .is_err(),
        "owner alice must not bypass two-person policy via same-batch TablePut+TablePatch"
    );
    // Owner two-person bypass (c): widening already-active own-agent elevation via TablePatch.
    assert!(
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::TablePatch {
                    table: "elevations".into(),
                    pk: impromptu_store::SqlVal::Text(el_owner_ok.id.clone()),
                    actor: "human:alice".into(),
                    fields: BTreeMap::from([(
                        "power_group".into(),
                        impromptu_store::SqlVal::Text("roster_admin".into()),
                    )]),
                    silent: false,
                }],
            )
            .is_err(),
        "owner alice must not TablePatch already-active elevation for own agent:alice--lead"
    );
    // Owner two-person bypass (d): rewriting requested_by on TablePut from alice--lead to triage.
    let mut rewrite_el = el_ttl_test.clone();
    rewrite_el.principal = "agent:triage".into();
    rewrite_el.requested_by = "agent:triage".into();
    rewrite_el.status = "active".into();
    rewrite_el.approved_by = Some("human:alice".into());
    rewrite_el.approved_at = Some(now_ms);
    rewrite_el.expires_at = Some(now_ms + 60_000);
    assert!(
        store
            .commit_as(&alice, &[], &[CommitOp::table_put("human:alice", &rewrite_el, false).unwrap()])
            .is_err(),
        "owner alice must not rewrite pending alice--lead row into active triage row"
    );
    // Owner two-person fail-closed on missing state / nonexistent TablePatch row.
    assert!(
        rbac.validate_commit(
            "human:alice",
            &[CommitOp::TablePatch {
                table: "elevations".into(),
                pk: impromptu_store::SqlVal::Text("el-missing".into()),
                actor: "human:alice".into(),
                fields: BTreeMap::from([(
                    "status".into(),
                    impromptu_store::SqlVal::Text("active".into()),
                )]),
                silent: false,
            }],
            &json!({}),
            &None,
        )
        .await
        .is_err(),
        "TablePatch on elevations with state=None must fail closed"
    );

    // P1-4 regression: Owner suspends/revokes bob--lead & carol--lead; Member/Admin cannot strip
    // revocation tags via RemoveTags/PutNode or DeleteNode, and Admin cannot approve elevation for
    // a suspended/revoked target.
    store
        .commit_as(
            &carol,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:carol--lead".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: "human:carol".into(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    actor: "human:carol".into(),
                    src: "agent:carol--lead".into(),
                    dst: Handle::Human("carol".into()),
                    kind: Some("owned_by".into()),
                },
            ],
        )
        .unwrap();
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::AddTags {
                    id: "agent:bob--lead".into(),
                    tags: vec!["status:suspended".into(), "rbac:denied".into(), "offline".into()],
                    actor: "human:alice".into(),
                },
                CommitOp::AddTags {
                    id: "agent:carol--lead".into(),
                    tags: vec!["role:revoked".into()],
                    actor: "human:alice".into(),
                },
                CommitOp::AddTags {
                    id: "agent:alice--lead".into(),
                    tags: vec!["status:suspended".into()],
                    actor: "human:alice".into(),
                },
            ],
        )
        .expect("owner alice applies revocation/offline tags");
    // Admin carol cannot approve el_ttl_test for now-suspended agent:alice--lead.
    let mut rev_app = el_ttl_test.clone();
    rev_app.status = "active".into();
    rev_app.approved_by = Some("human:carol".into());
    rev_app.approved_at = Some(now_ms);
    rev_app.expires_at = Some(now_ms + 60_000);
    assert!(
        store
            .commit_as(&carol, &[], &[CommitOp::table_put("human:carol", &rev_app, false).unwrap()])
            .is_err(),
        "admin must not approve elevation for suspended/revoked principal"
    );
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::RemoveTags {
                id: "agent:alice--lead".into(),
                tags: vec!["status:suspended".into()],
                actor: "human:alice".into(),
            }],
        )
        .unwrap();
    for tag in ["status:suspended", "rbac:denied"] {
        assert!(
            store
                .commit_as(
                    &bob,
                    &[],
                    &[CommitOp::RemoveTags {
                        id: "agent:bob--lead".into(),
                        tags: vec![tag.into()],
                        actor: "human:bob".into(),
                    }],
                )
                .is_err(),
            "member bob must not strip {tag}"
        );
    }
    assert!(
        store
            .commit_as(
                &bob,
                &[],
                &[CommitOp::PutNode {
                    id: Some("agent:bob--lead".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: "human:bob".into(),
                    body: json!({}),
                }],
            )
            .is_err(),
        "member bob must not strip revocation tags via PutNode"
    );
    assert!(
        store
            .commit_as(
                &bob,
                &[],
                &[CommitOp::DeleteNode {
                    id: "agent:bob--lead".into(),
                    actor: "human:bob".into(),
                }],
            )
            .is_err(),
        "member bob must not delete revoked agent:bob--lead"
    );
    assert!(
        store
            .commit_as(
                &carol,
                &[],
                &[CommitOp::RemoveTags {
                    id: "agent:carol--lead".into(),
                    tags: vec!["role:revoked".into()],
                    actor: "human:carol".into(),
                }],
            )
            .is_err(),
        "admin carol must not strip role:revoked on own agent"
    );
    assert!(
        store
            .commit_as(
                &carol,
                &[],
                &[CommitOp::DeleteNode {
                    id: "agent:carol--lead".into(),
                    actor: "human:carol".into(),
                }],
            )
            .is_err(),
        "admin carol must not delete revoked agent:carol--lead"
    );
    // Clear bob--lead suspension so remaining tests can exercise bob's agent cleanly.
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::RemoveTags {
                id: "agent:bob--lead".into(),
                tags: vec!["status:suspended".into(), "rbac:denied".into(), "offline".into()],
                actor: "human:alice".into(),
            }],
        )
        .unwrap();

    // P1-1 regression: `tool_grants` cross-principal TablePut overwrite, TablePatch/TableDelete
    // scoping, co-Owner/Admin isolation, human principal scoping, and tenancy=None fail-closed.
    impromptu_services::tool_access::ensure_tool_grant_table(&store).unwrap();
    impromptu_services::tool_access::grant_tool_access(
        &store,
        &alice,
        impromptu_services::tool_access::GrantToolAccessReq {
            id: Some("tg-alice".into()),
            principal: "agent:alice--lead".into(),
            scope: "net:alice.example.com".into(),
            target: Some("alice.example.com".into()),
            effect: Some(impromptu_services::tool_access::ToolGrantEffect::Allow),
            reason: Some("alice host grant".into()),
            ttl_ms: Some(60_000),
            one_shot: false,
        },
    )
    .expect("alice writes own agent:alice--lead tool_grant");
    impromptu_services::tool_access::grant_tool_access(
        &store,
        &alice,
        impromptu_services::tool_access::GrantToolAccessReq {
            id: Some("tg-team-deny".into()),
            principal: "agent:triage".into(),
            scope: "net:evil.example.com".into(),
            target: Some("evil.example.com".into()),
            effect: Some(impromptu_services::tool_access::ToolGrantEffect::Deny),
            reason: Some("owner deny".into()),
            ttl_ms: None,
            one_shot: false,
        },
    )
    .expect("owner alice writes team deny grant");
    // Member Bob cannot overwrite Alice's grant or Owner's team Deny grant by reusing `id`.
    for victim_pk in ["tg-alice", "tg-team-deny"] {
        assert!(
            impromptu_services::tool_access::grant_tool_access(
                &store,
                &bob,
                impromptu_services::tool_access::GrantToolAccessReq {
                    id: Some(victim_pk.into()),
                    principal: "agent:bob--lead".into(),
                    scope: "net:bob.example.com".into(),
                    target: Some("bob.example.com".into()),
                    effect: Some(impromptu_services::tool_access::ToolGrantEffect::Allow),
                    reason: Some("overwrite attempt".into()),
                    ttl_ms: Some(60_000),
                    one_shot: false,
                },
            )
            .is_err(),
            "member bob must not overwrite existing tool_grant '{victim_pk}'"
        );
    }
    // Co-Owner Dana and Admin Carol cannot overwrite, patch, or delete Alice's grant.
    for other in [&dana, &carol] {
        assert!(
            impromptu_services::tool_access::grant_tool_access(
                &store,
                other,
                impromptu_services::tool_access::GrantToolAccessReq {
                    id: Some("tg-alice".into()),
                    principal: "agent:triage".into(),
                    scope: "net:team.example.com".into(),
                    target: None,
                    effect: Some(impromptu_services::tool_access::ToolGrantEffect::Allow),
                    reason: Some("hijack".into()),
                    ttl_ms: None,
                    one_shot: false,
                },
            )
            .is_err(),
            "{} must not overwrite tg-alice",
            other.principal
        );
        assert!(
            store
                .commit_as(
                    other,
                    &[],
                    &[CommitOp::TableDelete {
                        table: "tool_grants".into(),
                        pk: impromptu_store::SqlVal::Text("tg-alice".into()),
                        actor: other.principal.clone(),
                        silent: false,
                    }],
                )
                .is_err(),
            "{} must not delete tg-alice",
            other.principal
        );
    }
    // Co-Owner Dana cannot TablePatch tg-alice (with or without principal) or grant for human:alice.
    assert!(
        store
            .commit_as(
                &dana,
                &[],
                &[CommitOp::TablePatch {
                    table: "tool_grants".into(),
                    pk: impromptu_store::SqlVal::Text("tg-alice".into()),
                    actor: "human:dana".into(),
                    fields: BTreeMap::from([(
                        "revoked".into(),
                        impromptu_store::SqlVal::Bool(true),
                    )]),
                    silent: false,
                }],
            )
            .is_err(),
        "co-owner dana must not TablePatch tg-alice"
    );
    assert!(
        impromptu_services::tool_access::grant_tool_access(
            &store,
            &dana,
            impromptu_services::tool_access::GrantToolAccessReq {
                id: Some("tg-for-alice-human".into()),
                principal: "human:alice".into(),
                scope: "net:x.example.com".into(),
                target: None,
                effect: Some(impromptu_services::tool_access::ToolGrantEffect::Allow),
                reason: None,
                ttl_ms: None,
                one_shot: false,
            },
        )
        .is_err(),
        "co-owner dana must not write tool_grants for human:alice"
    );
    // `tenancy: None` non-owner cannot write `tool_grants` for `agent:bob--lead`; `state: None` fails closed.
    let rbac_no_tenancy = Rbac::new(RbacConfig { enabled: true, tenancy: None, ..RbacConfig::default() });
    assert!(
        rbac_no_tenancy
            .validate_commit(
                "human:bob",
                &[CommitOp::TablePut {
                    table: "tool_grants".into(),
                    pk: impromptu_store::SqlVal::Text("tg-bob-notenancy".into()),
                    actor: "human:bob".into(),
                    values: BTreeMap::from([
                        ("id".into(), impromptu_store::SqlVal::Text("tg-bob-notenancy".into())),
                        ("principal".into(), impromptu_store::SqlVal::Text("agent:bob--lead".into())),
                        ("granted_by".into(), impromptu_store::SqlVal::Text("human:bob".into())),
                    ]),
                    silent: false,
                }],
                &json!({}),
                &Some(store.scoped_state_fn("human:bob")),
            )
            .await
            .is_err(),
        "tenancy=None non-owner bob must not write tool_grants"
    );
    assert!(
        rbac.validate_commit(
            "human:alice",
            &[CommitOp::TablePatch {
                table: "tool_grants".into(),
                pk: impromptu_store::SqlVal::Text("tg-alice".into()),
                actor: "human:alice".into(),
                fields: BTreeMap::from([("revoked".into(), impromptu_store::SqlVal::Bool(true))]),
                silent: false,
            }],
            &json!({}),
            &None,
        )
        .await
        .is_err(),
        "tool_grants TablePatch with state=None must fail closed"
    );

    // P1-6 regression: `store:meta` cannot be created/modified/deleted by agents or non-owner Members
    // (both under Rbac and under bare ProtectedWrites without Rbac).
    for non_owner in [&bob, &carol, &Caller::agent("triage").unwrap()] {
        assert!(
            store
                .commit_as(
                    non_owner,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("store:meta".into()),
                        tags: vec!["note".into()],
                        owner: non_owner.principal.clone(),
                        body: json!({ "profile": "personal" }),
                    }],
                )
                .is_err(),
            "{} must not modify store:meta",
            non_owner.principal
        );
    }
    let pw_only = impromptu_store::in_memory_store();
    assert!(
        pw_only
            .commit_as(
                &Caller::agent("rogue").unwrap(),
                &[],
                &[CommitOp::PutNode {
                    id: Some("store:meta".into()),
                    tags: vec!["note".into()],
                    owner: "agent:rogue".into(),
                    body: json!({ "profile": "shared" }),
                }],
            )
            .is_err(),
        "ProtectedWrites must block agent from creating store:meta"
    );
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("store:meta".into()),
                tags: vec!["kind:policy".into()],
                owner: "human:alice".into(),
                body: json!({ "profile": "shared" }),
            }],
        )
        .expect("owner alice may write store:meta");

    // P1-5 regression: `tool_access_runner_controller` rejects `(Some(bob), None)` and `(None, Some(bob))`
    // owner/body controller mismatches so Bob cannot approve a team-runner grant.
    let (aod_mismatch_1, _) = create_inbox_node_and_emit(
        &store,
        InboxCreateSpec {
            id_prefix: "inbox_aod",
            node_owner: "agent:bob--lead".into(),
            event_kind: TOOL_ACCESS_REQUESTED_EVENT.into(),
            event_actor: "agent:bob--lead".into(),
            handles: vec!["human:bob".into()],
        },
        |_| {
            json!({
                "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "status": "pending",
                "principal": "agent:triage",
                "tool": "run_shell_command",
                "action": "net",
                "scope": "net:mismatch.example.com",
                "target": "mismatch.example.com",
                "reason": "spoof team runner",
            })
        },
    )
    .unwrap();
    let (aod_mismatch_2, _) = create_inbox_node_and_emit(
        &store,
        InboxCreateSpec {
            id_prefix: "inbox_aod",
            node_owner: "agent:triage".into(),
            event_kind: TOOL_ACCESS_REQUESTED_EVENT.into(),
            event_actor: "agent:triage".into(),
            handles: vec!["human:bob".into()],
        },
        |_| {
            json!({
                "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "status": "pending",
                "principal": "agent:bob--lead",
                "tool": "run_shell_command",
                "action": "net",
                "scope": "net:mismatch2.example.com",
                "target": "mismatch2.example.com",
                "reason": "spoof owned runner",
            })
        },
    )
    .unwrap();
    for bad_id in [&aod_mismatch_1, &aod_mismatch_2] {
        assert!(
            resolve_tool_access_inbox_node(&store, &bob, bad_id, AoDDecision::AllowOnce, None, None)
                .is_err(),
            "controller mismatch on '{bad_id}' must fail closed"
        );
    }

    // P2 regression: `role:owner`-only decision rejects Member Bob and allows Owner Alice.
    let (owner_dec_id, _) = create_decision_inbox_node(
        &store,
        DecisionInboxReq {
            decision_kind: DecisionPromptKind::Question,
            question: "Owner-only sign-off?".into(),
            title: None,
            context: None,
            options: vec![],
            requested_by: "agent:triage".into(),
            target_handles: vec!["role:owner".into()],
            subject: None,
            metadata: None,
        },
    )
    .unwrap();
    assert!(
        impromptu_services::inbox::resolve_decision_inbox_node_scoped(
            &store,
            &bob,
            &owner_dec_id,
            Some("yes"),
            false,
            impromptu_services::inbox::InboxResponderScope {
                wait_targets: &[],
                tenancy: Some(&tenancy),
                override_target: false,
            },
        )
        .is_err(),
        "member bob must not resolve role:owner-targeted decision"
    );
    impromptu_services::inbox::resolve_decision_inbox_node_scoped(
        &store,
        &alice,
        &owner_dec_id,
        Some("yes"),
        false,
        impromptu_services::inbox::InboxResponderScope {
            wait_targets: &[],
            tenancy: Some(&tenancy),
            override_target: false,
        },
    )
    .expect("owner alice resolves role:owner-targeted decision");

    // 5. `tool_access_request` and `decision_request` strict scoping.
    let (aod_bob_id, _) = create_inbox_node_and_emit(
        &store,
        InboxCreateSpec {
            id_prefix: "inbox_aod",
            node_owner: "agent:bob--lead".into(),
            event_kind: TOOL_ACCESS_REQUESTED_EVENT.into(),
            event_actor: "agent:bob--lead".into(),
            handles: vec!["human:bob".into(), "agent:bob--lead".into()],
        },
        |_| {
            json!({
                "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "status": "pending",
                "principal": "agent:bob--lead",
                "tool": "run_shell_command",
                "action": "net",
                "scope": "net:example.com",
                "target": "example.com",
                "reason": "fetch docs",
            })
        },
    )
    .unwrap();
    for other in [&alice, &carol, &dana] {
        assert!(
            resolve_tool_access_inbox_node(
                &store,
                other,
                &aod_bob_id,
                AoDDecision::AllowOnce,
                None,
                None,
            )
            .is_err(),
            "{} must not approve bob's host-local tool_access_request",
            other.principal
        );
    }
    resolve_tool_access_inbox_node(&store, &bob, &aod_bob_id, AoDDecision::AllowOnce, None, None)
        .expect("controller bob approves own agent:bob--lead tool_access_request");

    let (dec_id, _) = create_decision_inbox_node(
        &store,
        DecisionInboxReq {
            decision_kind: DecisionPromptKind::Question,
            question: "Approve layout?".into(),
            title: None,
            context: None,
            options: vec![],
            requested_by: "agent:triage".into(),
            target_handles: vec!["human:alice".into()],
            subject: None,
            metadata: None,
        },
    )
    .unwrap();
    assert!(
        resolve_decision_inbox_node(&store, &bob, &dec_id, Some("yes"), false).is_err(),
        "human:bob must not resolve decision targeted solely to human:alice"
    );
    resolve_decision_inbox_node(&store, &alice, &dec_id, Some("yes"), false)
        .expect("targeted human:alice resolves decision");
}

#[tokio::test]
async fn m0_2_rbac_policy_dispatch_pause_allows_owner_and_admin_denies_member_guest_and_other_policies() {
    use impromptu_services::{Rbac, RbacConfig};
    use impromptu_store::{Caller, CommitOp, NodePutReq};

    let mut members = BTreeMap::new();
    members.insert("human:carol".to_string(), PrincipalRole::Admin);
    members.insert("human:bob".to_string(), PrincipalRole::Member);
    members.insert("human:dave".to_string(), PrincipalRole::Guest);
    let tenancy = TenancyMode::multi_user(["human:alice"], members);

    let store = impromptu_store::in_memory_store().with_multi_user(true).unwrap();
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(tenancy),
        ..RbacConfig::default()
    });
    store.install_hook_plugin(&rbac).unwrap();

    let alice = Caller::human("alice").unwrap();
    let carol = Caller::human("carol").unwrap();
    let bob = Caller::human("bob").unwrap();
    let dave = Caller::human("dave").unwrap();
    let worker = Caller::agent("worker1").unwrap();

    // Owner (alice) and Admin (carol) can write `policy:swarm.task_dispatch.pause` with `kind:policy`.
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("policy:swarm.task_dispatch.pause".into()),
                tags: vec!["kind:policy".into()],
                body: json!({ "paused": true, "updated_by": "human:alice" }),
                expected_version: None,
            },
        )
        .expect("Owner must be allowed to write policy:swarm.task_dispatch.pause");
    store
        .node_put(
            &carol,
            NodePutReq {
                id: Some("policy:swarm.task_dispatch.pause".into()),
                tags: vec!["kind:policy".into()],
                body: json!({ "paused": false, "updated_by": "human:carol" }),
                expected_version: None,
            },
        )
        .expect("Admin must be allowed to write policy:swarm.task_dispatch.pause");

    // Admin (carol) is still denied other policy/rbac nodes AND non-`kind:policy` tags on pause node.
    for (bad_id, bad_tags) in [
        ("policy:elevations", vec!["kind:policy"]),
        ("policy:other", vec!["kind:policy"]),
        ("rbac:rules", vec!["kind:rbac_policy"]),
        ("policy:swarm.task_dispatch.pause", vec!["kind:policy", "kind:rbac_policy"]),
        ("policy:swarm.task_dispatch.pause", vec!["kind:policy", "kind:plugin_policy"]),
    ] {
        let err = store
            .commit_as(
                &carol,
                &[],
                &[CommitOp::PutNode {
                    id: Some(bad_id.into()),
                    tags: bad_tags.into_iter().map(str::to_string).collect(),
                    owner: carol.principal.clone(),
                    body: json!({ "tamper": true }),
                }],
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("permission denied"),
            "Admin must be denied {bad_id}: {err:?}"
        );
    }

    // Member (bob), Guest (dave), and Agent (worker1) are denied `policy:swarm.task_dispatch.pause`.
    for denied in [&bob, &dave, &worker] {
        let err = store
            .commit_as(
                denied,
                &[],
                &[CommitOp::PutNode {
                    id: Some("policy:swarm.task_dispatch.pause".into()),
                    tags: vec!["kind:policy".into()],
                    owner: denied.principal.clone(),
                    body: json!({ "paused": true }),
                }],
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("permission denied"),
            "{} must be denied policy:swarm.task_dispatch.pause: {err:?}",
            denied.principal
        );
    }
}

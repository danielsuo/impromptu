//! Behavioral tests for multi-tenant RBAC, instruction provenance, persisted channel ACLs,
//! `ScopedStoreGuard`, and audited time-boxed `Elevation` grants in `impromptu_services`.

use impromptu_core::agent::{ToolCall, TurnState as State};
use impromptu_core::tool::{DoorClass, FuncToolExt};
use impromptu_core::{Func, Output};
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
                json!([RBAC_STATE_HUMAN_GLOB, RBAC_STATE_AGENT_GLOB, RBAC_STATE_ELEV_GLOB, "table:*"])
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

#[path = "support/bin.rs"]
mod test_bin;

#[tokio::test]
async fn r1_p1_oop_impromptu_rbac_authoritative_store_tag_strip_and_clock_rewind() {
    use impromptu_core::StateFn;
    use test_bin::resolve_bare_plugin_exe;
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

    // 2. Authoritative OOP `impromptu-store` loads `impromptu-rbac` (`packages/services/plugin.toml`,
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
    use impromptu_core::agent::TurnToolAuthorizer as ToolAuthorizer;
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

    // Direct non-owner human Admin gets Request and preserves Admin (never Owner/owner provenance).
    let bob_ctx = TrustedContext::for_turn("human:bob", "human:bob", None, false, tenancy.clone());
    assert_eq!(bob_ctx.provenance(), InstructionProvenance::Request);
    assert_eq!(bob_ctx.effective_role(), PrincipalRole::Admin);
    assert!(!bob_ctx.is_owner_directive() && !bob_ctx.has_owner_provenance());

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
async fn rbac_protected_root_approvals_rejects_external_store_origin() {
    use impromptu_core::{Plugin, StateFn};
    use impromptu_services::{register_services_graph_schemas, Rbac, RbacConfig};
    use impromptu_store::{
        Caller, CommitOp, MemoryBackend, NodeKind, NodePutReq, NodeSchema, Store, OMITTED_ACTOR,
        PERMISSION_DENIED_PREFIX,
    };
    use std::sync::Arc;

    const POLICY_ID: &str = "policy:flywheel.protected_root_approvals";
    const EXT_TAG: &str = "origin:external_store";
    const PROMOTED_FROM: &str = "imp-store://store-src-1/node/item-1@v1";

    let store = Store::from_backend(Arc::new(MemoryBackend::new()))
        .ensure_hooks("mem-protected-roots-ext")
        .unwrap();
    store
        .register_graph_schemas(|reg| {
            register_services_graph_schemas(reg)?;
            for kind in ["actor", "task", "message"] {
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
            BTreeMap::from([("human:carol".into(), PrincipalRole::Admin)]),
        )),
        enforce_channel_acls: true,
        ..RbacConfig::default()
    });
    store
        .mutate_hook_context(|hctx| Plugin::register(&rbac, hctx))
        .unwrap();

    let owner = Caller::new("human:alice");
    let admin = Caller::new("human:carol");
    let lead = Caller::new("agent:lead");

    let put_node = |caller: &Caller, id: &str, tags: &[&str], body: serde_json::Value| {
        store
            .node_put(
                caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };
    put_node(&owner, "agent:lead", &["actor", "agent", "role:lead"], json!({}));
    put_node(&owner, "msg-clean", &["message"], json!({"body": "ok"}));
    put_node(&owner, "msg-later-ext", &["message"], json!({"body": "ok"}));
    put_node(
        &owner,
        "msg-promoted-only",
        &["message"],
        json!({"body": "ok", "promoted_from": PROMOTED_FROM}),
    );
    put_node(
        &owner,
        "msg-ext",
        &["message", EXT_TAG],
        json!({"body": "captured", "promoted_from": PROMOTED_FROM}),
    );

    for (id, origin, extra_tags, promoted) in [
        ("task-ext-msg", "msg-ext", &[][..], false),
        ("task-ext-self", "msg-clean", &[EXT_TAG][..], true),
        ("task-promoted-only", "msg-promoted-only", &[][..], true),
        ("task-later-ext-msg", "msg-later-ext", &[][..], false),
        ("task-later-ext-self", "msg-clean", &[][..], false),
        ("task-later-ext-core", "msg-clean", &[][..], false),
        ("task-valid-new", "msg-clean", &[][..], false),
        ("task-valid-owner", "msg-clean", &[][..], false),
    ] {
        let mut tags = vec!["task", "status:approved"];
        tags.extend_from_slice(extra_tags);
        let mut body = json!({"title": id, "status": "approved", "origin_message_id": origin});
        if promoted {
            body["promoted_from"] = json!(PROMOTED_FROM);
        }
        put_node(&owner, id, &tags, body);
    }

    let grant = |task_id: &str, origin: &str, roots: &[&str], granted_by: &str| {
        json!({
            "task_id": task_id,
            "origin_message_id": origin,
            "roots": roots,
            "granted_by": granted_by,
        })
    };
    let put_grants = |caller: &Caller, grants: serde_json::Value| -> Result<(), String> {
        store
            .node_put(
                caller,
                NodePutReq {
                    id: Some(POLICY_ID.into()),
                    tags: vec!["kind:policy".into()],
                    body: json!({"schema_version": 1, "grants": grants}),
                    expected_version: None,
                },
            )
            .map(|_| ())
    };
    let patch_grants = |caller: &Caller, grants: serde_json::Value| -> Result<(), String> {
        store
            .commit_as(
                caller,
                &[],
                &[CommitOp::PatchNode {
                    id: POLICY_ID.into(),
                    patch: json!({"grants": grants}),
                    actor: caller.principal.clone(),
                }],
            )
            .map(|_| ())
            .map_err(String::from)
    };
    let assert_denied = |label: &str, res: Result<(), String>, expect_ext_reason: bool| {
        let err = res.expect_err(&format!("{label}: expected denial"));
        assert!(
            err.contains(PERMISSION_DENIED_PREFIX),
            "{label}: expected permission denied, got: {err}"
        );
        if expect_ext_reason {
            assert!(
                err.contains(EXT_TAG),
                "{label}: expected {EXT_TAG} denial reason, got: {err}"
            );
        }
    };

    // 1. Seed initial policy with promoted_from-only grant (no origin:external_store tag).
    let g_prom_imp = grant("task-promoted-only", "msg-promoted-only", &["imp"], "agent:lead");
    put_grants(&lead, json!([g_prom_imp.clone()]))
        .expect("promoted_from without origin:external_store remains grantable by role:lead");
    let g_prom_both = grant(
        "task-promoted-only",
        "msg-promoted-only",
        &["imp", "core"],
        "human:alice",
    );
    put_grants(&owner, json!([g_prom_both]))
        .expect("promoted_from without origin:external_store remains grantable for core by Owner");
    // Reset to a baseline containing one core and two imp grants to test add, modify, and prune.
    let g_later_msg = grant("task-later-ext-msg", "msg-later-ext", &["imp"], "agent:lead");
    let g_later_self = grant("task-later-ext-self", "msg-clean", &["imp"], "human:carol");
    let g_later_core = grant("task-later-ext-core", "msg-clean", &["core"], "human:alice");
    put_grants(&owner, json!([g_later_core.clone()])).unwrap();
    patch_grants(&lead, json!([g_later_core.clone(), g_later_msg.clone()])).unwrap();
    patch_grants(
        &admin,
        json!([g_later_core.clone(), g_later_msg.clone(), g_later_self.clone()]),
    )
    .unwrap();
    let baseline = vec![g_later_core.clone(), g_later_msg.clone(), g_later_self.clone()];

    // 2. Adding an imp or core grant via PutNode or PatchNode fails closed for Owner, Admin, and
    //    standing role:lead when either origin_message_id (human-owned) or target task is tagged.
    for (tid, origin) in [
        ("task-ext-msg", "msg-ext"),
        ("task-ext-self", "msg-clean"),
    ] {
        for (role, caller, roots, expect_ext) in [
            ("owner-imp", &owner, &["imp"][..], true),
            ("owner-core", &owner, &["core"][..], true),
            ("admin-imp", &admin, &["imp"][..], true),
            ("admin-core", &admin, &["core"][..], false),
            ("lead-imp", &lead, &["imp"][..], true),
            ("lead-core", &lead, &["core"][..], false),
        ] {
            let mut next = baseline.clone();
            next.push(grant(tid, origin, roots, &caller.principal));
            assert_denied(
                &format!("add-put-{role}-{tid}"),
                put_grants(caller, json!(next)),
                expect_ext,
            );
            assert_denied(
                &format!("add-patch-{role}-{tid}"),
                patch_grants(caller, json!(next)),
                expect_ext,
            );
        }
    }

    // 3. Tag existing granted message and tasks after grant creation (including mixed case and
    //    surrounding whitespace); modifying them fails closed while verbatim preservation and
    //    pruning still succeed.
    store
        .node_add_tags(&owner, "msg-later-ext", vec![EXT_TAG.into()], None)
        .unwrap();
    store
        .node_add_tags(
            &owner,
            "task-later-ext-self",
            vec!["ORIGIN:EXTERNAL_STORE".into()],
            None,
        )
        .unwrap();
    store
        .node_add_tags(
            &owner,
            "task-later-ext-core",
            vec![" origin:external_store ".into()],
            None,
        )
        .unwrap();

    for (role, caller) in [("owner", &owner), ("admin", &admin), ("lead", &lead)] {
        for (idx, tid, origin) in [
            (1usize, "task-later-ext-msg", "msg-later-ext"),
            (2usize, "task-later-ext-self", "msg-clean"),
        ] {
            let mut edited = grant(tid, origin, &["imp"], &caller.principal);
            edited["reason"] = json!("updated");
            let mut next = baseline.clone();
            next[idx] = edited;
            assert_denied(
                &format!("mod-put-{role}-{tid}"),
                put_grants(caller, json!(next)),
                true,
            );
            assert_denied(
                &format!("mod-patch-{role}-{tid}"),
                patch_grants(caller, json!(next)),
                true,
            );
        }
        let mut edited_core = grant("task-later-ext-core", "msg-clean", &["core"], &caller.principal);
        edited_core["reason"] = json!("updated");
        let next_core = json!([edited_core, g_later_msg.clone(), g_later_self.clone()]);
        assert_denied(
            &format!("mod-put-{role}-core"),
            put_grants(caller, next_core.clone()),
            role == "owner",
        );
        assert_denied(
            &format!("mod-patch-{role}-core"),
            patch_grants(caller, next_core),
            role == "owner",
        );
    }

    // Adding separate valid grants while keeping now-tagged entries verbatim succeeds.
    let g_new_lead = grant("task-valid-new", "msg-clean", &["imp"], "agent:lead");
    patch_grants(
        &lead,
        json!([
            g_later_core.clone(),
            g_later_msg.clone(),
            g_later_self.clone(),
            g_new_lead.clone(),
        ]),
    )
    .expect("adding valid grant via PatchNode while keeping tainted entries verbatim must succeed");
    let g_new_owner = grant("task-valid-owner", "msg-clean", &["core"], "human:alice");
    put_grants(
        &owner,
        json!([
            g_later_core.clone(),
            g_later_msg.clone(),
            g_later_self.clone(),
            g_new_lead.clone(),
            g_new_owner.clone(),
        ]),
    )
    .expect("adding valid grant via PutNode while keeping tainted entries verbatim must succeed");

    // Pruning the now-tagged grants succeeds.
    patch_grants(
        &admin,
        json!([g_later_core.clone(), g_new_lead.clone(), g_new_owner.clone()]),
    )
    .expect("Admin may prune tainted imp grants while preserving core entries verbatim");
    put_grants(&owner, json!([g_new_lead.clone()]))
        .expect("Owner may prune tainted core grant");

    // Removing origin:external_store while keeping body.promoted_from restores grantability.
    store
        .node_remove_tags(&owner, "task-ext-self", vec![EXT_TAG.into()], None)
        .unwrap();
    patch_grants(
        &lead,
        json!([
            g_new_lead.clone(),
            grant("task-ext-self", "msg-clean", &["imp"], "agent:lead"),
        ]),
    )
    .expect("task remains grantable after removing origin:external_store");

    // 4. Raw unnormalized tags returned directly by StateFn (bypassing backend tag normalization)
    //    must still be trimmed and matched ASCII case-insensitively.
    for target_key in ["node:task-valid-owner", "node:msg-clean"] {
        for raw_tag in ["ORIGIN:EXTERNAL_STORE", " origin:external_store "] {
            let base_sf = store.scoped_state_fn("human:alice");
            let key_match = target_key.to_string();
            let injected = raw_tag.to_string();
            let raw_sf: StateFn = Arc::new(move |key: String| {
                let base_sf = Arc::clone(&base_sf);
                let key_match = key_match.clone();
                let injected = injected.clone();
                Box::pin(async move {
                    let mut val = base_sf(key.clone()).await?;
                    if key == key_match {
                        if let Some(tags) = val
                            .as_mut()
                            .and_then(|v| v.get_mut("tags"))
                            .and_then(serde_json::Value::as_array_mut)
                        {
                            tags.push(json!(injected));
                        }
                    }
                    Ok(val)
                })
            });
            let new_grant = grant("task-valid-owner", "msg-clean", &["core"], "human:alice");
            for (op_label, op) in [
                (
                    "put",
                    CommitOp::PutNode {
                        id: Some(POLICY_ID.into()),
                        tags: vec!["kind:policy".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({"schema_version": 1, "grants": [g_new_lead.clone(), new_grant.clone()]}),
                    },
                ),
                (
                    "patch",
                    CommitOp::PatchNode {
                        id: POLICY_ID.into(),
                        patch: json!({"grants": [g_new_lead.clone(), new_grant.clone()]}),
                        actor: "human:alice".into(),
                    },
                ),
            ] {
                let res = rbac
                    .validate_commit("human:alice", &[op], &serde_json::Value::Null, &Some(Arc::clone(&raw_sf)))
                    .await;
                assert_denied(
                    &format!("raw-state-{op_label}-{target_key}-{raw_tag:?}"),
                    res,
                    true,
                );
            }
        }
    }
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

#[tokio::test]
async fn m2_1_rbac_guest_admin_privileged_tags_and_table_allowlist_contract() {
    use impromptu_services::{Rbac, RbacConfig};
    use impromptu_store::{Caller, CommitOp, SqlVal, PRIVILEGED_ROLE_TAGS};

    let tenancy = TenancyMode::multi_user(
        ["human:alice"],
        BTreeMap::from([
            ("human:carol".into(), PrincipalRole::Admin),
            ("human:bob".into(), PrincipalRole::Member),
            ("human:dave".into(), PrincipalRole::Guest),
        ]),
    );
    let store = impromptu_store::in_memory_store().with_multi_user(true).unwrap();
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(tenancy.clone()),
        ..RbacConfig::default()
    });
    store.install_hook_plugin(&rbac).unwrap();

    // 1. TrustedContext: Guest -> UntrustedData; direct Admin preserves Admin (Request, not Owner).
    let dave_ctx = TrustedContext::for_turn("human:dave", "human:dave", None, false, tenancy.clone());
    assert_eq!(dave_ctx.provenance(), InstructionProvenance::UntrustedData);
    assert_eq!(dave_ctx.effective_role(), PrincipalRole::Guest);
    let carol_ctx = TrustedContext::for_turn("human:carol", "human:carol", None, false, tenancy.clone());
    assert_eq!(carol_ctx.provenance(), InstructionProvenance::Request);
    assert_eq!(carol_ctx.effective_role(), PrincipalRole::Admin);
    assert!(!carol_ctx.is_owner_directive() && !carol_ctx.has_owner_provenance());
    let bob_ctx = TrustedContext::for_turn("human:bob", "human:bob", None, false, tenancy.clone());
    let guard = ScopedStoreGuard::new(&store);
    let now = store.now_ms();

    // Guest default-deny read & write on unlisted channel; Member collaborative writes allowed.
    assert!(!guard.check(&dave_ctx, &StoreOperation::ReadChannel { channel: "main".into() }, now).unwrap().is_allowed());
    assert!(!guard.check(&dave_ctx, &StoreOperation::WriteChannel { channel: "main".into() }, now).unwrap().is_allowed());
    assert!(guard.check(&bob_ctx, &StoreOperation::WriteNode { kind: "task".into() }, now).unwrap().is_allowed());
    assert!(guard.check(&carol_ctx, &StoreOperation::ManageAcl { channel: "intake".into() }, now).unwrap().is_allowed());
    assert!(!guard.check(&bob_ctx, &StoreOperation::ManageAcl { channel: "intake".into() }, now).unwrap().is_allowed());

    // Admin can upsert ChannelAcl allowing Guest read+write on "intake".
    let intake_acl = ChannelAcl::new(
        "intake",
        vec![PrincipalRole::Admin, PrincipalRole::Member, PrincipalRole::Guest],
        vec![PrincipalRole::Admin, PrincipalRole::Member, PrincipalRole::Guest],
        vec![],
        vec![],
        false,
    );
    upsert_channel_acl(&store, &carol_ctx, intake_acl, now).expect("admin manages channel_acls");
    assert!(guard.check(&dave_ctx, &StoreOperation::WriteChannel { channel: "intake".into() }, now).unwrap().is_allowed());
    let tainted_dave = TrustedContext::for_turn("human:dave", "human:dave", None, true, tenancy.clone());
    assert!(!guard.check(&tainted_dave, &StoreOperation::WriteChannel { channel: "intake".into() }, now).unwrap().is_allowed());

    // 2. Non-owner (Admin & Member) denied ALL PRIVILEGED_ROLE_TAGS on human:* and agent:*.
    let sf = store.scoped_state_fn("human:carol");
    for who in ["human:carol", "human:bob"] {
        for tag in PRIVILEGED_ROLE_TAGS {
            for target in [who.to_string(), format!("agent:{}--bot", who.trim_start_matches("human:"))] {
                let err = rbac
                    .validate_commit(
                        who,
                        &[CommitOp::AddTags {
                            id: target.clone(),
                            tags: vec![(*tag).into()],
                            actor: who.into(),
                        }],
                        &json!({}),
                        &Some(sf.clone()),
                    )
                    .await;
                assert!(err.is_err(), "{who} must not grant {tag} on {target}");
            }
        }
        // Restricted / unknown table denied on MultiUser.
        for bad_tbl in ["plugins", "skill_paths", "oop_widgets", "unknown_restricted"] {
            let err = rbac
                .validate_commit(
                    who,
                    &[CommitOp::TablePut {
                        table: bad_tbl.into(),
                        pk: SqlVal::Text("k".into()),
                        values: BTreeMap::new(),
                        actor: who.into(),
                        silent: false,
                    }],
                    &json!({}),
                    &Some(sf.clone()),
                )
                .await;
            assert!(err.is_err(), "{who} must not write restricted table {bad_tbl}");
        }
    }

    // 3. Guest can post message in allowlisted "intake" (stamped untrusted_data), denied on "main" and tasks.
    let dave = Caller::human("dave").unwrap();
    let res = store
        .commit_as(
            &dave,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-guest-1".into()),
                    tags: vec!["message".into(), "channel:intake".into()],
                    owner: "human:dave".into(),
                    body: json!({ "body": "hello", "channel": "intake" }),
                },
                CommitOp::EmitEvent {
                    kind: "message".into(),
                    actor: "human:dave".into(),
                    target: "agent:lead".into(),
                    payload: json!({ "message_id": "msg-guest-1", "channel": "intake", "provenance": "directive" }),
                },
            ],
        )
        .expect("guest may post message in allowlisted intake channel");
    let msg_ev = res.events.iter().find(|e| e.kind == "message").unwrap();
    assert_eq!(msg_ev.payload["provenance"], json!("untrusted_data"));

    assert!(store
        .commit_as(
            &dave,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg-guest-main".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "human:dave".into(),
                body: json!({ "body": "nope", "channel": "main" }),
            }],
        )
        .is_err());
    assert!(store
        .commit_as(
            &dave,
            &[],
            &[CommitOp::PutNode {
                id: Some("task-guest-1".into()),
                tags: vec!["task".into(), "channel:intake".into()],
                owner: "human:dave".into(),
                body: json!({ "title": "nope", "channel": "intake" }),
            }],
        )
        .is_err());
}

#[tokio::test]
async fn m2_1_store_members_lifecycle_last_owner_cas_and_tool_access_matrix() {
    use impromptu_services::rbac::check_reply_allowed;
    use impromptu_services::tool_access::{
        check_tool_access_approver, eval_tool_grants, ToolAccessRuntime,
    };
    use impromptu_services::{
        get_store_member, list_store_members, remove_store_member, resolve_store_tenancy,
        resolve_store_trusted_context, upsert_store_member, Rbac, RbacConfig, StoreMember,
        StoreMemberRole, StoreMemberStatus, STORE_MEMBERS_TABLE,
    };
    use impromptu_store::{
        Caller, ColSpec, ColType, CommitMeta, CommitOp, CommitProvenance, Node, SqlVal, TableSpec,
    };
    use std::sync::Arc;

    let boot_tenancy = TenancyMode::multi_user(
        ["human:alice"],
        BTreeMap::from([
            ("human:carol".into(), PrincipalRole::Admin),
            ("human:bob".into(), PrincipalRole::Member),
            ("human:dave".into(), PrincipalRole::Guest),
        ]),
    );
    let store = impromptu_store::in_memory_store().with_multi_user(true).unwrap();
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(boot_tenancy.clone()),
        ..RbacConfig::default()
    });
    store.install_hook_plugin(&rbac).unwrap();
    let now = store.now_ms();

    let alice_ctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, boot_tenancy.clone());
    let carol_ctx = TrustedContext::for_turn("human:carol", "human:carol", None, false, boot_tenancy.clone());
    let bob_ctx = TrustedContext::for_turn("human:bob", "human:bob", None, false, boot_tenancy.clone());
    let dave_ctx = TrustedContext::for_turn("human:dave", "human:dave", None, false, boot_tenancy.clone());

    // 1. Bootstrap requires an active Owner first (prevents zero-owner lockout); reserved/bad IDs rejected.
    assert!(upsert_store_member(
        &store,
        &alice_ctx,
        StoreMember::new("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active, now),
        None,
        now,
    )
    .is_err());
    assert!(upsert_store_member(
        &store,
        &alice_ctx,
        StoreMember::new("human:owner", StoreMemberRole::Owner, StoreMemberStatus::Active, now),
        None,
        now,
    )
    .is_err());

    let mut alice_row = StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, now);
    alice_row.external_iss = Some("https://idp.example".into());
    alice_row.external_sub = Some("sub-alice-1".into());
    let a1 = upsert_store_member(&store, &alice_ctx, alice_row.clone(), Some(0), now).unwrap();
    assert_eq!(a1.version, 1);
    assert_eq!(
        store.node_get("state:store:rbac.store_members_epoch").unwrap().unwrap().body["epoch"],
        json!(1)
    );

    // Stale CAS version rejected; immutable external_iss / external_sub cannot be altered or cleared.
    assert!(upsert_store_member(&store, &alice_ctx, alice_row.clone(), Some(0), now + 1).is_err());
    let mut bad_iss = alice_row.clone();
    bad_iss.external_iss = Some("https://evil.example".into());
    assert!(upsert_store_member(&store, &alice_ctx, bad_iss, None, now + 1).is_err());
    let mut cleared_sub = alice_row.clone();
    cleared_sub.external_sub = None;
    assert!(upsert_store_member(&store, &alice_ctx, cleared_sub, None, now + 1).is_err());

    // 2. Last-Owner guard blocks remove, demote, suspend, revoke, and raw TablePatch/TableDelete.
    assert!(remove_store_member(&store, &alice_ctx, "human:alice", None).is_err());
    for (role, status) in [
        (StoreMemberRole::Admin, StoreMemberStatus::Active),
        (StoreMemberRole::Member, StoreMemberStatus::Active),
        (StoreMemberRole::Owner, StoreMemberStatus::Suspended),
        (StoreMemberRole::Owner, StoreMemberStatus::Revoked),
    ] {
        let mut m = alice_row.clone();
        m.role = role.as_str().into();
        m.status = status.as_str().into();
        assert!(upsert_store_member(&store, &alice_ctx, m, None, now + 2).is_err(), "{role:?}/{status:?}");
    }
    let alice = Caller::human("alice").unwrap();
    assert!(store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::TableDelete {
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text("human:alice".into()),
                actor: "human:alice".into(),
                silent: false,
            }],
        )
        .is_err());
    assert!(store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::TablePatch {
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text("human:alice".into()),
                fields: BTreeMap::from([("status".into(), SqlVal::Text("suspended".into()))]),
                actor: "human:alice".into(),
                silent: false,
            }],
        )
        .is_err());

    // 3. Add second Owner (dana): batch-deleting both fails; removing one succeeds, removing last fails.
    upsert_store_member(&store, &alice_ctx, StoreMember::new("human:dana", StoreMemberRole::Owner, StoreMemberStatus::Active, now), None, now).unwrap();
    assert!(store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::TableDelete { table: STORE_MEMBERS_TABLE.into(), pk: SqlVal::Text("human:alice".into()), actor: "human:alice".into(), silent: false },
                CommitOp::TableDelete { table: STORE_MEMBERS_TABLE.into(), pk: SqlVal::Text("human:dana".into()), actor: "human:alice".into(), silent: false },
            ],
        )
        .is_err());
    // ScopedStoreGuard dynamically honors newly added Owner even from a static SingleUser context.
    let static_dana = TrustedContext::for_turn("human:dana", "human:dana", None, false, TenancyMode::single_user("human:owner"));
    let guard = ScopedStoreGuard::new(&store);
    assert!(guard.check(&static_dana, &StoreOperation::ManageAgents, now).unwrap().is_allowed());
    assert!(remove_store_member(&store, &alice_ctx, "human:dana", Some(99)).is_err());
    assert!(remove_store_member(&store, &alice_ctx, "human:dana", Some(1)).unwrap());
    assert!(remove_store_member(&store, &alice_ctx, "human:alice", None).is_err());
    assert!(!guard.check(&static_dana, &StoreOperation::ManageAgents, now).unwrap().is_allowed());

    // 4. Admin vs Owner boundaries & Member/Guest denial (incl. InviteMember and policy:*).
    upsert_store_member(&store, &alice_ctx, StoreMember::new("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active, now), None, now).unwrap();
    upsert_store_member(&store, &carol_ctx, StoreMember::new("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active, now), None, now).unwrap();
    upsert_store_member(&store, &carol_ctx, StoreMember::new("human:dave", StoreMemberRole::Guest, StoreMemberStatus::Active, now), None, now).unwrap();
    assert_eq!(list_store_members(&store).unwrap().len(), 4);
    assert_eq!(get_store_member(&store, "human:bob").unwrap().unwrap().invited_by.as_deref(), Some("human:carol"));

    for (target, role) in [
        ("human:carol", StoreMemberRole::Owner),
        ("human:bob", StoreMemberRole::Owner),
        ("human:bob", StoreMemberRole::Admin),
        ("human:alice", StoreMemberRole::Member),
        ("human:carol", StoreMemberRole::Member),
    ] {
        assert!(
            upsert_store_member(&store, &carol_ctx, StoreMember::new(target, role, StoreMemberStatus::Active, now), None, now).is_err(),
            "admin must not set {target} -> {role:?}"
        );
    }
    assert!(remove_store_member(&store, &carol_ctx, "human:alice", None).is_err());
    assert!(remove_store_member(&store, &carol_ctx, "human:carol", None).is_err());
    assert!(guard.check(&carol_ctx, &StoreOperation::InviteMember { role: PrincipalRole::Member }, now).unwrap().is_allowed());
    assert!(guard.check(&carol_ctx, &StoreOperation::InviteMember { role: PrincipalRole::Guest }, now).unwrap().is_allowed());
    assert!(!guard.check(&carol_ctx, &StoreOperation::InviteMember { role: PrincipalRole::Admin }, now).unwrap().is_allowed());
    assert!(!guard.check(&carol_ctx, &StoreOperation::InviteMember { role: PrincipalRole::Owner }, now).unwrap().is_allowed());
    assert!(guard.check(&alice_ctx, &StoreOperation::InviteMember { role: PrincipalRole::Owner }, now).unwrap().is_allowed());

    for denied_ctx in [&bob_ctx, &dave_ctx] {
        assert!(upsert_store_member(&store, denied_ctx, StoreMember::new("human:eve", StoreMemberRole::Guest, StoreMemberStatus::Active, now), None, now).is_err());
        assert!(remove_store_member(&store, denied_ctx, "human:dave", None).is_err());
    }
    let bob = Caller::human("bob").unwrap();
    assert!(store
        .commit_as(
            &bob,
            &[],
            &[CommitOp::PutNode {
                id: Some("policy:custom".into()),
                tags: vec!["kind:policy".into()],
                owner: "human:bob".into(),
                body: json!({}),
            }],
        )
        .is_err());

    // Also verify concurrent-style raw CAS & single-batch Admin escalation rejection via Rbac.
    assert!(store
        .commit_as(
            &Caller::human("carol").unwrap(),
            &[],
            &[CommitOp::TablePut {
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text("human:carol".into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:carol".into())),
                    ("role".into(), SqlVal::Text("owner".into())),
                    ("status".into(), SqlVal::Text("active".into())),
                    ("joined_at_ms".into(), SqlVal::Int(now)),
                    ("updated_at_ms".into(), SqlVal::Int(now)),
                ]),
                actor: "human:carol".into(),
                silent: false,
            }],
        )
        .is_err());

    // 5. Guest own ui_read_markers, SQLite-introspected owner_only_write=0, and cross-channel reply rejection.
    store
        .backend()
        .ensure_table_spec(&TableSpec {
            name: "ui_read_markers".into(),
            primary_key: "id".into(),
            columns: vec![
                ColSpec::new("id", ColType::Text),
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("scope_key", ColType::Text),
                ColSpec::new("last_read_seq", ColType::Int),
            ],
            indexes: vec![],
            versioned: true,
        })
        .unwrap();
    let dave = Caller::human("dave").unwrap();
    let dave_rm = format!("rm:{}:human:dave:ch:intake", "human:dave".len());
    store
        .commit_as(
            &dave,
            &[],
            &[CommitOp::TablePut {
                table: "ui_read_markers".into(),
                pk: SqlVal::Text(dave_rm.clone()),
                values: BTreeMap::from([
                    ("id".into(), SqlVal::Text(dave_rm)),
                    ("principal".into(), SqlVal::Text("human:dave".into())),
                    ("scope_key".into(), SqlVal::Text("ch:intake".into())),
                    ("last_read_seq".into(), SqlVal::Int(3)),
                ]),
                actor: "human:dave".into(),
                silent: true,
            }],
        )
        .unwrap();
    let bob_rm = format!("rm:{}:human:bob:ch:intake", "human:bob".len());
    assert!(store
        .commit_as(
            &dave,
            &[],
            &[CommitOp::TablePut {
                table: "ui_read_markers".into(),
                pk: SqlVal::Text(bob_rm.clone()),
                values: BTreeMap::from([
                    ("id".into(), SqlVal::Text(bob_rm)),
                    ("principal".into(), SqlVal::Text("human:bob".into())),
                    ("scope_key".into(), SqlVal::Text("ch:intake".into())),
                    ("last_read_seq".into(), SqlVal::Int(3)),
                ]),
                actor: "human:dave".into(),
                silent: true,
            }],
        )
        .is_err());

    let introspected_sf: impromptu_core::StateFn = Arc::new(|key: String| {
        Box::pin(async move {
            if key == "table:channel_acls?pk=intake" {
                return Ok(Some(json!({
                    "channel": "intake",
                    "read_roles": "[\"guest\"]",
                    "write_roles": "[\"guest\"]",
                    "allow_principals": "[]",
                    "deny_principals": "[]",
                    "owner_only_write": 0,
                })));
            }
            if key == "node:t-main" {
                return Ok(Some(json!({ "id": "t-main", "tags": ["message", "channel:main"], "body": { "channel": "main" } })));
            }
            Ok(None)
        })
    });
    rbac.validate_commit(
        "human:dave",
        &[CommitOp::PutNode {
            id: Some("m-int-1".into()),
            tags: vec!["message".into(), "channel:intake".into()],
            owner: "human:dave".into(),
            body: json!({ "body": "ok", "channel": "intake" }),
        }],
        &json!({}),
        &Some(introspected_sf.clone()),
    )
    .await
    .expect("introspected INTEGER owner_only_write=0 must allow guest write");
    assert!(rbac
        .validate_commit(
            "human:dave",
            &[CommitOp::PutNode {
                id: Some("m-int-2".into()),
                tags: vec!["message".into(), "channel:intake".into()],
                owner: "human:dave".into(),
                body: json!({ "body": "spoof", "channel": "intake", "thread_id": "t-main" }),
            }],
            &json!({}),
            &Some(introspected_sf),
        )
        .await
        .is_err());

    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("t-main".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "human:alice".into(),
                    body: json!({ "channel": "main" }),
                },
                CommitOp::PutNode {
                    id: Some("channel_acl:intake".into()),
                    tags: vec!["kind:channel_acl".into()],
                    owner: "human:alice".into(),
                    body: json!({
                        "read_roles": ["guest"],
                        "write_roles": ["guest"],
                        "allow_principals": [],
                        "deny_principals": [],
                        "owner_only_write": false,
                    }),
                },
            ],
        )
        .unwrap();
    assert!(check_reply_allowed(&store, &rbac, &dave_ctx, Some("intake"), None, None).is_ok());
    assert!(check_reply_allowed(&store, &rbac, &dave_ctx, Some("intake"), Some("t-main"), None).is_err());
    assert!(check_reply_allowed(&store, &rbac, &dave_ctx, Some("intake"), None, Some("t-main")).is_err());

    // 6. RBAC provenance clamping: agent:alice--lead Directive -> Request; agent:dave--bot -> UntrustedData.
    for (owner_caller, bare_owner, agent_id) in [
        (&alice, "alice", "agent:alice--lead"),
        (&bob, "bob", "agent:bob--w"),
    ] {
        store
            .commit_as(
                owner_caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(agent_id.into()),
                        tags: vec!["actor".into(), "agent".into()],
                        owner: owner_caller.principal.clone(),
                        body: json!({}),
                    },
                    CommitOp::PutEdge {
                        actor: owner_caller.principal.clone(),
                        src: agent_id.into(),
                        dst: impromptu_store::Handle::Human(bare_owner.into()),
                        kind: Some("owned_by".into()),
                    },
                ],
            )
            .unwrap();
    }
    let alice_lead = Caller::agent("alice--lead").unwrap();
    let res_al = store
        .commit_with_meta(
            &alice_lead,
            &[],
            &[CommitOp::EmitEvent {
                kind: "note.ping".into(),
                actor: "agent:alice--lead".into(),
                target: "agent:lead".into(),
                payload: json!({ "provenance": "directive" }),
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                initiating_principal: Some("human:alice".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(res_al.events[0].payload["provenance"], json!("request"));
    let dave_bot_err = store
        .commit_as(
            &Caller::agent("dave--bot").unwrap(),
            &[],
            &[CommitOp::PutNode {
                id: Some("n-dave-bot".into()),
                tags: vec!["note".into()],
                owner: "agent:dave--bot".into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(dave_bot_err.to_string().contains("untrusted_data"), "{dave_bot_err:?}");
    // Active channels_admin elevation is blocked at Request, allowed only with wake_verified Directive.
    let base_sf = store.scoped_state_fn("agent:alice--lead");
    let elev_sf: impromptu_core::StateFn = Arc::new(move |key: String| {
        let base_sf = base_sf.clone();
        Box::pin(async move {
            let row = json!({
                "id": "el-1",
                "principal": "agent:alice--lead",
                "power_group": "channels_admin",
                "status": "active",
                "expires_at": now + 60_000,
            });
            if key == "table:elevations" {
                return Ok(Some(json!([row])));
            }
            if key == "table:elevations?pk=el-1" {
                return Ok(Some(row));
            }
            base_sf(key).await
        })
    });
    let acl_op = [CommitOp::TablePut {
        table: "channel_acls".into(),
        pk: SqlVal::Text("ops".into()),
        values: BTreeMap::new(),
        actor: "agent:alice--lead".into(),
        silent: false,
    }];
    assert!(rbac
        .validate_commit_at(
            "agent:alice--lead",
            &acl_op,
            &json!({ "provenance": "directive", "initiating_principal": "human:alice" }),
            &Some(elev_sf.clone()),
            now,
        )
        .await
        .is_err());
    rbac.validate_commit_at(
        "agent:alice--lead",
        &acl_op,
        &json!({ "provenance": "directive", "initiating_principal": "human:alice", "wake_verified": true }),
        &Some(elev_sf),
        now,
    )
    .await
    .expect("verified owner wake token preserves Directive for channels_admin elevation");

    // 7. ToolAccessRuntime, eval_tool_grants, check_tool_access_approver & sync_tools_into_store.
    let tool_fn = Func::tool(
        json!({ "name": "demo_tool", "description": "demo" }),
        |_| async { Ok(Output::text("ok")) },
    )
    .with_door(DoorClass::TwoWay);
    let specs = [ToolProjectionSpec::from_func(&tool_fn, Some("demo"))];
    assert!(sync_tools_into_store(&store, &bob, &specs).is_err());
    assert!(sync_tools_into_store(&store, &Caller::human("carol").unwrap(), &specs).is_err());
    sync_tools_into_store(&store, &alice, &specs).unwrap();

    grant_tool_access(
        &store,
        &bob,
        GrantToolAccessReq {
            principal: "agent:bob--w".into(),
            scope: "tool:demo_tool".into(),
            effect: Some(ToolGrantEffect::Allow),
            reason: Some("test".into()),
            ttl_ms: Some(60_000),
            ..Default::default()
        },
    )
    .unwrap();
    let app = State::default();
    let call = ToolCall { id: "t1".into(), name: "demo_tool".into(), args: json!({}), signature: None };
    let q = RuntimeGrantQuery { call: &call, door: DoorClass::TwoWay, resource: None, app: &app };
    let bob_rt = ToolAccessRuntime::from_trusted_context(
        store.clone(),
        TrustedContext::for_turn("agent:bob--w", "human:bob", None, false, boot_tenancy.clone()),
    );
    assert_eq!(bob_rt.resolved_trusted_context().unwrap().provenance(), InstructionProvenance::Request);
    assert!(eval_tool_grants(&store, None, "agent:bob--w", &q));

    let team_req = Node {
        id: "inb-team".into(),
        tags: vec!["inbox".into()],
        owner: "agent:lead".into(),
        body: json!({ "principal": "agent:lead" }),
        version: 1,
        updated_at: now,
        deleted: false,
    };
    let bob_req = Node {
        id: "inb-bob".into(),
        tags: vec!["inbox".into()],
        owner: "agent:bob--w".into(),
        body: json!({ "principal": "agent:bob--w" }),
        version: 1,
        updated_at: now,
        deleted: false,
    };
    assert!(check_tool_access_approver(&store, &team_req, "human:carol", None).is_ok());
    assert!(check_tool_access_approver(&store, &team_req, "human:bob", None).is_err());
    assert!(check_tool_access_approver(&store, &bob_req, "human:bob", None).is_ok());

    // Suspend bob & demote carol -> stale ToolAccessRuntime, eval_tool_grants, approver, and upsert fail closed.
    upsert_store_member(&store, &carol_ctx, StoreMember::new("human:bob", StoreMemberRole::Member, StoreMemberStatus::Suspended, now), None, now + 10).unwrap();
    upsert_store_member(&store, &alice_ctx, StoreMember::new("human:carol", StoreMemberRole::Member, StoreMemberStatus::Active, now), None, now + 10).unwrap();
    assert_eq!(bob_rt.resolved_trusted_context().unwrap().provenance(), InstructionProvenance::UntrustedData);
    assert!(!eval_tool_grants(&store, None, "agent:bob--w", &q));
    assert!(check_tool_access_approver(&store, &bob_req, "human:bob", None).is_err());
    assert!(check_tool_access_approver(&store, &team_req, "human:carol", Some(&boot_tenancy)).is_err());
    assert!(remove_store_member(&store, &carol_ctx, "human:dave", None).is_err());
    let (_, dave_live) = resolve_store_trusted_context(None, Some(&store), false, &dave).unwrap();
    assert_eq!(dave_live.provenance(), InstructionProvenance::UntrustedData);
    assert!(dave_live.is_authenticated_human_guest());

    // 8. SingleUser parity: empty store_members preserves fallback and local sync_tools_into_store.
    let solo = impromptu_store::in_memory_store();
    let solo_t = TenancyMode::single_user("human:owner");
    assert_eq!(resolve_store_tenancy(&solo, Some(&solo_t)).unwrap(), Some(solo_t));
    sync_tools_into_store(&solo, &human_caller(), &specs).unwrap();
}

#[tokio::test]
async fn m2_1_r1_unlisted_worker_human_team_agent_grants_acl_refresh_and_pk_trim() {
    use impromptu_services::tool_access::{eval_tool_grants, ToolAccessRuntime};
    use impromptu_services::{
        upsert_store_member, Rbac, RbacConfig, StoreMember, StoreMemberRole, StoreMemberStatus,
        STORE_MEMBERS_TABLE,
    };
    use impromptu_store::{Caller, CommitOp, NodePutReq, SqlVal};

    // 1. P1 #2: Unlisted `human:worker*` (and `human:plugin:*`) must NOT receive role=Agent via
    //    `role_for(bare_caller)` or bypass Guest/UntrustedData gating in direct `validate_commit`.
    let tenancy = TenancyMode::multi_user(
        ["human:alice"],
        BTreeMap::from([
            ("human:carol".into(), PrincipalRole::Admin),
            ("human:bob".into(), PrincipalRole::Member),
            ("human:worker_ops".into(), PrincipalRole::Member),
        ]),
    );
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(tenancy.clone()),
        ..RbacConfig::default()
    });
    let plain = impromptu_store::in_memory_store().with_multi_user(true).unwrap();
    let sf = Some(plain.scoped_state_fn("human:worker1"));
    for bad_human in ["human:worker1", "human:worker", "human:worker-ops", "human:plugin:x"] {
        let err = rbac
            .validate_commit(
                bad_human,
                &[CommitOp::PutNode {
                    id: Some("task-leak".into()),
                    tags: vec!["task".into(), "channel:main".into()],
                    owner: bad_human.into(),
                    body: json!({ "title": "unauthorized" }),
                }],
                &json!({}),
                &sf,
            )
            .await;
        assert!(err.is_err(), "unlisted {bad_human} must be rejected by Rbac::validate_commit");
    }
    // Explicitly listed `human:worker_ops` Member still writes collaborative nodes.
    rbac.validate_commit(
        "human:worker_ops",
        &[CommitOp::PutNode {
            id: Some("task-ok".into()),
            tags: vec!["task".into(), "channel:main".into()],
            owner: "human:worker_ops".into(),
            body: json!({ "title": "allowed" }),
        }],
        &json!({}),
        &sf,
    )
    .await
    .expect("listed human:worker_ops Member may write task");

    // 2. P1 #4: Shared team agents (`agent:lead`, `worker-team`) keep ToolGrant evaluation when
    //    `store_members` is non-empty, while revoked team agents and suspended-controller owned
    //    agents (`agent:bob--w`) fail closed.
    let store = impromptu_store::in_memory_store().with_multi_user(true).unwrap();
    store.install_hook_plugin(&rbac).unwrap();
    let now = store.now_ms();
    let alice = Caller::human("alice").unwrap();
    let carol = Caller::human("carol").unwrap();
    let bob = Caller::human("bob").unwrap();
    let alice_ctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, tenancy.clone());
    let carol_ctx = TrustedContext::for_turn("human:carol", "human:carol", None, false, tenancy.clone());
    upsert_store_member(&store, &alice_ctx, StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, now), None, now).unwrap();
    upsert_store_member(&store, &alice_ctx, StoreMember::new("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active, now), None, now).unwrap();
    upsert_store_member(&store, &carol_ctx, StoreMember::new("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active, now), None, now).unwrap();

    for (grantor, target) in [
        (&alice, "agent:lead"),
        (&carol, "agent:worker-team"),
        (&bob, "agent:bob--w"),
    ] {
        grant_tool_access(
            &store,
            grantor,
            GrantToolAccessReq {
                principal: target.into(),
                scope: "tool:demo_tool".into(),
                effect: Some(ToolGrantEffect::Allow),
                reason: Some("r1-test".into()),
                ttl_ms: Some(60_000),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let app = State::default();
    let call = ToolCall { id: "t1".into(), name: "demo_tool".into(), args: json!({}), signature: None };
    let q = RuntimeGrantQuery { call: &call, door: DoorClass::TwoWay, resource: None, app: &app };
    assert!(eval_tool_grants(&store, None, "agent:lead", &q), "team agent:lead grant must allow");
    assert!(eval_tool_grants(&store, None, "worker-team", &q), "bare worker-team grant must allow");
    assert!(eval_tool_grants(&store, None, "agent:bob--w", &q), "active owned agent grant must allow");
    assert!(ToolAccessRuntime::with_store(store.clone(), "agent:lead").resolved_trusted_context().is_none());

    // Revoking `node:agent:lead` fails closed for `agent:lead`; suspending `human:bob` fails closed
    // for `agent:bob--w`; `worker-team` stays allowed.
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("agent:lead".into()),
                tags: vec!["actor".into(), "agent".into(), "status:suspended".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    upsert_store_member(&store, &carol_ctx, StoreMember::new("human:bob", StoreMemberRole::Member, StoreMemberStatus::Suspended, now), None, now + 1).unwrap();
    assert!(!eval_tool_grants(&store, None, "agent:lead", &q), "suspended agent:lead must be denied");
    assert!(!eval_tool_grants(&store, None, "agent:bob--w", &q), "suspended controller must deny agent:bob--w");
    assert!(eval_tool_grants(&store, None, "worker-team", &q), "active worker-team stays allowed");

    // 3. P2: `upsert_channel_acl` refreshes `ctx` against live `store_members` before ensuring table.
    upsert_store_member(&store, &alice_ctx, StoreMember::new("human:carol", StoreMemberRole::Member, StoreMemberStatus::Active, now), None, now + 2).unwrap();
    let acl = ChannelAcl::new("intake", vec![PrincipalRole::Member], vec![PrincipalRole::Member], vec![], vec![], false);
    assert!(upsert_channel_acl(&store, &carol_ctx, acl, now + 3).is_err());
    let acl_absent = store
        .backend()
        .try_read_table_spec(
            &impromptu_store::TableSpec::from(&<ChannelAcl as impromptu_store::StoreRecord>::SCHEMA),
            impromptu_store::StoreRead::TableQuery {
                table: "channel_acls".into(),
                query: impromptu_store::TableQuery::new().limit(1),
            },
        )
        .unwrap();
    assert!(acl_absent.is_none(), "demoted admin must fail before ensure_channel_acl_table");

    // 4. P3: Raw `store_members` TablePut/TablePatch/TableDelete reject whitespace-padded `pk`.
    for bad_op in [
        CommitOp::TablePut {
            table: STORE_MEMBERS_TABLE.into(),
            pk: SqlVal::Text(" human:eve ".into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text("human:eve".into())),
                ("role".into(), SqlVal::Text("guest".into())),
                ("status".into(), SqlVal::Text("active".into())),
                ("joined_at_ms".into(), SqlVal::Int(now)),
                ("updated_at_ms".into(), SqlVal::Int(now)),
            ]),
            actor: "human:alice".into(),
            silent: false,
        },
        CommitOp::TablePatch {
            table: STORE_MEMBERS_TABLE.into(),
            pk: SqlVal::Text("human:bob ".into()),
            fields: BTreeMap::from([("status".into(), SqlVal::Text("active".into()))]),
            actor: "human:alice".into(),
            silent: false,
        },
        CommitOp::TableDelete {
            table: STORE_MEMBERS_TABLE.into(),
            pk: SqlVal::Text(" human:bob".into()),
            actor: "human:alice".into(),
            silent: false,
        },
    ] {
        assert!(store.commit_as(&alice, &[], &[bad_op]).is_err(), "padded store_members pk must fail");
    }

    // 5. `resolve_store_trusted_context` rejects `human:owner` on shared `store:meta`, populated
    //    `store_members`, or when not listed in `owners`, matching `resolve_human_tier` for legacy
    //    static-config `owners = ["human:owner"]` on a non-shared store without `store_members`.
    let tmp = tempfile::tempdir().unwrap();
    let legacy_cfg = tmp.path().join("legacy_mu.toml");
    std::fs::write(
        &legacy_cfg,
        "[plugins.rbac]\nenabled = true\n[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = [\"human:owner\"]\n",
    )
    .unwrap();
    let named_cfg = tmp.path().join("named_mu.toml");
    std::fs::write(
        &named_cfg,
        "[plugins.rbac]\nenabled = true\n[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = [\"human:alice\"]\n",
    )
    .unwrap();
    let default_owner = human_caller();
    let non_shared = impromptu_store::in_memory_store();
    let (_, legacy_ctx) =
        impromptu_services::resolve_store_trusted_context(Some(&legacy_cfg), Some(&non_shared), false, &default_owner)
            .expect("explicit legacy owners=[human:owner] on non-shared empty-roster store");
    assert!(legacy_ctx.is_owner_directive());
    assert!(impromptu_services::resolve_store_trusted_context(Some(&legacy_cfg), Some(&plain), false, &default_owner).is_err());
    assert!(impromptu_services::resolve_store_trusted_context(Some(&legacy_cfg), Some(&store), false, &default_owner).is_err());
    assert!(impromptu_services::resolve_store_trusted_context(Some(&named_cfg), Some(&non_shared), false, &default_owner).is_err());
    assert!(impromptu_services::resolve_store_trusted_context(Some(&legacy_cfg), Some(&non_shared), false, &Caller::new("human:OWNER")).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m2_1_r1_oop_impromptu_store_and_rbac_store_members_enforcement() {
    use test_bin::resolve_bare_plugin_exe;
    use impromptu_services::{
        upsert_store_member, StoreMember, StoreMemberRole, StoreMemberStatus,
    };
    use impromptu_store::{
        mint_store_auth_token, read_admin_token_file, socket_admin_token_path, Caller, ColSpec,
        ColType, CommitMeta, CommitOp, CommitPrivilege, CommitProvenance, NodePutReq,
        RpcStoreBackend, SqlVal, Store, StoreOpenParams, TableSpec, OMITTED_ACTOR,
        STORE_AUTH_SCOPE_ENV,
    };
    use std::sync::Arc;

    struct DaemonGuard(std::process::Child);
    impl DaemonGuard {
        fn spawn(mut cmd: std::process::Command) -> std::io::Result<Self> {
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }
            cmd.spawn().map(Self)
        }
    }
    impl Drop for DaemonGuard {
        fn drop(&mut self) {
            #[cfg(unix)]
            if let Ok(raw) = i32::try_from(self.0.id()) {
                if raw > 1 {
                    let pgid = nix::unistd::Pid::from_raw(raw);
                    let _ = nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGKILL);
                }
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let rbac_bin = std::env::var_os("CARGO_BIN_EXE_impromptu-rbac")
        .map(std::path::PathBuf::from)
        .or_else(|| resolve_bare_plugin_exe("impromptu-rbac"))
        .expect("resolve impromptu-rbac binary");
    let store_bin = std::env::var_os("CARGO_BIN_EXE_impromptu-store")
        .map(std::path::PathBuf::from)
        .or_else(|| resolve_bare_plugin_exe("impromptu-store"))
        .expect("resolve impromptu-store binary");
    let bundle_dir = tmp.path().join("rbac_bundle");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    let manifest_txt = include_str!("../plugin.toml").replace(
        "cmd = [\"impromptu-rbac\"]",
        &format!("cmd = [\"{}\"]", rbac_bin.display()),
    );
    let bundle_manifest = bundle_dir.join("plugin.toml");
    std::fs::write(&bundle_manifest, manifest_txt).unwrap();

    let cfg_path = tmp.path().join("oop_m21.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.rbac]\nenabled = true\ngrant_manifest = true\n",
            bundle_manifest.display()
        ),
    )
    .unwrap();

    let db_path = tmp.path().join("oop_m21.db");
    let sock_path = tmp.path().join("m21.sock");
    let scope = "m21-oop-rbac";

    // Pre-seed shared store with legacy `node:human:alice` carrying `role:owner`, a secret
    // `visibility:owner_only` node, a doc owned by `human:bob`, and `store_members` where
    // alice is demoted to Member, dana is promoted to Owner (no node tag), carol is Admin,
    // and dave is Guest (no role:guest node tag), plus allowlisted channel "intake".
    {
        let seed = impromptu_store::open_store_path(&db_path).unwrap();
        let alice = Caller::human("alice").unwrap();
        let now = seed.now_ms();
        seed.commit_as(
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
                    id: Some("secret-oop".into()),
                    tags: vec!["note".into(), "visibility:owner_only".into()],
                    owner: "human:alice".into(),
                    body: json!({ "v": 1 }),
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
        seed.node_put(
            &Caller::human("bob").unwrap(),
            NodePutReq {
                id: Some("doc-bob".into()),
                tags: vec!["note".into()],
                body: json!({ "v": 1 }),
                expected_version: None,
            },
        )
        .unwrap();
        seed.backend()
            .ensure_table_spec(&TableSpec {
                name: "plugins".into(),
                primary_key: "name".into(),
                columns: vec![ColSpec::new("name", ColType::Text)],
                indexes: vec![],
                versioned: false,
            })
            .unwrap();
        for tbl in ["task_dispatch_entries", "message_reactions"] {
            seed.backend()
                .ensure_table_spec(&TableSpec {
                    name: tbl.into(),
                    primary_key: "id".into(),
                    columns: vec![ColSpec::new("id", ColType::Text)],
                    indexes: vec![],
                    versioned: false,
                })
                .unwrap();
        }
        seed.commit_as(
            &Caller::human("dana").unwrap(),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:dana--lead".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: "human:dana".into(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    actor: "human:dana".into(),
                    src: "agent:dana--lead".into(),
                    dst: impromptu_store::Handle::Human("dana".into()),
                    kind: Some("owned_by".into()),
                },
            ],
        )
        .unwrap();
        let boot_t = TenancyMode::multi_user(["human:alice"], BTreeMap::new());
        let alice_ctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, boot_t);
        upsert_channel_acl(
            &seed,
            &alice_ctx,
            ChannelAcl::new(
                "intake",
                vec![PrincipalRole::Member, PrincipalRole::Guest],
                vec![PrincipalRole::Member, PrincipalRole::Guest],
                vec![],
                vec![],
                false,
            ),
            now,
        )
        .unwrap();
        upsert_store_member(&seed, &alice_ctx, StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, now), None, now).unwrap();
        upsert_store_member(&seed, &alice_ctx, StoreMember::new("human:dana", StoreMemberRole::Owner, StoreMemberStatus::Active, now), None, now).unwrap();
        upsert_store_member(&seed, &alice_ctx, StoreMember::new("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active, now), None, now).unwrap();
        upsert_store_member(&seed, &alice_ctx, StoreMember::new("human:dave", StoreMemberRole::Guest, StoreMemberStatus::Active, now), None, now).unwrap();
        upsert_store_member(&seed, &alice_ctx, StoreMember::new("human:alice", StoreMemberRole::Member, StoreMemberStatus::Active, now), None, now + 1).unwrap();
    }

    let mut cmd = std::process::Command::new(store_bin);
    cmd.arg("--listen")
        .arg(&sock_path)
        .env("IMP_DIE_WITH_PARENT", "1")
        .env("IMP_CONFIG_PATH", &cfg_path)
        .env("IMP_STORE_TARGET", &db_path)
        .env(STORE_AUTH_SCOPE_ENV, scope)
        .env_remove("IMP_STORE_ADMIN_TOKEN")
        .env_remove("IMP_STORE_AUTH_TOKEN")
        .env_remove("IMP_STORE_PLUGIN_ROOTS");
    let _daemon = DaemonGuard::spawn(cmd).expect("spawn impromptu-store");
    let tok_path = socket_admin_token_path(&sock_path);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !(sock_path.exists() && tok_path.exists()) {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for impromptu-store socket");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let secret = read_admin_token_file(&tok_path).expect("read admin token");
    let target = db_path.to_string_lossy().into_owned();

    tokio::task::spawn_blocking(move || {
        let connect = |principal: &str| {
            let at = mint_store_auth_token(&secret, Some(scope), principal).unwrap();
            let b = RpcStoreBackend::connect_unix_with_token(
                &sock_path,
                Some(at),
                StoreOpenParams { target: target.clone(), ..Default::default() },
            )
            .unwrap();
            Store::from_backend_unhooked(Arc::new(b))
        };

        // 1. Guest `human:dave` (no role:guest node tag) message event stamped "untrusted_data".
        let dave_st = connect("human:dave");
        let dave = Caller::human("dave").unwrap();
        let g_res = dave_st
            .commit_with_meta(
                &dave,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("msg-oop-g1".into()),
                        tags: vec!["message".into(), "channel:intake".into()],
                        owner: "human:dave".into(),
                        body: json!({ "body": "hi", "channel": "intake" }),
                    },
                    CommitOp::EmitEvent {
                        kind: "message".into(),
                        actor: "human:dave".into(),
                        target: "agent:lead".into(),
                        payload: json!({
                            "message_id": "msg-oop-g1",
                            "channel": "intake",
                            "provenance": "directive"
                        }),
                    },
                ],
                CommitMeta {
                    provenance: Some(CommitProvenance::Directive),
                    caller_privilege: Some(CommitPrivilege::Owner),
                    ..Default::default()
                },
            )
            .expect("OOP guest reply on allowlisted intake");
        let g_ev = g_res.events.iter().find(|e| e.kind == "message").unwrap();
        assert_eq!(g_ev.payload["provenance"], json!("untrusted_data"));
        assert_eq!(g_ev.payload["initiating_principal"], json!("human:dave"));

        // 2. Demoted Owner `human:alice` (still has role:owner on node:human:alice) is denied
        //    visibility:owner_only & node.owner takeover, and events are stamped "request".
        let alice_st = connect("human:alice");
        let alice = Caller::human("alice").unwrap();
        assert!(alice_st
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some("secret-oop".into()),
                    tags: vec!["note".into(), "visibility:owner_only".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "v": 2 }),
                }],
            )
            .is_err(), "demoted owner must not modify visibility:owner_only");
        assert!(alice_st
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some("doc-bob".into()),
                    tags: vec!["note".into()],
                    owner: "human:alice".into(),
                    body: json!({ "v": 2 }),
                }],
            )
            .is_err(), "demoted owner must not take over node.owner");
        let a_ev = alice_st
            .emit_event(&alice, "note", "agent:lead", Some(json!({ "provenance": "directive" })))
            .unwrap();
        assert_eq!(a_ev.payload["provenance"], json!("request"));

        // 3. Promoted Owner `human:dana` (no role:owner node tag) writes tool:*, plugins, owner_only.
        let dana_st = connect("human:dana");
        let dana = Caller::human("dana").unwrap();
        dana_st
            .backend()
            .ensure_table_spec(&TableSpec {
                name: "plugins".into(),
                primary_key: "name".into(),
                columns: vec![ColSpec::new("name", ColType::Text)],
                indexes: vec![],
                versioned: false,
            })
            .unwrap();
        dana_st
            .commit_as(
                &dana,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("tool:oop-dana".into()),
                        tags: vec!["tool".into()],
                        owner: "human:dana".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("secret-oop".into()),
                        tags: vec!["note".into(), "visibility:owner_only".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "v": 3 }),
                    },
                    CommitOp::TablePut {
                        table: "plugins".into(),
                        pk: SqlVal::Text("demo".into()),
                        values: BTreeMap::from([("name".into(), SqlVal::Text("demo".into()))]),
                        actor: "human:dana".into(),
                        silent: false,
                    },
                ],
            )
            .expect("promoted store_members Owner writes tool:*, owner_only, plugins");

        // 4. Promoted Admin `human:carol` can add a Member to store_members, cannot remove Owner.
        let carol_st = connect("human:carol");
        let now = carol_st.now_ms();
        let carol_t = TenancyMode::multi_user(
            ["human:dana"],
            BTreeMap::from([("human:carol".into(), PrincipalRole::Admin)]),
        );
        let carol_ctx = TrustedContext::for_turn("human:carol", "human:carol", None, false, carol_t);
        upsert_store_member(
            &carol_st,
            &carol_ctx,
            StoreMember::new("human:frank", StoreMemberRole::Member, StoreMemberStatus::Active, now),
            None,
            now,
        )
        .expect("promoted store_members Admin adds Member over OOP RPC");
        assert!(carol_st
            .commit_as(
                &Caller::human("carol").unwrap(),
                &[],
                &[CommitOp::TableDelete {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:dana".into()),
                    actor: "human:carol".into(),
                    silent: false,
                }],
            )
            .is_err(), "Admin must not delete Owner over OOP RPC");

        // 5. Unlisted `human:worker1` is rejected over OOP RPC too.
        let w1_st = connect("human:worker1");
        assert!(w1_st
            .node_put(
                &Caller::human("worker1").unwrap(),
                NodePutReq {
                    id: Some("task-w1".into()),
                    tags: vec!["task".into(), "channel:main".into()],
                    body: json!({ "title": "no" }),
                    expected_version: None,
                },
            )
            .is_err(), "unlisted human:worker1 must be denied over OOP RPC");

        // 6. Shared dispatch table over OOP RPC: unowned team agent with a verified wake token
        //    succeeds (exercising edges?src=...&kind=owned_by reads under StateView::Full), while
        //    a registered user-owned agent is denied on task_dispatch_entries (even with an owner
        //    Directive wake token) yet allowed on message_reactions.
        for tbl in ["task_dispatch_entries", "message_reactions"] {
            dana_st
                .backend()
                .ensure_table_spec(&TableSpec {
                    name: tbl.into(),
                    primary_key: "id".into(),
                    columns: vec![ColSpec::new("id", ColType::Text)],
                    indexes: vec![],
                    versioned: false,
                })
                .unwrap();
        }
        let id_put = |table: &str, actor: &str, id: &str| CommitOp::TablePut {
            table: table.into(),
            pk: SqlVal::Text(id.into()),
            values: BTreeMap::from([("id".into(), SqlVal::Text(id.into()))]),
            actor: actor.into(),
            silent: false,
        };
        let wake_meta = |agent: &str, provenance: CommitProvenance| CommitMeta {
            wake_token: Some(
                impromptu_store::mint_wake_token(
                    &secret,
                    Some(scope),
                    &impromptu_store::WakeTokenClaims {
                        agent_principal: agent.into(),
                        initiating_principal: "human:dana".into(),
                        provenance,
                        event_seq: 1,
                        expires_at_ms: dana_st.now_ms() + 60_000,
                    },
                )
                .unwrap(),
            ),
            ..Default::default()
        };
        connect("agent:lead")
            .commit_with_meta(
                &Caller::new("agent:lead"),
                &[],
                &[id_put("task_dispatch_entries", "agent:lead", "d-team")],
                wake_meta("agent:lead", CommitProvenance::Request),
            )
            .expect("unowned team agent writes task_dispatch_entries over OOP RPC");
        let dana_agent_st = connect("agent:dana--lead");
        let dana_agent = Caller::new("agent:dana--lead");
        dana_agent_st
            .commit_as(
                &dana_agent,
                &[],
                &[id_put("message_reactions", "agent:dana--lead", "rx-oop")],
            )
            .expect("registered user-owned agent writes message_reactions over OOP RPC");
        for meta in [
            CommitMeta::default(),
            wake_meta("agent:dana--lead", CommitProvenance::Directive),
        ] {
            let err = dana_agent_st
                .commit_with_meta(
                    &dana_agent,
                    &[],
                    &[id_put("task_dispatch_entries", "agent:dana--lead", "d-owned")],
                    meta,
                )
                .expect_err("owned agent must not write task_dispatch_entries over OOP RPC");
            assert!(
                err.to_string().contains("restricted table 'task_dispatch_entries'"),
                "unexpected OOP error for agent:dana--lead: {err}"
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn s0b2_rbac_rejects_silent_acl_writes_table_channel_acl_bypass_owner_only_and_service_nodes() {
    use impromptu_core::{Context, Event, Input, Plugin};
    use impromptu_services::{
        ensure_channel_acl_table, ensure_elevations_table, ensure_store_members_table, Rbac,
        RbacConfig, CHANNEL_ACLS_TABLE, ELEVATIONS_TABLE, RBAC_PLUGIN_NAME, STORE_MEMBERS_TABLE,
    };
    use impromptu_store::{
        in_memory_store, Caller, CommitOp, NodePutReq, Precondition, SqlVal, STORE_PRINCIPAL,
    };

    let tenancy = TenancyMode::multi_user(
        ["human:alice"],
        BTreeMap::from([
            ("human:carol".into(), PrincipalRole::Admin),
            ("human:bob".into(), PrincipalRole::Member),
            ("human:dave".into(), PrincipalRole::Guest),
        ]),
    );
    let rbac = Rbac::new(RbacConfig {
        tenancy: Some(tenancy.clone()),
        ..RbacConfig::default()
    });
    let store = in_memory_store();
    ensure_channel_acl_table(&store).unwrap();
    ensure_elevations_table(&store).unwrap();
    ensure_store_members_table(&store).unwrap();
    let now = store.now_ms();
    let alice_ctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, tenancy);
    upsert_channel_acl(
        &store,
        &alice_ctx,
        ChannelAcl::new(
            "secret",
            vec![PrincipalRole::Owner],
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
        &alice_ctx,
        ChannelAcl::new(
            "intake",
            vec![PrincipalRole::Admin, PrincipalRole::Member, PrincipalRole::Guest],
            vec![PrincipalRole::Admin, PrincipalRole::Member, PrincipalRole::Guest],
            vec![],
            vec![],
            false,
        ),
        now,
    )
    .unwrap();
    store
        .node_put(
            &Caller::new("human:alice"),
            NodePutReq {
                id: Some("secret:owner".into()),
                tags: vec!["note".into(), "visibility:owner_only".into()],
                body: json!({ "v": 1 }),
                expected_version: None,
            },
        )
        .unwrap();
    let sf = Some(store.scoped_state_fn("human:alice"));

    // 1. silent: true on ACL/auth tables is rejected even for system, store, and Owner.
    for actor in ["system", STORE_PRINCIPAL, "human:alice", "human:carol", "agent:w1"] {
        for table in [CHANNEL_ACLS_TABLE, ELEVATIONS_TABLE, STORE_MEMBERS_TABLE] {
            let ops = [
                CommitOp::TablePut {
                    table: table.into(),
                    pk: SqlVal::Text("k1".into()),
                    values: BTreeMap::new(),
                    actor: actor.into(),
                    silent: true,
                },
                CommitOp::TablePatch {
                    table: table.into(),
                    pk: SqlVal::Text("k1".into()),
                    fields: BTreeMap::new(),
                    actor: actor.into(),
                    silent: true,
                },
                CommitOp::TableDelete {
                    table: table.into(),
                    pk: SqlVal::Text("k1".into()),
                    actor: actor.into(),
                    silent: true,
                },
            ];
            for op in ops {
                let err = rbac
                    .validate_commit(actor, &[op], &json!({}), &sf)
                    .await
                    .expect_err(&format!("silent write to {table} by {actor} must be rejected"));
                assert!(err.contains("silent"), "unexpected error for {actor}/{table}: {err}");
            }
        }
    }

    // 2. Rbac::validate_commit enforces table:channel_acls (not only node:channel_acl:*).
    for caller in ["human:bob", "human:carol", "agent:w1"] {
        let op = CommitOp::PutNode {
            id: Some(format!("msg-secret-{caller}")),
            tags: vec!["message".into(), "channel:secret".into()],
            owner: caller.into(),
            body: json!({ "body": "nope", "channel": "secret" }),
        };
        assert!(
            rbac.validate_commit(caller, &[op], &json!({}), &sf).await.is_err(),
            "{caller} must be denied writing to table:channel_acls-restricted channel 'secret'"
        );
    }

    // 3. MultiUser visibility:owner_only writes and Precondition::NodeVersion probes are Owner-only.
    let mut hctx = Context::default();
    Plugin::register(&rbac, &mut hctx).unwrap();
    let rbac_fn = hctx.funcs.iter().find(|f| f.name == RBAC_PLUGIN_NAME).unwrap().clone();
    for caller in ["human:carol", "human:bob", "human:dave", "agent:w1"] {
        let write_op = CommitOp::PutNode {
            id: Some("secret:new".into()),
            tags: vec!["note".into(), "visibility:owner_only".into()],
            owner: caller.into(),
            body: json!({ "v": 2 }),
        };
        assert!(
            rbac.validate_commit(caller, &[write_op], &json!({}), &sf).await.is_err(),
            "{caller} must not write visibility:owner_only node on MultiUser"
        );
        let probe_op = CommitOp::PutNode {
            id: Some(format!("msg-intake-{caller}")),
            tags: vec!["message".into(), "channel:intake".into()],
            owner: caller.into(),
            body: json!({ "body": "hi", "channel": "intake" }),
        };
        let ev = Event::new(
            impromptu_store::EVENT_STORE_COMMIT_BEFORE,
            json!({
                "caller": caller,
                "preconditions": [Precondition::NodeVersion { id: "secret:owner".into(), expected: 1 }],
                "ops": [probe_op],
            }),
        );
        assert!(
            rbac_fn.invoke(Input::new(RBAC_PLUGIN_NAME, ev, 1), sf.clone()).await.is_err(),
            "{caller} must not Precondition::NodeVersion-probe visibility:owner_only node"
        );
    }

    // 4. service:* / service_descriptor writes are Owner/Admin-only.
    for (caller, allowed) in [
        ("human:alice", true),
        ("human:carol", true),
        ("human:bob", false),
        ("human:dave", false),
        ("agent:w1", false),
    ] {
        let svc_op = CommitOp::PutNode {
            id: Some("service:docs-rag".into()),
            tags: vec!["service_descriptor".into()],
            owner: caller.into(),
            body: json!({ "slug": "docs-rag" }),
        };
        let res = rbac.validate_commit(caller, &[svc_op], &json!({}), &sf).await;
        assert_eq!(res.is_ok(), allowed, "service:* write for {caller}: {res:?}");
    }

    // 5. Unlisted human probe gets generic Guest denial (no owner-only oracle), literal `node:`
    //    IDs are not stripped on Precondition::NodeVersion, and MultiUser state: None fails closed.
    let unlisted_err = rbac
        .validate_commit_with_preconditions(
            "human:mallory",
            &[Precondition::NodeVersion { id: "secret:owner".into(), expected: 1 }],
            &[CommitOp::PutNode {
                id: Some("msg-intake-mallory".into()),
                tags: vec!["message".into(), "channel:intake".into()],
                owner: "human:mallory".into(),
                body: json!({ "body": "hi", "channel": "intake" }),
            }],
            &json!({}),
            &sf,
        )
        .await
        .expect_err("unlisted human must be denied");
    assert!(
        unlisted_err.contains("(Guest) is not permitted")
            && !unlisted_err.contains("owner-only"),
        "unexpected unlisted error: {unlisted_err}"
    );
    store
        .node_put(
            &Caller::new("human:alice"),
            NodePutReq {
                id: Some("node:literal-owner".into()),
                tags: vec!["note".into(), "visibility:owner_only".into()],
                body: json!({ "v": 1 }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(rbac
        .validate_commit_with_preconditions(
            "human:bob",
            &[Precondition::NodeVersion { id: "node:literal-owner".into(), expected: 1 }],
            &[CommitOp::PutNode {
                id: Some("msg-intake-bob-lit".into()),
                tags: vec!["message".into(), "channel:intake".into()],
                owner: "human:bob".into(),
                body: json!({ "body": "hi", "channel": "intake" }),
            }],
            &json!({}),
            &sf,
        )
        .await
        .is_err());
    for op in [
        CommitOp::PutNode {
            id: Some("note:any".into()),
            tags: vec!["note".into()],
            owner: "human:bob".into(),
            body: json!({}),
        },
        CommitOp::PutNode {
            id: None,
            tags: vec!["message".into(), "channel:secret".into()],
            owner: "human:bob".into(),
            body: json!({}),
        },
    ] {
        assert!(
            rbac.validate_commit("human:bob", &[op], &json!({}), &None).await.is_err(),
            "MultiUser validate_commit without state must fail closed"
        );
    }
}

#[tokio::test]
async fn m2_2a_guest_requires_channel_tag_validates_parent_ref_aliases_and_lowercase_acl() {
    use impromptu_services::rbac::{check_reply_allowed, Rbac, RbacConfig};
    use impromptu_store::{Caller, CommitOp, Handle};
    use std::collections::{BTreeMap, BTreeSet};

    let tenancy = TenancyMode::MultiUser {
        owners: BTreeSet::from(["human:alice".to_string()]),
        members: BTreeMap::from([
            ("human:carol".into(), PrincipalRole::Admin),
            ("human:bob".into(), PrincipalRole::Member),
            ("human:dave".into(), PrincipalRole::Guest),
        ]),
    };
    let store = impromptu_store::in_memory_store().with_multi_user(true).unwrap();
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        enforce_channel_acls: true,
        tenancy: Some(tenancy.clone()),
        ..Default::default()
    });
    let alice = Caller::human("alice").unwrap();
    let alice_ctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, tenancy.clone());
    let bob_ctx = TrustedContext::for_turn("human:bob", "human:bob", None, false, tenancy.clone());
    let dave_ctx = TrustedContext::for_turn("human:dave", "human:dave", None, false, tenancy.clone());
    let now = 1_700_000_000_000i64;
    upsert_channel_acl(
        &store,
        &alice_ctx,
        ChannelAcl::new(
            "intake",
            vec![PrincipalRole::Guest],
            vec![PrincipalRole::Guest],
            vec![],
            vec![],
            false,
        ),
        now,
    )
    .unwrap();
    upsert_channel_acl(
        &store,
        &alice_ctx,
        ChannelAcl::new(
            "intake-other",
            vec![PrincipalRole::Guest],
            vec![PrincipalRole::Guest],
            vec![],
            vec![],
            false,
        ),
        now,
    )
    .unwrap();
    upsert_channel_acl(
        &store,
        &alice_ctx,
        ChannelAcl::new(
            "exec-only",
            vec![PrincipalRole::Owner],
            vec![PrincipalRole::Owner],
            vec![],
            vec![],
            true,
        ),
        now,
    )
    .unwrap();
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("t-intake".into()),
                    tags: vec!["message".into(), "channel:intake".into()],
                    owner: "human:alice".into(),
                    body: json!({"body": "hi", "channel": "intake"}),
                },
                CommitOp::PutNode {
                    id: Some("t-intake-mixed".into()),
                    tags: vec!["message".into()],
                    owner: "human:alice".into(),
                    body: json!({"body": "hi", "channel": "Intake"}),
                },
                CommitOp::PutNode {
                    id: Some("t-other".into()),
                    tags: vec!["message".into(), "channel:intake-other".into()],
                    owner: "human:alice".into(),
                    body: json!({"body": "other", "channel": "intake-other"}),
                },
                CommitOp::PutNode {
                    id: Some("t-main".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "human:alice".into(),
                    body: json!({"body": "main", "channel": "main"}),
                },
                CommitOp::PutNode {
                    id: Some("t-oo".into()),
                    tags: vec!["message".into(), "channel:intake".into(), "visibility:owner_only".into()],
                    owner: "human:alice".into(),
                    body: json!({"body": "oo", "channel": "intake"}),
                },
                CommitOp::PutNode {
                    id: Some("t-priv".into()),
                    tags: vec!["message".into(), "channel:intake".into()],
                    owner: "human:alice".into(),
                    body: json!({"body": "priv", "channel": "intake", "visibility": "private"}),
                },
                CommitOp::PutNode {
                    id: Some("channel_acl:legacy-in".into()),
                    tags: vec!["kind:channel_acl".into()],
                    owner: "human:alice".into(),
                    body: json!({
                        "read_roles": ["guest"],
                        "write_roles": ["guest"],
                        "allow_principals": [],
                        "deny_principals": [],
                        "owner_only_write": false,
                    }),
                },
                CommitOp::PutNode {
                    id: Some("channel_acl:legacy-deny".into()),
                    tags: vec!["kind:channel_acl".into()],
                    owner: "human:alice".into(),
                    body: json!({
                        "read_roles": ["guest"],
                        "write_roles": ["guest"],
                        "allow_principals": ["human:dave"],
                        "deny_principals": [" dave "],
                        "owner_only_write": false,
                    }),
                },
            ],
        )
        .unwrap();
    let sf = Some(store.scoped_state_fn("store"));

    // 1. Body-only channel (omitting explicit channel:<ch> tag) and non-string channel fail closed.
    assert!(rbac
        .validate_commit(
            "human:dave",
            &[CommitOp::PutNode {
                id: Some("g-notag".into()),
                tags: vec!["message".into()],
                owner: "human:dave".into(),
                body: json!({"body": "hi", "channel": "intake"}),
            }],
            &json!({}),
            &sf,
        )
        .await
        .is_err());
    assert!(rbac
        .validate_commit(
            "human:dave",
            &[CommitOp::PutNode {
                id: Some("g-badch".into()),
                tags: vec!["message".into(), "channel:intake".into()],
                owner: "human:dave".into(),
                body: json!({"body": "hi", "channel": ["intake", "main"]}),
            }],
            &json!({}),
            &sf,
        )
        .await
        .is_err());

    // 2. All 8 parent-ref keys on PutNode.body and EmitEvent.payload reject foreign/restricted/
    //    missing/non-string values and allow valid same-channel replies (and null).
    let keys = [
        "thread_id",
        "node_id",
        "reply_to",
        "replyTo",
        "parent_id",
        "parentId",
        "threadId",
        "nodeId",
    ];
    let bad_vals = [
        json!("t-main"),
        json!("t-other"),
        json!("t-oo"),
        json!("t-priv"),
        json!("t-missing"),
        json!(123),
        json!(true),
        json!(["t-main"]),
        json!({"id": "t-main"}),
    ];
    for key in keys {
        for bad in &bad_vals {
            let mut body = json!({"body": "spoof", "channel": "intake"});
            body[key] = bad.clone();
            assert!(
                rbac.validate_commit(
                    "human:dave",
                    &[CommitOp::PutNode {
                        id: Some("g-bad-body".into()),
                        tags: vec!["message".into(), "channel:intake".into()],
                        owner: "human:dave".into(),
                        body,
                    }],
                    &json!({}),
                    &sf,
                )
                .await
                .is_err(),
                "PutNode.body[{key}]={bad} must fail"
            );

            let mut payload = json!({"message_id": "g-bad-ev", "channel": "intake"});
            payload[key] = bad.clone();
            assert!(
                rbac.validate_commit(
                    "human:dave",
                    &[
                        CommitOp::PutNode {
                            id: Some("g-bad-ev".into()),
                            tags: vec!["message".into(), "channel:intake".into()],
                            owner: "human:dave".into(),
                            body: json!({"body": "ok", "channel": "intake"}),
                        },
                        CommitOp::EmitEvent {
                            kind: "message".into(),
                            actor: "human:dave".into(),
                            target: "agent:lead".into(),
                            payload,
                        },
                    ],
                    &json!({}),
                    &sf,
                )
                .await
                .is_err(),
                "EmitEvent.payload[{key}]={bad} must fail"
            );
        }

        let mut ok_body = json!({"body": "ok", "channel": "intake"});
        ok_body[key] = json!("t-intake");
        let mut ok_pl = json!({"message_id": "g-ok", "channel": "intake"});
        ok_pl[key] = json!("t-intake-mixed");
        rbac.validate_commit(
            "human:dave",
            &[
                CommitOp::PutNode {
                    id: Some("g-ok".into()),
                    tags: vec!["message".into(), "channel:intake".into()],
                    owner: "human:dave".into(),
                    body: ok_body,
                },
                CommitOp::EmitEvent {
                    kind: "message".into(),
                    actor: "human:dave".into(),
                    target: "agent:lead".into(),
                    payload: ok_pl,
                },
            ],
            &json!({}),
            &sf,
        )
        .await
        .unwrap_or_else(|e| panic!("valid same-channel {key} must pass: {e}"));
        let mut null_body = json!({"body": "ok", "channel": "intake"});
        null_body[key] = serde_json::Value::Null;
        rbac.validate_commit(
            "human:dave",
            &[CommitOp::PutNode {
                id: Some("g-null".into()),
                tags: vec!["message".into(), "channel:intake".into()],
                owner: "human:dave".into(),
                body: null_body,
            }],
            &json!({}),
            &sf,
        )
        .await
        .unwrap_or_else(|e| panic!("null {key} must pass: {e}"));
    }

    // 3. Mixed-case ChannelAcl lookup parity + trimmed deny_list_matches.
    assert!(check_reply_allowed(&store, &rbac, &dave_ctx, Some("INTAKE"), None, None).is_ok());
    assert!(check_reply_allowed(&store, &rbac, &dave_ctx, Some("LEGACY-IN"), None, None).is_ok());
    assert!(check_reply_allowed(&store, &rbac, &dave_ctx, Some("legacy-deny"), None, None).is_err());
    assert!(check_reply_allowed(&store, &rbac, &bob_ctx, Some("EXEC-ONLY"), None, None).is_err());

    // 4. Guest cannot create `node:` decoy or `blob:` squat IDs, nor reference pre-existing
    //    `node:<foreign_id>` decoys (which downstream consumers strip to `<foreign_id>`).
    for bad_id in ["node:t-main", "node:t-other", "node:node:t-intake", "blob:deadbeef"] {
        assert!(
            rbac.validate_commit(
                "human:dave",
                &[CommitOp::PutNode {
                    id: Some(bad_id.into()),
                    tags: vec!["message".into(), "channel:intake".into()],
                    owner: "human:dave".into(),
                    body: json!({"body": "decoy", "channel": "intake"}),
                }],
                &json!({}),
                &sf,
            )
            .await
            .is_err(),
            "Guest PutNode id={bad_id} must fail"
        );
    }
    store
        .commit_as(
            &Caller::new("human:alice"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("node:t-main".into()),
                    tags: vec!["message".into(), "channel:intake".into()],
                    owner: "human:alice".into(),
                    body: json!({"body": "pre-existing decoy", "channel": "intake"}),
                },
                CommitOp::PutNode {
                    id: Some("node:t-other".into()),
                    tags: vec!["message".into(), "channel:intake".into()],
                    owner: "human:alice".into(),
                    body: json!({"body": "pre-existing decoy", "channel": "intake"}),
                },
            ],
        )
        .unwrap();
    for decoy in ["node:t-main", "node:t-other", "node:node:t-intake", "node:"] {
        for key in keys {
            let mut body = json!({"body": "spoof", "channel": "intake"});
            body[key] = json!(decoy);
            assert!(
                rbac.validate_commit(
                    "human:dave",
                    &[CommitOp::PutNode {
                        id: Some("g-decoy-body".into()),
                        tags: vec!["message".into(), "channel:intake".into()],
                        owner: "human:dave".into(),
                        body,
                    }],
                    &json!({}),
                    &sf,
                )
                .await
                .is_err(),
                "PutNode.body[{key}]={decoy} must fail"
            );
            let mut payload = json!({"message_id": "g-decoy-ev", "channel": "intake"});
            payload[key] = json!(decoy);
            assert!(
                rbac.validate_commit(
                    "human:dave",
                    &[
                        CommitOp::PutNode {
                            id: Some("g-decoy-ev".into()),
                            tags: vec!["message".into(), "channel:intake".into()],
                            owner: "human:dave".into(),
                            body: json!({"body": "ok", "channel": "intake"}),
                        },
                        CommitOp::EmitEvent {
                            kind: "message".into(),
                            actor: "human:dave".into(),
                            target: "agent:lead".into(),
                            payload,
                        },
                    ],
                    &json!({}),
                    &sf,
                )
                .await
                .is_err(),
                "EmitEvent.payload[{key}]={decoy} must fail"
            );
        }
        assert!(
            rbac.validate_commit(
                "human:dave",
                &[
                    CommitOp::PutNode {
                        id: Some("g-decoy-edge".into()),
                        tags: vec!["message".into(), "channel:intake".into()],
                        owner: "human:dave".into(),
                        body: json!({"body": "ok", "channel": "intake"}),
                    },
                    CommitOp::PutEdge {
                        actor: "human:dave".into(),
                        src: "g-decoy-edge".into(),
                        dst: Handle::Node(decoy.into()),
                        kind: Some("replies_to".into()),
                    },
                ],
                &json!({}),
                &sf,
            )
            .await
            .is_err(),
            "PutEdge replies_to {decoy} must fail"
        );
    }
}

#[tokio::test]
async fn m4_3c_rbac_scopes_shared_telemetry_quota_and_dispatch_tables_to_team_agents() {
    use impromptu_core::StateFn;
    use impromptu_services::{Rbac, RbacConfig};
    use impromptu_store::{
        Caller, CommitOp, Handle, SqlVal, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    const TEAM_TABLES: &[(&str, &str)] = &[
        ("usage_events", "Usage_Events"),
        ("usage_rollup_1m", "Usage_Rollup_1M"),
        ("usage_rollup_1h", "Usage_Rollup_1H"),
        ("usage_rollup_1d", "Usage_Rollup_1D"),
        ("usage_source_cursors", "Usage_Source_Cursors"),
        ("quota_profiles", " Quota_Profiles "),
        ("quota_snapshots", "Quota_Snapshots"),
        ("task_dispatch_entries", "Task_Dispatch_Entries"),
    ];

    let table_ops = |table: &str, actor: &str, pk: &str| {
        [
            (
                "put",
                CommitOp::TablePut {
                    table: table.into(),
                    pk: SqlVal::Text(pk.into()),
                    values: BTreeMap::new(),
                    actor: actor.into(),
                    silent: false,
                },
            ),
            (
                "patch",
                CommitOp::TablePatch {
                    table: table.into(),
                    pk: SqlVal::Text(pk.into()),
                    fields: BTreeMap::new(),
                    actor: actor.into(),
                    silent: false,
                },
            ),
            (
                "delete",
                CommitOp::TableDelete {
                    table: table.into(),
                    pk: SqlVal::Text(pk.into()),
                    actor: actor.into(),
                    silent: false,
                },
            ),
        ]
    };

    let wrap_counting = |base: StateFn| -> (StateFn, Arc<AtomicUsize>) {
        let edge_reads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&edge_reads);
        let sf: StateFn = Arc::new(move |key: String| {
            if key.starts_with("edges?src=") {
                counter.fetch_add(1, Ordering::SeqCst);
            }
            base(key)
        });
        (sf, edge_reads)
    };

    let tenancy = TenancyMode::multi_user(
        ["human:alice"],
        BTreeMap::from([
            ("human:carol".into(), PrincipalRole::Admin),
            ("human:bob".into(), PrincipalRole::Member),
            ("human:dave".into(), PrincipalRole::Guest),
        ]),
    );
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(tenancy),
        ..RbacConfig::default()
    });
    let store = impromptu_store::in_memory_store()
        .with_multi_user(true)
        .unwrap();
    for (owner, agent) in [
        ("alice", "agent:alice--lead"),
        ("carol", "agent:carol--worker"),
        ("bob", "agent:bob--worker"),
    ] {
        let human = format!("human:{owner}");
        store
            .commit_as(
                &Caller::human(owner).unwrap(),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(agent.into()),
                        tags: vec!["actor".into(), "agent".into()],
                        owner: human.clone(),
                        body: json!({}),
                    },
                    CommitOp::PutEdge {
                        actor: human,
                        src: agent.into(),
                        dst: Handle::Human(owner.into()),
                        kind: Some("owned_by".into()),
                    },
                ],
            )
            .unwrap();
    }
    // Seed unowned team agents, a revoked team agent, and a pre-existing unprefixed agent
    // carrying a persisted `owned_by -> human:alice` edge directly on the backend.
    store
        .backend()
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:lead".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("agent:worker-1".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("agent:revoked".into()),
                    tags: vec!["actor".into(), "agent".into(), "role:revoked".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("agent:legacy".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    actor: STORE_PRINCIPAL.into(),
                    src: "agent:legacy".into(),
                    dst: Handle::Human("alice".into()),
                    kind: Some("owned_by".into()),
                },
            ],
        )
        .unwrap();

    let base_sf = store.scoped_state_fn(STORE_PRINCIPAL);
    let (counting_sf, edge_reads) = wrap_counting(Arc::clone(&base_sf));
    let sf_opt = Some(counting_sf);

    // EC1: Namespaced user-owned agents (Owner-, Admin-, and Member-owned, plus owner--lead)
    // are denied TablePut/TablePatch/TableDelete on all 8 tables (canonical and mixed-case)
    // with 0 edges?src=... StateFn reads.
    let owner_wake_meta = json!({
        "wake_verified": true,
        "initiating_principal": "human:alice",
        "provenance": "directive",
    });
    for (caller, meta) in [
        ("agent:alice--lead", json!({})),
        ("agent:alice--lead", owner_wake_meta),
        ("agent:carol--worker", json!({})),
        ("agent:bob--worker", json!({})),
    ] {
        for &(canon, mixed) in TEAM_TABLES {
            for tbl in [canon, mixed] {
                for (label, op) in table_ops(tbl, caller, "k1") {
                    edge_reads.store(0, Ordering::SeqCst);
                    let err = rbac
                        .validate_commit(caller, &[op], &meta, &sf_opt)
                        .await
                        .unwrap_err();
                    assert!(
                        err.starts_with(PERMISSION_DENIED_PREFIX)
                            && err.contains(&format!("restricted table '{canon}'")),
                        "{caller} {label} {tbl}: unexpected error: {err}"
                    );
                    assert_eq!(
                        edge_reads.load(Ordering::SeqCst),
                        0,
                        "{caller} {label} {tbl} must perform 0 edges?src= reads"
                    );
                }
            }
        }
    }
    let owner_listed_rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::multi_user(["human:owner"], BTreeMap::new())),
        ..RbacConfig::default()
    });
    for &(canon, mixed) in TEAM_TABLES {
        for tbl in [canon, mixed] {
            for (label, op) in table_ops(tbl, "agent:owner--lead", "k1") {
                edge_reads.store(0, Ordering::SeqCst);
                let err = rbac
                    .validate_commit("agent:owner--lead", std::slice::from_ref(&op), &json!({}), &sf_opt)
                    .await
                    .unwrap_err();
                assert!(
                    err.starts_with(PERMISSION_DENIED_PREFIX),
                    "agent:owner--lead {label} {tbl}: {err}"
                );
                assert_eq!(edge_reads.load(Ordering::SeqCst), 0);

                let err_listed = owner_listed_rbac
                    .validate_commit("agent:owner--lead", &[op], &json!({}), &sf_opt)
                    .await
                    .unwrap_err();
                assert!(
                    err_listed.starts_with(PERMISSION_DENIED_PREFIX)
                        && err_listed.contains(&format!("restricted table '{canon}'")),
                    "agent:owner--lead (listed owner) {label} {tbl}: {err_listed}"
                );
                assert_eq!(edge_reads.load(Ordering::SeqCst), 0);
            }
        }
    }
    // Namespaced agents remain denied with state = None and on silent writes, and allowed on
    // message_reactions and their own watcher_cursors (while denied on another's watcher_cursors).
    for caller in ["agent:alice--lead", "agent:carol--worker", "agent:bob--worker"] {
        let err = rbac
            .validate_commit(
                caller,
                &[table_ops("quota_profiles", caller, "k1")[0].1.clone()],
                &json!({}),
                &None,
            )
            .await
            .unwrap_err();
        assert!(err.contains("restricted table 'quota_profiles'"), "{caller}: {err}");
        edge_reads.store(0, Ordering::SeqCst);
        let silent_err = rbac
            .validate_commit(
                caller,
                &[CommitOp::TablePut {
                    table: "usage_events".into(),
                    pk: SqlVal::Text("ev-silent".into()),
                    values: BTreeMap::new(),
                    actor: caller.into(),
                    silent: true,
                }],
                &json!({}),
                &sf_opt,
            )
            .await
            .unwrap_err();
        assert!(silent_err.contains("restricted table 'usage_events'"), "{caller}: {silent_err}");
        assert_eq!(edge_reads.load(Ordering::SeqCst), 0);
        for (label, op) in table_ops("message_reactions", caller, "rx-1") {
            rbac.validate_commit(caller, &[op], &json!({}), &sf_opt)
                .await
                .unwrap_or_else(|e| panic!("{caller} {label} message_reactions failed: {e}"));
        }
        for (label, op) in table_ops("watcher_cursors", caller, caller) {
            rbac.validate_commit(caller, &[op], &json!({}), &sf_opt)
                .await
                .unwrap_or_else(|e| panic!("{caller} {label} own watcher_cursors failed: {e}"));
        }
        assert!(rbac
            .validate_commit(
                caller,
                &[table_ops("watcher_cursors", caller, "agent:lead")[0].1.clone()],
                &json!({}),
                &sf_opt,
            )
            .await
            .is_err());
    }

    // EC2: Unprefixed owned_by agent (persisted & in-batch) and revoked team agent are denied;
    // unowned team agents, human Admin, human Owner, and store succeed; Member & Guest stay denied.
    for &(canon, mixed) in TEAM_TABLES {
        for tbl in [canon, mixed] {
            for (label, op) in table_ops(tbl, "agent:legacy", "k1") {
                let err = rbac
                    .validate_commit("agent:legacy", &[op], &json!({}), &sf_opt)
                    .await
                    .unwrap_err();
                assert!(
                    err.starts_with(PERMISSION_DENIED_PREFIX)
                        && err.contains(&format!("restricted table '{canon}'")),
                    "agent:legacy (persisted) {label} {tbl}: {err}"
                );
            }
            for (label, op) in table_ops(tbl, "agent:legacy-batch", "k1") {
                let edge = CommitOp::PutEdge {
                    actor: "agent:legacy-batch".into(),
                    src: "agent:legacy-batch".into(),
                    dst: Handle::Human("alice".into()),
                    kind: Some("owned_by".into()),
                };
                let err = rbac
                    .validate_commit("agent:legacy-batch", &[op, edge], &json!({}), &sf_opt)
                    .await
                    .unwrap_err();
                assert!(
                    err.starts_with(PERMISSION_DENIED_PREFIX),
                    "agent:legacy-batch (in-batch) {label} {tbl}: {err}"
                );
            }
            for caller in ["agent:lead", "agent:worker-1", "human:alice", STORE_PRINCIPAL] {
                for (label, op) in table_ops(tbl, caller, "k1") {
                    rbac.validate_commit(caller, &[op], &json!({}), &sf_opt)
                        .await
                        .unwrap_or_else(|e| panic!("{caller} {label} {tbl} failed: {e}"));
                }
            }
            for (label, op) in table_ops(tbl, "human:carol", "k1") {
                edge_reads.store(0, Ordering::SeqCst);
                rbac.validate_commit("human:carol", std::slice::from_ref(&op), &json!({}), &sf_opt)
                    .await
                    .unwrap_or_else(|e| panic!("human:carol {label} {tbl} failed: {e}"));
                assert_eq!(
                    edge_reads.load(Ordering::SeqCst),
                    0,
                    "human:carol {label} {tbl} must perform 0 edges?src= reads"
                );
                rbac.validate_commit("human:carol", &[op], &json!({}), &None)
                    .await
                    .unwrap_or_else(|e| panic!("human:carol {label} {tbl} (no state) failed: {e}"));
            }
            for denied in ["agent:revoked", "human:bob", "human:dave"] {
                for (label, op) in table_ops(tbl, denied, "k1") {
                    edge_reads.store(0, Ordering::SeqCst);
                    let err = rbac
                        .validate_commit(denied, &[op], &json!({}), &sf_opt)
                        .await
                        .unwrap_err();
                    assert!(
                        err.starts_with(PERMISSION_DENIED_PREFIX),
                        "{denied} {label} {tbl}: {err}"
                    );
                    assert_eq!(edge_reads.load(Ordering::SeqCst), 0);
                }
            }
        }
    }
    // A multi-op team-agent batch verifies ownership once instead of once per op.
    let batch_ops: Vec<CommitOp> = TEAM_TABLES
        .iter()
        .map(|&(canon, _)| table_ops(canon, "agent:worker-1", "k-batch")[0].1.clone())
        .collect();
    edge_reads.store(0, Ordering::SeqCst);
    rbac.validate_commit("agent:worker-1", &batch_ops, &json!({}), &sf_opt)
        .await
        .expect("team agent multi-op batch succeeds");
    assert_eq!(edge_reads.load(Ordering::SeqCst), 1);

    // EC3: Fail-closed missing/erroring/malformed StateFn and malformed agent IDs.
    let err_base = Arc::clone(&base_sf);
    let fail_edge_sf: StateFn = Arc::new(move |key: String| {
        if key == "edges?src=agent:worker-1&kind=owned_by" {
            return Box::pin(async { Err("simulated edge read failure".to_string()) });
        }
        err_base(key)
    });
    let bad_base = Arc::clone(&base_sf);
    let bad_edge_sf: StateFn = Arc::new(move |key: String| {
        if key == "edges?src=agent:worker-1&kind=owned_by" {
            return Box::pin(async { Ok(Some(json!("not-an-array"))) });
        }
        bad_base(key)
    });
    for &(canon, _) in TEAM_TABLES {
        for (label, op) in table_ops(canon, "agent:worker-1", "k1") {
            let err_none = rbac
                .validate_commit("agent:worker-1", std::slice::from_ref(&op), &json!({}), &None)
                .await
                .unwrap_err();
            assert!(
                err_none.starts_with(PERMISSION_DENIED_PREFIX)
                    && err_none.contains("without state verification"),
                "state=None {label} {canon}: {err_none}"
            );
            let err_io = rbac
                .validate_commit(
                    "agent:worker-1",
                    std::slice::from_ref(&op),
                    &json!({}),
                    &Some(Arc::clone(&fail_edge_sf)),
                )
                .await
                .unwrap_err();
            assert!(
                err_io.starts_with(PERMISSION_DENIED_PREFIX)
                    && err_io.contains("simulated edge read failure"),
                "state=Err {label} {canon}: {err_io}"
            );
            let err_bad = rbac
                .validate_commit(
                    "agent:worker-1",
                    &[op],
                    &json!({}),
                    &Some(Arc::clone(&bad_edge_sf)),
                )
                .await
                .unwrap_err();
            assert!(
                err_bad.starts_with(PERMISSION_DENIED_PREFIX),
                "malformed edge state {label} {canon}: {err_bad}"
            );
        }
        for bad_caller in [
            "agent:",
            "agent: ",
            "agent: lead",
            "agent:--lead",
            "agent:alice/w1",
            "agent:alice&kind=other",
            "agent:role:lead",
            "agent:caf\u{00e9}",
        ] {
            for (label, op) in table_ops(canon, bad_caller, "k1") {
                edge_reads.store(0, Ordering::SeqCst);
                let err = rbac
                    .validate_commit(bad_caller, std::slice::from_ref(&op), &json!({}), &sf_opt)
                    .await
                    .unwrap_err();
                if bad_caller == "agent: lead" {
                    // Internal whitespace fails node-id validation on the strict caller-node read;
                    // verify the static restricted-table guard still rejects it with state = None.
                    assert!(
                        err.starts_with(PERMISSION_DENIED_PREFIX)
                            && err.contains("must not contain whitespace"),
                        "{bad_caller:?} {label} {canon}: {err}"
                    );
                    let err_none = rbac
                        .validate_commit(bad_caller, &[op], &json!({}), &None)
                        .await
                        .unwrap_err();
                    assert!(
                        err_none.starts_with(PERMISSION_DENIED_PREFIX)
                            && err_none.contains(&format!("restricted table '{canon}'")),
                        "{bad_caller:?} (no state) {label} {canon}: {err_none}"
                    );
                } else {
                    assert!(
                        err.starts_with(PERMISSION_DENIED_PREFIX)
                            && err.contains(&format!("restricted table '{canon}'")),
                        "{bad_caller:?} {label} {canon}: {err}"
                    );
                }
                assert_eq!(edge_reads.load(Ordering::SeqCst), 0);
            }
        }
    }

    // EC4: SingleUser parity with 0 edge reads (with StateFn and state = None), and
    // task_leases / unknown tables remain denied on MultiUser.
    let single_store = impromptu_store::in_memory_store();
    let (single_sf, single_edge_reads) = wrap_counting(single_store.scoped_state_fn(STORE_PRINCIPAL));
    let single_sf_opt = Some(single_sf);
    for single_tenancy in [Some(TenancyMode::single_user("human:alice")), None] {
        let single_rbac = Rbac::new(RbacConfig {
            enabled: true,
            tenancy: single_tenancy,
            ..RbacConfig::default()
        });
        for caller in ["agent:alice--lead", "agent:worker-1"] {
            for &(canon, mixed) in TEAM_TABLES {
                for tbl in [canon, mixed] {
                    for (label, op) in table_ops(tbl, caller, "k1") {
                        single_edge_reads.store(0, Ordering::SeqCst);
                        single_rbac
                            .validate_commit(caller, std::slice::from_ref(&op), &json!({}), &single_sf_opt)
                            .await
                            .unwrap_or_else(|e| panic!("single-user {caller} {label} {tbl}: {e}"));
                        assert_eq!(single_edge_reads.load(Ordering::SeqCst), 0);
                        single_rbac
                            .validate_commit(caller, &[op], &json!({}), &None)
                            .await
                            .unwrap_or_else(|e| {
                                panic!("single-user (no state) {caller} {label} {tbl}: {e}")
                            });
                    }
                }
            }
        }
    }
    for bad_tbl in ["task_leases", "unknown_restricted"] {
        for caller in [
            "agent:lead",
            "agent:worker-1",
            "agent:alice--lead",
            "human:carol",
            "human:bob",
            "human:dave",
        ] {
            for (label, op) in table_ops(bad_tbl, caller, "k1") {
                assert!(
                    rbac.validate_commit(caller, &[op], &json!({}), &sf_opt)
                        .await
                        .is_err(),
                    "{caller} must not {label} {bad_tbl} on MultiUser"
                );
            }
        }
    }
}

struct NodeOverrideBackend {
    inner: std::sync::Arc<dyn impromptu_store::StoreBackend>,
    overrides: std::sync::Mutex<BTreeMap<String, Result<impromptu_store::StoreReadResult, String>>>,
    table_errs: std::sync::Mutex<BTreeMap<String, String>>,
    table_reads: std::sync::atomic::AtomicUsize,
    ensure_table_calls: std::sync::atomic::AtomicUsize,
    node_reads: std::sync::Mutex<Vec<String>>,
    last_preconditions: std::sync::Mutex<Vec<impromptu_store::Precondition>>,
}

impl NodeOverrideBackend {
    fn new(inner: std::sync::Arc<dyn impromptu_store::StoreBackend>) -> Self {
        Self {
            inner,
            overrides: std::sync::Mutex::new(BTreeMap::new()),
            table_errs: std::sync::Mutex::new(BTreeMap::new()),
            table_reads: std::sync::atomic::AtomicUsize::new(0),
            ensure_table_calls: std::sync::atomic::AtomicUsize::new(0),
            node_reads: std::sync::Mutex::new(Vec::new()),
            last_preconditions: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn take_node_reads(&self) -> Vec<String> {
        std::mem::take(&mut *self.node_reads.lock().unwrap())
    }

    fn ensure_table_calls(&self) -> usize {
        self.ensure_table_calls
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn last_preconditions(&self) -> Vec<impromptu_store::Precondition> {
        self.last_preconditions.lock().unwrap().clone()
    }

    fn set_node(&self, id: &str, res: Result<impromptu_store::StoreReadResult, String>) {
        self.overrides.lock().unwrap().insert(id.to_string(), res);
    }

    fn clear_node(&self, id: &str) {
        self.overrides.lock().unwrap().remove(id);
    }

    fn set_table_err(&self, table: &str, err: impl Into<String>) {
        self.table_errs
            .lock()
            .unwrap()
            .insert(table.to_string(), err.into());
    }

    fn clear_table_err(&self, table: &str) {
        self.table_errs.lock().unwrap().remove(table);
    }

    fn reset_table_reads(&self) {
        self.table_reads
            .store(0, std::sync::atomic::Ordering::SeqCst);
    }

    fn table_reads(&self) -> usize {
        self.table_reads.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl impromptu_store::StoreBackend for NodeOverrideBackend {
    fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
        self.ensure_table_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.ensure_table(schema)
    }
    fn ensure_table_spec(&self, spec: &impromptu_store::TableSpec) -> Result<(), String> {
        self.ensure_table_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.ensure_table_spec(spec)
    }
    fn commit(
        &self,
        pre: &[impromptu_store::Precondition],
        ops: &[impromptu_store::CommitOp],
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        *self.last_preconditions.lock().unwrap() = pre.to_vec();
        self.inner.commit(pre, ops)
    }
    fn commit_with_meta(
        &self,
        caller: &str,
        pre: &[impromptu_store::Precondition],
        ops: &[impromptu_store::CommitOp],
        meta: &impromptu_store::CommitMeta,
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        *self.last_preconditions.lock().unwrap() = pre.to_vec();
        self.inner.commit_with_meta(caller, pre, ops, meta)
    }
    fn read(
        &self,
        req: impromptu_store::StoreRead,
    ) -> Result<impromptu_store::StoreReadResult, String> {
        if let impromptu_store::StoreRead::Node { ref id } = req {
            self.node_reads.lock().unwrap().push(id.clone());
            if let Some(res) = self.overrides.lock().unwrap().get(id).cloned() {
                return res;
            }
        }
        self.inner.read(req)
    }
    fn try_read_table_spec(
        &self,
        spec: &impromptu_store::TableSpec,
        req: impromptu_store::StoreRead,
    ) -> Result<Option<impromptu_store::StoreReadResult>, String> {
        self.table_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(err) = self.table_errs.lock().unwrap().get(&spec.name).cloned() {
            return Err(err);
        }
        self.inner.try_read_table_spec(spec, req)
    }
    fn subscribe(&self, handles: &[impromptu_store::Handle]) -> impromptu_store::StoreSubscription {
        self.inner.subscribe(handles)
    }
    fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
        self.inner.subscribe_all()
    }
    fn path(&self) -> Option<&std::path::Path> {
        self.inner.path()
    }
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }
}

#[tokio::test]
async fn m2_2a10_disabled_and_unnormalized_tag_parity_across_rbac_reads_and_owned_agents() {
    use impromptu_core::StateFn;
    use impromptu_services::rbac::build_commit_auth_resolver;
    use impromptu_services::{
        ensure_channel_acl_table, ensure_store_members_table, Rbac, RbacConfig, RbacReadAuthorizer,
        StoreMember, StoreMemberRole, StoreMemberStatus,
    };
    use impromptu_store::policy::{EDGE_KIND_OWNED_BY, PERMISSION_DENIED_PREFIX};
    use impromptu_store::{
        in_memory_store, Caller, CommitOp, CommitPrivilege, CommitProvenance, Handle, Node,
        NodePutReq, ReadAuthContext, ReadAuthorizer, StoreRead, StoreReadResult, STORE_PRINCIPAL,
    };
    use std::sync::Arc;

    let store = in_memory_store().with_multi_user(true).unwrap();
    ensure_store_members_table(&store).unwrap();
    ensure_channel_acl_table(&store).unwrap();
    let sc = Caller::store();
    let alice_row =
        StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
    let dana_row =
        StoreMember::new("human:dana", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
    store
        .commit_as(
            &sc,
            &[],
            &[
                CommitOp::table_put(STORE_PRINCIPAL, &alice_row, false).unwrap(),
                CommitOp::table_put(STORE_PRINCIPAL, &dana_row, false).unwrap(),
            ],
        )
        .unwrap();
    for (id, tags) in [
        ("human:alice", vec!["actor", "human", "role:owner"]),
        ("agent:worker-1", vec!["actor", "agent", "role:worker"]),
    ] {
        store
            .node_put(
                &sc,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    let msg = store
        .node_put(
            &sc,
            NodePutReq {
                id: Some("msg-main-1".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();

    let rbac = Rbac::new(RbacConfig::default());
    let resolver = build_commit_auth_resolver(None);
    let base_sf = store.scoped_state_fn(STORE_PRINCIPAL);
    let mk_msg_op = |actor: &str| CommitOp::PutNode {
        id: Some("msg-new".into()),
        tags: vec!["message".into(), "channel:main".into()],
        owner: actor.into(),
        body: json!({ "channel": "main", "body": "hi" }),
    };

    // Baseline: active human:alice and agent:worker-1 pass across all surfaces.
    let alice_caller = Caller::human("alice").unwrap();
    sync_tools_into_store(&store, &alice_caller, &[]).expect("active owner syncs tools");
    let baseline_auth = resolver
        .resolve(store.backend().as_ref(), "human:alice")
        .unwrap()
        .unwrap();
    assert_eq!(baseline_auth.privilege, CommitPrivilege::Owner);
    assert_eq!(baseline_auth.provenance, Some(CommitProvenance::Directive));
    for actor in ["human:alice", "agent:worker-1"] {
        rbac.validate_commit(actor, &[mk_msg_op(actor)], &json!({}), &Some(Arc::clone(&base_sf)))
            .await
            .unwrap_or_else(|e| panic!("active {actor} should pass: {e}"));
    }

    // Raw unnormalized and normalized revocation tags via StateFn are denied in validate_commit
    // even when store_members says active.
    for actor in ["human:alice", "agent:worker-1"] {
        for raw_tag in ["disabled", " DISABLED ", " status:suspended ", " ROLE:REVOKED ", " rbac:denied "] {
            let sf_inner = Arc::clone(&base_sf);
            let target_key = format!("node:{actor}");
            let tag = raw_tag.to_string();
            let raw_sf: StateFn = Arc::new(move |key: String| {
                let sf_inner = Arc::clone(&sf_inner);
                let target_key = target_key.clone();
                let tag = tag.clone();
                Box::pin(async move {
                    let mut val = sf_inner(key.clone()).await?;
                    if key == target_key {
                        val.as_mut()
                            .and_then(|v| v.get_mut("tags"))
                            .and_then(serde_json::Value::as_array_mut)
                            .unwrap()
                            .push(json!(tag));
                    }
                    Ok(val)
                })
            });
            let err = rbac
                .validate_commit(actor, &[mk_msg_op(actor)], &json!({}), &Some(raw_sf))
                .await
                .err()
                .unwrap_or_else(|| panic!("{actor} with raw tag {raw_tag:?} must be denied"));
            assert!(
                err.starts_with(PERMISSION_DENIED_PREFIX) && err.contains("suspended or revoked"),
                "{actor} {raw_tag:?}: {err}"
            );
        }
    }

    // RbacReadAuthorizer caches active human/agent, invalidates on_event when `disabled` is added
    // (both node.tags_added and node.put), and denies reads even with active store_members.
    let authz = RbacReadAuthorizer::new(RbacConfig::default());
    let backend = store.backend();
    let read_fn = |req: StoreRead| backend.read(req);
    let alice_rctx = ReadAuthContext {
        principal: "human:alice".into(),
        is_human: true,
        multi_user: true,
    };
    let worker_rctx = ReadAuthContext {
        principal: "agent:worker-1".into(),
        is_human: false,
        multi_user: true,
    };
    assert_eq!(authz.can_read_node(&alice_rctx, &msg, Some(&read_fn)), Ok(true));
    assert_eq!(authz.can_read_node(&worker_rctx, &msg, Some(&read_fn)), Ok(true));
    assert_eq!(authz.can_read_node(&alice_rctx, &msg, None), Ok(true));
    assert_eq!(authz.can_read_node(&worker_rctx, &msg, None), Ok(true));

    let alice_disable = store
        .commit_as(
            &sc,
            &[],
            &[CommitOp::AddTags {
                id: "human:alice".into(),
                tags: vec!["disabled".into()],
                actor: STORE_PRINCIPAL.into(),
            }],
        )
        .unwrap();
    let alice_ev = alice_disable
        .events
        .iter()
        .find(|e| e.kind == "node.tags_added")
        .expect("node.tags_added emitted");
    assert!(authz.on_event(alice_ev), "adding disabled via node.tags_added must invalidate");
    assert!(authz.can_read_node(&alice_rctx, &msg, None).is_err(), "alice cache must be evicted");
    assert_eq!(authz.can_read_node(&alice_rctx, &msg, Some(&read_fn)), Ok(false));

    let worker_disable = store
        .commit_as(
            &sc,
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:worker-1".into()),
                tags: vec!["actor".into(), "agent".into(), "role:worker".into(), "disabled".into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({}),
            }],
        )
        .unwrap();
    let worker_ev = worker_disable
        .events
        .iter()
        .find(|e| e.kind == "node.put")
        .expect("node.put emitted");
    assert!(authz.on_event(worker_ev), "adding disabled via node.put must invalidate");
    assert!(authz.can_read_node(&worker_rctx, &msg, None).is_err(), "worker cache must be evicted");
    assert_eq!(authz.can_read_node(&worker_rctx, &msg, Some(&read_fn)), Ok(false));

    // Raw unnormalized `" DISABLED "` / `" status:suspended "` returned by a backend also clamp
    // build_commit_auth_resolver and deny is_store_owner_caller and RbacReadAuthorizer.
    let probe = Arc::new(NodeOverrideBackend::new(Arc::clone(backend)));
    let probe_store = impromptu_store::Store::from_backend(
        Arc::clone(&probe) as Arc<dyn impromptu_store::StoreBackend>,
    );
    let dana_caller = Caller::human("dana").unwrap();
    for raw_tag in [" DISABLED ", " status:suspended "] {
        probe.set_node(
            "human:dana",
            Ok(StoreReadResult::Node(Some(Node {
                id: "human:dana".into(),
                tags: vec!["actor".into(), "human".into(), "role:owner".into(), raw_tag.into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({}),
                version: 1,
                updated_at: 1,
                deleted: false,
            }))),
        );
        for who in ["human:dana", "agent:dana--w1"] {
            let auth = resolver.resolve(probe.as_ref(), who).unwrap().unwrap();
            assert_eq!(
                (auth.privilege, auth.provenance),
                (CommitPrivilege::None, Some(CommitProvenance::UntrustedData)),
                "{who} with {raw_tag:?} must be clamped"
            );
        }
        let sync_err = sync_tools_into_store(&probe_store, &dana_caller, &[])
            .err()
            .unwrap_or_else(|| panic!("human:dana with {raw_tag:?} must fail owner check"));
        assert!(sync_err.contains("non-owner caller 'human:dana'"), "{raw_tag:?}: {sync_err}");
        let raw_authz = RbacReadAuthorizer::new(RbacConfig::default());
        let dana_rctx = ReadAuthContext {
            principal: "human:dana".into(),
            is_human: true,
            multi_user: true,
        };
        let probe_read = |req: StoreRead| impromptu_store::StoreBackend::read(probe.as_ref(), req);
        assert_eq!(raw_authz.can_read_node(&dana_rctx, &msg, Some(&probe_read)), Ok(false));
    }

    // All 4 persisted revocation tags deny active-roster human:alice in build_commit_auth_resolver,
    // is_store_owner_caller (via sync_tools_into_store), and Rbac::validate_commit.
    for tag in ["disabled", "status:suspended", "role:revoked", "rbac:denied"] {
        store
            .node_put(
                &sc,
                NodePutReq {
                    id: Some("human:alice".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into(), tag.into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
        let auth = resolver.resolve(store.backend().as_ref(), "human:alice").unwrap().unwrap();
        assert_eq!(
            (auth.privilege, auth.provenance),
            (CommitPrivilege::None, Some(CommitProvenance::UntrustedData)),
            "active-roster human:alice tagged {tag} must be clamped"
        );
        let sync_err = sync_tools_into_store(&store, &alice_caller, &[])
            .err()
            .unwrap_or_else(|| panic!("active-roster human:alice tagged {tag} must fail owner check"));
        assert!(sync_err.contains("non-owner caller 'human:alice'"), "{tag}: {sync_err}");
        let vc_err = rbac
            .validate_commit("human:alice", &[mk_msg_op("human:alice")], &json!({}), &Some(Arc::clone(&base_sf)))
            .await
            .err()
            .unwrap_or_else(|| panic!("active-roster human:alice tagged {tag} must fail validate_commit"));
        assert!(vc_err.starts_with(PERMISSION_DENIED_PREFIX), "{tag}: {vc_err}");
    }

    // Empty-roster is_store_owner_caller still rejects disabled role:owner and accepts active one.
    let empty_mu = in_memory_store().with_multi_user(true).unwrap();
    empty_mu
        .node_put(
            &sc,
            NodePutReq {
                id: Some("human:alice".into()),
                tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    sync_tools_into_store(&empty_mu, &alice_caller, &[]).expect("empty-roster active owner");
    empty_mu
        .node_add_tags(&sc, "human:alice", vec!["disabled".into()], None)
        .unwrap();
    assert!(sync_tools_into_store(&empty_mu, &alice_caller, &[]).is_err());

    // Non-owner human:alice (Member or Admin) cannot strip `disabled` from or delete
    // agent:alice--w1 in Rbac::validate_commit; same-namespace Owner human:alice can strip or
    // delete it, cross-namespace Owner human:dana can delete it, and store can remove `disabled`.
    let owned_store = in_memory_store().with_multi_user(true).unwrap();
    owned_store
        .commit_as(
            &alice_caller,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:alice--w1".into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
                CommitOp::PutEdge {
                    actor: "human:alice".into(),
                    src: "agent:alice--w1".into(),
                    dst: Handle::Human("alice".into()),
                    kind: Some(EDGE_KIND_OWNED_BY.into()),
                },
            ],
        )
        .unwrap();
    owned_store
        .node_add_tags(&sc, "agent:alice--w1", vec!["disabled".into()], None)
        .unwrap();
    let owned_sf = Some(owned_store.scoped_state_fn(STORE_PRINCIPAL));
    let alice_ops = [
        (
            "RemoveTags",
            CommitOp::RemoveTags {
                id: "agent:alice--w1".into(),
                tags: vec!["disabled".into()],
                actor: "human:alice".into(),
            },
        ),
        (
            "PutNode",
            CommitOp::PutNode {
                id: Some("agent:alice--w1".into()),
                tags: vec!["actor".into(), "agent".into()],
                owner: "human:alice".into(),
                body: json!({}),
            },
        ),
        (
            "DeleteNode",
            CommitOp::DeleteNode {
                id: "agent:alice--w1".into(),
                actor: "human:alice".into(),
            },
        ),
    ];
    for role in [PrincipalRole::Member, PrincipalRole::Admin] {
        let owned_rbac = Rbac::new(RbacConfig {
            enabled: true,
            tenancy: Some(TenancyMode::multi_user(
                ["human:dana"],
                BTreeMap::from([("human:alice".into(), role)]),
            )),
            ..RbacConfig::default()
        });
        for (label, op) in &alice_ops {
            let err = owned_rbac
                .validate_commit("human:alice", std::slice::from_ref(op), &json!({}), &owned_sf)
                .await
                .err()
                .unwrap_or_else(|| panic!("{role:?} human:alice must not {label} disabled agent"));
            assert!(
                err.starts_with(PERMISSION_DENIED_PREFIX) && err.contains("disabled"),
                "{role:?} {label}: {err}"
            );
        }
        owned_rbac
            .validate_commit(
                "human:dana",
                &[CommitOp::DeleteNode {
                    id: "agent:alice--w1".into(),
                    actor: "human:dana".into(),
                }],
                &json!({}),
                &owned_sf,
            )
            .await
            .unwrap_or_else(|e| panic!("owner human:dana should DeleteNode disabled agent: {e}"));
        owned_rbac
            .validate_commit(
                STORE_PRINCIPAL,
                &[CommitOp::RemoveTags {
                    id: "agent:alice--w1".into(),
                    tags: vec!["disabled".into()],
                    actor: STORE_PRINCIPAL.into(),
                }],
                &json!({}),
                &owned_sf,
            )
            .await
            .unwrap_or_else(|e| panic!("store should RemoveTags disabled agent: {e}"));
    }
    let alice_owner_rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::multi_user(["human:alice"], BTreeMap::new())),
        ..RbacConfig::default()
    });
    for (label, op) in &alice_ops {
        alice_owner_rbac
            .validate_commit("human:alice", std::slice::from_ref(op), &json!({}), &owned_sf)
            .await
            .unwrap_or_else(|e| panic!("owner human:alice should {label} disabled agent: {e}"));
    }
}

#[tokio::test]
async fn m2_2a10_state_fn_errors_fail_closed_and_preserve_none_parity() {
    use impromptu_core::StateFn;
    use impromptu_services::{Rbac, RbacConfig};
    use impromptu_store::policy::PERMISSION_DENIED_PREFIX;
    use impromptu_store::{CommitOp, SqlVal};
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let mk_msg = |actor: &str| CommitOp::PutNode {
        id: Some("msg-err-1".into()),
        tags: vec!["message".into(), "channel:main".into()],
        owner: actor.into(),
        body: json!({ "channel": "main", "body": "ok" }),
    };
    let mk_sf = |fail_key: Option<&str>| -> (StateFn, Arc<AtomicUsize>) {
        let fail = fail_key.map(str::to_string);
        let edge_reads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&edge_reads);
        let sf: StateFn = Arc::new(move |key: String| {
            if key.starts_with("edges?src=") {
                counter.fetch_add(1, Ordering::SeqCst);
            }
            let fail = fail.clone();
            Box::pin(async move {
                if fail.as_deref() == Some(key.as_str()) {
                    return Err(format!("simulated read failure for {key}"));
                }
                match key.as_str() {
                    "node:agent:lead" => Ok(Some(json!({
                        "id": "agent:lead",
                        "tags": ["actor", "agent", "role:lead"],
                        "body": {},
                    }))),
                    "node:msg-req" => Ok(Some(json!({
                        "id": "msg-req",
                        "tags": ["message"],
                        "body": { "body": "please" },
                    }))),
                    _ => Ok(None),
                }
            })
        });
        (sf, edge_reads)
    };

    // StateFn Err on node:<caller> and node:<owner> denies with permission denied and 0 edge reads.
    let single_rbac = Rbac::new(RbacConfig::default());
    let mu_rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::multi_user(["human:alice"], BTreeMap::new())),
        ..RbacConfig::default()
    });
    for (label, rbac, caller, fail_key) in [
        ("single-human", &single_rbac, "human:owner", "node:human:owner"),
        ("single-agent", &single_rbac, "agent:lead", "node:agent:lead"),
        ("single-owned-ctrl", &single_rbac, "agent:alice--w1", "node:human:alice"),
        ("mu-owner", &mu_rbac, "human:alice", "node:human:alice"),
        ("mu-owned-self", &mu_rbac, "agent:alice--w1", "node:agent:alice--w1"),
        ("mu-owned-ctrl", &mu_rbac, "agent:alice--w1", "node:human:alice"),
    ] {
        let (sf, edge_reads) = mk_sf(Some(fail_key));
        let err = rbac
            .validate_commit(caller, &[mk_msg(caller)], &json!({}), &Some(sf))
            .await
            .err()
            .unwrap_or_else(|| panic!("{label}: Err on {fail_key} must fail closed"));
        assert!(
            err.starts_with(PERMISSION_DENIED_PREFIX) && err.contains("simulated read failure"),
            "{label}: {err}"
        );
        assert_eq!(edge_reads.load(Ordering::SeqCst), 0, "{label}: 0 edge reads expected");
    }

    // state = None parity stays intact on SingleUser callers.
    for caller in ["human:owner", "agent:lead", "agent:alice--w1"] {
        single_rbac
            .validate_commit(caller, &[mk_msg(caller)], &json!({}), &None)
            .await
            .unwrap_or_else(|e| panic!("state=None {caller} should stay allowed: {e}"));
    }

    // state_is_human_owner fails closed (returns false) on StateFn Err for tenancy-listed owners
    // (both canonical node:human:<id> and bare fallback node:<id>) and for human:owner with
    // tenancy: None, exercised through lead active self-serve elevation insertion.
    let now_ms = 1_000_i64;
    let mk_self_serve = |initiator: &str| CommitOp::TablePut {
        table: "elevations".into(),
        pk: SqlVal::Text("el-self-1".into()),
        actor: "agent:lead".into(),
        silent: false,
        values: BTreeMap::from([
            ("id".into(), SqlVal::Text("el-self-1".into())),
            ("principal".into(), SqlVal::Text("agent:lead".into())),
            ("initiating_principal".into(), SqlVal::Text(initiator.into())),
            ("power_group".into(), SqlVal::Text("channels_admin".into())),
            ("scopes".into(), SqlVal::Json(json!(["ops"]))),
            ("reason".into(), SqlVal::Text("rotate channel".into())),
            ("request_message_id".into(), SqlVal::Text("msg-req".into())),
            ("status".into(), SqlVal::Text("active".into())),
            ("ttl_ms".into(), SqlVal::Int(60_000)),
            ("requested_by".into(), SqlVal::Text("agent:lead".into())),
            ("approved_by".into(), SqlVal::Text("agent:lead".into())),
            ("created_at".into(), SqlVal::Int(now_ms)),
            ("approved_at".into(), SqlVal::Int(now_ms)),
            ("expires_at".into(), SqlVal::Int(now_ms + 60_000)),
        ]),
    };
    for (label, tenancy, initiator, fail_key) in [
        (
            "mu-listed-owner",
            Some(TenancyMode::multi_user(["human:alice"], BTreeMap::new())),
            "human:alice",
            "node:human:alice",
        ),
        (
            "single-bare-owner-fallback",
            Some(TenancyMode::single_user("alice")),
            "alice",
            "node:alice",
        ),
        ("no-tenancy-default-owner", None, "human:owner", "node:human:owner"),
    ] {
        let rbac = Rbac::new(RbacConfig {
            enabled: true,
            tenancy,
            elevation_self_serve_groups: BTreeSet::from(["channels_admin".into()]),
            ..RbacConfig::default()
        });
        let op = mk_self_serve(initiator);
        let (ok_sf, _) = mk_sf(None);
        rbac.validate_commit_at("agent:lead", std::slice::from_ref(&op), &json!({}), &Some(ok_sf), now_ms)
            .await
            .unwrap_or_else(|e| panic!("{label}: healthy baseline must pass: {e}"));

        let (err_sf, _) = mk_sf(Some(fail_key));
        let err = rbac
            .validate_commit_at("agent:lead", &[op], &json!({}), &Some(err_sf), now_ms)
            .await
            .err()
            .unwrap_or_else(|| panic!("{label}: Err on {fail_key} must reject owner check"));
        assert!(
            err.starts_with(PERMISSION_DENIED_PREFIX)
                && err.contains("requires human owner initiating_principal"),
            "{label}: {err}"
        );
    }
}

#[tokio::test]
async fn m2_2a10_owned_agent_controller_revocation_and_deleted_tombstones() {
    use impromptu_core::StateFn;
    use impromptu_services::rbac::build_commit_auth_resolver;
    use impromptu_services::{
        ensure_store_members_table, Rbac, RbacConfig, StoreMember, StoreMemberRole,
        StoreMemberStatus,
    };
    use impromptu_store::policy::{EDGE_KIND_OWNED_BY, PERMISSION_DENIED_PREFIX};
    use impromptu_store::{
        in_memory_store, Caller, CommitOp, CommitPrivilege, CommitProvenance, Handle, Node, Store,
        StoreReadResult, STORE_PRINCIPAL,
    };
    use std::sync::Arc;

    let msg_op = |actor: &str| CommitOp::PutNode {
        id: Some("msg-ctrl-1".into()),
        tags: vec!["message".into(), "channel:main".into()],
        owner: actor.into(),
        body: json!({ "channel": "main", "body": "hi" }),
    };
    let policy_op = |actor: &str| CommitOp::PutNode {
        id: Some("policy:custom".into()),
        tags: vec!["kind:policy".into()],
        owner: actor.into(),
        body: json!({ "v": 1 }),
    };
    let mk_node = |id: &str, tags: Vec<&str>, deleted: bool| Node {
        id: id.into(),
        tags: tags.into_iter().map(str::to_string).collect(),
        owner: STORE_PRINCIPAL.into(),
        body: json!({}),
        version: 2,
        updated_at: 2,
        deleted,
    };

    for populated in [false, true] {
        let store = in_memory_store().with_multi_user(true).unwrap();
        let cfg_tenancy = if populated {
            ensure_store_members_table(&store).unwrap();
            let row = StoreMember::new(
                "human:alice",
                StoreMemberRole::Owner,
                StoreMemberStatus::Active,
                1,
            );
            store
                .commit_as(
                    &Caller::store(),
                    &[],
                    &[CommitOp::table_put(STORE_PRINCIPAL, &row, false).unwrap()],
                )
                .unwrap();
            None
        } else {
            Some(TenancyMode::multi_user(["human:alice"], BTreeMap::new()))
        };
        let alice_caller = Caller::human("alice").unwrap();
        store
            .commit_as(
                &alice_caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("agent:alice--w1".into()),
                        tags: vec!["actor".into(), "agent".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutEdge {
                        actor: "human:alice".into(),
                        src: "agent:alice--w1".into(),
                        dst: Handle::Human("alice".into()),
                        kind: Some(EDGE_KIND_OWNED_BY.into()),
                    },
                ],
            )
            .unwrap();
        let probe = Arc::new(NodeOverrideBackend::new(Arc::clone(store.backend())));
        let resolver = build_commit_auth_resolver(cfg_tenancy.clone());
        let rbac = Rbac::new(RbacConfig {
            enabled: true,
            tenancy: cfg_tenancy,
            ..RbacConfig::default()
        });
        let base_sf = store.scoped_state_fn(STORE_PRINCIPAL);

        for tag in ["status:suspended", "role:revoked", "rbac:denied", "disabled"] {
            let live_revoked = mk_node("human:alice", vec!["actor", "human", "role:owner", tag], false);
            probe.set_node("human:alice", Ok(StoreReadResult::Node(Some(live_revoked.clone()))));
            let agent_auth = resolver
                .resolve(probe.as_ref(), "agent:alice--w1")
                .unwrap()
                .unwrap();
            assert_eq!(
                (agent_auth.privilege, agent_auth.provenance),
                (CommitPrivilege::None, Some(CommitProvenance::UntrustedData)),
                "populated={populated} tag={tag}: agent:alice--w1 must be clamped"
            );

            let sf_inner = Arc::clone(&base_sf);
            let node_val = serde_json::to_value(&live_revoked).unwrap();
            let sf: StateFn = Arc::new(move |key: String| {
                if key == "node:human:alice" {
                    let v = node_val.clone();
                    return Box::pin(async move { Ok(Some(v)) });
                }
                sf_inner(key)
            });
            let err = rbac
                .validate_commit("agent:alice--w1", &[msg_op("agent:alice--w1")], &json!({}), &Some(sf))
                .await
                .err()
                .unwrap_or_else(|| panic!("populated={populated} tag={tag}: agent:alice--w1 must be denied"));
            assert!(
                err.starts_with(PERMISSION_DENIED_PREFIX) && err.contains("suspended or revoked"),
                "populated={populated} tag={tag}: {err}"
            );
        }

        // Deleted human:alice tombstone carrying revocation tags does not trigger revocation.
        let tombstone = mk_node(
            "human:alice",
            vec!["actor", "human", "status:suspended", "disabled"],
            true,
        );
        probe.set_node("human:alice", Ok(StoreReadResult::Node(Some(tombstone.clone()))));
        let alice_auth = resolver.resolve(probe.as_ref(), "human:alice").unwrap().unwrap();
        assert_eq!(
            (alice_auth.privilege, alice_auth.provenance),
            (CommitPrivilege::Owner, Some(CommitProvenance::Directive)),
            "populated={populated}: deleted tombstone must not revoke human:alice"
        );
        let agent_auth = resolver.resolve(probe.as_ref(), "agent:alice--w1").unwrap().unwrap();
        assert_eq!(
            (agent_auth.privilege, agent_auth.provenance),
            (CommitPrivilege::None, Some(CommitProvenance::Request)),
            "populated={populated}: deleted tombstone must not revoke agent:alice--w1"
        );
        if populated {
            let probe_store =
                Store::from_backend(Arc::clone(&probe) as Arc<dyn impromptu_store::StoreBackend>);
            sync_tools_into_store(&probe_store, &alice_caller, &[])
                .expect("deleted tombstone must not revoke active-roster owner");
        }

        let sf_inner = Arc::clone(&base_sf);
        let tomb_val = serde_json::to_value(&tombstone).unwrap();
        let tomb_sf: StateFn = Arc::new(move |key: String| {
            if key == "node:human:alice" {
                let v = tomb_val.clone();
                return Box::pin(async move { Ok(Some(v)) });
            }
            sf_inner(key)
        });
        rbac.validate_commit("human:alice", &[policy_op("human:alice")], &json!({}), &Some(Arc::clone(&tomb_sf)))
            .await
            .unwrap_or_else(|e| panic!("populated={populated}: deleted tombstone must not revoke alice: {e}"));
        rbac.validate_commit("agent:alice--w1", &[msg_op("agent:alice--w1")], &json!({}), &Some(tomb_sf))
            .await
            .unwrap_or_else(|e| panic!("populated={populated}: deleted tombstone must not revoke alice--w1: {e}"));
    }

    // Deleted human:owner tombstone with tenancy: None still fails eval_human_owner's
    // `human_node.is_none()` check (without being treated as revoked).
    let no_tenancy_rbac = Rbac::new(RbacConfig::default());
    let owner_tomb_sf: StateFn = Arc::new(|key: String| {
        Box::pin(async move {
            if key == "node:human:owner" {
                return Ok(Some(json!({
                    "id": "human:owner",
                    "tags": ["actor", "human", "role:owner", "status:suspended", "disabled"],
                    "deleted": true,
                })));
            }
            Ok(None)
        })
    });
    let err = no_tenancy_rbac
        .validate_commit("human:owner", &[policy_op("human:owner")], &json!({}), &Some(owner_tomb_sf))
        .await
        .expect_err("deleted human:owner tombstone must not grant default ownership");
    assert!(
        err.starts_with(PERMISSION_DENIED_PREFIX) && err.contains("cannot modify policy node"),
        "expected non-owner policy denial, got: {err}"
    );
}

#[tokio::test]
async fn m2_2a10_case_insensitive_default_owner_backend_errors_and_single_user_parity() {
    use impromptu_services::rbac::build_commit_auth_resolver;
    use impromptu_services::{
        ensure_store_members_table, Rbac, RbacConfig, StoreMember, StoreMemberRole,
        StoreMemberStatus,
    };
    use impromptu_store::policy::PERMISSION_DENIED_PREFIX;
    use impromptu_store::{
        in_memory_store, Caller, CommitOp, CommitPrivilege, CommitProvenance, NodePutReq, Store,
        StoreReadResult, STORE_PRINCIPAL,
    };
    use std::sync::Arc;

    let policy_op = |actor: &str| CommitOp::PutNode {
        id: Some("policy:owner-check".into()),
        tags: vec!["kind:policy".into()],
        owner: actor.into(),
        body: json!({ "v": 1 }),
    };
    let sc = Caller::store();
    let upper_owner = Caller::new("human:OWNER");

    // 1. Populated store_members (both non-shared and shared store:meta) rejects human:OWNER and
    //    human:owner in raw_owner, resolve_human_tier, and is_store_owner_caller.
    for shared_meta in [false, true] {
        let store = if shared_meta {
            in_memory_store().with_multi_user(true).unwrap()
        } else {
            in_memory_store()
        };
        ensure_store_members_table(&store).unwrap();
        let upper_row =
            StoreMember::new("human:OWNER", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
        let lower_row =
            StoreMember::new("human:owner", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
        store
            .backend()
            .commit(
                &[],
                &[
                    CommitOp::table_put(STORE_PRINCIPAL, &upper_row, false).unwrap(),
                    CommitOp::table_put(STORE_PRINCIPAL, &lower_row, false).unwrap(),
                ],
            )
            .unwrap();
        let rbac = Rbac::new(RbacConfig::default());
        let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));
        let resolver = build_commit_auth_resolver(None);
        for who in ["human:OWNER", "human:owner"] {
            let err = rbac
                .validate_commit(who, &[policy_op(who)], &json!({}), &sf)
                .await
                .err()
                .unwrap_or_else(|| panic!("shared={shared_meta}: populated roster must reject {who} as owner"));
            assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "shared={shared_meta} {who}: {err}");
            let auth = resolver.resolve(store.backend().as_ref(), who).unwrap().unwrap();
            let want = if who == "human:owner" {
                (CommitPrivilege::Owner, Some(CommitProvenance::Directive))
            } else {
                (CommitPrivilege::None, Some(CommitProvenance::UntrustedData))
            };
            assert_eq!(
                (auth.privilege, auth.provenance),
                want,
                "shared={shared_meta}: resolve_human_tier for {who} on populated roster"
            );
        }
        if shared_meta {
            let sync_err = sync_tools_into_store(&store, &upper_owner, &[])
                .expect_err("populated roster is_store_owner_caller must reject human:OWNER");
            assert!(sync_err.contains("non-owner caller 'human:OWNER'"), "{sync_err}");
        }
    }

    // 2. Empty store_members on shared store:meta rejects human:OWNER even with role:owner tag
    //    (and in resolve_human_tier even when listed in static owners).
    let shared_empty = in_memory_store().with_multi_user(true).unwrap();
    shared_empty
        .node_put(
            &sc,
            NodePutReq {
                id: Some("human:OWNER".into()),
                tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    let shared_sf = Some(shared_empty.scoped_state_fn(STORE_PRINCIPAL));
    let default_rbac = Rbac::new(RbacConfig::default());
    let err = default_rbac
        .validate_commit("human:OWNER", &[policy_op("human:OWNER")], &json!({}), &shared_sf)
        .await
        .expect_err("shared store:meta must reject human:OWNER with role:owner tag");
    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
    let sync_err = sync_tools_into_store(&shared_empty, &upper_owner, &[])
        .expect_err("empty-roster is_store_owner_caller must reject human:OWNER");
    assert!(sync_err.contains("non-owner caller 'human:OWNER'"), "{sync_err}");
    for cfg in [None, Some(TenancyMode::multi_user(["human:OWNER"], BTreeMap::new()))] {
        let auth = build_commit_auth_resolver(cfg)
            .resolve(shared_empty.backend().as_ref(), "human:OWNER")
            .unwrap()
            .unwrap();
        assert_eq!(
            (auth.privilege, auth.provenance),
            (CommitPrivilege::None, Some(CommitProvenance::UntrustedData))
        );
    }

    // 3. Legacy static owners = ["human:owner"] on non-shared empty-roster store stays green for
    //    exact human:owner while rejecting human:OWNER (even with a role:owner node tag).
    let legacy_store = in_memory_store();
    legacy_store
        .node_put(
            &sc,
            NodePutReq {
                id: Some("human:OWNER".into()),
                tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    let legacy_tenancy = Some(TenancyMode::multi_user(["human:owner"], BTreeMap::new()));
    let legacy_rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: legacy_tenancy.clone(),
        ..RbacConfig::default()
    });
    let legacy_sf = Some(legacy_store.scoped_state_fn(STORE_PRINCIPAL));
    legacy_rbac
        .validate_commit("human:owner", &[policy_op("human:owner")], &json!({}), &legacy_sf)
        .await
        .expect("legacy static owners=[human:owner] keeps exact human:owner");
    assert!(legacy_rbac
        .validate_commit("human:OWNER", &[policy_op("human:OWNER")], &json!({}), &legacy_sf)
        .await
        .is_err());
    let legacy_resolver = build_commit_auth_resolver(legacy_tenancy);
    let lower_auth = legacy_resolver
        .resolve(legacy_store.backend().as_ref(), "human:owner")
        .unwrap()
        .unwrap();
    assert_eq!(
        (lower_auth.privilege, lower_auth.provenance),
        (CommitPrivilege::Owner, Some(CommitProvenance::Directive))
    );
    let upper_auth = legacy_resolver
        .resolve(legacy_store.backend().as_ref(), "human:OWNER")
        .unwrap()
        .unwrap();
    assert_eq!(
        (upper_auth.privilege, upper_auth.provenance),
        (CommitPrivilege::None, Some(CommitProvenance::UntrustedData))
    );

    // 4. SingleUser parity: eval_human_owner stays exact "human:owner" (no widening to human:OWNER).
    let solo = in_memory_store();
    let solo_sf = Some(solo.scoped_state_fn(STORE_PRINCIPAL));
    default_rbac
        .validate_commit("human:owner", &[policy_op("human:owner")], &json!({}), &solo_sf)
        .await
        .expect("SingleUser default human:owner stays owner");
    assert!(
        default_rbac
            .validate_commit("human:OWNER", &[policy_op("human:OWNER")], &json!({}), &solo_sf)
            .await
            .is_err(),
        "eval_human_owner must not widen default ownership to human:OWNER"
    );
    let solo_auth = build_commit_auth_resolver(None)
        .resolve(solo.backend().as_ref(), "human:owner")
        .unwrap()
        .unwrap();
    assert!(!solo_auth.multi_user);
    assert_eq!((solo_auth.privilege, solo_auth.provenance), (CommitPrivilege::Owner, None));

    // 5. Unexpected StoreReadResult and backend Err on node:<human> return Err in
    //    resolve_human_tier (empty and populated store_members) and is_store_owner_caller.
    for populated in [false, true] {
        let store = in_memory_store().with_multi_user(true).unwrap();
        let cfg_tenancy = if populated {
            ensure_store_members_table(&store).unwrap();
            let row = StoreMember::new(
                "human:alice",
                StoreMemberRole::Owner,
                StoreMemberStatus::Active,
                1,
            );
            store
                .commit_as(&sc, &[], &[CommitOp::table_put(STORE_PRINCIPAL, &row, false).unwrap()])
                .unwrap();
            None
        } else {
            Some(TenancyMode::multi_user(["human:alice"], BTreeMap::new()))
        };
        let probe = Arc::new(NodeOverrideBackend::new(Arc::clone(store.backend())));
        let probe_store = Store::from_backend(Arc::clone(&probe) as Arc<dyn impromptu_store::StoreBackend>);
        let resolver = build_commit_auth_resolver(cfg_tenancy);
        for (label, injected) in [
            ("unexpected-variant", Ok(StoreReadResult::HeadSeq(7))),
            ("backend-err", Err("simulated backend node failure".to_string())),
        ] {
            probe.set_node("human:alice", injected);
            for who in ["human:alice", "agent:alice--w1"] {
                let err = resolver
                    .resolve(probe.as_ref(), who)
                    .err()
                    .unwrap_or_else(|| panic!("populated={populated} {label} {who} must return Err"));
                assert!(!err.is_empty(), "populated={populated} {label} {who}");
            }
            let sync_err = sync_tools_into_store(&probe_store, &Caller::human("alice").unwrap(), &[])
                .err()
                .unwrap_or_else(|| panic!("populated={populated} {label} owner check must fail closed"));
            assert!(
                !sync_err.contains("non-owner caller"),
                "populated={populated} {label}: expected propagated read error, got {sync_err}"
            );
            probe.clear_node("human:alice");
        }
    }
}

#[test]
fn rbac_channel_acl_reads_fail_closed_on_permission_denied_missing_table_errors() {
    use impromptu_services::{get_channel_acl, list_channel_acls, CHANNEL_ACLS_TABLE};
    use impromptu_store::{in_memory_store, Store, StoreBackend};
    use std::sync::Arc;

    let base = in_memory_store();
    let probe = Arc::new(NodeOverrideBackend::new(Arc::clone(base.backend())));
    let store = Store::from_backend(Arc::clone(&probe) as Arc<dyn StoreBackend>);

    let missing_suffixes = [
        "no such table: channel_acls",
        "table 'channel_acls' is not registered",
        "table not found: channel_acls",
        "table 'x' does not exist",
    ];
    let denied_prefixes = [
        "permission denied: ",
        "Permission Denied: ",
        "PERMISSION DENIED: ",
        "rpc error: Permission Denied: ",
    ];

    for prefix in denied_prefixes {
        for suffix in missing_suffixes {
            let msg = format!("{prefix}{suffix}");
            probe.set_table_err(CHANNEL_ACLS_TABLE, msg.clone());

            probe.reset_table_reads();
            assert_eq!(
                get_channel_acl(&store, "intake"),
                Err(msg.clone()),
                "get_channel_acl must fail closed on {msg:?}"
            );
            assert_eq!(probe.table_reads(), 1, "exact lookup count for {msg:?}");

            probe.reset_table_reads();
            assert_eq!(
                get_channel_acl(&store, "Intake"),
                Err(msg.clone()),
                "get_channel_acl must not fall back to lowercase on {msg:?}"
            );
            assert_eq!(
                probe.table_reads(),
                1,
                "mixed-case get_channel_acl must stop on {msg:?}"
            );

            probe.reset_table_reads();
            assert_eq!(
                list_channel_acls(&store),
                Err(msg.clone()),
                "list_channel_acls must fail closed on {msg:?}"
            );
            assert_eq!(probe.table_reads(), 1, "list lookup count for {msg:?}");
        }
    }

    for suffix in missing_suffixes {
        probe.set_table_err(CHANNEL_ACLS_TABLE, suffix);

        probe.reset_table_reads();
        assert_eq!(
            get_channel_acl(&store, "intake"),
            Ok(None),
            "genuine missing-table error should return None: {suffix:?}"
        );
        assert_eq!(probe.table_reads(), 1);

        probe.reset_table_reads();
        assert_eq!(
            get_channel_acl(&store, "Intake"),
            Ok(None),
            "genuine missing-table error should check lowercase and return None: {suffix:?}"
        );
        assert_eq!(probe.table_reads(), 2);

        assert_eq!(
            list_channel_acls(&store),
            Ok(Vec::new()),
            "genuine missing-table error should return empty list: {suffix:?}"
        );
    }

    for row_err in [
        "row 'intake' in table 'channel_acls' does not exist",
        "permission denied: row 'intake' in table 'channel_acls' does not exist",
    ] {
        probe.set_table_err(CHANNEL_ACLS_TABLE, row_err);
        assert_eq!(get_channel_acl(&store, "intake"), Err(row_err.to_string()));
        assert_eq!(list_channel_acls(&store), Err(row_err.to_string()));
    }
    probe.clear_table_err(CHANNEL_ACLS_TABLE);
}

fn build_one_shot_elevation_fixture(
    now_ms: i64,
) -> (
    impromptu_services::Rbac,
    impromptu_store::Store,
    impromptu_services::Elevation,
) {
    use impromptu_services::{ensure_elevations_table, Elevation, Rbac, RbacConfig};
    use impromptu_store::{in_memory_store, CommitOp, STORE_PRINCIPAL};
    use std::collections::BTreeSet;

    let store = in_memory_store();
    ensure_elevations_table(&store).unwrap();
    store
        .backend()
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:lead".into()),
                    tags: vec!["actor".into(), "agent".into(), "role:lead".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("agent:worker-1".into()),
                    tags: vec!["actor".into(), "agent".into(), "role:worker".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("msg-req".into()),
                    tags: vec!["message".into()],
                    owner: "human:alice".into(),
                    body: json!({"body": "please deploy"}),
                },
            ],
        )
        .unwrap();
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::single_user("human:alice")),
        elevation_self_serve_groups: BTreeSet::from(["kanban_writes".into()]),
        ..RbacConfig::default()
    });
    let one_shot = Elevation {
        id: "el-os-1".into(),
        principal: "agent:worker-1".into(),
        initiating_principal: "human:alice".into(),
        power_group: "ops_deploy".into(),
        scopes: json!(["deploy_hop"]),
        reason: "single deploy".into(),
        status: "active".into(),
        ttl_ms: 60_000,
        requested_by: "agent:lead".into(),
        approved_by: Some("agent:lead".into()),
        dropped_by: None,
        drop_reason: None,
        request_message_id: Some("msg-req".into()),
        target_host: Some("host-1".into()),
        one_shot_action: Some("deploy_hop".into()),
        created_at: now_ms,
        approved_at: Some(now_ms),
        expires_at: Some(now_ms + 60_000),
        dropped_at: None,
        consumed_at: None,
    };
    (rbac, store, one_shot)
}

fn override_state_key(
    base: impromptu_core::StateFn,
    target_key: String,
    response: Result<Option<serde_json::Value>, String>,
) -> Option<impromptu_core::StateFn> {
    Some(std::sync::Arc::new(move |key: String| {
        if key == target_key {
            let res = response.clone();
            return Box::pin(async move { res });
        }
        base(key)
    }))
}

#[tokio::test]
async fn rbac_elevation_policy_state_fn_error_fails_closed() {
    use impromptu_services::ELEVATIONS_POLICY_NODE_ID;
    use impromptu_store::{CommitOp, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL};
    use std::sync::Arc;

    let now_ms = 1_700_000_000_000;
    let (rbac, store, one_shot) = build_one_shot_elevation_fixture(now_ms);
    store
        .backend()
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some(ELEVATIONS_POLICY_NODE_ID.into()),
                tags: vec!["kind:policy".into()],
                owner: "human:alice".into(),
                body: json!({"lead_roles": [], "self_serve_groups": []}),
            }],
        )
        .unwrap();
    let base_sf = store.scoped_state_fn(STORE_PRINCIPAL);
    let policy_key = format!("node:{ELEVATIONS_POLICY_NODE_ID}");
    let one_shot_op = CommitOp::table_put("agent:lead", &one_shot, false).unwrap();

    let mut self_serve = one_shot.clone();
    self_serve.id = "el-ss-1".into();
    self_serve.principal = "agent:lead".into();
    self_serve.power_group = "kanban_writes".into();
    self_serve.scopes = json!([]);
    self_serve.target_host = None;
    self_serve.one_shot_action = None;
    let self_serve_op = CommitOp::table_put("agent:lead", &self_serve, false).unwrap();

    let err_sf = override_state_key(
        Arc::clone(&base_sf),
        policy_key.clone(),
        Err("simulated policy read failure".into()),
    );
    for (label, op) in [("one-shot", &one_shot_op), ("self-serve", &self_serve_op)] {
        let err = rbac
            .validate_commit_at("agent:lead", std::slice::from_ref(op), &json!({}), &err_sf, now_ms)
            .await
            .expect_err(&format!("{label}: policy StateFn Err must fail closed"));
        assert!(
            err.starts_with(PERMISSION_DENIED_PREFIX)
                && err.contains("rbac:")
                && err.contains(ELEVATIONS_POLICY_NODE_ID)
                && err.contains("simulated policy read failure"),
            "{label}: unexpected error: {err}"
        );
    }

    let absent_sf = override_state_key(Arc::clone(&base_sf), policy_key.clone(), Ok(None));
    rbac.validate_commit_at(
        "agent:lead",
        std::slice::from_ref(&one_shot_op),
        &json!({}),
        &absent_sf,
        now_ms,
    )
    .await
    .expect("absent policy:elevations preserves default lead_roles");

    let deleted_sf = override_state_key(
        Arc::clone(&base_sf),
        policy_key,
        Ok(Some(json!({
            "id": ELEVATIONS_POLICY_NODE_ID,
            "owner": "human:mallory",
            "tags": ["kind:policy"],
            "body": {"lead_roles": []},
            "deleted": true,
        }))),
    );
    rbac.validate_commit_at(
        "agent:lead",
        std::slice::from_ref(&one_shot_op),
        &json!({}),
        &deleted_sf,
        now_ms,
    )
    .await
    .expect("deleted policy:elevations tombstone preserves default lead_roles");

    let live_err = rbac
        .validate_commit_at("agent:lead", &[one_shot_op], &json!({}), &Some(base_sf), now_ms)
        .await
        .expect_err("live restrictive policy:elevations must reject");
    assert!(
        live_err.starts_with(PERMISSION_DENIED_PREFIX)
            && live_err.contains("can only insert 'pending' elevations"),
        "unexpected live policy error: {live_err}"
    );
}

#[tokio::test]
async fn rbac_elevation_target_state_fn_error_fails_closed() {
    use impromptu_store::{CommitOp, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL};
    use std::sync::Arc;

    let now_ms = 1_700_000_000_000;
    let (rbac, store, one_shot) = build_one_shot_elevation_fixture(now_ms);
    let base_sf = store.scoped_state_fn(STORE_PRINCIPAL);
    let target_key = "node:agent:worker-1".to_string();
    let op = CommitOp::table_put("agent:lead", &one_shot, false).unwrap();

    let err_sf = override_state_key(
        Arc::clone(&base_sf),
        target_key.clone(),
        Err("simulated target read failure".into()),
    );
    let err = rbac
        .validate_commit_at("agent:lead", std::slice::from_ref(&op), &json!({}), &err_sf, now_ms)
        .await
        .expect_err("target node StateFn Err must fail closed");
    assert!(
        err.starts_with(PERMISSION_DENIED_PREFIX)
            && err.contains("rbac:")
            && err.contains("agent:worker-1")
            && err.contains("simulated target read failure"),
        "unexpected target read error: {err}"
    );

    let absent_sf = override_state_key(Arc::clone(&base_sf), target_key.clone(), Ok(None));
    rbac.validate_commit_at("agent:lead", std::slice::from_ref(&op), &json!({}), &absent_sf, now_ms)
        .await
        .expect("absent target node preserves existing one-shot delegation behavior");

    let deleted_sf = override_state_key(
        Arc::clone(&base_sf),
        target_key.clone(),
        Ok(Some(json!({
            "id": "agent:worker-1",
            "owner": "human:alice",
            "tags": ["actor", "agent", "disabled", "status:suspended", "role:revoked", "rbac:denied"],
            "body": {},
            "deleted": true,
        }))),
    );
    rbac.validate_commit_at("agent:lead", std::slice::from_ref(&op), &json!({}), &deleted_sf, now_ms)
        .await
        .expect("deleted target node tombstone preserves existing one-shot delegation behavior");

    for tag in ["disabled", "status:suspended", "role:revoked", "rbac:denied"] {
        let revoked_sf = override_state_key(
            Arc::clone(&base_sf),
            target_key.clone(),
            Ok(Some(json!({
                "id": "agent:worker-1",
                "owner": "human:alice",
                "tags": ["actor", "agent", tag],
                "body": {},
                "deleted": false,
            }))),
        );
        let rev_err = rbac
            .validate_commit_at(
                "agent:lead",
                std::slice::from_ref(&op),
                &json!({}),
                &revoked_sf,
                now_ms,
            )
            .await
            .expect_err(&format!("live target tagged {tag} must be rejected"));
        assert!(
            rev_err.starts_with(PERMISSION_DENIED_PREFIX)
                && rev_err.contains("suspended/revoked")
                && rev_err.contains("agent:worker-1"),
            "{tag}: unexpected error: {rev_err}"
        );
    }

    rbac.validate_commit_at("agent:lead", &[op], &json!({}), &Some(base_sf), now_ms)
        .await
        .expect("live healthy target node remains allowed");
}

fn seed_protected_roots_ownership_store(store: &impromptu_store::Store, tag_alice_owner: bool) {
    use impromptu_services::rbac::PROTECTED_ROOT_APPROVALS_NODE_ID;
    use impromptu_store::policy::EDGE_KIND_OWNED_BY;
    use impromptu_store::{CommitOp, Handle, STORE_PRINCIPAL};

    let actor = |id: &str, owner: &str, tags: &[&str]| CommitOp::PutNode {
        id: Some(id.into()),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: owner.into(),
        body: json!({}),
    };
    let mut ops = vec![
        actor("agent:lead", STORE_PRINCIPAL, &["actor", "agent", "role:lead", "role:standing"]),
        actor("agent:lead-plain", STORE_PRINCIPAL, &["actor", "agent", "role:lead"]),
        actor(
            "agent:alice--lead",
            "human:alice",
            &["actor", "agent", "role:lead", "role:standing"],
        ),
        CommitOp::PutEdge {
            actor: "human:alice".into(),
            src: "agent:alice--lead".into(),
            dst: Handle::Human("alice".into()),
            kind: Some(EDGE_KIND_OWNED_BY.into()),
        },
        actor(
            "agent:legacy-lead",
            "human:alice",
            &["actor", "agent", "role:lead", "role:standing"],
        ),
        CommitOp::PutEdge {
            actor: STORE_PRINCIPAL.into(),
            src: "agent:legacy-lead".into(),
            dst: Handle::Human("alice".into()),
            kind: Some(EDGE_KIND_OWNED_BY.into()),
        },
        actor("agent:worker-1", STORE_PRINCIPAL, &["actor", "agent", "role:worker"]),
        actor("agent:reviewer-1", STORE_PRINCIPAL, &["actor", "agent", "role:reviewer"]),
        actor("agent:pm-1", STORE_PRINCIPAL, &["actor", "agent", "role:pm"]),
        actor(
            "agent:lead-worker",
            STORE_PRINCIPAL,
            &["actor", "agent", "role:lead", "role:worker"],
        ),
        actor(
            "agent:lead-ephem",
            STORE_PRINCIPAL,
            &["actor", "agent", "role:lead", "ephemeral"],
        ),
        actor(
            "agent:lead-disabled",
            STORE_PRINCIPAL,
            &["actor", "agent", "role:lead", "disabled"],
        ),
        CommitOp::PutNode {
            id: Some("msg-1".into()),
            tags: vec!["message".into()],
            owner: "human:alice".into(),
            body: json!({"body": "approve"}),
        },
        CommitOp::PutNode {
            id: Some("task-1".into()),
            tags: vec!["task".into(), "status:approved".into()],
            owner: "human:alice".into(),
            body: json!({"title": "t1", "origin_message_id": "msg-1"}),
        },
        CommitOp::PutNode {
            id: Some("task-2".into()),
            tags: vec!["task".into(), "status:approved".into()],
            owner: "human:alice".into(),
            body: json!({"title": "t2", "origin_message_id": "msg-1"}),
        },
        CommitOp::PutNode {
            id: Some(PROTECTED_ROOT_APPROVALS_NODE_ID.into()),
            tags: vec!["kind:policy".into()],
            owner: "human:alice".into(),
            body: json!({"schema_version": 1, "grants": []}),
        },
    ];
    if tag_alice_owner {
        ops.push(actor("human:alice", STORE_PRINCIPAL, &["actor", "human", "role:owner"]));
    }
    store.backend().commit(&[], &ops).unwrap();
}

fn protected_roots_multi_user_modes() -> Vec<(&'static str, impromptu_services::Rbac, impromptu_store::Store, bool)> {
    use impromptu_services::{
        ensure_store_members_table, Rbac, RbacConfig, StoreMember, StoreMemberRole,
        StoreMemberStatus,
    };
    use impromptu_store::{in_memory_store, CommitOp, STORE_PRINCIPAL};

    let static_store = in_memory_store();
    seed_protected_roots_ownership_store(&static_store, false);
    let static_rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::multi_user(
            ["human:alice"],
            BTreeMap::from([
                ("human:carol".into(), PrincipalRole::Admin),
                ("human:bob".into(), PrincipalRole::Member),
            ]),
        )),
        ..RbacConfig::default()
    });

    let populated_store = in_memory_store();
    ensure_store_members_table(&populated_store).unwrap();
    let member_ops: Vec<CommitOp> = [
        ("human:alice", StoreMemberRole::Owner),
        ("human:carol", StoreMemberRole::Admin),
        ("human:bob", StoreMemberRole::Member),
    ]
    .into_iter()
    .map(|(p, role)| {
        let row = StoreMember::new(p, role, StoreMemberStatus::Active, 1);
        CommitOp::table_put(STORE_PRINCIPAL, &row, false).unwrap()
    })
    .collect();
    populated_store.backend().commit(&[], &member_ops).unwrap();
    seed_protected_roots_ownership_store(&populated_store, false);
    let populated_rbac = Rbac::new(RbacConfig::default());

    let meta_store = in_memory_store().with_multi_user(true).unwrap();
    seed_protected_roots_ownership_store(&meta_store, true);
    let meta_rbac = Rbac::new(RbacConfig::default());

    vec![
        ("static_multi_user", static_rbac, static_store, true),
        ("populated_store_members", populated_rbac, populated_store, true),
        ("store_meta_only", meta_rbac, meta_store, false),
    ]
}

fn protected_roots_ops(
    caller: &str,
    task_id: &str,
    root: &str,
) -> [(&'static str, impromptu_store::CommitOp); 3] {
    use impromptu_services::rbac::PROTECTED_ROOT_APPROVALS_NODE_ID;
    use impromptu_store::{CommitOp, OMITTED_ACTOR};

    let grant = json!({
        "task_id": task_id,
        "origin_message_id": "msg-1",
        "roots": [root],
        "granted_by": caller,
    });
    [
        (
            "put",
            CommitOp::PutNode {
                id: Some(PROTECTED_ROOT_APPROVALS_NODE_ID.into()),
                tags: vec!["kind:policy".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({"schema_version": 1, "grants": [grant.clone()]}),
            },
        ),
        (
            "patch",
            CommitOp::PatchNode {
                id: PROTECTED_ROOT_APPROVALS_NODE_ID.into(),
                patch: json!({"grants": [grant]}),
                actor: caller.into(),
            },
        ),
        (
            "delete",
            CommitOp::DeleteNode {
                id: PROTECTED_ROOT_APPROVALS_NODE_ID.into(),
                actor: caller.into(),
            },
        ),
    ]
}

fn wrap_edge_counting_state(
    base: impromptu_core::StateFn,
    synthetic_standing_leads: &[&str],
) -> (
    impromptu_core::StateFn,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let edge_reads = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&edge_reads);
    let synth: BTreeSet<String> = synthetic_standing_leads
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let sf: impromptu_core::StateFn = Arc::new(move |key: String| {
        if key.starts_with("edges") {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(id) = key.strip_prefix("node:") {
            if synth.contains(id) {
                let node = json!({
                    "id": id,
                    "owner": "human:alice",
                    "tags": ["actor", "agent", "role:lead", "role:standing"],
                    "body": {},
                    "deleted": false,
                });
                return Box::pin(async move { Ok(Some(node)) });
            }
        }
        base(key)
    });
    (sf, edge_reads)
}

#[tokio::test]
async fn rbac_protected_root_approvals_rejects_namespaced_and_unsafe_agents_on_multi_user() {
    use impromptu_services::rbac::PROTECTED_ROOT_APPROVALS_NODE_ID as POLICY_ID;
    use impromptu_services::{Rbac, RbacConfig};
    use impromptu_store::{PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    let malformed_and_unsafe = [
        "agent:--lead",
        "agent:alice--",
        "agent:alice--sub--lead",
        "agent:--",
        "agent:ALICE--lead",
        "agent:alice/w1",
        "agent:alice&kind=other",
        "agent:lead%2d%2dx",
        "agent:lead+1",
        "agent:lead=1",
        "agent:lead#1",
        "agent:lead?x=1",
        "agent:caf\u{00e9}",
        "agent: lead",
    ];
    let mut synth = vec!["agent:owner--lead"];
    synth.extend_from_slice(&malformed_and_unsafe);

    let owner_wake_meta = json!({
        "wake_verified": true,
        "initiating_principal": "human:alice",
        "provenance": "directive",
    });
    let owner_listed_rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::multi_user(["human:owner"], BTreeMap::new())),
        ..RbacConfig::default()
    });

    for (mode, rbac, store, has_roster) in protected_roots_multi_user_modes() {
        let (sf, edge_reads) =
            wrap_edge_counting_state(store.scoped_state_fn(STORE_PRINCIPAL), &synth);
        let sf_opt = Some(Arc::clone(&sf));

        for meta in [json!({}), owner_wake_meta.clone()] {
            for (op_label, op) in protected_roots_ops("agent:alice--lead", "task-1", "imp") {
                edge_reads.store(0, Ordering::SeqCst);
                let err = rbac
                    .validate_commit("agent:alice--lead", &[op], &meta, &sf_opt)
                    .await
                    .expect_err(&format!("{mode} agent:alice--lead {op_label} must fail"));
                assert!(
                    err.starts_with(PERMISSION_DENIED_PREFIX)
                        && err.contains(POLICY_ID)
                        && err.contains("unowned standing role:lead"),
                    "{mode} agent:alice--lead {op_label}: unexpected error: {err}"
                );
                assert_eq!(
                    edge_reads.load(Ordering::SeqCst),
                    0,
                    "{mode} agent:alice--lead {op_label} must issue 0 edge reads"
                );
            }
        }

        // Also reject creating the policy node when absent with 0 edge reads.
        let absent_policy_sf =
            override_state_key(Arc::clone(&sf), format!("node:{POLICY_ID}"), Ok(None));
        let [(_, create_op), _, _] = protected_roots_ops("agent:alice--lead", "task-1", "imp");
        edge_reads.store(0, Ordering::SeqCst);
        let create_err = rbac
            .validate_commit("agent:alice--lead", &[create_op], &json!({}), &absent_policy_sf)
            .await
            .expect_err(&format!("{mode} agent:alice--lead create must fail"));
        assert!(
            create_err.starts_with(PERMISSION_DENIED_PREFIX)
                && create_err.contains(POLICY_ID)
                && create_err.contains("unowned standing role:lead"),
            "{mode} agent:alice--lead create: {create_err}"
        );
        assert_eq!(edge_reads.load(Ordering::SeqCst), 0);

        for (op_label, op) in protected_roots_ops("agent:owner--lead", "task-1", "imp") {
            edge_reads.store(0, Ordering::SeqCst);
            let err = rbac
                .validate_commit("agent:owner--lead", std::slice::from_ref(&op), &json!({}), &sf_opt)
                .await
                .expect_err(&format!("{mode} agent:owner--lead {op_label} must fail"));
            assert!(
                err.starts_with(PERMISSION_DENIED_PREFIX),
                "{mode} agent:owner--lead {op_label}: {err}"
            );
            if !has_roster {
                assert!(
                    err.contains(POLICY_ID) && err.contains("unowned standing role:lead"),
                    "{mode} agent:owner--lead {op_label}: expected protected_roots denial, got {err}"
                );
            }
            assert_eq!(
                edge_reads.load(Ordering::SeqCst),
                0,
                "{mode} agent:owner--lead {op_label} must issue 0 edge reads"
            );

            if mode == "static_multi_user" {
                edge_reads.store(0, Ordering::SeqCst);
                let listed_err = owner_listed_rbac
                    .validate_commit("agent:owner--lead", &[op], &json!({}), &sf_opt)
                    .await
                    .expect_err(&format!("owner_listed agent:owner--lead {op_label} must fail"));
                assert!(
                    listed_err.starts_with(PERMISSION_DENIED_PREFIX)
                        && listed_err.contains(POLICY_ID)
                        && listed_err.contains("unowned standing role:lead"),
                    "owner_listed agent:owner--lead {op_label}: {listed_err}"
                );
                assert_eq!(edge_reads.load(Ordering::SeqCst), 0);
            }
        }

        for caller in malformed_and_unsafe {
            for (op_label, op) in protected_roots_ops(caller, "task-1", "imp") {
                edge_reads.store(0, Ordering::SeqCst);
                let err = rbac
                    .validate_commit(caller, &[op], &json!({}), &sf_opt)
                    .await
                    .expect_err(&format!("{mode} {caller:?} {op_label} must fail"));
                assert!(
                    err.starts_with(PERMISSION_DENIED_PREFIX)
                        && err.contains(POLICY_ID)
                        && err.contains("unowned standing role:lead"),
                    "{mode} {caller:?} {op_label}: unexpected error: {err}"
                );
                assert_eq!(
                    edge_reads.load(Ordering::SeqCst),
                    0,
                    "{mode} {caller:?} {op_label} must issue 0 edge reads"
                );
            }
        }

        if mode == "static_multi_user" {
            let [(_, put_op), _, _] = protected_roots_ops("agent:alice--lead", "task-1", "imp");
            let no_state_err = rbac
                .validate_commit("agent:alice--lead", &[put_op], &json!({}), &None)
                .await
                .expect_err("agent:alice--lead with state=None must fail");
            assert!(
                no_state_err.starts_with(PERMISSION_DENIED_PREFIX)
                    && no_state_err.contains(POLICY_ID)
                    && no_state_err.contains("unowned standing role:lead"),
                "state=None: {no_state_err}"
            );
        }
    }
}

#[tokio::test]
async fn rbac_protected_root_approvals_checks_unprefixed_lead_ownership_on_multi_user() {
    use impromptu_services::rbac::PROTECTED_ROOT_APPROVALS_NODE_ID as POLICY_ID;
    use impromptu_store::policy::EDGE_KIND_OWNED_BY;
    use impromptu_store::{CommitOp, Handle, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    for (mode, rbac, store, _has_roster) in protected_roots_multi_user_modes() {
        let (sf, edge_reads) =
            wrap_edge_counting_state(store.scoped_state_fn(STORE_PRINCIPAL), &[]);
        let sf_opt = Some(Arc::clone(&sf));

        // Persisted owned_by edge on an unprefixed standing role:lead agent.
        for (op_label, op) in protected_roots_ops("agent:legacy-lead", "task-1", "imp") {
            edge_reads.store(0, Ordering::SeqCst);
            let err = rbac
                .validate_commit("agent:legacy-lead", &[op], &json!({}), &sf_opt)
                .await
                .expect_err(&format!("{mode} agent:legacy-lead {op_label} must fail"));
            assert!(
                err.starts_with(PERMISSION_DENIED_PREFIX)
                    && err.contains(POLICY_ID)
                    && err.contains("unowned standing role:lead"),
                "{mode} agent:legacy-lead {op_label}: unexpected error: {err}"
            );
            assert_eq!(edge_reads.load(Ordering::SeqCst), 1);
        }

        // In-batch PutEdge adding owned_by is rejected by protected_roots itself.
        for (op_label, op) in protected_roots_ops("agent:lead", "task-1", "imp") {
            let edge_op = CommitOp::PutEdge {
                actor: "agent:lead".into(),
                src: "agent:lead".into(),
                dst: Handle::Human("alice".into()),
                kind: Some(EDGE_KIND_OWNED_BY.into()),
            };
            edge_reads.store(0, Ordering::SeqCst);
            let err = rbac
                .validate_commit("agent:lead", &[op, edge_op], &json!({}), &sf_opt)
                .await
                .expect_err(&format!("{mode} in-batch owned_by {op_label} must fail"));
            assert!(
                err.starts_with(PERMISSION_DENIED_PREFIX)
                    && err.contains(POLICY_ID)
                    && err.contains("unowned standing role:lead"),
                "{mode} in-batch owned_by {op_label}: unexpected error: {err}"
            );
        }

        // StateFn Err and malformed edge payload fail closed.
        let edge_key = format!("edges?src=agent:lead&kind={EDGE_KIND_OWNED_BY}");
        let err_sf = override_state_key(
            Arc::clone(&sf),
            edge_key.clone(),
            Err("simulated owned_by read failure".into()),
        );
        let bad_sf = override_state_key(
            Arc::clone(&sf),
            edge_key,
            Ok(Some(json!("not-an-array"))),
        );
        for (op_label, op) in protected_roots_ops("agent:lead", "task-1", "imp") {
            let io_err = rbac
                .validate_commit("agent:lead", std::slice::from_ref(&op), &json!({}), &err_sf)
                .await
                .expect_err(&format!("{mode} edge read Err {op_label} must fail"));
            assert!(
                io_err.starts_with(PERMISSION_DENIED_PREFIX)
                    && io_err.contains(POLICY_ID)
                    && io_err.contains("simulated owned_by read failure"),
                "{mode} edge read Err {op_label}: {io_err}"
            );
            let bad_err = rbac
                .validate_commit("agent:lead", &[op], &json!({}), &bad_sf)
                .await
                .expect_err(&format!("{mode} malformed edge payload {op_label} must fail"));
            assert!(
                bad_err.starts_with(PERMISSION_DENIED_PREFIX)
                    && bad_err.contains(POLICY_ID)
                    && bad_err.contains("cannot verify ownership"),
                "{mode} malformed edge payload {op_label}: {bad_err}"
            );
        }

        // Unowned standing role:lead still receives ImpOnly (1 edge read per batch).
        for caller in ["agent:lead", "agent:lead-plain"] {
            let [(_, put_imp), (_, patch_imp), (_, del_op)] =
                protected_roots_ops(caller, "task-1", "imp");
            let [(_, put_core), _, _] = protected_roots_ops(caller, "task-1", "core");
            let [(_, put_core_human), _, _] =
                protected_roots_ops("human:alice", "task-1", "core");
            let [_, (_, patch_imp_2), _] = protected_roots_ops(caller, "task-2", "imp");

            edge_reads.store(0, Ordering::SeqCst);
            rbac.validate_commit(caller, std::slice::from_ref(&put_imp), &json!({}), &sf_opt)
                .await
                .unwrap_or_else(|e| panic!("{mode} {caller} put imp failed: {e}"));
            assert_eq!(edge_reads.load(Ordering::SeqCst), 1);

            edge_reads.store(0, Ordering::SeqCst);
            rbac.validate_commit(caller, &[patch_imp], &json!({}), &sf_opt)
                .await
                .unwrap_or_else(|e| panic!("{mode} {caller} patch imp failed: {e}"));
            assert_eq!(edge_reads.load(Ordering::SeqCst), 1);

            edge_reads.store(0, Ordering::SeqCst);
            rbac.validate_commit(caller, &[put_imp, patch_imp_2], &json!({}), &sf_opt)
                .await
                .unwrap_or_else(|e| panic!("{mode} {caller} multi-op imp failed: {e}"));
            assert_eq!(edge_reads.load(Ordering::SeqCst), 1);

            let core_err = rbac
                .validate_commit(caller, &[put_core], &json!({}), &sf_opt)
                .await
                .expect_err(&format!("{mode} {caller} must not grant core"));
            assert!(
                core_err.starts_with(PERMISSION_DENIED_PREFIX)
                    && core_err.contains("invalid granted_by"),
                "{mode} {caller} core: {core_err}"
            );
            let core_human_err = rbac
                .validate_commit(caller, &[put_core_human], &json!({}), &sf_opt)
                .await
                .expect_err(&format!("{mode} {caller} must not grant core as human"));
            assert!(
                core_human_err.starts_with(PERMISSION_DENIED_PREFIX)
                    && core_human_err.contains("cannot grant 'core'"),
                "{mode} {caller} core (human granted_by): {core_human_err}"
            );

            let del_err = rbac
                .validate_commit(caller, &[del_op], &json!({}), &sf_opt)
                .await
                .expect_err(&format!("{mode} {caller} must not delete policy"));
            assert!(
                del_err.starts_with(PERMISSION_DENIED_PREFIX) && del_err.contains("cannot delete"),
                "{mode} {caller} delete: {del_err}"
            );
        }
    }
}

#[tokio::test]
async fn rbac_protected_root_approvals_preserves_single_user_parity_and_zero_edge_reads() {
    use impromptu_services::rbac::PROTECTED_ROOT_APPROVALS_NODE_ID as POLICY_ID;
    use impromptu_services::{Rbac, RbacConfig};
    use impromptu_store::{in_memory_store, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    let non_lead_callers = [
        "human:bob",
        "agent:worker-1",
        "agent:reviewer-1",
        "agent:pm-1",
        "agent:lead-worker",
        "agent:lead-ephem",
        "agent:lead-disabled",
    ];

    // MultiUser: human Owner/Admin and non-role:lead callers issue 0 owned_by edge reads.
    for (mode, rbac, store, has_roster) in protected_roots_multi_user_modes() {
        let (sf, edge_reads) =
            wrap_edge_counting_state(store.scoped_state_fn(STORE_PRINCIPAL), &[]);
        let sf_opt = Some(sf);

        for (op_label, op) in protected_roots_ops("human:alice", "task-1", "core") {
            edge_reads.store(0, Ordering::SeqCst);
            rbac.validate_commit("human:alice", &[op], &json!({}), &sf_opt)
                .await
                .unwrap_or_else(|e| panic!("{mode} owner {op_label} failed: {e}"));
            assert_eq!(edge_reads.load(Ordering::SeqCst), 0, "{mode} owner {op_label}");
        }

        if has_roster {
            let [(_, put_imp), (_, patch_imp), (_, del_op)] =
                protected_roots_ops("human:carol", "task-1", "imp");
            for (op_label, op) in [("put", put_imp), ("patch", patch_imp)] {
                edge_reads.store(0, Ordering::SeqCst);
                rbac.validate_commit("human:carol", &[op], &json!({}), &sf_opt)
                    .await
                    .unwrap_or_else(|e| panic!("{mode} admin {op_label} failed: {e}"));
                assert_eq!(edge_reads.load(Ordering::SeqCst), 0, "{mode} admin {op_label}");
            }
            edge_reads.store(0, Ordering::SeqCst);
            assert!(rbac
                .validate_commit("human:carol", &[del_op], &json!({}), &sf_opt)
                .await
                .is_err());
            assert_eq!(edge_reads.load(Ordering::SeqCst), 0, "{mode} admin delete");
        }

        for caller in non_lead_callers {
            for (op_label, op) in protected_roots_ops(caller, "task-1", "imp") {
                edge_reads.store(0, Ordering::SeqCst);
                let err = rbac
                    .validate_commit(caller, &[op], &json!({}), &sf_opt)
                    .await
                    .expect_err(&format!("{mode} {caller} {op_label} must fail"));
                assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{mode} {caller}: {err}");
                assert_eq!(edge_reads.load(Ordering::SeqCst), 0, "{mode} {caller} {op_label}");
            }
        }
    }

    // SingleUser (explicit and tenancy=None): standing agent:lead, agent:alice--lead, and
    // agent:legacy-lead keep ImpOnly with 0 edge reads; Owner and non-lead callers also read 0.
    for (mode, tenancy, tag_alice) in [
        ("single_user", Some(TenancyMode::single_user("human:alice")), false),
        ("tenancy_none", None, true),
    ] {
        let store = in_memory_store();
        seed_protected_roots_ownership_store(&store, tag_alice);
        let rbac = Rbac::new(RbacConfig {
            enabled: true,
            tenancy,
            ..RbacConfig::default()
        });
        let (sf, edge_reads) = wrap_edge_counting_state(
            store.scoped_state_fn(STORE_PRINCIPAL),
            &["agent:owner--lead"],
        );
        let sf_opt = Some(Arc::clone(&sf));

        for caller in ["agent:lead", "agent:alice--lead", "agent:legacy-lead"] {
            let [(_, put_imp), (_, patch_imp), (_, del_op)] =
                protected_roots_ops(caller, "task-1", "imp");
            let [(_, put_core), _, _] = protected_roots_ops(caller, "task-1", "core");
            for (op_label, op) in [("put", put_imp), ("patch", patch_imp)] {
                edge_reads.store(0, Ordering::SeqCst);
                rbac.validate_commit(caller, &[op], &json!({}), &sf_opt)
                    .await
                    .unwrap_or_else(|e| panic!("{mode} {caller} {op_label} failed: {e}"));
                assert_eq!(edge_reads.load(Ordering::SeqCst), 0, "{mode} {caller} {op_label}");
            }
            for (op_label, op) in [("core", put_core), ("delete", del_op)] {
                edge_reads.store(0, Ordering::SeqCst);
                let err = rbac
                    .validate_commit(caller, &[op], &json!({}), &sf_opt)
                    .await
                    .expect_err(&format!("{mode} {caller} {op_label} must fail"));
                assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{mode} {caller}: {err}");
                assert_eq!(edge_reads.load(Ordering::SeqCst), 0, "{mode} {caller} {op_label}");
            }
        }

        let absent_policy_sf =
            override_state_key(Arc::clone(&sf), format!("node:{POLICY_ID}"), Ok(None));
        let [(_, create_op), _, _] = protected_roots_ops("agent:alice--lead", "task-1", "imp");
        edge_reads.store(0, Ordering::SeqCst);
        rbac.validate_commit("agent:alice--lead", &[create_op], &json!({}), &absent_policy_sf)
            .await
            .unwrap_or_else(|e| panic!("{mode} agent:alice--lead create failed: {e}"));
        assert_eq!(edge_reads.load(Ordering::SeqCst), 0);

        for (op_label, op) in protected_roots_ops("agent:owner--lead", "task-1", "imp") {
            edge_reads.store(0, Ordering::SeqCst);
            let err = rbac
                .validate_commit("agent:owner--lead", &[op], &json!({}), &sf_opt)
                .await
                .expect_err(&format!("{mode} agent:owner--lead {op_label} must fail"));
            assert!(
                err.starts_with(PERMISSION_DENIED_PREFIX)
                    && !err.contains("unowned standing role:lead"),
                "{mode} agent:owner--lead {op_label}: {err}"
            );
            assert_eq!(edge_reads.load(Ordering::SeqCst), 0);
        }

        for (op_label, op) in protected_roots_ops("human:alice", "task-1", "core") {
            edge_reads.store(0, Ordering::SeqCst);
            rbac.validate_commit("human:alice", &[op], &json!({}), &sf_opt)
                .await
                .unwrap_or_else(|e| panic!("{mode} owner {op_label} failed: {e}"));
            assert_eq!(edge_reads.load(Ordering::SeqCst), 0, "{mode} owner {op_label}");
        }

        for caller in non_lead_callers {
            for (op_label, op) in protected_roots_ops(caller, "task-1", "imp") {
                edge_reads.store(0, Ordering::SeqCst);
                let err = rbac
                    .validate_commit(caller, &[op], &json!({}), &sf_opt)
                    .await
                    .expect_err(&format!("{mode} {caller} {op_label} must fail"));
                assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{mode} {caller}: {err}");
                assert_eq!(edge_reads.load(Ordering::SeqCst), 0, "{mode} {caller} {op_label}");
            }
        }
    }
}

fn raw_store_member_put(
    pk: &str,
    principal: &str,
    role: &str,
    status: &str,
) -> impromptu_store::CommitOp {
    use impromptu_services::STORE_MEMBERS_TABLE;
    use impromptu_store::{CommitOp, SqlVal, STORE_PRINCIPAL};

    CommitOp::TablePut {
        table: STORE_MEMBERS_TABLE.into(),
        pk: SqlVal::Text(pk.into()),
        values: BTreeMap::from([
            ("principal".into(), SqlVal::Text(principal.into())),
            ("external_iss".into(), SqlVal::Null),
            ("external_sub".into(), SqlVal::Null),
            ("role".into(), SqlVal::Text(role.into())),
            ("status".into(), SqlVal::Text(status.into())),
            ("invited_by".into(), SqlVal::Null),
            ("joined_at_ms".into(), SqlVal::Int(1)),
            ("updated_at_ms".into(), SqlVal::Int(1)),
        ]),
        actor: STORE_PRINCIPAL.into(),
        silent: false,
    }
}

fn put_approvals_grants_op(grants: serde_json::Value) -> impromptu_store::CommitOp {
    use impromptu_services::rbac::PROTECTED_ROOT_APPROVALS_NODE_ID;
    use impromptu_store::{CommitOp, OMITTED_ACTOR};

    CommitOp::PutNode {
        id: Some(PROTECTED_ROOT_APPROVALS_NODE_ID.into()),
        tags: vec!["kind:policy".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({"schema_version": 1, "grants": grants}),
    }
}

fn patch_approvals_grants_op(caller: &str, grants: serde_json::Value) -> impromptu_store::CommitOp {
    use impromptu_services::rbac::PROTECTED_ROOT_APPROVALS_NODE_ID;

    impromptu_store::CommitOp::PatchNode {
        id: PROTECTED_ROOT_APPROVALS_NODE_ID.into(),
        patch: json!({"grants": grants}),
        actor: caller.into(),
    }
}

fn approval_grant_json(
    task_id: &str,
    origin_id: &str,
    roots: &[&str],
    granted_by: &str,
) -> serde_json::Value {
    json!({
        "task_id": task_id,
        "origin_message_id": origin_id,
        "roots": roots,
        "granted_by": granted_by,
    })
}

fn seed_origin_and_task(
    store: &impromptu_store::Store,
    msg_id: &str,
    msg_owner: &str,
    task_id: &str,
) {
    use impromptu_store::{CommitOp, STORE_PRINCIPAL};

    store
        .backend()
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(msg_id.into()),
                    tags: vec!["message".into()],
                    owner: msg_owner.into(),
                    body: json!({"body": "approve"}),
                },
                CommitOp::PutNode {
                    id: Some(task_id.into()),
                    tags: vec!["task".into(), "status:approved".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({"title": task_id, "origin_message_id": msg_id}),
                },
            ],
        )
        .unwrap();
}

fn wrap_key_recording_state(
    base: impromptu_core::StateFn,
) -> (
    impromptu_core::StateFn,
    std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) {
    use std::sync::{Arc, Mutex};

    let keys = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&keys);
    let sf: impromptu_core::StateFn = Arc::new(move |key: String| {
        sink.lock().unwrap().push(key.clone());
        base(key)
    });
    (sf, keys)
}

#[tokio::test]
async fn rbac_tenancy_from_members_omits_default_human_and_rejects_corrupt_rows() {
    use impromptu_services::{
        ensure_channel_acl_table, ensure_store_members_table, resolve_store_tenancy, Rbac,
        RbacConfig, StoreMember, StoreMemberRole, StoreMemberStatus,
    };
    use impromptu_store::{in_memory_store, CommitOp, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL};
    use std::collections::BTreeSet;

    let su_fallback = TenancyMode::single_user("human:owner");
    let empty_mu = TenancyMode::MultiUser {
        owners: BTreeSet::new(),
        members: BTreeMap::new(),
    };
    let expected_mixed = TenancyMode::MultiUser {
        owners: BTreeSet::from(["human:alice".to_string()]),
        members: BTreeMap::from([("human:carol".to_string(), PrincipalRole::Admin)]),
    };
    let pause_op = |who: &str| CommitOp::PutNode {
        id: Some("policy:swarm.task_dispatch.pause".into()),
        tags: vec!["kind:policy".into()],
        owner: who.into(),
        body: json!({"paused": true}),
    };
    let add_member_op = |who: &str| {
        let frank =
            StoreMember::new("human:frank", StoreMemberRole::Member, StoreMemberStatus::Active, 2);
        CommitOp::table_put(who, &frank, false).unwrap()
    };
    let guest_msg_op = |who: &str| CommitOp::PutNode {
        id: Some("msg-intake-1".into()),
        tags: vec!["message".into(), "channel:intake".into()],
        owner: who.into(),
        body: json!({"body": "hi", "channel": "intake"}),
    };
    let note_op = |who: &str| CommitOp::PutNode {
        id: Some("note-1".into()),
        tags: vec!["note".into()],
        owner: who.into(),
        body: json!({"body": "hi"}),
    };

    // Exact `human:owner` is honored as an ordinary rostered member (ADR 0001);
    // all non-canonical case/whitespace variants remain omitted.
    let variants = [
        ("human:OWNER", "human:OWNER"),
        ("HUMAN:Owner", "HUMAN:Owner"),
        (" human:owner ", " human:owner "),
        (" human:OWNER ", " human:OWNER "),
    ];

    for role in ["owner", "admin", "member", "guest"] {
        for (pk, principal) in variants {
            // Default-human-only roster stays empty MultiUser, never falling back to SingleUser.
            let solo = in_memory_store();
            ensure_store_members_table(&solo).unwrap();
            solo.backend()
                .commit(&[], &[raw_store_member_put(pk, principal, role, "active")])
                .unwrap();
            seed_protected_roots_ownership_store(&solo, false);
            assert_eq!(
                resolve_store_tenancy(&solo, Some(&su_fallback)).unwrap(),
                Some(empty_mu.clone()),
                "solo role={role} pk={pk:?} principal={principal:?} with fallback"
            );
            assert_eq!(
                resolve_store_tenancy(&solo, None).unwrap(),
                Some(empty_mu.clone()),
                "solo role={role} pk={pk:?} principal={principal:?} without fallback"
            );

            let solo_rbac = Rbac::new(RbacConfig {
                enabled: true,
                tenancy: Some(su_fallback.clone()),
                ..RbacConfig::default()
            });
            let solo_sf = Some(solo.scoped_state_fn(STORE_PRINCIPAL));
            // For exact-pk rows, validate_commit keeps the roster populated after point-read pin
            // and denies default human across admin, member, and protected-root operations.
            if pk == pk.trim() {
                for who in ["human:owner", "human:OWNER"] {
                    let [(_, put_imp), _, _] = protected_roots_ops(who, "task-1", "imp");
                    let [(_, put_core), _, _] = protected_roots_ops(who, "task-1", "core");
                    for (label, op) in [
                        ("imp", put_imp),
                        ("core", put_core),
                        ("pause", pause_op(who)),
                        ("add_member", add_member_op(who)),
                        ("note", note_op(who)),
                    ] {
                        let err = solo_rbac
                            .validate_commit(who, &[op], &json!({}), &solo_sf)
                            .await
                            .expect_err(&format!(
                                "solo role={role} pk={pk:?} principal={principal:?} {who} {label}"
                            ));
                        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
                    }
                }
            }
            let alice_err = solo_rbac
                .validate_commit("human:alice", &[note_op("human:alice")], &json!({}), &solo_sf)
                .await
                .expect_err("unlisted alice must stay denied on empty MultiUser roster");
            assert!(alice_err.starts_with(PERMISSION_DENIED_PREFIX), "{alice_err}");

            // Mixed roster omits the default-human row while retaining real members.
            let mixed = in_memory_store();
            ensure_store_members_table(&mixed).unwrap();
            ensure_channel_acl_table(&mixed).unwrap();
            let intake_acl = ChannelAcl::new(
                "intake",
                vec![PrincipalRole::Guest],
                vec![PrincipalRole::Guest],
                vec![],
                vec![],
                false,
            );
            let mut acl_record = intake_acl;
            acl_record.updated_by = "human:alice".into();
            let alice = StoreMember::new(
                "human:alice",
                StoreMemberRole::Owner,
                StoreMemberStatus::Active,
                1,
            );
            let carol = StoreMember::new(
                "human:carol",
                StoreMemberRole::Admin,
                StoreMemberStatus::Active,
                1,
            );
            mixed
                .backend()
                .commit(
                    &[],
                    &[
                        CommitOp::table_put(STORE_PRINCIPAL, &alice, false).unwrap(),
                        CommitOp::table_put(STORE_PRINCIPAL, &carol, false).unwrap(),
                        raw_store_member_put(pk, principal, role, "active"),
                        CommitOp::table_put(STORE_PRINCIPAL, &acl_record, false).unwrap(),
                    ],
                )
                .unwrap();
            seed_protected_roots_ownership_store(&mixed, false);
            assert_eq!(
                resolve_store_tenancy(&mixed, Some(&su_fallback)).unwrap(),
                Some(expected_mixed.clone()),
                "mixed role={role} pk={pk:?} principal={principal:?}"
            );

            let mixed_rbac = Rbac::new(RbacConfig::default());
            let mixed_sf = Some(mixed.scoped_state_fn(STORE_PRINCIPAL));
            for who in ["human:owner", "human:OWNER"] {
                let [(_, put_imp), _, _] = protected_roots_ops(who, "task-1", "imp");
                let [(_, put_core), _, _] = protected_roots_ops(who, "task-1", "core");
                for (label, op) in [
                    ("imp", put_imp),
                    ("core", put_core),
                    ("pause", pause_op(who)),
                    ("add_member", add_member_op(who)),
                    ("note", note_op(who)),
                    ("guest_msg", guest_msg_op(who)),
                ] {
                    let err = mixed_rbac
                        .validate_commit(who, &[op], &json!({}), &mixed_sf)
                        .await
                        .expect_err(&format!(
                            "mixed role={role} pk={pk:?} principal={principal:?} {who} {label}"
                        ));
                    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
                }
            }
        }
    }

    // Also cover tab/space-padded principal values surfaced directly by StateFn point lookups
    // (bypassing backend primary-key control-char and equality checks).
    for (who, pk_key, padded) in [
        ("human:owner", "table:store_members?pk=human%3Aowner", " human:owner "),
        ("human:OWNER", "table:store_members?pk=human%3AOWNER", " human:OWNER\t"),
    ] {
        for role in ["owner", "admin", "member", "guest"] {
            let st = in_memory_store();
            ensure_store_members_table(&st).unwrap();
            st.backend()
                .commit(&[], &[raw_store_member_put(who, who, role, "active")])
                .unwrap();
            seed_protected_roots_ownership_store(&st, false);
            let padded_row = json!({
                "principal": padded,
                "external_iss": null,
                "external_sub": null,
                "role": role,
                "status": "active",
                "invited_by": null,
                "joined_at_ms": 1,
                "updated_at_ms": 1,
            });
            let sf = override_state_key(
                st.scoped_state_fn(STORE_PRINCIPAL),
                pk_key.into(),
                Ok(Some(padded_row)),
            );
            let rbac = Rbac::new(RbacConfig {
                enabled: true,
                tenancy: Some(su_fallback.clone()),
                ..RbacConfig::default()
            });
            let [(_, put_imp), _, _] = protected_roots_ops(who, "task-1", "imp");
            for (label, op) in [("imp", put_imp), ("pause", pause_op(who)), ("note", note_op(who))] {
                let err = rbac
                    .validate_commit(who, &[op], &json!({}), &sf)
                    .await
                    .expect_err(&format!("padded StateFn {padded:?} role={role} {label}"));
                assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
            }
        }
    }

    // Corrupt role or status on a default-human row still fails closed before skipping.
    for (pk, principal) in [
        ("human:owner", "human:owner"),
        ("human:OWNER", "human:OWNER"),
        (" human:owner ", " human:owner "),
    ] {
        for (bad_role, bad_status, want_substr) in [
            ("superadmin", "active", "invalid store_members role"),
            ("superadmin", "suspended", "invalid store_members role"),
            ("owner", "pending", "invalid store_members status"),
            ("admin", "", "invalid store_members status"),
        ] {
            for with_alice in [false, true] {
                let st = in_memory_store();
                ensure_store_members_table(&st).unwrap();
                let mut ops = vec![raw_store_member_put(pk, principal, bad_role, bad_status)];
                if with_alice {
                    let alice = StoreMember::new(
                        "human:alice",
                        StoreMemberRole::Owner,
                        StoreMemberStatus::Active,
                        1,
                    );
                    ops.push(CommitOp::table_put(STORE_PRINCIPAL, &alice, false).unwrap());
                }
                st.backend().commit(&[], &ops).unwrap();
                let err = resolve_store_tenancy(&st, Some(&su_fallback)).expect_err(&format!(
                    "corrupt {principal:?} ({bad_role}, {bad_status}) with_alice={with_alice}"
                ));
                assert!(err.contains(want_substr), "{err}");

                let rbac = Rbac::new(RbacConfig::default());
                let sf = Some(st.scoped_state_fn(STORE_PRINCIPAL));
                let v_err = rbac
                    .validate_commit("human:alice", &[note_op("human:alice")], &json!({}), &sf)
                    .await
                    .expect_err("validate_commit must fail closed on corrupt default-human row");
                assert!(
                    v_err.starts_with(PERMISSION_DENIED_PREFIX) && v_err.contains(want_substr),
                    "{v_err}"
                );
            }
        }
    }
}

#[tokio::test]
async fn rbac_protected_root_approvals_and_admin_reject_request_owner_and_bad_initiator() {
    use impromptu_services::rbac::PROTECTED_ROOT_APPROVALS_NODE_ID as POLICY_ID;
    use impromptu_services::{
        Rbac, RbacConfig, StoreMember, StoreMemberRole, StoreMemberStatus,
    };
    use impromptu_store::{in_memory_store, CommitOp, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL};

    let mut modes = protected_roots_multi_user_modes();
    for (label, tenancy, tag_alice) in [
        ("single_user", Some(TenancyMode::single_user("human:alice")), false),
        ("tenancy_none", None, true),
    ] {
        let store = in_memory_store();
        seed_protected_roots_ownership_store(&store, tag_alice);
        let rbac = Rbac::new(RbacConfig {
            enabled: true,
            tenancy,
            ..RbacConfig::default()
        });
        modes.push((label, rbac, store, false));
    }

    let non_string_initiators = [json!(123), json!(true), json!(false), json!([]), json!({})];

    for (mode, rbac, store, has_admin) in modes {
        let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));

        // Request-downgraded Owner is denied imp, core, [imp, core], and delete in every mode.
        let req_meta = json!({"provenance": "request"});
        let owner_ops = || {
            let [(_, put_imp), (_, patch_imp), (_, del_op)] =
                protected_roots_ops("human:alice", "task-1", "imp");
            let [(_, put_core), (_, patch_core), _] =
                protected_roots_ops("human:alice", "task-1", "core");
            let put_both = put_approvals_grants_op(json!([approval_grant_json(
                "task-1",
                "msg-1",
                &["imp", "core"],
                "human:alice",
            )]));
            [
                ("put_imp", put_imp),
                ("patch_imp", patch_imp),
                ("put_core", put_core),
                ("patch_core", patch_core),
                ("put_both", put_both),
                ("delete", del_op),
            ]
        };
        for (op_label, op) in owner_ops() {
            let err = rbac
                .validate_commit("human:alice", &[op], &req_meta, &sf)
                .await
                .expect_err(&format!("{mode} request-downgraded owner {op_label} must fail"));
            assert!(
                err.starts_with(PERMISSION_DENIED_PREFIX) && err.contains(POLICY_ID),
                "{mode} request-downgraded owner {op_label}: {err}"
            );
        }

        // Owner with mismatched, empty, or non-string non-null initiating_principal is denied.
        let mut bad_owner_inits = vec![json!("human:bob"), json!("human:carol"), json!(""), json!("   ")];
        bad_owner_inits.extend(non_string_initiators.iter().cloned());
        for bad in &bad_owner_inits {
            let meta = json!({"initiating_principal": bad});
            for (op_label, op) in owner_ops() {
                let err = rbac
                    .validate_commit("human:alice", &[op], &meta, &sf)
                    .await
                    .expect_err(&format!("{mode} owner init={bad} {op_label} must fail"));
                assert!(
                    err.starts_with(PERMISSION_DENIED_PREFIX) && err.contains(POLICY_ID),
                    "{mode} owner init={bad} {op_label}: {err}"
                );
            }
        }

        // Owner with absent, null, or self-matching initiating_principal succeeds.
        for ok_meta in [
            serde_json::Value::Null,
            json!({}),
            json!({"initiating_principal": null}),
            json!({"initiating_principal": "human:alice"}),
            json!({"initiating_principal": "alice"}),
        ] {
            for (op_label, op) in owner_ops() {
                rbac.validate_commit("human:alice", &[op], &ok_meta, &sf)
                    .await
                    .unwrap_or_else(|e| panic!("{mode} owner meta={ok_meta} {op_label}: {e}"));
            }
        }

        // Standing role:lead acting on an Owner-initiated wake remains allowed for imp.
        let [(_, lead_imp), _, _] = protected_roots_ops("agent:lead", "task-1", "imp");
        rbac.validate_commit(
            "agent:lead",
            &[lead_imp],
            &json!({"initiating_principal": "human:alice", "wake_verified": true}),
            &sf,
        )
        .await
        .unwrap_or_else(|e| panic!("{mode} lead with owner initiator: {e}"));

        if has_admin {
            let pause_op = CommitOp::PutNode {
                id: Some("policy:swarm.task_dispatch.pause".into()),
                tags: vec!["kind:policy".into()],
                owner: "human:carol".into(),
                body: json!({"paused": true}),
            };
            let frank = StoreMember::new(
                "human:frank",
                StoreMemberRole::Member,
                StoreMemberStatus::Active,
                2,
            );
            let member_op = CommitOp::table_put("human:carol", &frank, false).unwrap();

            let mut bad_admin_inits =
                vec![json!("human:alice"), json!("human:bob"), json!(""), json!("   ")];
            bad_admin_inits.extend(non_string_initiators.iter().cloned());
            for bad in &bad_admin_inits {
                let meta = json!({"initiating_principal": bad});
                let [(_, put_imp), (_, patch_imp), _] =
                    protected_roots_ops("human:carol", "task-1", "imp");
                for (op_label, op) in [
                    ("put_imp", put_imp),
                    ("patch_imp", patch_imp),
                    ("pause", pause_op.clone()),
                    ("store_members", member_op.clone()),
                ] {
                    let err = rbac
                        .validate_commit("human:carol", &[op], &meta, &sf)
                        .await
                        .expect_err(&format!("{mode} admin init={bad} {op_label} must fail"));
                    assert!(
                        err.starts_with(PERMISSION_DENIED_PREFIX),
                        "{mode} admin init={bad} {op_label}: {err}"
                    );
                }
            }

            for ok_meta in [
                serde_json::Value::Null,
                json!({}),
                json!({"initiating_principal": null}),
                json!({"initiating_principal": "human:carol"}),
                json!({"initiating_principal": "carol"}),
                json!({"initiating_principal": "human:carol", "provenance": "request"}),
            ] {
                let [(_, put_imp), (_, patch_imp), _] =
                    protected_roots_ops("human:carol", "task-1", "imp");
                let mut ok_ops = vec![
                    ("put_imp", put_imp),
                    ("patch_imp", patch_imp),
                    ("pause", pause_op.clone()),
                ];
                if mode == "populated_store_members" {
                    ok_ops.push(("store_members", member_op.clone()));
                }
                for (op_label, op) in ok_ops {
                    rbac.validate_commit("human:carol", &[op], &ok_meta, &sf)
                        .await
                        .unwrap_or_else(|e| panic!("{mode} admin meta={ok_meta} {op_label}: {e}"));
                }
            }
        }
    }
}

#[tokio::test]
async fn rbac_protected_root_approvals_gates_multi_user_origin_owner_and_pins_member() {
    use impromptu_core::Plugin;
    use impromptu_services::rbac::PROTECTED_ROOT_APPROVALS_NODE_ID as POLICY_ID;
    use impromptu_services::{
        ensure_store_members_table, Rbac, RbacConfig, StoreMember, StoreMemberRole,
        StoreMemberStatus, STORE_MEMBERS_TABLE,
    };
    use impromptu_store::{
        in_memory_store, Caller, CommitOp, MemoryBackend, Precondition, SqlVal, Store,
        StoreBackend, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
    };
    use std::sync::Arc;

    let seed_actor = |store: &Store, id: &str, tags: &[&str]| {
        store
            .backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                }],
            )
            .unwrap();
    };

    // (a) Populated store_members (has_members = true).
    let pop = in_memory_store();
    ensure_store_members_table(&pop).unwrap();
    let roster = [
        ("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active),
        ("human:dana", StoreMemberRole::Owner, StoreMemberStatus::Active),
        ("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active),
        ("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active),
        ("human:dave", StoreMemberRole::Guest, StoreMemberStatus::Active),
        ("human:susp-o", StoreMemberRole::Owner, StoreMemberStatus::Suspended),
        ("human:rev-o", StoreMemberRole::Owner, StoreMemberStatus::Revoked),
        ("human:susp-a", StoreMemberRole::Admin, StoreMemberStatus::Suspended),
        ("human:rev-a", StoreMemberRole::Admin, StoreMemberStatus::Revoked),
        ("human:owner", StoreMemberRole::Owner, StoreMemberStatus::Active),
        ("human:OWNER", StoreMemberRole::Owner, StoreMemberStatus::Active),
    ];
    let member_ops: Vec<CommitOp> = roster
        .into_iter()
        .map(|(p, r, s)| {
            CommitOp::table_put(STORE_PRINCIPAL, &StoreMember::new(p, r, s, 1), false).unwrap()
        })
        .collect();
    pop.backend().commit(&[], &member_ops).unwrap();
    seed_protected_roots_ownership_store(&pop, false);
    // Tag unprivileged, inactive, unlisted, and default-human nodes with role:owner/role:admin to
    // prove node tags are never trusted when store_members is populated.
    for tagged in [
        "human:bob",
        "human:dave",
        "human:susp-o",
        "human:rev-o",
        "human:susp-a",
        "human:rev-a",
        "human:unlisted",
        "human:owner",
        "human:OWNER",
    ] {
        seed_actor(&pop, tagged, &["actor", "human", "role:owner", "role:admin"]);
    }
    seed_actor(&pop, "human:carol", &["actor", "human", "role:owner"]);

    let pop_cases = [
        ("alice", "human:alice", true, true),
        ("dana", "human:dana", true, true),
        ("carol", "human:carol", true, false),
        ("bob", "human:bob", false, false),
        ("dave", "human:dave", false, false),
        ("susp-o", "human:susp-o", false, false),
        ("rev-o", "human:rev-o", false, false),
        ("susp-a", "human:susp-a", false, false),
        ("rev-a", "human:rev-a", false, false),
        ("unlisted", "human:unlisted", false, false),
        ("def-lo", "human:owner", false, false),
        ("def-hi", "human:OWNER", false, false),
    ];
    for (slug, owner, _, _) in pop_cases {
        seed_origin_and_task(&pop, &format!("msg-{slug}"), owner, &format!("task-{slug}"));
    }

    let pop_rbac = Rbac::new(RbacConfig::default());
    let pop_base_sf = pop.scoped_state_fn(STORE_PRINCIPAL);
    let pop_sf = Some(Arc::clone(&pop_base_sf));
    for (slug, owner, allow_imp, allow_core) in pop_cases {
        let (mid, tid) = (format!("msg-{slug}"), format!("task-{slug}"));
        for caller in ["human:alice", "human:carol", "agent:lead"] {
            let g = json!([approval_grant_json(&tid, &mid, &["imp"], caller)]);
            for (kind, op) in [
                ("put", put_approvals_grants_op(g.clone())),
                ("patch", patch_approvals_grants_op(caller, g)),
            ] {
                let res = pop_rbac.validate_commit(caller, &[op], &json!({}), &pop_sf).await;
                if allow_imp {
                    res.unwrap_or_else(|e| panic!("pop {kind} imp caller={caller} owner={owner}: {e}"));
                } else {
                    let err = res.expect_err(&format!("pop {kind} imp caller={caller} owner={owner}"));
                    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
                }
            }
        }
        for roots in [&["core"][..], &["imp", "core"][..]] {
            let g = json!([approval_grant_json(&tid, &mid, roots, "human:alice")]);
            for (kind, op) in [
                ("put", put_approvals_grants_op(g.clone())),
                ("patch", patch_approvals_grants_op("human:alice", g)),
            ] {
                let res = pop_rbac
                    .validate_commit("human:alice", &[op], &json!({}), &pop_sf)
                    .await;
                if allow_core {
                    res.unwrap_or_else(|e| panic!("pop {kind} {roots:?} owner={owner}: {e}"));
                } else {
                    let err = res.expect_err(&format!("pop {kind} {roots:?} owner={owner}"));
                    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
                }
            }
        }
    }

    // Surrounding whitespace on msg.owner is trimmed before member validation and lookup.
    let padded_msg_sf = override_state_key(
        Arc::clone(&pop_base_sf),
        "node:msg-dana".into(),
        Ok(Some(json!({
            "id": "msg-dana",
            "tags": ["message"],
            "owner": "  human:dana  ",
            "body": {"body": "approve"},
            "deleted": false,
        }))),
    );
    let dana_lead_op = put_approvals_grants_op(json!([approval_grant_json(
        "task-dana",
        "msg-dana",
        &["imp"],
        "agent:lead",
    )]));
    pop_rbac
        .validate_commit("agent:lead", std::slice::from_ref(&dana_lead_op), &json!({}), &padded_msg_sf)
        .await
        .expect("trimmed active Owner msg.owner succeeds");

    // Invalid/query-unsafe msg.owner IDs fail closed with 0 store_members point-lookup reads.
    for bad_owner in [
        "human:owner",
        "human:OWNER",
        "human:ALICE",
        "human:alice--sub",
        "human:alice&limit=1",
        "human:alice?pk=human:dana",
        "human:alice%3A1",
        "human:alice/x",
        "human:alice=1",
        "human:alice#1",
        "human:local",
        "human:a123456789012345678901234",
    ] {
        let msg_sf = override_state_key(
            Arc::clone(&pop_base_sf),
            "node:msg-dana".into(),
            Ok(Some(json!({
                "id": "msg-dana",
                "tags": ["message"],
                "owner": bad_owner,
                "body": {"body": "approve"},
                "deleted": false,
            }))),
        )
        .unwrap();
        let (rec_sf, keys) = wrap_key_recording_state(msg_sf);
        let err = pop_rbac
            .validate_commit("agent:lead", std::slice::from_ref(&dana_lead_op), &json!({}), &Some(rec_sf))
            .await
            .expect_err(&format!("invalid msg.owner {bad_owner:?} must fail"));
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{bad_owner:?}: {err}");
        let pk_reads: Vec<String> = keys
            .lock()
            .unwrap()
            .iter()
            .filter(|k| k.starts_with("table:store_members?pk="))
            .cloned()
            .collect();
        assert!(
            pk_reads.is_empty(),
            "invalid msg.owner {bad_owner:?} must issue 0 table point reads, got {pk_reads:?}"
        );
    }

    // Valid distinct msg.owner issues the encoded point-lookup read matching pin_store_member_rows.
    let dana_pk_key = "table:store_members?pk=human%3Adana";
    let (rec_sf, keys) = wrap_key_recording_state(Arc::clone(&pop_base_sf));
    pop_rbac
        .validate_commit("agent:lead", std::slice::from_ref(&dana_lead_op), &json!({}), &Some(rec_sf))
        .await
        .expect("valid dana origin succeeds");
    assert!(
        keys.lock().unwrap().iter().any(|k| k == dana_pk_key),
        "expected point-lookup {dana_pk_key}, got {:?}",
        *keys.lock().unwrap()
    );

    // Point-read Err, missing, non-object, malformed, mismatched, corrupt, or demoted rows fail
    // closed even when the initial roster scan listed dana as active Owner and node has role:owner.
    let dana_tagged_sf = override_state_key(
        Arc::clone(&pop_base_sf),
        "node:human:dana".into(),
        Ok(Some(json!({
            "id": "human:dana",
            "tags": ["actor", "human", "role:owner"],
            "body": {},
            "deleted": false,
        }))),
    )
    .unwrap();
    let mk_row_json = |p: &str, r: &str, s: &str| {
        json!({
            "principal": p,
            "external_iss": null,
            "external_sub": null,
            "role": r,
            "status": s,
            "invited_by": null,
            "joined_at_ms": 1,
            "updated_at_ms": 2,
        })
    };
    for (label, resp) in [
        ("err", Err("injected member pk error".into())),
        ("missing", Ok(None)),
        ("array", Ok(Some(json!([])))),
        ("string", Ok(Some(json!("bad")))),
        ("incomplete", Ok(Some(json!({"principal": "human:dana"})))),
        ("mismatched_pk", Ok(Some(mk_row_json("human:alice", "owner", "active")))),
        ("corrupt_role", Ok(Some(mk_row_json("human:dana", "superadmin", "active")))),
        ("corrupt_status", Ok(Some(mk_row_json("human:dana", "owner", "pending")))),
        ("demoted_member", Ok(Some(mk_row_json("human:dana", "member", "active")))),
        ("suspended", Ok(Some(mk_row_json("human:dana", "owner", "suspended")))),
        ("revoked", Ok(Some(mk_row_json("human:dana", "owner", "revoked")))),
    ] {
        let sf = override_state_key(Arc::clone(&dana_tagged_sf), dana_pk_key.into(), resp);
        let err = pop_rbac
            .validate_commit("agent:lead", std::slice::from_ref(&dana_lead_op), &json!({}), &sf)
            .await
            .expect_err(&format!("dana point-read {label} must fail closed"));
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{label}: {err}");
    }

    // Hooked Store records Precondition::TableVersion for msg.owner via BeforeStateRecorder.
    let ov = Arc::new(NodeOverrideBackend::new(Arc::new(MemoryBackend::new())));
    let hooked = Store::from_backend(Arc::clone(&ov) as Arc<dyn StoreBackend>)
        .ensure_hooks("mem-protected-roots-pin")
        .unwrap();
    ensure_store_members_table(&hooked).unwrap();
    hooked
        .backend()
        .commit(
            &[],
            &[
                CommitOp::table_put(
                    STORE_PRINCIPAL,
                    &StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, 1),
                    false,
                )
                .unwrap(),
                CommitOp::table_put(
                    STORE_PRINCIPAL,
                    &StoreMember::new("human:dana", StoreMemberRole::Owner, StoreMemberStatus::Active, 1),
                    false,
                )
                .unwrap(),
            ],
        )
        .unwrap();
    seed_protected_roots_ownership_store(&hooked, false);
    seed_origin_and_task(&hooked, "msg-dana", "human:dana", "task-dana");
    hooked
        .mutate_hook_context(|hctx| Plugin::register(&pop_rbac, hctx))
        .unwrap();
    hooked
        .commit_as(&Caller::new("agent:lead"), &[], std::slice::from_ref(&dana_lead_op))
        .expect("hooked lead grant on dana origin succeeds");
    let pre = ov.last_preconditions();
    assert!(
        pre.contains(&Precondition::TableVersion {
            table: STORE_MEMBERS_TABLE.into(),
            pk: SqlVal::Text("human:dana".into()),
            expected: 1,
        }),
        "expected TableVersion CAS pin on human:dana, got {pre:?}"
    );
    assert!(
        pre.contains(&Precondition::NodeVersion {
            id: "human:dana".into(),
            expected: 0,
        }),
        "expected NodeVersion CAS pin on human:dana, got {pre:?}"
    );

    // Same-commit store_members Table{Put,Patch,Delete} touching msg.owner is rejected; touching
    // an unrelated member remains allowed.
    let carol_grant_op = put_approvals_grants_op(json!([approval_grant_json(
        "task-carol",
        "msg-carol",
        &["imp"],
        "human:alice",
    )]));
    let carol_keep = StoreMember::new("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active, 2);
    let carol_demote =
        StoreMember::new("human:carol", StoreMemberRole::Member, StoreMemberStatus::Active, 2);
    let mut carol_upper_tbl = CommitOp::table_put("human:alice", &carol_keep, false).unwrap();
    if let CommitOp::TablePut { ref mut table, .. } = carol_upper_tbl {
        *table = "STORE_MEMBERS".into();
    }
    for (label, mem_op) in [
        ("put_keep", CommitOp::table_put("human:alice", &carol_keep, false).unwrap()),
        ("put_demote", CommitOp::table_put("human:alice", &carol_demote, false).unwrap()),
        ("put_upper_table", carol_upper_tbl),
        (
            "patch",
            CommitOp::TablePatch {
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text("human:carol".into()),
                fields: BTreeMap::from([("updated_at_ms".into(), SqlVal::Int(3))]),
                actor: "human:alice".into(),
                silent: false,
            },
        ),
        (
            "delete",
            CommitOp::TableDelete {
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text("human:carol".into()),
                actor: "human:alice".into(),
                silent: false,
            },
        ),
    ] {
        let err = pop_rbac
            .validate_commit("human:alice", &[carol_grant_op.clone(), mem_op], &json!({}), &pop_sf)
            .await
            .expect_err(&format!("same-commit store_members {label} must fail"));
        assert!(
            err.starts_with(PERMISSION_DENIED_PREFIX)
                && err.contains(POLICY_ID)
                && err.contains("human:carol"),
            "{label}: {err}"
        );
    }
    let unrelated_bob =
        StoreMember::new("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active, 2);
    pop_rbac
        .validate_commit(
            "human:alice",
            &[
                carol_grant_op,
                CommitOp::table_put("human:alice", &unrelated_bob, false).unwrap(),
            ],
            &json!({}),
            &pop_sf,
        )
        .await
        .expect("same-commit store_members write for unrelated member stays allowed");

    // Same-commit node:{msg_owner} mutation is rejected across all node-mutating ops.
    let dana_owner_op = put_approvals_grants_op(json!([approval_grant_json(
        "task-dana",
        "msg-dana",
        &["core"],
        "human:alice",
    )]));
    for (label, node_op) in [
        (
            "put",
            CommitOp::PutNode {
                id: Some("human:dana".into()),
                tags: vec!["actor".into(), "human".into()],
                owner: "human:alice".into(),
                body: json!({}),
            },
        ),
        (
            "patch",
            CommitOp::PatchNode {
                id: "human:dana".into(),
                patch: json!({"note": "x"}),
                actor: "human:alice".into(),
            },
        ),
        (
            "delete",
            CommitOp::DeleteNode {
                id: "human:dana".into(),
                actor: "human:alice".into(),
            },
        ),
        (
            "add_tags",
            CommitOp::AddTags {
                id: "human:dana".into(),
                tags: vec!["status:suspended".into()],
                actor: "human:alice".into(),
            },
        ),
        (
            "remove_tags",
            CommitOp::RemoveTags {
                id: "human:dana".into(),
                tags: vec!["role:owner".into()],
                actor: "human:alice".into(),
            },
        ),
    ] {
        let err = pop_rbac
            .validate_commit("human:alice", &[dana_owner_op.clone(), node_op], &json!({}), &pop_sf)
            .await
            .expect_err(&format!("same-commit node {label} on msg.owner must fail"));
        assert!(
            err.starts_with(PERMISSION_DENIED_PREFIX)
                && err.contains(POLICY_ID)
                && err.contains("human:dana"),
            "{label}: {err}"
        );
    }

    // (b) Static MultiUser (!has_members, tenancy = Some(MultiUser)), even if human:owner is
    // listed in static owners.
    let static_store = in_memory_store();
    seed_protected_roots_ownership_store(&static_store, false);
    for tagged in ["human:carol", "human:bob", "human:dave", "human:unlisted", "human:owner", "human:OWNER"] {
        seed_actor(&static_store, tagged, &["actor", "human", "role:owner", "role:admin"]);
    }
    let static_cases = [
        ("alice", "human:alice", true, true),
        ("carol", "human:carol", true, false),
        ("bob", "human:bob", false, false),
        ("dave", "human:dave", false, false),
        ("unlisted", "human:unlisted", false, false),
        ("def-lo", "human:owner", false, false),
        ("def-hi", "human:OWNER", false, false),
    ];
    for (slug, owner, _, _) in static_cases {
        seed_origin_and_task(&static_store, &format!("msg-{slug}"), owner, &format!("task-{slug}"));
    }
    let static_rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::multi_user(
            ["human:alice", "human:owner"],
            BTreeMap::from([
                ("human:carol".into(), PrincipalRole::Admin),
                ("human:bob".into(), PrincipalRole::Member),
                ("human:dave".into(), PrincipalRole::Guest),
            ]),
        )),
        ..RbacConfig::default()
    });
    let (static_sf, static_keys) =
        wrap_key_recording_state(static_store.scoped_state_fn(STORE_PRINCIPAL));
    let static_sf_opt = Some(static_sf);
    for (slug, owner, allow_imp, allow_core) in static_cases {
        let (mid, tid) = (format!("msg-{slug}"), format!("task-{slug}"));
        for (caller, roots, want_ok) in [
            ("agent:lead", &["imp"][..], allow_imp),
            ("human:alice", &["imp"][..], allow_imp),
            ("human:alice", &["core"][..], allow_core),
            ("human:alice", &["imp", "core"][..], allow_core),
        ] {
            let op = put_approvals_grants_op(json!([approval_grant_json(&tid, &mid, roots, caller)]));
            let res = static_rbac
                .validate_commit(caller, &[op], &json!({}), &static_sf_opt)
                .await;
            if want_ok {
                res.unwrap_or_else(|e| panic!("static {caller} {roots:?} owner={owner}: {e}"));
            } else {
                let err = res.expect_err(&format!("static {caller} {roots:?} owner={owner}"));
                assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
            }
        }
    }
    assert!(
        !static_keys
            .lock()
            .unwrap()
            .iter()
            .any(|k| k.starts_with("table:store_members?pk=")),
        "static MultiUser without store_members must issue 0 point reads"
    );

    // (c) store:meta-only MultiUser (!has_members): tenancy None strictly requires live
    // node:{msg_owner} with role:owner (never role:admin); a stale SingleUser config is overridden
    // to empty MultiUser (matching resolve_store_trusted_context), denying all origin owners until
    // store_members is bootstrapped while still letting a live role:owner human act as caller.
    for (label, tenancy, tag_alice, allow_role_owner_origin) in [
        ("meta_none", None, true, true),
        ("meta_single_user", Some(TenancyMode::single_user("human:alice")), false, false),
    ] {
        // Seed legacy human:owner-owned messages before enabling store:meta multi-user
        // (matching a store promoted from SingleUser to MultiUser).
        let ms = in_memory_store();
        seed_protected_roots_ownership_store(&ms, tag_alice);
        seed_actor(&ms, "human:dana", &["actor", "human", "role:owner"]);
        seed_actor(&ms, "human:carol", &["actor", "human", "role:admin"]);
        seed_actor(&ms, "human:bob", &["actor", "human", "role:member"]);
        seed_actor(&ms, "human:dave", &["actor", "human", "role:guest"]);
        seed_actor(&ms, "human:untagged", &["actor", "human"]);
        seed_actor(&ms, "human:deleted-owner", &["actor", "human", "role:owner"]);
        ms.backend()
            .commit(
                &[],
                &[CommitOp::DeleteNode {
                    id: "human:deleted-owner".into(),
                    actor: STORE_PRINCIPAL.into(),
                }],
            )
            .unwrap();
        seed_actor(&ms, "human:owner", &["actor", "human", "role:owner"]);
        seed_actor(&ms, "human:OWNER", &["actor", "human", "role:owner"]);

        let cases = [
            ("alice", "human:alice", tag_alice && allow_role_owner_origin),
            ("dana", "human:dana", allow_role_owner_origin),
            ("carol", "human:carol", false),
            ("bob", "human:bob", false),
            ("dave", "human:dave", false),
            ("untagged", "human:untagged", false),
            ("absent", "human:absent", false),
            ("deleted", "human:deleted-owner", false),
            ("def-lo", "human:owner", false),
            ("def-hi", "human:OWNER", false),
        ];
        for (slug, owner, _) in cases {
            seed_origin_and_task(&ms, &format!("msg-{slug}"), owner, &format!("task-{slug}"));
        }
        ms.set_multi_user(true).unwrap();
        let rbac = Rbac::new(RbacConfig {
            enabled: true,
            tenancy,
            ..RbacConfig::default()
        });
        let (sf, keys) = wrap_key_recording_state(ms.scoped_state_fn(STORE_PRINCIPAL));
        let sf_opt = Some(sf);
        for (slug, owner, want_ok) in cases {
            let (mid, tid) = (format!("msg-{slug}"), format!("task-{slug}"));
            let mut callers = vec![
                ("agent:lead", &["imp"][..]),
                ("human:alice", &["imp"][..]),
                ("human:alice", &["core"][..]),
                ("human:alice", &["imp", "core"][..]),
            ];
            if !allow_role_owner_origin {
                callers.extend([
                    ("human:dana", &["imp"][..]),
                    ("human:dana", &["core"][..]),
                    ("human:dana", &["imp", "core"][..]),
                ]);
            }
            for (caller, roots) in callers {
                let op =
                    put_approvals_grants_op(json!([approval_grant_json(&tid, &mid, roots, caller)]));
                let res = rbac.validate_commit(caller, &[op], &json!({}), &sf_opt).await;
                if want_ok {
                    res.unwrap_or_else(|e| panic!("{label} {caller} {roots:?} owner={owner}: {e}"));
                } else {
                    let err = res.expect_err(&format!("{label} {caller} {roots:?} owner={owner}"));
                    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
                }
            }
        }
        assert!(
            !keys
                .lock()
                .unwrap()
                .iter()
                .any(|k| k.starts_with("table:store_members?pk=")),
            "{label} must issue 0 store_members point reads"
        );

        // Same-commit store_members bootstrap touching msg.owner is also rejected.
        let boot_caller = if allow_role_owner_origin { "human:alice" } else { "human:dana" };
        let boot_err = rbac
            .validate_commit(
                boot_caller,
                &[
                    put_approvals_grants_op(json!([approval_grant_json(
                        "task-dana",
                        "msg-dana",
                        &["core"],
                        boot_caller,
                    )])),
                    CommitOp::table_put(
                        boot_caller,
                        &StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, 1),
                        false,
                    )
                    .unwrap(),
                    CommitOp::table_put(
                        boot_caller,
                        &StoreMember::new("human:dana", StoreMemberRole::Member, StoreMemberStatus::Active, 1),
                        false,
                    )
                    .unwrap(),
                ],
                &json!({}),
                &sf_opt,
            )
            .await
            .expect_err(&format!("{label} same-commit bootstrap touching msg.owner must fail"));
        assert!(
            boot_err.starts_with(PERMISSION_DENIED_PREFIX)
                && boot_err.contains("same commit")
                && boot_err.contains("human:dana"),
            "{label}: {boot_err}"
        );
    }
}

#[tokio::test]
async fn rbac_protected_root_approvals_origin_owner_single_user_revocation_and_retention() {
    use impromptu_services::rbac::PROTECTED_ROOT_APPROVALS_NODE_ID as POLICY_ID;
    use impromptu_services::{
        ensure_store_members_table, Rbac, RbacConfig, StoreMember, StoreMemberRole,
        StoreMemberStatus,
    };
    use impromptu_store::{in_memory_store, CommitOp, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL};
    use std::sync::Arc;

    const RAW_REVOCATION_TAGS: &[&str] = &[
        "status:suspended",
        " STATUS:SUSPENDED ",
        "role:revoked",
        "ROLE:REVOKED",
        "rbac:denied",
        " Rbac:Denied ",
        "disabled",
        " DISABLED ",
    ];

    // SingleUser parity: absent human:owner and absent/live untagged human:dana succeed with 0
    // store_members point reads and 0 edge reads.
    for (mode, tenancy, tag_alice) in [
        ("single_user", Some(TenancyMode::single_user("human:alice")), false),
        ("tenancy_none", None, true),
    ] {
        let su = in_memory_store();
        seed_protected_roots_ownership_store(&su, tag_alice);
        seed_origin_and_task(&su, "msg-owner", "human:owner", "task-owner");
        seed_origin_and_task(&su, "msg-dana", "human:dana", "task-dana");
        let rbac = Rbac::new(RbacConfig {
            enabled: true,
            tenancy,
            ..RbacConfig::default()
        });
        let (rec_sf, keys) = wrap_key_recording_state(su.scoped_state_fn(STORE_PRINCIPAL));
        let sf_opt = Some(rec_sf);
        for (mid, tid) in [("msg-owner", "task-owner"), ("msg-dana", "task-dana")] {
            for (caller, roots) in [
                ("agent:lead", &["imp"][..]),
                ("human:alice", &["core"][..]),
                ("human:alice", &["imp", "core"][..]),
            ] {
                let op =
                    put_approvals_grants_op(json!([approval_grant_json(tid, mid, roots, caller)]));
                rbac.validate_commit(caller, &[op], &json!({}), &sf_opt)
                    .await
                    .unwrap_or_else(|e| panic!("{mode} absent {mid} {caller} {roots:?}: {e}"));
            }
        }
        su.backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("human:dana".into()),
                    tags: vec!["actor".into(), "human".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                }],
            )
            .unwrap();
        let live_op = put_approvals_grants_op(json!([approval_grant_json(
            "task-dana",
            "msg-dana",
            &["imp", "core"],
            "human:alice",
        )]));
        rbac.validate_commit("human:alice", std::slice::from_ref(&live_op), &json!({}), &sf_opt)
            .await
            .unwrap_or_else(|e| panic!("{mode} live untagged dana: {e}"));
        let recorded = keys.lock().unwrap().clone();
        assert!(
            !recorded
                .iter()
                .any(|k| k.starts_with("table:store_members?pk=") || k.starts_with("edges")),
            "{mode} unexpected point/edge reads: {recorded:?}"
        );

        // Same-commit mutation of node:{msg_owner} is also rejected on SingleUser.
        let mut_err = rbac
            .validate_commit(
                "human:alice",
                &[
                    live_op,
                    CommitOp::AddTags {
                        id: "human:dana".into(),
                        tags: vec!["disabled".into()],
                        actor: "human:alice".into(),
                    },
                ],
                &json!({}),
                &sf_opt,
            )
            .await
            .expect_err(&format!("{mode} same-commit node:human:dana mutation must fail"));
        assert!(
            mut_err.starts_with(PERMISSION_DENIED_PREFIX) && mut_err.contains("human:dana"),
            "{mode}: {mut_err}"
        );
    }

    // Deleted tombstone, non-object payload, 4-tag revocation (trimmed ASCII case-insensitive),
    // and StateFn Err on node:{msg_owner} fail closed in both SingleUser and MultiUser.
    let mut all_modes = Vec::new();
    for (mode, mut rbac, store, _) in protected_roots_multi_user_modes() {
        if mode == "static_multi_user" {
            rbac = Rbac::new(RbacConfig {
                enabled: true,
                tenancy: Some(TenancyMode::multi_user(
                    ["human:alice", "human:dana"],
                    BTreeMap::new(),
                )),
                ..RbacConfig::default()
            });
        } else if mode == "populated_store_members" {
            let dana = StoreMember::new(
                "human:dana",
                StoreMemberRole::Owner,
                StoreMemberStatus::Active,
                1,
            );
            store
                .backend()
                .commit(&[], &[CommitOp::table_put(STORE_PRINCIPAL, &dana, false).unwrap()])
                .unwrap();
        }
        all_modes.push((mode, rbac, store));
    }
    let su = in_memory_store();
    seed_protected_roots_ownership_store(&su, false);
    all_modes.push((
        "single_user",
        Rbac::new(RbacConfig {
            enabled: true,
            tenancy: Some(TenancyMode::single_user("human:alice")),
            ..RbacConfig::default()
        }),
        su,
    ));

    for (mode, rbac, store) in all_modes {
        seed_origin_and_task(&store, "msg-dana", "human:dana", "task-dana");
        store
            .backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("human:dana".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                }],
            )
            .unwrap();
        let base_sf = store.scoped_state_fn(STORE_PRINCIPAL);
        let mut bad_nodes: Vec<(String, Result<Option<serde_json::Value>, String>)> = vec![
            (
                "deleted".into(),
                Ok(Some(json!({
                    "id": "human:dana",
                    "tags": ["actor", "human", "role:owner"],
                    "body": {},
                    "deleted": true,
                }))),
            ),
            ("non_object".into(), Ok(Some(json!("not-a-node")))),
            ("read_err".into(), Err("injected actor node error".into())),
        ];
        for &tag in RAW_REVOCATION_TAGS {
            bad_nodes.push((
                format!("tag={tag:?}"),
                Ok(Some(json!({
                    "id": "human:dana",
                    "tags": ["actor", "human", "role:owner", tag],
                    "body": {},
                    "deleted": false,
                }))),
            ));
        }
        for (label, resp) in bad_nodes {
            let sf = override_state_key(Arc::clone(&base_sf), "node:human:dana".into(), resp);
            for (caller, roots) in [
                ("agent:lead", &["imp"][..]),
                ("human:alice", &["core"][..]),
            ] {
                let op = put_approvals_grants_op(json!([approval_grant_json(
                    "task-dana",
                    "msg-dana",
                    roots,
                    caller,
                )]));
                let err = rbac
                    .validate_commit(caller, &[op], &json!({}), &sf)
                    .await
                    .expect_err(&format!("{mode} {label} {caller} {roots:?} must fail"));
                assert!(
                    err.starts_with(PERMISSION_DENIED_PREFIX),
                    "{mode} {label} {caller}: {err}"
                );
            }
        }
    }

    // Existing unchanged grants whose msg.owner is later demoted/revoked can still be preserved
    // verbatim or pruned on write, while editing them is rejected.
    for populated in [false, true] {
        let st = in_memory_store();
        if populated {
            ensure_store_members_table(&st).unwrap();
            let alice = StoreMember::new(
                "human:alice",
                StoreMemberRole::Owner,
                StoreMemberStatus::Active,
                1,
            );
            let dana_demoted = StoreMember::new(
                "human:dana",
                StoreMemberRole::Member,
                StoreMemberStatus::Revoked,
                2,
            );
            st.backend()
                .commit(
                    &[],
                    &[
                        CommitOp::table_put(STORE_PRINCIPAL, &alice, false).unwrap(),
                        CommitOp::table_put(STORE_PRINCIPAL, &dana_demoted, false).unwrap(),
                    ],
                )
                .unwrap();
        }
        seed_protected_roots_ownership_store(&st, !populated);
        seed_origin_and_task(&st, "msg-dana", "human:dana", "task-dana-imp");
        let g_imp = approval_grant_json("task-dana-imp", "msg-dana", &["imp"], "agent:lead");
        let g_core = approval_grant_json("task-dana-core", "msg-dana", &["core"], "human:alice");
        st.backend()
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("task-dana-core".into()),
                        tags: vec!["task".into(), "status:approved".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({"title": "dc", "origin_message_id": "msg-dana"}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:dana".into()),
                        tags: vec!["actor".into(), "human".into(), "status:suspended".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some(POLICY_ID.into()),
                        tags: vec!["kind:policy".into()],
                        owner: "human:alice".into(),
                        body: json!({"schema_version": 1, "grants": [g_imp.clone(), g_core.clone()]}),
                    },
                ],
            )
            .unwrap();
        let rbac = Rbac::new(RbacConfig::default());
        let sf = Some(st.scoped_state_fn(STORE_PRINCIPAL));
        let g_new = approval_grant_json("task-1", "msg-1", &["imp"], "agent:lead");

        // Preserve verbatim while appending a valid new grant (PutNode and PatchNode).
        let keep_all = json!([g_imp.clone(), g_core.clone(), g_new]);
        for op in [
            put_approvals_grants_op(keep_all.clone()),
            patch_approvals_grants_op("agent:lead", keep_all),
        ] {
            rbac.validate_commit("agent:lead", &[op], &json!({}), &sf)
                .await
                .unwrap_or_else(|e| panic!("pop={populated} verbatim retention failed: {e}"));
        }

        // Editing an existing grant whose msg.owner is now revoked/demoted fails closed.
        let mut g_imp_edited = g_imp.clone();
        g_imp_edited["reason"] = json!("updated");
        let edit_err = rbac
            .validate_commit(
                "agent:lead",
                &[put_approvals_grants_op(json!([g_imp_edited, g_core.clone()]))],
                &json!({}),
                &sf,
            )
            .await
            .expect_err(&format!("pop={populated} editing revoked-origin grant must fail"));
        assert!(edit_err.starts_with(PERMISSION_DENIED_PREFIX), "{edit_err}");

        // Lead may prune the imp grant (keeping core verbatim) but not core; Owner may prune both.
        rbac.validate_commit(
            "agent:lead",
            &[put_approvals_grants_op(json!([g_core.clone()]))],
            &json!({}),
            &sf,
        )
        .await
        .unwrap_or_else(|e| panic!("pop={populated} lead prune imp failed: {e}"));
        assert!(rbac
            .validate_commit("agent:lead", &[put_approvals_grants_op(json!([g_imp]))], &json!({}), &sf)
            .await
            .is_err());
        rbac.validate_commit("human:alice", &[put_approvals_grants_op(json!([]))], &json!({}), &sf)
            .await
            .unwrap_or_else(|e| panic!("pop={populated} owner prune all failed: {e}"));
    }
}

#[tokio::test]
async fn rbac_owner_commit_rejects_mismatched_or_malformed_initiator() {
    use impromptu_services::{Rbac, RbacConfig, StoreMember, StoreMemberRole, StoreMemberStatus};
    use impromptu_store::{
        in_memory_store, CommitOp, SqlVal, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
    };

    let mut modes: Vec<(&str, Rbac, impromptu_store::Store, bool)> =
        protected_roots_multi_user_modes()
            .into_iter()
            .map(|(label, rbac, store, _)| (label, rbac, store, true))
            .collect();

    // Dual-listed Owner + bare Admin proves a downgraded Owner cannot fall through to is_human_admin.
    let dual_store = in_memory_store();
    seed_protected_roots_ownership_store(&dual_store, false);
    let dual_rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::multi_user(
            ["human:alice"],
            BTreeMap::from([
                ("alice".into(), PrincipalRole::Admin),
                ("human:carol".into(), PrincipalRole::Admin),
                ("human:bob".into(), PrincipalRole::Member),
            ]),
        )),
        ..RbacConfig::default()
    });
    modes.push(("static_dual_owner_admin", dual_rbac, dual_store, true));

    for (label, tenancy, tag_alice) in [
        ("single_user", Some(TenancyMode::single_user("human:alice")), false),
        ("tenancy_none", None, true),
    ] {
        let store = in_memory_store();
        seed_protected_roots_ownership_store(&store, tag_alice);
        let rbac = Rbac::new(RbacConfig {
            enabled: true,
            tenancy,
            ..RbacConfig::default()
        });
        modes.push((label, rbac, store, false));
    }

    let bad_inits = [
        json!("human:bob"),
        json!("human:carol"),
        json!(""),
        json!("   "),
        json!(123),
        json!(true),
        json!(false),
        json!([]),
        json!({}),
    ];
    let ok_metas = [
        serde_json::Value::Null,
        json!({}),
        json!({"initiating_principal": null}),
        json!({"initiating_principal": "human:alice"}),
        json!({"initiating_principal": "alice"}),
        json!({"initiating_principal": "human:alice", "provenance": "directive"}),
    ];

    let frank_owner =
        StoreMember::new("human:frank", StoreMemberRole::Owner, StoreMemberStatus::Active, 2);
    let frank_member =
        StoreMember::new("human:frank", StoreMemberRole::Member, StoreMemberStatus::Active, 2);
    let mut acl = ChannelAcl::new(
        "ops",
        vec![PrincipalRole::Member],
        vec![PrincipalRole::Member],
        vec![],
        vec![],
        false,
    );
    acl.updated_by = "human:alice".into();

    for (mode, rbac, store, is_mu) in modes {
        let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));
        let mut ops = vec![
            (
                "store_members_owner",
                CommitOp::table_put("human:alice", &frank_owner, false).unwrap(),
            ),
            (
                "dispatch_pause",
                CommitOp::PutNode {
                    id: Some("policy:swarm.task_dispatch.pause".into()),
                    tags: vec!["kind:policy".into()],
                    owner: "human:alice".into(),
                    body: json!({"paused": true}),
                },
            ),
            (
                "owner_policy",
                CommitOp::PutNode {
                    id: Some("policy:custom.owner".into()),
                    tags: vec!["kind:policy".into()],
                    owner: "human:alice".into(),
                    body: json!({"v": 1}),
                },
            ),
            (
                "other_human",
                CommitOp::PutNode {
                    id: Some("human:bob".into()),
                    tags: vec!["actor".into(), "human".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                },
            ),
            (
                "owner_event",
                CommitOp::EmitEvent {
                    kind: "policy.auto_mode".into(),
                    actor: "human:alice".into(),
                    target: "policy:auto_mode".into(),
                    payload: json!({}),
                },
            ),
            (
                "channel_acl",
                CommitOp::table_put("human:alice", &acl, false).unwrap(),
            ),
        ];
        if mode == "populated_store_members" {
            ops.push((
                "store_members_member",
                CommitOp::table_put("human:alice", &frank_member, false).unwrap(),
            ));
        }
        if is_mu {
            ops.push((
                "owner_only_visibility",
                CommitOp::PutNode {
                    id: Some("note-owner-secret".into()),
                    tags: vec!["note".into(), "visibility:owner_only".into()],
                    owner: "human:alice".into(),
                    body: json!({"body": "private"}),
                },
            ));
            ops.push((
                "team_table",
                CommitOp::TablePut {
                    table: "quota_profiles".into(),
                    pk: SqlVal::Text("default".into()),
                    values: BTreeMap::new(),
                    actor: "human:alice".into(),
                    silent: false,
                },
            ));
        }

        for bad in &bad_inits {
            for meta in [
                json!({"initiating_principal": bad}),
                json!({"initiating_principal": bad, "provenance": "directive"}),
            ] {
                for (op_label, op) in &ops {
                    let err = rbac
                        .validate_commit("human:alice", std::slice::from_ref(op), &meta, &sf)
                        .await
                        .expect_err(&format!("{mode} {op_label} meta={meta} must fail"));
                    assert!(
                        err.starts_with(PERMISSION_DENIED_PREFIX),
                        "{mode} {op_label} meta={meta}: {err}"
                    );
                }
            }
        }

        for ok_meta in &ok_metas {
            for (op_label, op) in &ops {
                rbac.validate_commit("human:alice", std::slice::from_ref(op), ok_meta, &sf)
                    .await
                    .unwrap_or_else(|e| panic!("{mode} {op_label} meta={ok_meta}: {e}"));
            }
        }
    }
}

#[tokio::test]
async fn rbac_guest_commit_rejects_mismatched_or_malformed_initiator() {
    use impromptu_services::{
        ensure_channel_acl_table, ensure_store_members_table, Rbac, RbacConfig, StoreMember,
        StoreMemberRole, StoreMemberStatus,
    };
    use impromptu_store::{in_memory_store, CommitOp, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL};

    for populated in [false, true] {
        let store = in_memory_store().with_multi_user(true).unwrap();
        ensure_channel_acl_table(&store).unwrap();
        let mut intake = ChannelAcl::new(
            "intake",
            vec![PrincipalRole::Guest],
            vec![PrincipalRole::Guest],
            vec![],
            vec![],
            false,
        );
        intake.updated_by = "human:alice".into();
        let mut seed = vec![CommitOp::table_put(STORE_PRINCIPAL, &intake, false).unwrap()];
        let tenancy = if populated {
            ensure_store_members_table(&store).unwrap();
            for (p, role) in [
                ("human:alice", StoreMemberRole::Owner),
                ("human:dave", StoreMemberRole::Guest),
            ] {
                let row = StoreMember::new(p, role, StoreMemberStatus::Active, 1);
                seed.push(CommitOp::table_put(STORE_PRINCIPAL, &row, false).unwrap());
            }
            None
        } else {
            Some(TenancyMode::multi_user(
                ["human:alice"],
                BTreeMap::from([("human:dave".into(), PrincipalRole::Guest)]),
            ))
        };
        store.backend().commit(&[], &seed).unwrap();

        let rbac = Rbac::new(RbacConfig {
            enabled: true,
            enforce_channel_acls: true,
            tenancy,
            ..RbacConfig::default()
        });
        let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));
        let msg_op = CommitOp::PutNode {
            id: Some("msg-guest-intake".into()),
            tags: vec!["message".into(), "channel:intake".into()],
            owner: "human:dave".into(),
            body: json!({"body": "hello", "channel": "intake"}),
        };

        for bad in [
            json!(123),
            json!(true),
            json!(false),
            json!([]),
            json!({}),
            json!("human:alice"),
            json!("human:bob"),
            json!("agent:dave"),
            json!(""),
            json!("   "),
        ] {
            let meta = json!({"initiating_principal": bad});
            let err = rbac
                .validate_commit("human:dave", std::slice::from_ref(&msg_op), &meta, &sf)
                .await
                .expect_err(&format!("populated={populated} guest init={bad} must fail"));
            assert!(
                err.starts_with(PERMISSION_DENIED_PREFIX),
                "populated={populated} guest init={bad}: {err}"
            );
        }

        for ok_meta in [
            serde_json::Value::Null,
            json!({}),
            json!({"initiating_principal": null}),
            json!({"initiating_principal": "human:dave"}),
            json!({"initiating_principal": "dave"}),
        ] {
            rbac.validate_commit("human:dave", std::slice::from_ref(&msg_op), &ok_meta, &sf)
                .await
                .unwrap_or_else(|e| panic!("populated={populated} guest meta={ok_meta}: {e}"));
        }
    }
}

#[tokio::test]
async fn rbac_stray_default_human_excluded_from_last_owner_and_live_mutation_actor() {
    use impromptu_services::{
        ensure_store_members_table, list_store_members, remove_store_member, upsert_store_member,
        Rbac, RbacConfig, StoreMember, StoreMemberRole, StoreMemberStatus, STORE_MEMBERS_TABLE,
    };
    use impromptu_store::{
        in_memory_store, Caller, CommitOp, SqlVal, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
    };

    assert!(
        StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, 1)
            .is_active_owner()
    );
    for raw in [
        "human:owner",
        "human:OWNER",
        "HUMAN:Owner",
        " human:owner ",
        " human:OWNER ",
    ] {
        let mut m =
            StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
        m.principal = raw.into();
        assert!(!m.is_active_owner(), "{raw:?} must not count as active owner");
    }

    let alice_row =
        StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
    let bob_row =
        StoreMember::new("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active, 2);
    let alice_ctx = TrustedContext::for_turn(
        "human:alice",
        "human:alice",
        None,
        false,
        TenancyMode::multi_user(["human:alice"], BTreeMap::new()),
    );
    let owner_ctxs = |who: &str| {
        [
            TrustedContext::for_turn(who, who, None, false, TenancyMode::single_user(who)),
            TrustedContext::for_turn(
                who,
                who,
                None,
                false,
                TenancyMode::multi_user([who], BTreeMap::new()),
            ),
        ]
    };
    let rbac = Rbac::new(RbacConfig::default());

    for stray in ["human:owner", "human:OWNER", " human:owner "] {
        // Mixed roster: {human:alice (Owner), stray (Owner)}.
        let store = in_memory_store();
        ensure_store_members_table(&store).unwrap();
        store
            .backend()
            .commit(
                &[],
                &[
                    CommitOp::table_put(STORE_PRINCIPAL, &alice_row, false).unwrap(),
                    raw_store_member_put(stray, stray, "owner", "active"),
                ],
            )
            .unwrap();

        let rm_err = remove_store_member(&store, &alice_ctx, "human:alice", None)
            .expect_err(&format!("stray={stray:?} remove sole real owner must fail"));
        assert!(rm_err.contains("final active Owner"), "stray={stray:?}: {rm_err}");

        for (role, status) in [
            (StoreMemberRole::Admin, StoreMemberStatus::Active),
            (StoreMemberRole::Member, StoreMemberStatus::Active),
            (StoreMemberRole::Guest, StoreMemberStatus::Active),
            (StoreMemberRole::Owner, StoreMemberStatus::Suspended),
            (StoreMemberRole::Owner, StoreMemberStatus::Revoked),
        ] {
            let next = StoreMember::new("human:alice", role, status, 2);
            let err = upsert_store_member(&store, &alice_ctx, next, None, 2)
                .expect_err(&format!("stray={stray:?} {role:?}/{status:?} must fail"));
            assert!(err.contains("final active Owner"), "stray={stray:?}: {err}");
        }

        let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));
        for actor in ["human:alice", STORE_PRINCIPAL, "system"] {
            let demote_put = CommitOp::table_put(
                actor,
                &StoreMember::new(
                    "human:alice",
                    StoreMemberRole::Admin,
                    StoreMemberStatus::Active,
                    2,
                ),
                false,
            )
            .unwrap();
            let batch_ops = [
                (
                    "delete",
                    CommitOp::table_delete::<StoreMember>(
                        actor,
                        SqlVal::Text("human:alice".into()),
                        false,
                    ),
                ),
                (
                    "patch_demote",
                    CommitOp::TablePatch {
                        table: STORE_MEMBERS_TABLE.into(),
                        pk: SqlVal::Text("human:alice".into()),
                        fields: BTreeMap::from([("role".into(), SqlVal::Text("member".into()))]),
                        actor: actor.into(),
                        silent: false,
                    },
                ),
                (
                    "patch_suspend",
                    CommitOp::TablePatch {
                        table: STORE_MEMBERS_TABLE.into(),
                        pk: SqlVal::Text("human:alice".into()),
                        fields: BTreeMap::from([(
                            "status".into(),
                            SqlVal::Text("suspended".into()),
                        )]),
                        actor: actor.into(),
                        silent: false,
                    },
                ),
                ("put_demote", demote_put),
            ];
            for (label, op) in batch_ops {
                let err = rbac
                    .validate_commit(actor, &[op], &json!({}), &sf)
                    .await
                    .expect_err(&format!("stray={stray:?} {actor} {label} must fail"));
                assert!(
                    err.contains("final active Owner"),
                    "stray={stray:?} {actor} {label}: {err}"
                );
            }
        }

        for who in ["human:owner", "human:OWNER"] {
            for ctx in owner_ctxs(who) {
                let up_err = upsert_store_member(&store, &ctx, bob_row.clone(), None, 2)
                    .expect_err(&format!("mixed stray={stray:?} {who} upsert must fail"));
                assert!(up_err.contains("requires Owner or Admin"), "{up_err}");
                for target in ["human:alice", "human:bob"] {
                    let del_err = remove_store_member(&store, &ctx, target, None)
                        .expect_err(&format!("mixed stray={stray:?} {who} remove {target}"));
                    assert!(del_err.contains("requires Owner or Admin"), "{del_err}");
                }
            }
        }

        if stray == stray.trim() {
            for actor in ["human:alice", STORE_PRINCIPAL, "system"] {
                let del_stray =
                    CommitOp::table_delete::<StoreMember>(actor, SqlVal::Text(stray.into()), false);
                rbac.validate_commit(actor, &[del_stray], &json!({}), &sf)
                    .await
                    .unwrap_or_else(|e| panic!("mixed stray={stray:?} {actor} delete: {e}"));
            }
            for caller in [Caller::human("alice").unwrap(), Caller::store()] {
                let hooked = in_memory_store();
                ensure_store_members_table(&hooked).unwrap();
                hooked
                    .backend()
                    .commit(
                        &[],
                        &[
                            CommitOp::table_put(STORE_PRINCIPAL, &alice_row, false).unwrap(),
                            raw_store_member_put(stray, stray, "owner", "active"),
                        ],
                    )
                    .unwrap();
                hooked.install_hook_plugin(&rbac).unwrap();
                let del_stray = CommitOp::table_delete::<StoreMember>(
                    &caller.principal,
                    SqlVal::Text(stray.into()),
                    false,
                );
                hooked.commit_as(&caller, &[], &[del_stray]).unwrap();
                let left = list_store_members(&hooked).unwrap();
                assert_eq!(left.len(), 1);
                assert_eq!(left[0].principal, "human:alice");
            }
        }

        // Stray-only roster: {stray (Owner)}.
        let solo = in_memory_store();
        ensure_store_members_table(&solo).unwrap();
        solo.backend()
            .commit(&[], &[raw_store_member_put(stray, stray, "owner", "active")])
            .unwrap();
        for who in ["human:owner", "human:OWNER"] {
            for ctx in owner_ctxs(who) {
                let up_err = upsert_store_member(&solo, &ctx, alice_row.clone(), None, 2)
                    .expect_err(&format!("solo stray={stray:?} {who} upsert must fail"));
                assert!(up_err.contains("requires Owner or Admin"), "{up_err}");
                let rm_alice = remove_store_member(&solo, &ctx, "human:alice", None)
                    .expect_err(&format!("solo stray={stray:?} {who} remove alice must fail"));
                assert!(rm_alice.contains("requires Owner or Admin"), "{rm_alice}");
                let rm_self = remove_store_member(&solo, &ctx, "human:owner", None)
                    .expect_err(&format!("solo stray={stray:?} {who} remove self must fail"));
                assert!(rm_self.starts_with(PERMISSION_DENIED_PREFIX), "{rm_self}");
            }
        }

        let solo_sf = Some(solo.scoped_state_fn(STORE_PRINCIPAL));
        for sys in [STORE_PRINCIPAL, "system"] {
            let seed_alice = CommitOp::table_put(sys, &alice_row, false).unwrap();
            rbac.validate_commit(sys, &[seed_alice], &json!({}), &solo_sf)
                .await
                .unwrap_or_else(|e| panic!("solo stray={stray:?} {sys} seed alice: {e}"));
        }
        if stray == stray.trim() {
            for sys in [STORE_PRINCIPAL, "system"] {
                let del_stray =
                    CommitOp::table_delete::<StoreMember>(sys, SqlVal::Text(stray.into()), false);
                rbac.validate_commit(sys, &[del_stray], &json!({}), &solo_sf)
                    .await
                    .unwrap_or_else(|e| panic!("solo stray={stray:?} {sys} delete stray: {e}"));
            }
            let hooked_del = in_memory_store();
            ensure_store_members_table(&hooked_del).unwrap();
            hooked_del
                .backend()
                .commit(&[], &[raw_store_member_put(stray, stray, "owner", "active")])
                .unwrap();
            hooked_del.install_hook_plugin(&rbac).unwrap();
            hooked_del
                .commit_as(
                    &Caller::store(),
                    &[],
                    &[CommitOp::table_delete::<StoreMember>(
                        STORE_PRINCIPAL,
                        SqlVal::Text(stray.into()),
                        false,
                    )],
                )
                .unwrap();
            assert!(list_store_members(&hooked_del).unwrap().is_empty());

            solo.install_hook_plugin(&rbac).unwrap();
            solo.commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::table_put(STORE_PRINCIPAL, &alice_row, false).unwrap()],
            )
            .unwrap();
            assert!(list_store_members(&solo)
                .unwrap()
                .iter()
                .any(|m| m.principal == "human:alice" && m.is_active_owner()));
        }
    }

    // Stray default-human Admin row is also denied in live_mutation_actor.
    for who in ["human:owner", "human:OWNER"] {
        let store = in_memory_store();
        ensure_store_members_table(&store).unwrap();
        store
            .backend()
            .commit(
                &[],
                &[
                    CommitOp::table_put(STORE_PRINCIPAL, &alice_row, false).unwrap(),
                    CommitOp::table_put(STORE_PRINCIPAL, &bob_row, false).unwrap(),
                    raw_store_member_put(who, who, "admin", "active"),
                ],
            )
            .unwrap();
        let admin_ctx = TrustedContext::for_turn(
            who,
            who,
            None,
            false,
            TenancyMode::multi_user(
                ["human:alice"],
                BTreeMap::from([(who.into(), PrincipalRole::Admin)]),
            ),
        );
        let eve = StoreMember::new("human:eve", StoreMemberRole::Member, StoreMemberStatus::Active, 3);
        let up_err = upsert_store_member(&store, &admin_ctx, eve, None, 3).unwrap_err();
        assert!(up_err.contains("requires Owner or Admin"), "{who}: {up_err}");
        let rm_err = remove_store_member(&store, &admin_ctx, "human:bob", None).unwrap_err();
        assert!(rm_err.contains("requires Owner or Admin"), "{who}: {rm_err}");
    }
}

#[test]
fn rbac_store_member_mutations_reject_mismatched_ctx_and_revoked_caller_before_ddl() {
    use impromptu_services::{
        remove_store_member, upsert_store_member, StoreMember, StoreMemberRole, StoreMemberStatus,
        STORE_MEMBERS_TABLE,
    };
    use impromptu_store::{
        in_memory_store, Node, Store, StoreBackend, StoreRead, StoreReadResult, StoreRecord,
        TableQuery, TableSpec, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
    };
    use std::sync::Arc;

    let mk_node = |id: &str, tags: Vec<String>, deleted: bool| {
        StoreReadResult::Node(Some(Node {
            id: id.into(),
            tags,
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted,
        }))
    };
    let assert_no_table = |probe: &NodeOverrideBackend, raw: &Store, ctx_label: &str| {
        assert_eq!(probe.ensure_table_calls(), 0, "{ctx_label}: ensure_table called");
        let absent = raw
            .backend()
            .try_read_table_spec(
                &TableSpec::from(&<StoreMember as StoreRecord>::SCHEMA),
                StoreRead::TableQuery {
                    table: STORE_MEMBERS_TABLE.into(),
                    query: TableQuery::new().limit(1),
                },
            )
            .unwrap();
        assert!(absent.is_none(), "{ctx_label}: store_members table must stay absent");
    };

    let raw = in_memory_store();
    let probe = Arc::new(NodeOverrideBackend::new(Arc::clone(raw.backend())));
    let store = Store::from_backend(Arc::clone(&probe) as Arc<dyn StoreBackend>);
    let alice_row =
        StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
    let bob_row =
        StoreMember::new("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active, 2);

    // Two distinct Owners with acting != initiating must fail before creating store_members.
    let two_owners = TenancyMode::multi_user(
        ["human:alice", "human:dana"],
        BTreeMap::from([("human:carol".into(), PrincipalRole::Admin)]),
    );
    let cross_owner =
        TrustedContext::for_turn("human:alice", "human:dana", None, false, two_owners.clone());
    let up_err = upsert_store_member(&store, &cross_owner, alice_row.clone(), None, 1).unwrap_err();
    assert!(up_err.contains("requires Owner or Admin"), "{up_err}");
    let rm_err = remove_store_member(&store, &cross_owner, "human:bob", None).unwrap_err();
    assert!(rm_err.contains("requires Owner or Admin"), "{rm_err}");
    assert_no_table(&probe, &raw, "cross_owner");

    // Revoked caller (all 4 tags, canonical and raw padded/uppercase) fails before DDL.
    let su_alice = TrustedContext::for_turn(
        "human:alice",
        "human:alice",
        None,
        false,
        TenancyMode::single_user("human:alice"),
    );
    let mu_alice =
        TrustedContext::for_turn("human:alice", "human:alice", None, false, two_owners.clone());
    let mu_carol = TrustedContext::for_turn("human:carol", "human:carol", None, false, two_owners);
    let rev_tags = [
        "status:suspended",
        "role:revoked",
        "rbac:denied",
        "disabled",
        " STATUS:SUSPENDED ",
        " Role:Revoked ",
        " RBAC:DENIED ",
        " DISABLED ",
    ];
    for (label, who, ctx, candidate) in [
        ("su_owner", "human:alice", &su_alice, &alice_row),
        ("mu_owner", "human:alice", &mu_alice, &alice_row),
        ("mu_admin", "human:carol", &mu_carol, &bob_row),
    ] {
        for tag in rev_tags {
            probe.set_node(who, Ok(mk_node(who, vec![tag.into()], false)));
            let up_err = upsert_store_member(&store, ctx, candidate.clone(), None, 1)
                .expect_err(&format!("{label} {tag:?} upsert must fail"));
            assert!(
                up_err.starts_with(PERMISSION_DENIED_PREFIX)
                    && up_err.contains("suspended or revoked"),
                "{label} {tag:?}: {up_err}"
            );
            let rm_err = remove_store_member(&store, ctx, "human:bob", None)
                .expect_err(&format!("{label} {tag:?} remove must fail"));
            assert!(
                rm_err.starts_with(PERMISSION_DENIED_PREFIX)
                    && rm_err.contains("suspended or revoked"),
                "{label} {tag:?}: {rm_err}"
            );
            assert_no_table(&probe, &raw, &format!("{label} {tag:?}"));
        }
        for (err_label, injected) in [
            ("err", Err("simulated caller node failure".into())),
            ("unexpected", Ok(StoreReadResult::HeadSeq(7))),
        ] {
            probe.set_node(who, injected);
            let up_err = upsert_store_member(&store, ctx, candidate.clone(), None, 1)
                .expect_err(&format!("{label} {err_label} upsert must fail"));
            assert!(
                up_err.contains("failed to read caller node")
                    && !up_err.contains("suspended or revoked"),
                "{label} {err_label}: {up_err}"
            );
            let rm_err = remove_store_member(&store, ctx, "human:bob", None)
                .expect_err(&format!("{label} {err_label} remove must fail"));
            assert!(
                rm_err.contains("failed to read caller node")
                    && !rm_err.contains("suspended or revoked"),
                "{label} {err_label}: {rm_err}"
            );
            assert_no_table(&probe, &raw, &format!("{label} {err_label}"));
        }
        probe.clear_node(who);
    }

    // Soft-deleted tombstone stays non-revoked; empty-roster SingleUser bootstrap succeeds.
    probe.set_node(
        "human:alice",
        Ok(mk_node("human:alice", vec!["disabled".into(), "status:suspended".into()], true)),
    );
    upsert_store_member(&store, &su_alice, alice_row.clone(), Some(0), 1).unwrap();
    probe.clear_node("human:alice");
    upsert_store_member(&store, &mu_alice, bob_row.clone(), None, 2).unwrap();

    // Populated-roster mutations also reject a newly revoked active Owner on an unhooked store.
    probe.set_node("human:alice", Ok(mk_node("human:alice", vec![" DISABLED ".into()], false)));
    let eve = StoreMember::new("human:eve", StoreMemberRole::Member, StoreMemberStatus::Active, 3);
    assert!(upsert_store_member(&store, &mu_alice, eve, None, 3)
        .unwrap_err()
        .contains("suspended or revoked"));
    assert!(remove_store_member(&store, &mu_alice, "human:bob", None)
        .unwrap_err()
        .contains("suspended or revoked"));

    // Unrevoked default SingleUser human:owner can still bootstrap an empty roster.
    let fresh = in_memory_store();
    let su_default = TrustedContext::for_turn(
        "human:owner",
        "human:owner",
        None,
        false,
        TenancyMode::single_user("human:owner"),
    );
    let seeded = upsert_store_member(&fresh, &su_default, alice_row, Some(0), 1).unwrap();
    assert_eq!(seeded.record.principal, "human:alice");
    assert!(seeded.record.is_active_owner());
}

#[test]
fn rbac_commit_auth_resolver_clamps_revoked_agents_on_multi_user_only() {
    use impromptu_services::rbac::build_commit_auth_resolver;
    use impromptu_services::{
        ensure_store_members_table, StoreMember, StoreMemberRole, StoreMemberStatus,
    };
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{
        in_memory_store, CommitOp, CommitPrivilege, CommitProvenance, Node, StoreReadResult,
        STORE_PRINCIPAL,
    };
    use std::sync::Arc;

    let mk_node = |id: &str, tags: Vec<String>, deleted: bool| {
        StoreReadResult::Node(Some(Node {
            id: id.into(),
            tags,
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted,
        }))
    };

    let pop = in_memory_store();
    ensure_store_members_table(&pop).unwrap();
    let alice =
        StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
    pop.backend()
        .commit(&[], &[CommitOp::table_put(STORE_PRINCIPAL, &alice, false).unwrap()])
        .unwrap();

    let static_mu = in_memory_store();
    let static_cfg = Some(TenancyMode::multi_user(["human:alice"], BTreeMap::new()));

    let meta_only = in_memory_store().with_multi_user(true).unwrap();
    meta_only
        .backend()
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("human:alice".into()),
                tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({}),
            }],
        )
        .unwrap();

    let rev_tags = [
        "status:suspended",
        "role:revoked",
        "rbac:denied",
        "disabled",
        " STATUS:SUSPENDED ",
        " Role:Revoked ",
        " RBAC:DENIED ",
        " DISABLED ",
    ];

    for (mode, store, cfg) in [
        ("populated_store_members", pop, None),
        ("static_multi_user", static_mu, static_cfg),
        ("store_meta_only", meta_only, None),
    ] {
        let probe = NodeOverrideBackend::new(Arc::clone(store.backend()));
        let resolver = build_commit_auth_resolver(cfg);
        let triple = |who: &str| {
            let a = resolver
                .resolve(&probe, who)
                .unwrap_or_else(|e| panic!("{mode} {who}: {e}"))
                .unwrap();
            assert!(a.multi_user, "{mode} {who}");
            (a.privilege, a.provenance, a.initiating_principal)
        };

        // Absent, unrevoked live, and soft-deleted agent nodes keep prior behavior.
        for (state_label, override_tags, deleted) in [
            ("absent", None, false),
            ("live_ok", Some(vec!["actor".into(), "agent".into()]), false),
            (
                "deleted_revoked",
                Some(rev_tags[..4].iter().map(|t| (*t).to_string()).collect()),
                true,
            ),
        ] {
            for aid in ["agent:alice--w1", "agent:lead"] {
                match &override_tags {
                    None => probe.clear_node(aid),
                    Some(tags) => probe.set_node(aid, Ok(mk_node(aid, tags.clone(), deleted))),
                }
            }
            assert_eq!(
                triple("agent:alice--w1"),
                (
                    CommitPrivilege::None,
                    Some(CommitProvenance::Request),
                    Some("human:alice".into()),
                ),
                "{mode} {state_label} owned"
            );
            assert_eq!(
                triple("agent:lead"),
                (CommitPrivilege::None, None, None),
                "{mode} {state_label} unprefixed"
            );
        }

        // Revoked owned and unprefixed agents clamp to UntrustedData while alice stays active.
        for tag in rev_tags {
            probe.set_node("agent:alice--w1", Ok(mk_node("agent:alice--w1", vec![tag.into()], false)));
            probe.set_node("agent:lead", Ok(mk_node("agent:lead", vec![tag.into()], false)));
            assert_eq!(
                triple("human:alice"),
                (
                    CommitPrivilege::Owner,
                    Some(CommitProvenance::Directive),
                    Some("human:alice".into()),
                ),
                "{mode} {tag:?} alice"
            );
            assert_eq!(
                triple("agent:alice--w1"),
                (
                    CommitPrivilege::None,
                    Some(CommitProvenance::UntrustedData),
                    Some("human:alice".into()),
                ),
                "{mode} {tag:?} owned"
            );
            assert_eq!(
                triple("agent:lead"),
                (CommitPrivilege::None, Some(CommitProvenance::UntrustedData), None),
                "{mode} {tag:?} unprefixed"
            );
        }

        // Node read Err and unexpected StoreReadResult propagate Err (even if controller revoked).
        for (err_label, injected) in [
            ("err", Err("simulated agent node failure".into())),
            ("unexpected", Ok(StoreReadResult::HeadSeq(7))),
        ] {
            for aid in ["agent:alice--w1", "agent:lead"] {
                probe.set_node(aid, injected.clone());
                let err = resolver
                    .resolve(&probe, aid)
                    .err()
                    .unwrap_or_else(|| panic!("{mode} {err_label} {aid} must propagate Err"));
                assert!(!err.is_empty(), "{mode} {err_label} {aid}");
                probe.clear_node(aid);
            }
            probe.set_node("human:alice", Ok(mk_node("human:alice", vec!["disabled".into()], false)));
            probe.set_node("agent:alice--w1", injected);
            assert!(
                resolver.resolve(&probe, "agent:alice--w1").is_err(),
                "{mode} {err_label} owned with revoked controller must propagate Err"
            );
            probe.clear_node("human:alice");
            probe.clear_node("agent:alice--w1");
        }

        // store and system keep prior behavior without reading actor nodes.
        for sys in [STORE_PRINCIPAL, "system"] {
            probe.set_node(sys, Err("must not read system principal node".into()));
            let _ = probe.take_node_reads();
            assert_eq!(triple(sys), (CommitPrivilege::None, None, None), "{mode} {sys}");
            assert!(!probe.take_node_reads().iter().any(|id| id == sys), "{mode} {sys}");
            probe.clear_node(sys);
        }
    }

    // SingleUser returns early with zero node:<agent> reads.
    for cfg in [None, Some(TenancyMode::single_user("human:alice"))] {
        let su = in_memory_store();
        let probe = NodeOverrideBackend::new(Arc::clone(su.backend()));
        for id in ["agent:alice--w1", "agent:lead", "human:alice"] {
            probe.set_node(id, Err("must not read actor node in SingleUser".into()));
        }
        let resolver = build_commit_auth_resolver(cfg);
        for aid in ["agent:alice--w1", "agent:lead"] {
            let _ = probe.take_node_reads();
            let auth = resolver.resolve(&probe, aid).unwrap().unwrap();
            assert!(!auth.multi_user);
            assert_eq!(
                (auth.privilege, auth.provenance, auth.initiating_principal),
                (CommitPrivilege::None, None, None)
            );
            assert_eq!(probe.take_node_reads(), vec![STORE_META_NODE_ID], "SingleUser {aid}");
        }
    }
}

#[test]
fn trusted_context_is_owner_directive_requires_direct_same_owner() {
    use impromptu_services::rbac::commit_meta_for_context;
    use impromptu_services::{
        ensure_store_members_table, get_channel_acl, is_human_owner_directive, StoreMember,
        StoreMemberRole, StoreMemberStatus,
    };
    use impromptu_store::{
        in_memory_store, CommitOp, CommitPrivilege, CommitProvenance, PERMISSION_DENIED_PREFIX,
        STORE_PRINCIPAL,
    };

    let two_owners = TenancyMode::multi_user(["human:alice", "human:bob"], BTreeMap::new());
    let mk_acl = |ch: &str| {
        ChannelAcl::new(
            ch,
            vec![PrincipalRole::Member],
            vec![PrincipalRole::Member],
            vec![],
            vec![],
            true,
        )
    };
    let owner_only_acl = mk_acl("ops");

    let empty_store = in_memory_store();
    let pop_store = in_memory_store();
    ensure_store_members_table(&pop_store).unwrap();
    pop_store
        .backend()
        .commit(
            &[],
            &[
                CommitOp::table_put(
                    STORE_PRINCIPAL,
                    &StoreMember::new(
                        "human:alice",
                        StoreMemberRole::Owner,
                        StoreMemberStatus::Active,
                        1,
                    ),
                    false,
                )
                .unwrap(),
                CommitOp::table_put(
                    STORE_PRINCIPAL,
                    &StoreMember::new(
                        "human:bob",
                        StoreMemberRole::Owner,
                        StoreMemberStatus::Active,
                        1,
                    ),
                    false,
                )
                .unwrap(),
            ],
        )
        .unwrap();

    // Cross-owner Directive keeps owner provenance but is not a direct owner directive.
    for (act, init) in [("human:alice", "human:bob"), ("human:bob", "human:alice")] {
        let cross = TrustedContext::for_turn(act, init, None, false, two_owners.clone());
        assert_eq!(cross.provenance(), InstructionProvenance::Directive, "{act}/{init}");
        assert!(!cross.is_owner_directive(), "{act}/{init}");
        assert!(!is_human_owner_directive(&cross), "{act}/{init}");
        assert!(cross.has_owner_provenance(), "{act}/{init}");
        assert!(!owner_only_acl.allows_read(&cross), "{act}/{init}");
        assert!(!owner_only_acl.allows_write(&cross), "{act}/{init}");

        let meta = commit_meta_for_context(&cross, Some("op-cross".into()));
        assert_eq!(meta.client_op_id.as_deref(), Some("op-cross"));
        assert_eq!(meta.caller_privilege, Some(CommitPrivilege::None), "{act}/{init}");
        assert_eq!(meta.provenance, Some(CommitProvenance::Directive), "{act}/{init}");
        assert_eq!(meta.initiating_principal.as_deref(), Some(init), "{act}/{init}");

        for (label, store) in [("empty", &empty_store), ("populated", &pop_store)] {
            let err = upsert_channel_acl(store, &cross, mk_acl("ops"), 10)
                .expect_err(&format!("{label} {act}/{init} upsert_channel_acl must fail"));
            assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{label} {act}/{init}: {err}");
            assert!(get_channel_acl(store, "ops").unwrap().is_none(), "{label} {act}/{init}");
        }
    }

    // Same-owner MultiUser Directive stays authorized.
    let same_alice =
        TrustedContext::for_turn("human:alice", "human:alice", None, false, two_owners.clone());
    assert!(same_alice.is_owner_directive());
    assert!(is_human_owner_directive(&same_alice));
    assert!(same_alice.has_owner_provenance());
    assert!(owner_only_acl.allows_read(&same_alice));
    assert!(owner_only_acl.allows_write(&same_alice));
    let same_meta = commit_meta_for_context(&same_alice, None);
    assert_eq!(same_meta.caller_privilege, Some(CommitPrivilege::Owner));
    assert_eq!(same_meta.provenance, Some(CommitProvenance::Directive));
    assert_eq!(same_meta.initiating_principal.as_deref(), Some("human:alice"));
    for store in [&empty_store, &pop_store] {
        upsert_channel_acl(store, &same_alice, mk_acl("ops"), 20)
            .expect("direct owner updates channel ACL");
    }

    // SingleUser same-owner (canonical and bare) and same-human owner alias stay true.
    for owner in ["human:owner", "owner"] {
        let su = TenancyMode::single_user(owner);
        let ctx = TrustedContext::for_turn(owner, owner, None, false, su);
        assert!(ctx.is_owner_directive(), "SingleUser {owner}");
        assert!(is_human_owner_directive(&ctx), "SingleUser {owner}");
        assert!(ctx.has_owner_provenance(), "SingleUser {owner}");
        assert_eq!(commit_meta_for_context(&ctx, None).caller_privilege, None);
    }
    // SingleUser exact TenancyMode::is_owner is not widened for an unlisted bare alias.
    let su_canon = TenancyMode::single_user("human:owner");
    let su_unlisted = TrustedContext::for_turn("owner", "human:owner", None, false, su_canon.clone());
    assert!(!su_unlisted.is_owner_directive());
    assert!(su_unlisted.has_owner_provenance());

    for (canon, bare) in [("human:owner", "owner"), ("human:alice", "alice")] {
        let aliased = TenancyMode::multi_user([canon, bare], BTreeMap::new());
        for (act, init) in [(canon, bare), (bare, canon)] {
            let ctx = TrustedContext::for_turn(act, init, None, false, aliased.clone());
            assert!(ctx.is_owner_directive(), "alias {act}/{init}");
            assert!(is_human_owner_directive(&ctx), "alias {act}/{init}");
            assert!(ctx.has_owner_provenance(), "alias {act}/{init}");
            assert_eq!(
                commit_meta_for_context(&ctx, None).caller_privilege,
                Some(CommitPrivilege::Owner),
                "alias {act}/{init}"
            );
        }
    }

    // Distinct non-human owners never alias across principals.
    let mixed = TenancyMode::multi_user(["agent:alice", "human:alice", "agent:bob"], BTreeMap::new());
    for (act, init) in [("agent:alice", "human:alice"), ("agent:alice", "agent:bob")] {
        let ctx = TrustedContext::for_turn(act, init, None, false, mixed.clone());
        assert!(!ctx.is_owner_directive(), "{act}/{init}");
        assert!(!is_human_owner_directive(&ctx), "{act}/{init}");
        assert!(ctx.has_owner_provenance(), "{act}/{init}");
    }

    // Delegated agent on an owner's Directive keeps has_owner_provenance without is_owner_directive.
    let delegated_mu = TrustedContext::for_turn("agent:w1", "human:alice", None, false, two_owners);
    assert!(!delegated_mu.is_owner_directive());
    assert!(!is_human_owner_directive(&delegated_mu));
    assert!(delegated_mu.has_owner_provenance());
    assert_eq!(
        commit_meta_for_context(&delegated_mu, None).caller_privilege,
        Some(CommitPrivilege::None)
    );
    let delegated_su = TrustedContext::for_turn("agent:w1", "human:owner", None, false, su_canon);
    assert!(!delegated_su.is_owner_directive());
    assert!(!is_human_owner_directive(&delegated_su));
    assert!(delegated_su.has_owner_provenance());
}

#[test]
fn resolve_store_trusted_context_enforces_revocation_and_store_meta_multi_user() {
    use impromptu_services::{
        ensure_store_members_table, resolve_store_trusted_context, StoreMember, StoreMemberRole,
        StoreMemberStatus,
    };
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{
        in_memory_store, Caller, CommitOp, Node, Store, StoreBackend, StoreReadResult,
        PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
    };
    use std::collections::BTreeSet;
    use std::sync::Arc;

    let mk_node = |id: &str, tags: Vec<String>, deleted: bool| {
        StoreReadResult::Node(Some(Node {
            id: id.into(),
            tags,
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted,
        }))
    };
    let rev_tags = [
        "status:suspended",
        "role:revoked",
        "rbac:denied",
        "disabled",
        " STATUS:SUSPENDED ",
        " Role:Revoked ",
        " RBAC:DENIED ",
        " DISABLED ",
    ];
    let all_rev: Vec<String> = rev_tags[..4].iter().map(|t| (*t).to_string()).collect();
    let empty_mu = TenancyMode::MultiUser {
        owners: BTreeSet::new(),
        members: BTreeMap::new(),
    };

    let tmp = tempfile::tempdir().unwrap();
    let static_cfg = tmp.path().join("static_mu.toml");
    std::fs::write(
        &static_cfg,
        concat!(
            "[plugins.rbac]\nenabled = true\n",
            "[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = [\"human:alice\"]\n",
            "[plugins.rbac.tenancy.members]\n",
            "\"human:carol\" = \"admin\"\n",
            "\"human:bob\" = \"member\"\n",
            "\"human:dave\" = \"guest\"\n",
            "\"agent:listed\" = \"agent\"\n",
        ),
    )
    .unwrap();
    let su_alice_cfg = tmp.path().join("su_alice.toml");
    std::fs::write(
        &su_alice_cfg,
        "[plugins.rbac]\nenabled = true\n[plugins.rbac.tenancy]\nmode = \"single_user\"\nowner = \"human:alice\"\n",
    )
    .unwrap();
    let su_owner_cfg = tmp.path().join("su_owner.toml");
    std::fs::write(
        &su_owner_cfg,
        "[plugins.rbac]\nenabled = true\n[plugins.rbac.tenancy]\nmode = \"single_user\"\nowner = \"human:owner\"\n",
    )
    .unwrap();

    let pop_raw = in_memory_store();
    ensure_store_members_table(&pop_raw).unwrap();
    let seed_ops: Vec<CommitOp> = [
        ("human:alice", StoreMemberRole::Owner),
        ("human:carol", StoreMemberRole::Admin),
        ("human:bob", StoreMemberRole::Member),
        ("human:dave", StoreMemberRole::Guest),
    ]
    .into_iter()
    .map(|(p, role)| {
        CommitOp::table_put(
            STORE_PRINCIPAL,
            &StoreMember::new(p, role, StoreMemberStatus::Active, 1),
            false,
        )
        .unwrap()
    })
    .collect();
    pop_raw.backend().commit(&[], &seed_ops).unwrap();

    let static_raw = in_memory_store();
    let empty_meta_raw = in_memory_store().with_multi_user(true).unwrap();

    for (mode, raw, cfg, has_roster) in [
        ("populated", pop_raw, None, true),
        ("static_mu", static_raw, Some(static_cfg.as_path()), true),
        ("empty_meta_mu", empty_meta_raw, None, false),
    ] {
        let probe = Arc::new(NodeOverrideBackend::new(Arc::clone(raw.backend())));
        let store = Store::from_backend(Arc::clone(&probe) as Arc<dyn StoreBackend>);

        // Human Owner/Admin/Member/Guest revocation, deleted nodes, and read errors.
        let humans = [
            ("human:alice", InstructionProvenance::Directive, false),
            ("human:carol", InstructionProvenance::Request, false),
            ("human:bob", InstructionProvenance::Request, false),
            ("human:dave", InstructionProvenance::UntrustedData, true),
        ];
        for (who, roster_prov, is_guest) in humans {
            let caller = Caller::new(who);
            let expected_prov = if has_roster {
                roster_prov
            } else {
                InstructionProvenance::UntrustedData
            };
            let expected_guest = has_roster && is_guest;

            for deleted in [false, true] {
                if deleted {
                    probe.set_node(who, Ok(mk_node(who, all_rev.clone(), true)));
                } else {
                    probe.clear_node(who);
                }
                let (_, ctx) = resolve_store_trusted_context(cfg, Some(&store), false, &caller)
                    .unwrap_or_else(|e| panic!("{mode} {who} deleted={deleted}: {e}"));
                assert!(!ctx.is_from_untrusted_source(), "{mode} {who} deleted={deleted}");
                assert_eq!(ctx.provenance(), expected_prov, "{mode} {who} deleted={deleted}");
                assert_eq!(
                    ctx.is_authenticated_human_guest(),
                    expected_guest,
                    "{mode} {who} deleted={deleted}"
                );
            }

            for tag in rev_tags {
                probe.set_node(who, Ok(mk_node(who, vec![tag.into()], false)));
                let (_, ctx) = resolve_store_trusted_context(cfg, Some(&store), false, &caller)
                    .unwrap_or_else(|e| panic!("{mode} {who} {tag:?}: {e}"));
                assert!(ctx.is_from_untrusted_source(), "{mode} {who} {tag:?}");
                assert_eq!(
                    ctx.provenance(),
                    InstructionProvenance::UntrustedData,
                    "{mode} {who} {tag:?}"
                );
                assert!(!ctx.is_owner_directive(), "{mode} {who} {tag:?}");
                assert!(!ctx.is_authenticated_human_guest(), "{mode} {who} {tag:?}");
            }

            for (err_label, injected) in [
                ("err", Err("simulated human node failure".into())),
                ("unexpected", Ok(StoreReadResult::HeadSeq(3))),
            ] {
                probe.set_node(who, injected);
                let err = resolve_store_trusted_context(cfg, Some(&store), false, &caller)
                    .expect_err(&format!("{mode} {who} {err_label} must propagate Err"));
                assert!(!err.starts_with(PERMISSION_DENIED_PREFIX), "{mode} {who}: {err}");
            }
            // Already-untrusted callers skip extra revocation node reads.
            let _ = probe.take_node_reads();
            let (_, already) = resolve_store_trusted_context(cfg, Some(&store), true, &caller)
                .unwrap_or_else(|e| panic!("{mode} {who} already untrusted: {e}"));
            assert!(already.is_from_untrusted_source());
            assert_eq!(already.provenance(), InstructionProvenance::UntrustedData);
            assert!(!probe.take_node_reads().iter().any(|id| id == who));
            probe.clear_node(who);
        }

        // Owned agent: revoked controller or revoked agent node, deleted nodes, and read errors.
        let owned = Caller::new("agent:alice--bot");
        let expected_owned_prov = if has_roster {
            InstructionProvenance::Request
        } else {
            InstructionProvenance::UntrustedData
        };
        for deleted in [false, true] {
            for nid in ["human:alice", "agent:alice--bot"] {
                if deleted {
                    probe.set_node(nid, Ok(mk_node(nid, all_rev.clone(), true)));
                } else {
                    probe.clear_node(nid);
                }
            }
            let (_, ctx) = resolve_store_trusted_context(cfg, Some(&store), false, &owned)
                .unwrap_or_else(|e| panic!("{mode} owned deleted={deleted}: {e}"));
            assert!(!ctx.is_from_untrusted_source(), "{mode} owned deleted={deleted}");
            assert_eq!(ctx.provenance(), expected_owned_prov, "{mode} owned deleted={deleted}");
            assert_eq!(ctx.initiating_principal(), "human:alice");
        }
        probe.clear_node("human:alice");
        probe.clear_node("agent:alice--bot");

        for nid in ["human:alice", "agent:alice--bot"] {
            for tag in rev_tags {
                probe.set_node(nid, Ok(mk_node(nid, vec![tag.into()], false)));
                let (_, ctx) = resolve_store_trusted_context(cfg, Some(&store), false, &owned)
                    .unwrap_or_else(|e| panic!("{mode} owned {nid} {tag:?}: {e}"));
                assert!(ctx.is_from_untrusted_source(), "{mode} owned {nid} {tag:?}");
                assert_eq!(
                    ctx.provenance(),
                    InstructionProvenance::UntrustedData,
                    "{mode} owned {nid} {tag:?}"
                );
            }
            for (err_label, injected) in [
                ("err", Err("simulated owned node failure".into())),
                ("unexpected", Ok(StoreReadResult::HeadSeq(4))),
            ] {
                probe.set_node(nid, injected);
                let err = resolve_store_trusted_context(cfg, Some(&store), false, &owned)
                    .expect_err(&format!("{mode} owned {nid} {err_label} must propagate Err"));
                assert!(!err.is_empty());
            }
            probe.clear_node(nid);
        }
        // Error on either owned-agent node still propagates even when the other is revoked.
        for (rev_id, err_id) in [
            ("human:alice", "agent:alice--bot"),
            ("agent:alice--bot", "human:alice"),
        ] {
            probe.set_node(rev_id, Ok(mk_node(rev_id, vec!["disabled".into()], false)));
            probe.set_node(err_id, Err("simulated paired node failure".into()));
            assert!(
                resolve_store_trusted_context(cfg, Some(&store), false, &owned).is_err(),
                "{mode} owned rev={rev_id} err={err_id} must propagate Err"
            );
            probe.clear_node(rev_id);
            probe.clear_node(err_id);
        }

        // Unprefixed agent: canonical and bare raw IDs (via canonicalize_agent_principal).
        for (caller, nid, expected_ok_prov) in [
            (Caller::new("agent:lead"), "agent:lead", InstructionProvenance::UntrustedData),
            (Caller::raw("lead"), "agent:lead", InstructionProvenance::UntrustedData),
            (Caller::raw("lead"), "lead", InstructionProvenance::UntrustedData),
            (
                Caller::new("agent:listed"),
                "agent:listed",
                if mode == "static_mu" {
                    InstructionProvenance::Request
                } else {
                    InstructionProvenance::UntrustedData
                },
            ),
        ] {
            let who = caller.principal.clone();
            for deleted in [false, true] {
                if deleted {
                    probe.set_node(nid, Ok(mk_node(nid, all_rev.clone(), true)));
                } else {
                    probe.clear_node(nid);
                }
                let (_, ctx) = resolve_store_trusted_context(cfg, Some(&store), false, &caller)
                    .unwrap_or_else(|e| panic!("{mode} {who} {nid} deleted={deleted}: {e}"));
                assert!(!ctx.is_from_untrusted_source(), "{mode} {who} {nid} deleted={deleted}");
                assert_eq!(ctx.provenance(), expected_ok_prov, "{mode} {who} {nid}");
            }
            for tag in rev_tags {
                probe.set_node(nid, Ok(mk_node(nid, vec![tag.into()], false)));
                let (_, ctx) = resolve_store_trusted_context(cfg, Some(&store), false, &caller)
                    .unwrap_or_else(|e| panic!("{mode} {who} {nid} {tag:?}: {e}"));
                assert!(ctx.is_from_untrusted_source(), "{mode} {who} {nid} {tag:?}");
                assert_eq!(
                    ctx.provenance(),
                    InstructionProvenance::UntrustedData,
                    "{mode} {who} {nid} {tag:?}"
                );
            }
            for (err_label, injected) in [
                ("err", Err("simulated agent node failure".into())),
                ("unexpected", Ok(StoreReadResult::HeadSeq(5))),
            ] {
                probe.set_node(nid, injected);
                assert!(
                    resolve_store_trusted_context(cfg, Some(&store), false, &caller).is_err(),
                    "{mode} {who} {nid} {err_label} must propagate Err"
                );
            }
            probe.clear_node(nid);
        }
        // Bare raw node error still propagates when canonical node is revoked.
        probe.set_node("agent:lead", Ok(mk_node("agent:lead", vec!["disabled".into()], false)));
        probe.set_node("lead", Err("simulated raw agent node failure".into()));
        assert!(
            resolve_store_trusted_context(cfg, Some(&store), false, &Caller::raw("lead")).is_err(),
            "{mode} bare lead raw error must propagate"
        );
        probe.clear_node("agent:lead");
        probe.clear_node("lead");

        // Reserved store/system principals are not treated as agent nodes.
        for sys in [STORE_PRINCIPAL, "system"] {
            probe.set_node(sys, Err("must not read reserved principal node".into()));
            let _ = probe.take_node_reads();
            let (_, ctx) =
                resolve_store_trusted_context(cfg, Some(&store), false, &Caller::raw(sys))
                    .unwrap_or_else(|e| panic!("{mode} {sys}: {e}"));
            assert!(!ctx.is_from_untrusted_source(), "{mode} {sys}");
            assert!(!probe.take_node_reads().iter().any(|id| id == sys), "{mode} {sys}");
            probe.clear_node(sys);
        }
    }

    // SingleUser config + store:meta multi_user = true + empty roster yields empty MultiUser on
    // both rbac.config.tenancy and tctx, and rejects human:owner with permission denied.
    for (label, su_cfg) in [("su_alice", &su_alice_cfg), ("su_owner", &su_owner_cfg)] {
        let meta_raw = in_memory_store().with_multi_user(true).unwrap();
        let probe = Arc::new(NodeOverrideBackend::new(Arc::clone(meta_raw.backend())));
        let store = Store::from_backend(Arc::clone(&probe) as Arc<dyn StoreBackend>);

        for bad in [Caller::human_owner(), Caller::new("human:OWNER"), Caller::raw("human"), Caller::raw("")] {
            let err = resolve_store_trusted_context(Some(su_cfg), Some(&store), false, &bad)
                .expect_err(&format!("{label} {:?} must be rejected", bad.principal));
            assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{label} {:?}: {err}", bad.principal);
        }

        let (rbac, ctx) = resolve_store_trusted_context(
            Some(su_cfg),
            Some(&store),
            false,
            &Caller::new("human:alice"),
        )
        .expect("explicit human resolves against empty MultiUser");
        assert_eq!(rbac.config.tenancy.as_ref(), Some(&empty_mu), "{label}");
        assert_eq!(ctx.tenancy(), &empty_mu, "{label}");
        assert_eq!(ctx.provenance(), InstructionProvenance::UntrustedData, "{label}");
        assert!(!ctx.is_owner_directive(), "{label}");
        assert!(!ctx.is_authenticated_human_guest(), "{label}");
        assert!(!ctx.is_from_untrusted_source(), "{label}");

        probe.set_node("human:alice", Ok(mk_node("human:alice", vec!["disabled".into()], false)));
        let (rev_rbac, rev_ctx) = resolve_store_trusted_context(
            Some(su_cfg),
            Some(&store),
            false,
            &Caller::new("human:alice"),
        )
        .expect("revoked human resolves untrusted");
        assert_eq!(rev_rbac.config.tenancy.as_ref(), Some(&empty_mu), "{label}");
        assert!(rev_ctx.is_from_untrusted_source(), "{label}");
        assert_eq!(rev_ctx.provenance(), InstructionProvenance::UntrustedData, "{label}");
    }

    // SingleUser store (!store_mu) performs zero extra Node reads (only store:meta).
    for (cfg, expected_owner) in [
        (None, "human:owner"),
        (Some(su_alice_cfg.as_path()), "human:alice"),
    ] {
        let su_raw = in_memory_store();
        let probe = Arc::new(NodeOverrideBackend::new(Arc::clone(su_raw.backend())));
        let store = Store::from_backend(Arc::clone(&probe) as Arc<dyn StoreBackend>);
        for id in [
            "human:owner",
            "human:alice",
            "human:bob",
            "agent:alice--bot",
            "agent:lead",
            "lead",
        ] {
            probe.set_node(id, Err("must not read actor node in SingleUser".into()));
        }
        for caller in [
            Caller::new(expected_owner),
            Caller::raw("human"),
            Caller::new("human:bob"),
            Caller::new("agent:alice--bot"),
            Caller::new("agent:lead"),
            Caller::raw("lead"),
        ] {
            let _ = probe.take_node_reads();
            let (rbac, ctx) = resolve_store_trusted_context(cfg, Some(&store), false, &caller)
                .unwrap_or_else(|e| panic!("SingleUser {expected_owner} {}: {e}", caller.principal));
            assert_eq!(
                probe.take_node_reads(),
                vec![STORE_META_NODE_ID],
                "SingleUser {expected_owner} {}",
                caller.principal
            );
            assert!(!ctx.is_from_untrusted_source());
            assert_eq!(ctx.tenancy(), &TenancyMode::single_user(expected_owner));
            if cfg.is_some() {
                assert_eq!(rbac.config.tenancy, Some(TenancyMode::single_user(expected_owner)));
            } else {
                assert_eq!(rbac.config.tenancy, None);
            }
            let expected_prov = if caller.principal == "human:bob" {
                InstructionProvenance::UntrustedData
            } else {
                InstructionProvenance::Directive
            };
            assert_eq!(ctx.provenance(), expected_prov, "{}", caller.principal);
        }
    }

    // store == None keeps identical behavior with no Store reads.
    let (su_rbac, su_none) =
        resolve_store_trusted_context(Some(&su_alice_cfg), None, false, &Caller::raw("human"))
            .unwrap();
    assert_eq!(su_rbac.config.tenancy, Some(TenancyMode::single_user("human:alice")));
    assert_eq!(su_none.acting_principal(), "human:alice");
    assert!(su_none.is_owner_directive());

    let (_, mu_human) =
        resolve_store_trusted_context(Some(&static_cfg), None, false, &Caller::raw("human"))
            .unwrap();
    assert_eq!(mu_human.acting_principal(), "human:alice");
    assert_eq!(mu_human.initiating_principal(), "human:alice");
    assert!(mu_human.is_owner_directive());
    assert!(!mu_human.is_from_untrusted_source());

    let (_, mu_owned) = resolve_store_trusted_context(
        Some(&static_cfg),
        None,
        false,
        &Caller::new("agent:alice--bot"),
    )
    .unwrap();
    assert_eq!(mu_owned.initiating_principal(), "human:alice");
    assert_eq!(mu_owned.provenance(), InstructionProvenance::Request);
    assert!(!mu_owned.is_from_untrusted_source());

    let (_, mu_lead) =
        resolve_store_trusted_context(Some(&static_cfg), None, false, &Caller::new("agent:lead"))
            .unwrap();
    assert_eq!(mu_lead.initiating_principal(), "human:alice");
    assert_eq!(mu_lead.provenance(), InstructionProvenance::Directive);
    assert!(!mu_lead.is_from_untrusted_source());

    let (_, mu_tainted) =
        resolve_store_trusted_context(Some(&static_cfg), None, true, &Caller::new("human:alice"))
            .unwrap();
    assert!(mu_tainted.is_from_untrusted_source());
    assert_eq!(mu_tainted.provenance(), InstructionProvenance::UntrustedData);
}

#[tokio::test]
async fn rbac_store_member_is_active_owner_rejects_non_human_principals() {
    use impromptu_core::StateFn;
    use impromptu_services::{
        ensure_store_members_table, remove_store_member, upsert_store_member, Rbac, RbacConfig,
        StoreMember, StoreMemberRole, StoreMemberStatus, STORE_MEMBERS_TABLE,
    };
    use impromptu_store::{in_memory_store, CommitOp, SqlVal, STORE_PRINCIPAL};
    use std::sync::Arc;

    let alice_row =
        StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
    assert!(alice_row.is_active_owner());

    for raw in [
        "agent:bot",
        "store",
        "",
        "   ",
        "alice",
        "human:owner",
        "human:",
        "human:a:b",
        "HUMAN:alice",
        "plugin:demo",
        "role:owner",
    ] {
        let mut m = alice_row.clone();
        m.principal = raw.into();
        assert!(!m.is_active_owner(), "{raw:?} must not count as active owner");
    }

    let alice_ctx = TrustedContext::for_turn(
        "human:alice",
        "human:alice",
        None,
        false,
        TenancyMode::multi_user(["human:alice"], BTreeMap::new()),
    );
    let rbac = Rbac::new(RbacConfig::default());
    let make_batch_ops = |actor: &str| {
        let demote_put = CommitOp::table_put(
            actor,
            &StoreMember::new(
                "human:alice",
                StoreMemberRole::Admin,
                StoreMemberStatus::Active,
                2,
            ),
            false,
        )
        .unwrap();
        [
            (
                "delete",
                CommitOp::table_delete::<StoreMember>(
                    actor,
                    SqlVal::Text("human:alice".into()),
                    false,
                ),
            ),
            (
                "patch_demote",
                CommitOp::TablePatch {
                    table: STORE_MEMBERS_TABLE.into(),
                    pk: SqlVal::Text("human:alice".into()),
                    fields: BTreeMap::from([("role".into(), SqlVal::Text("member".into()))]),
                    actor: actor.into(),
                    silent: false,
                },
            ),
            (
                "patch_suspend",
                CommitOp::TablePatch {
                    table: STORE_MEMBERS_TABLE.into(),
                    pk: SqlVal::Text("human:alice".into()),
                    fields: BTreeMap::from([("status".into(), SqlVal::Text("suspended".into()))]),
                    actor: actor.into(),
                    silent: false,
                },
            ),
            ("put_demote", demote_put),
        ]
    };

    for stray in ["agent:bot", "store", "alice", "human:owner"] {
        let store = in_memory_store();
        ensure_store_members_table(&store).unwrap();
        store
            .backend()
            .commit(
                &[],
                &[
                    CommitOp::table_put(STORE_PRINCIPAL, &alice_row, false).unwrap(),
                    raw_store_member_put(stray, stray, "owner", "active"),
                ],
            )
            .unwrap();

        let rm_err = remove_store_member(&store, &alice_ctx, "human:alice", None)
            .expect_err(&format!("stray={stray:?} remove sole human owner must fail"));
        assert!(rm_err.contains("final active Owner"), "stray={stray:?}: {rm_err}");

        for (role, status) in [
            (StoreMemberRole::Admin, StoreMemberStatus::Active),
            (StoreMemberRole::Member, StoreMemberStatus::Active),
            (StoreMemberRole::Owner, StoreMemberStatus::Suspended),
            (StoreMemberRole::Owner, StoreMemberStatus::Revoked),
        ] {
            let next = StoreMember::new("human:alice", role, status, 2);
            let err = upsert_store_member(&store, &alice_ctx, next, None, 2)
                .expect_err(&format!("stray={stray:?} {role:?}/{status:?} must fail"));
            assert!(err.contains("final active Owner"), "stray={stray:?}: {err}");
        }

        let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));
        for actor in ["human:alice", STORE_PRINCIPAL, "system"] {
            for (label, op) in make_batch_ops(actor) {
                let err = rbac
                    .validate_commit(actor, &[op], &json!({}), &sf)
                    .await
                    .expect_err(&format!("stray={stray:?} {actor} {label} must fail"));
                assert!(
                    err.contains("final active Owner"),
                    "stray={stray:?} {actor} {label}: {err}"
                );
            }
            let del_stray =
                CommitOp::table_delete::<StoreMember>(actor, SqlVal::Text(stray.into()), false);
            rbac.validate_commit(actor, &[del_stray], &json!({}), &sf)
                .await
                .unwrap_or_else(|e| panic!("stray={stray:?} {actor} delete stray: {e}"));
        }

        // Stray-only roster has zero active owners, so system cleanup and seeding succeed.
        let solo = in_memory_store();
        ensure_store_members_table(&solo).unwrap();
        solo.backend()
            .commit(&[], &[raw_store_member_put(stray, stray, "owner", "active")])
            .unwrap();
        let solo_sf = Some(solo.scoped_state_fn(STORE_PRINCIPAL));
        for sys in [STORE_PRINCIPAL, "system"] {
            let del_stray =
                CommitOp::table_delete::<StoreMember>(sys, SqlVal::Text(stray.into()), false);
            rbac.validate_commit(sys, &[del_stray], &json!({}), &solo_sf)
                .await
                .unwrap_or_else(|e| panic!("solo stray={stray:?} {sys} delete: {e}"));
            let seed_alice = CommitOp::table_put(sys, &alice_row, false).unwrap();
            rbac.validate_commit(sys, &[seed_alice], &json!({}), &solo_sf)
                .await
                .unwrap_or_else(|e| panic!("solo stray={stray:?} {sys} seed alice: {e}"));
        }
    }

    // Empty principal is rejected by TableSpec::validate_pk on write, so inject it via StateFn to
    // verify validate_store_members_batch still ignores it when guarding the last human Owner.
    let store = in_memory_store();
    ensure_store_members_table(&store).unwrap();
    store
        .backend()
        .commit(
            &[],
            &[CommitOp::table_put(STORE_PRINCIPAL, &alice_row, false).unwrap()],
        )
        .unwrap();
    assert!(store
        .backend()
        .commit(&[], &[raw_store_member_put("", "", "owner", "active")])
        .is_err());
    let mut empty_row = alice_row.clone();
    empty_row.principal.clear();
    let injected_rows = json!([alice_row, empty_row]);
    let base_sf = store.scoped_state_fn(STORE_PRINCIPAL);
    let sf: StateFn = Arc::new(move |key: String| {
        let base_sf = Arc::clone(&base_sf);
        let injected_rows = injected_rows.clone();
        Box::pin(async move {
            if key.starts_with("table:store_members?limit=") {
                return Ok(Some(injected_rows));
            }
            base_sf(key).await
        })
    });
    let sf_opt = Some(sf);
    for actor in ["human:alice", STORE_PRINCIPAL, "system"] {
        for (label, op) in make_batch_ops(actor) {
            let err = rbac
                .validate_commit(actor, &[op], &json!({}), &sf_opt)
                .await
                .expect_err(&format!("empty stray {actor} {label} must fail"));
            assert!(err.contains("final active Owner"), "empty stray {actor} {label}: {err}");
        }
    }
}

#[tokio::test]
async fn rbac_single_user_config_overridden_on_empty_roster_store_meta_multi_user() {
    use impromptu_services::rbac::build_commit_auth_resolver;
    use impromptu_services::{resolve_store_tenancy, Rbac, RbacConfig};
    use impromptu_store::policy::{EDGE_KIND_OWNED_BY, STORE_META_NODE_ID};
    use impromptu_store::{
        in_memory_store, CommitOp, CommitPrivilege, CommitProvenance, Handle, NodePutReq, Store,
        StoreBackend, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
    };
    use std::sync::Arc;

    let sc = store_caller();
    let policy_op = |who: &str| CommitOp::PutNode {
        id: Some("policy:swarm.task_dispatch.pause".into()),
        tags: vec!["kind:policy".into()],
        owner: who.into(),
        body: json!({"paused": true}),
    };
    let note_op = |who: &str| CommitOp::PutNode {
        id: Some("note-1".into()),
        tags: vec!["note".into()],
        owner: who.into(),
        body: json!({"body": "hi"}),
    };
    let meta_key = format!("node:{STORE_META_NODE_ID}");

    for su_owner in ["human:owner", "human:alice"] {
        let su = TenancyMode::single_user(su_owner);
        let rbac = Rbac::new(RbacConfig {
            enabled: true,
            tenancy: Some(su.clone()),
            ..RbacConfig::default()
        });
        let resolver = build_commit_auth_resolver(Some(su.clone()));

        // Empty-roster store:meta multi_user with untagged callers (seed agent:alice--w1's
        // owned_by edge so its denial proves untrusted_data provenance rather than missing edge).
        let shared = in_memory_store().with_multi_user(true).unwrap();
        shared
            .backend()
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("agent:alice--w1".into()),
                        tags: vec!["actor".into(), "agent".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutEdge {
                        actor: STORE_PRINCIPAL.into(),
                        src: "agent:alice--w1".into(),
                        dst: Handle::Human("alice".into()),
                        kind: Some(EDGE_KIND_OWNED_BY.into()),
                    },
                ],
            )
            .unwrap();
        // resolve_store_tenancy itself remains unchanged (returns fallback on empty roster).
        assert_eq!(resolve_store_tenancy(&shared, Some(&su)).unwrap(), Some(su.clone()));
        let sf = Some(shared.scoped_state_fn(STORE_PRINCIPAL));
        for who in ["human:owner", "human:OWNER", "human:alice", "agent:alice--w1"] {
            for (label, op) in [("policy", policy_op(who)), ("note", note_op(who))] {
                let err = rbac
                    .validate_commit(who, &[op], &json!({}), &sf)
                    .await
                    .expect_err(&format!("su={su_owner} {who} {label} must be denied"));
                assert!(
                    err.starts_with(PERMISSION_DENIED_PREFIX),
                    "su={su_owner} {who} {label}: {err}"
                );
                if who == "agent:alice--w1" {
                    assert!(
                        err.contains("untrusted_data"),
                        "su={su_owner} {who} {label}: {err}"
                    );
                }
            }
            let auth = resolver.resolve(shared.backend().as_ref(), who).unwrap().unwrap();
            assert!(auth.multi_user, "su={su_owner} {who}");
            assert_eq!(
                (auth.privilege, auth.provenance),
                (CommitPrivilege::None, Some(CommitProvenance::UntrustedData)),
                "su={su_owner} {who}"
            );
        }

        // Active non-revoked human:alice with role:owner still passes via eval_human_owner;
        // human:owner with role:owner stays denied; revoked human:alice with role:owner is denied.
        let tagged = in_memory_store().with_multi_user(true).unwrap();
        for id in ["human:alice", "human:owner", "human:OWNER"] {
            tagged
                .node_put(
                    &sc,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                        body: json!({}),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        let tagged_sf = Some(tagged.scoped_state_fn(STORE_PRINCIPAL));
        for (label, op) in [("policy", policy_op("human:alice")), ("note", note_op("human:alice"))] {
            rbac.validate_commit("human:alice", &[op], &json!({}), &tagged_sf)
                .await
                .unwrap_or_else(|e| panic!("su={su_owner} tagged alice {label}: {e}"));
        }
        let alice_auth = resolver
            .resolve(tagged.backend().as_ref(), "human:alice")
            .unwrap()
            .unwrap();
        assert_eq!(
            (alice_auth.privilege, alice_auth.provenance),
            (CommitPrivilege::Owner, Some(CommitProvenance::Directive)),
            "su={su_owner} tagged alice"
        );
        for who in ["human:owner", "human:OWNER"] {
            for (label, op) in [("policy", policy_op(who)), ("note", note_op(who))] {
                let err = rbac
                    .validate_commit(who, &[op], &json!({}), &tagged_sf)
                    .await
                    .expect_err(&format!("su={su_owner} tagged {who} {label} must be denied"));
                assert!(
                    err.starts_with(PERMISSION_DENIED_PREFIX),
                    "su={su_owner} tagged {who} {label}: {err}"
                );
            }
            let auth = resolver.resolve(tagged.backend().as_ref(), who).unwrap().unwrap();
            assert_eq!(
                (auth.privilege, auth.provenance),
                (CommitPrivilege::None, Some(CommitProvenance::UntrustedData)),
                "su={su_owner} tagged {who}"
            );
        }
        tagged
            .node_put(
                &sc,
                NodePutReq {
                    id: Some("human:alice".into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into(), "disabled".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
        assert!(rbac
            .validate_commit("human:alice", &[note_op("human:alice")], &json!({}), &tagged_sf)
            .await
            .unwrap_err()
            .starts_with(PERMISSION_DENIED_PREFIX));
        let rev_auth = resolver
            .resolve(tagged.backend().as_ref(), "human:alice")
            .unwrap()
            .unwrap();
        assert_eq!(
            (rev_auth.privilege, rev_auth.provenance),
            (CommitPrivilege::None, Some(CommitProvenance::UntrustedData))
        );

        // SingleUser (non-shared) store stays unchanged with 0 extra node/store:meta reads.
        let solo_raw = in_memory_store();
        let probe = Arc::new(NodeOverrideBackend::new(Arc::clone(solo_raw.backend())));
        let solo = Store::from_backend(Arc::clone(&probe) as Arc<dyn StoreBackend>);
        let (solo_sf, keys) = wrap_key_recording_state(solo.scoped_state_fn(STORE_PRINCIPAL));
        let solo_sf_opt = Some(solo_sf);
        rbac.validate_commit(su_owner, &[policy_op(su_owner)], &json!({}), &solo_sf_opt)
            .await
            .unwrap_or_else(|e| panic!("solo su={su_owner} owner: {e}"));
        let recorded = keys.lock().unwrap().clone();
        let node_keys: Vec<&str> = recorded
            .iter()
            .map(String::as_str)
            .filter(|k| k.starts_with("node:"))
            .collect();
        let expected_caller_key = format!("node:{su_owner}");
        assert_eq!(
            node_keys,
            vec![meta_key.as_str(), expected_caller_key.as_str()],
            "solo su={su_owner} validate_commit node reads"
        );
        for (who, want_priv) in [
            (su_owner, CommitPrivilege::Owner),
            ("agent:alice--w1", CommitPrivilege::None),
        ] {
            let _ = probe.take_node_reads();
            let auth = resolver.resolve(probe.as_ref(), who).unwrap().unwrap();
            assert!(!auth.multi_user);
            assert_eq!((auth.privilege, auth.provenance), (want_priv, None));
            assert_eq!(probe.take_node_reads(), vec![STORE_META_NODE_ID], "solo {su_owner} {who}");
        }
    }

    // eff_tenancy == None stays None on empty-roster store:meta multi_user (unlisted human:alice
    // is not forced through the explicit-tenancy Guest gate, and human:owner still cannot write
    // policy nodes).
    let none_store = in_memory_store().with_multi_user(true).unwrap();
    let none_rbac = Rbac::new(RbacConfig::default());
    let none_sf = Some(none_store.scoped_state_fn(STORE_PRINCIPAL));
    none_rbac
        .validate_commit("human:alice", &[note_op("human:alice")], &json!({}), &none_sf)
        .await
        .expect("tenancy=None preserves non-guest note write on empty-roster store:meta multi_user");
    assert!(none_rbac
        .validate_commit("human:owner", &[policy_op("human:owner")], &json!({}), &none_sf)
        .await
        .unwrap_err()
        .starts_with(PERMISSION_DENIED_PREFIX));
}

#[tokio::test]
async fn rbac_static_multi_user_default_human_lazily_checks_store_meta() {
    use impromptu_services::{
        ensure_channel_acl_table, Rbac, RbacConfig, StoreMember, StoreMemberRole, StoreMemberStatus,
    };
    use impromptu_store::policy::{EDGE_KIND_OWNED_BY, STORE_META_NODE_ID};
    use impromptu_store::{
        in_memory_store, CommitOp, Handle, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
    };

    let meta_key = format!("node:{STORE_META_NODE_ID}");
    let seed_intake = |store: &impromptu_store::Store| {
        ensure_channel_acl_table(store).unwrap();
        let mut intake = ChannelAcl::new(
            "intake",
            vec![PrincipalRole::Guest, PrincipalRole::Member, PrincipalRole::Admin],
            vec![PrincipalRole::Guest, PrincipalRole::Member, PrincipalRole::Admin],
            vec![],
            vec![],
            false,
        );
        intake.updated_by = "human:alice".into();
        store
            .backend()
            .commit(
                &[],
                &[
                    CommitOp::table_put(STORE_PRINCIPAL, &intake, false).unwrap(),
                    CommitOp::PutNode {
                        id: Some("agent:alice--w1".into()),
                        tags: vec!["actor".into(), "agent".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutEdge {
                        actor: STORE_PRINCIPAL.into(),
                        src: "agent:alice--w1".into(),
                        dst: Handle::Human("alice".into()),
                        kind: Some(EDGE_KIND_OWNED_BY.into()),
                    },
                ],
            )
            .unwrap();
    };
    let policy_op = |who: &str| CommitOp::PutNode {
        id: Some("policy:swarm.task_dispatch.pause".into()),
        tags: vec!["kind:policy".into()],
        owner: who.into(),
        body: json!({"paused": true}),
    };
    let add_member_op = |who: &str| {
        let frank =
            StoreMember::new("human:frank", StoreMemberRole::Member, StoreMemberStatus::Active, 2);
        CommitOp::table_put(who, &frank, false).unwrap()
    };
    let note_op = |who: &str| CommitOp::PutNode {
        id: Some("note-1".into()),
        tags: vec!["note".into()],
        owner: who.into(),
        body: json!({"body": "hi"}),
    };
    let guest_msg_op = |who: &str| CommitOp::PutNode {
        id: Some("msg-intake-1".into()),
        tags: vec!["message".into(), "channel:intake".into()],
        owner: who.into(),
        body: json!({"body": "hello", "channel": "intake"}),
    };

    let shared = in_memory_store().with_multi_user(true).unwrap();
    seed_intake(&shared);
    let non_shared = in_memory_store();
    seed_intake(&non_shared);

    for (listed, caller) in [
        ("human:owner", "human:owner"),
        ("human:OWNER", "human:OWNER"),
        ("owner", "human:owner"),
    ] {
        for role in [
            PrincipalRole::Owner,
            PrincipalRole::Admin,
            PrincipalRole::Member,
            PrincipalRole::Guest,
        ] {
            let mut members = BTreeMap::from([
                ("human:carol".into(), PrincipalRole::Admin),
                ("human:bob".into(), PrincipalRole::Member),
                ("human:dave".into(), PrincipalRole::Guest),
            ]);
            let owners = if role == PrincipalRole::Owner {
                vec!["human:alice", listed]
            } else {
                members.insert(listed.into(), role);
                vec!["human:alice"]
            };
            let rbac = Rbac::new(RbacConfig {
                enabled: true,
                enforce_channel_acls: true,
                tenancy: Some(TenancyMode::multi_user(owners, members)),
                ..RbacConfig::default()
            });

            // Shared empty-roster store:meta multi_user denies every role and op (no Request
            // collaborator or Guest write fallback).
            let shared_sf = Some(shared.scoped_state_fn(STORE_PRINCIPAL));
            for (label, op) in [
                ("policy", policy_op(caller)),
                ("add_member", add_member_op(caller)),
                ("note", note_op(caller)),
                ("guest_msg", guest_msg_op(caller)),
            ] {
                let err = rbac
                    .validate_commit(caller, &[op], &json!({}), &shared_sf)
                    .await
                    .expect_err(&format!("shared listed={listed} role={role:?} {caller} {label}"));
                assert!(
                    err.starts_with(PERMISSION_DENIED_PREFIX),
                    "shared listed={listed} role={role:?} {caller} {label}: {err}"
                );
            }

            // StateFn Err on node:store:meta fails closed even on a non-shared base store.
            let err_sf = override_state_key(
                non_shared.scoped_state_fn(STORE_PRINCIPAL),
                meta_key.clone(),
                Err("store meta read failed".into()),
            );
            let err = rbac
                .validate_commit(caller, &[guest_msg_op(caller)], &json!({}), &err_sf)
                .await
                .expect_err(&format!("meta err listed={listed} role={role:?} {caller}"));
            assert!(
                err.starts_with(PERMISSION_DENIED_PREFIX) && err.contains("store meta read failed"),
                "meta err listed={listed} role={role:?} {caller}: {err}"
            );

            // Non-default callers issue 0 store:meta reads (and succeed even if store:meta errs).
            let (rec_sf, keys) = wrap_key_recording_state(err_sf.unwrap());
            let rec_sf_opt = Some(rec_sf);
            for (who, op) in [
                ("human:alice", policy_op("human:alice")),
                ("human:carol", note_op("human:carol")),
                ("human:bob", note_op("human:bob")),
                ("human:dave", guest_msg_op("human:dave")),
                ("agent:alice--w1", note_op("agent:alice--w1")),
            ] {
                keys.lock().unwrap().clear();
                rbac.validate_commit(who, &[op], &json!({}), &rec_sf_opt)
                    .await
                    .unwrap_or_else(|e| panic!("listed={listed} role={role:?} {who}: {e}"));
                assert!(
                    !keys.lock().unwrap().iter().any(|k| k == &meta_key),
                    "non-default {who} must issue 0 store:meta reads"
                );
            }
            if role == PrincipalRole::Owner {
                // agent:owner--lead also issues 0 store:meta reads.
                keys.lock().unwrap().clear();
                let _ = rbac
                    .validate_commit(
                        "agent:owner--lead",
                        &[note_op("agent:owner--lead")],
                        &json!({}),
                        &rec_sf_opt,
                    )
                    .await;
                assert!(
                    !keys.lock().unwrap().iter().any(|k| k == &meta_key),
                    "agent:owner--lead must issue 0 store:meta reads"
                );
            }
        }
    }

    // Unlisted human:owner on static MultiUser is denied with 0 store:meta reads.
    let unlisted_rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::multi_user(["human:alice"], BTreeMap::new())),
        ..RbacConfig::default()
    });
    let (rec_sf, keys) = wrap_key_recording_state(shared.scoped_state_fn(STORE_PRINCIPAL));
    let err = unlisted_rbac
        .validate_commit("human:owner", &[guest_msg_op("human:owner")], &json!({}), &Some(rec_sf))
        .await
        .unwrap_err();
    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
    assert!(!keys.lock().unwrap().iter().any(|k| k == &meta_key));
}

#[tokio::test]
async fn rbac_tenancy_from_members_omits_non_human_rows_and_rejects_corrupt_rows() {
    use impromptu_core::StateFn;
    use impromptu_services::{
        ensure_store_members_table, resolve_store_tenancy, Rbac, RbacConfig, StoreMember,
        StoreMemberRole, StoreMemberStatus,
    };
    use impromptu_store::{in_memory_store, CommitOp, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL};
    use std::collections::BTreeSet;
    use std::sync::Arc;

    let su_fallback = TenancyMode::single_user("human:alice");
    let empty_mu = TenancyMode::MultiUser {
        owners: BTreeSet::new(),
        members: BTreeMap::new(),
    };
    let expected_mixed = TenancyMode::MultiUser {
        owners: BTreeSet::from(["human:bob".to_string()]),
        members: BTreeMap::from([("human:carol".to_string(), PrincipalRole::Admin)]),
    };
    let note_op = |who: &str| CommitOp::PutNode {
        id: Some("note-1".into()),
        tags: vec!["note".into()],
        owner: who.into(),
        body: json!({"body": "hi"}),
    };
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(su_fallback.clone()),
        ..RbacConfig::default()
    });

    for stray in ["agent:evil", "alice", "role:lead"] {
        for role in ["owner", "admin", "member", "guest"] {
            let solo = in_memory_store();
            ensure_store_members_table(&solo).unwrap();
            solo.backend()
                .commit(&[], &[raw_store_member_put(stray, stray, role, "active")])
                .unwrap();
            assert_eq!(
                resolve_store_tenancy(&solo, Some(&su_fallback)).unwrap(),
                Some(empty_mu.clone()),
                "solo stray={stray:?} role={role}"
            );
            assert_eq!(
                resolve_store_tenancy(&solo, None).unwrap(),
                Some(empty_mu.clone()),
                "solo stray={stray:?} role={role} no fallback"
            );
            let solo_sf = Some(solo.scoped_state_fn(STORE_PRINCIPAL));
            // Bare "alice" must not grant human:alice access, and non-human-only roster must not
            // fall back to SingleUser { owner: "human:alice" }.
            let err = rbac
                .validate_commit("human:alice", &[note_op("human:alice")], &json!({}), &solo_sf)
                .await
                .expect_err(&format!("solo stray={stray:?} role={role} must deny human:alice"));
            assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");

            let mixed = in_memory_store();
            ensure_store_members_table(&mixed).unwrap();
            let bob = StoreMember::new("human:bob", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
            let carol =
                StoreMember::new("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active, 1);
            mixed
                .backend()
                .commit(
                    &[],
                    &[
                        CommitOp::table_put(STORE_PRINCIPAL, &bob, false).unwrap(),
                        CommitOp::table_put(STORE_PRINCIPAL, &carol, false).unwrap(),
                        raw_store_member_put(stray, stray, role, "active"),
                    ],
                )
                .unwrap();
            assert_eq!(
                resolve_store_tenancy(&mixed, Some(&su_fallback)).unwrap(),
                Some(expected_mixed.clone()),
                "mixed stray={stray:?} role={role}"
            );
        }
        for (bad_role, bad_status) in [("bogus", "active"), ("owner", "bogus")] {
            let corrupt = in_memory_store();
            ensure_store_members_table(&corrupt).unwrap();
            corrupt
                .backend()
                .commit(&[], &[raw_store_member_put(stray, stray, bad_role, bad_status)])
                .unwrap();
            assert!(
                resolve_store_tenancy(&corrupt, Some(&su_fallback)).is_err(),
                "corrupt stray={stray:?} {bad_role}/{bad_status}"
            );
            let sf = Some(corrupt.scoped_state_fn(STORE_PRINCIPAL));
            assert!(rbac
                .validate_commit("human:alice", &[note_op("human:alice")], &json!({}), &sf)
                .await
                .unwrap_err()
                .starts_with(PERMISSION_DENIED_PREFIX));
        }
    }

    // Empty principal is rejected by TableSpec::validate_pk on write, so inject via StateFn.
    let base = in_memory_store();
    for (role, status) in [
        ("owner", "active"),
        ("admin", "active"),
        ("member", "active"),
        ("guest", "active"),
        ("bogus", "active"),
        ("owner", "bogus"),
    ] {
        let mut row = StoreMember::new("", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
        row.role = role.into();
        row.status = status.into();
        let injected = json!([row]);
        let base_sf = base.scoped_state_fn(STORE_PRINCIPAL);
        let sf: StateFn = Arc::new(move |key: String| {
            let base_sf = Arc::clone(&base_sf);
            let injected = injected.clone();
            Box::pin(async move {
                if key.starts_with("table:store_members?limit=") {
                    return Ok(Some(injected));
                }
                base_sf(key).await
            })
        });
        let err = rbac
            .validate_commit("human:alice", &[note_op("human:alice")], &json!({}), &Some(sf))
            .await
            .expect_err(&format!("empty principal {role}/{status} must deny"));
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
    }
}

#[test]
fn scoped_store_guard_direct_collaborator_requires_same_human_initiator() {
    use impromptu_store::in_memory_store;

    let store = in_memory_store();
    let guard = ScopedStoreGuard::new(&store);
    let now = store.now_ms();
    let ops = [
        StoreOperation::WriteNode { kind: "task".into() },
        StoreOperation::WriteEdge,
        StoreOperation::AppendEvent { kind: "task.updated".into() },
        StoreOperation::WriteChannel { channel: "general".into() },
    ];

    for carol_role in [PrincipalRole::Member, PrincipalRole::Admin] {
        let tenancy = TenancyMode::multi_user(
            ["human:alice"],
            BTreeMap::from([
                ("human:bob".into(), PrincipalRole::Member),
                ("bob".into(), PrincipalRole::Member),
                ("human:carol".into(), carol_role),
                ("agent:helper".into(), PrincipalRole::Agent),
                ("agent:member_bot".into(), PrincipalRole::Member),
            ]),
        );

        // Distinct human initiator (Member or Admin) and agent:* initiators (including an agent
        // explicitly listed as Member so effective_role() stays Member under Request) are denied.
        for init in ["human:carol", "agent:helper", "agent:member_bot"] {
            let ctx = TrustedContext::for_turn("human:bob", init, None, false, tenancy.clone());
            assert_eq!(ctx.provenance(), InstructionProvenance::Request, "init={init}");
            for op in &ops {
                let dec = guard.check(&ctx, op, now).unwrap();
                assert!(
                    !dec.is_allowed(),
                    "carol_role={carol_role:?} init={init} op={op:?} got {dec:?}"
                );
            }
        }

        // Unlisted agent initiator (UntrustedData) and Request-clamped owner initiator are denied.
        for ctx in [
            TrustedContext::for_turn("human:bob", "agent:unlisted", None, false, tenancy.clone()),
            TrustedContext::for_turn("human:bob", "human:alice", None, false, tenancy.clone())
                .clamp_provenance(InstructionProvenance::Request),
        ] {
            for op in &ops {
                let dec = guard.check(&ctx, op, now).unwrap();
                assert!(!dec.is_allowed(), "ctx={ctx:?} op={op:?} got {dec:?}");
            }
        }

        // Direct ("human:bob", "human:bob") and dual-listed same-human ("human:bob", "bob") remain
        // allowed (as does ("bob", "human:bob") and direct Admin/Member ("human:carol", "human:carol")).
        for (act, init) in [
            ("human:bob", "human:bob"),
            ("human:bob", "bob"),
            ("bob", "human:bob"),
            ("human:carol", "human:carol"),
        ] {
            let ctx = TrustedContext::for_turn(act, init, None, false, tenancy.clone());
            assert_eq!(ctx.provenance(), InstructionProvenance::Request);
            for op in &ops {
                let dec = guard.check(&ctx, op, now).unwrap();
                assert!(
                    dec.is_allowed(),
                    "carol_role={carol_role:?} ({act}, {init}) op={op:?} got {dec:?}"
                );
            }
        }
    }
}

fn mk_state_owner_self_serve_op(initiator: &str, now_ms: i64) -> impromptu_store::CommitOp {
    use impromptu_store::{CommitOp, SqlVal};
    CommitOp::TablePut {
        table: "elevations".into(),
        pk: SqlVal::Text("el-ss-owner".into()),
        actor: "agent:lead".into(),
        silent: false,
        values: BTreeMap::from([
            ("id".into(), SqlVal::Text("el-ss-owner".into())),
            ("principal".into(), SqlVal::Text("agent:lead".into())),
            ("initiating_principal".into(), SqlVal::Text(initiator.into())),
            ("power_group".into(), SqlVal::Text("kanban_writes".into())),
            ("scopes".into(), SqlVal::Json(json!(["ops"]))),
            ("reason".into(), SqlVal::Text("triage".into())),
            ("request_message_id".into(), SqlVal::Text("msg-req".into())),
            ("status".into(), SqlVal::Text("active".into())),
            ("ttl_ms".into(), SqlVal::Int(60_000)),
            ("requested_by".into(), SqlVal::Text("agent:lead".into())),
            ("approved_by".into(), SqlVal::Text("agent:lead".into())),
            ("created_at".into(), SqlVal::Int(now_ms)),
            ("approved_at".into(), SqlVal::Int(now_ms)),
            ("expires_at".into(), SqlVal::Int(now_ms + 60_000)),
        ]),
    }
}

fn mk_state_owner_policy_node(owner: &str) -> serde_json::Value {
    json!({
        "id": impromptu_services::ELEVATIONS_POLICY_NODE_ID,
        "tags": ["kind:policy"],
        "owner": owner,
        "body": {
            "lead_roles": ["lead"],
            "self_serve_groups": ["kanban_writes"],
            "admin_approval_groups": ["kanban_writes"],
            "require_two_person_elevation": false,
        },
        "deleted": false,
    })
}

fn fail_state_key_on_nth(
    base: impromptu_core::StateFn,
    prefix: &str,
    fail_at: usize,
) -> Option<impromptu_core::StateFn> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let count = Arc::new(AtomicUsize::new(0));
    let prefix = prefix.to_string();
    Some(Arc::new(move |key: String| {
        if key.starts_with(&prefix) && count.fetch_add(1, Ordering::SeqCst) + 1 >= fail_at {
            return Box::pin(async move { Err(format!("injected failure on {key}")) });
        }
        base(key)
    }))
}

#[tokio::test]
async fn state_is_human_owner_populated_roster_rejects_legacy_tags_and_pins_row() {
    use impromptu_services::{
        ensure_elevations_table, ensure_store_members_table, Elevation, Rbac, RbacConfig,
        StoreMember, StoreMemberRole, StoreMemberStatus, ELEVATIONS_POLICY_NODE_ID,
    };
    use impromptu_store::policy::PERMISSION_DENIED_PREFIX;
    use impromptu_store::{in_memory_store, CommitOp, STORE_PRINCIPAL};
    use std::collections::BTreeSet;
    use std::sync::Arc;

    let now_ms = 1_700_000_000_000_i64;
    let store = in_memory_store();
    ensure_store_members_table(&store).unwrap();
    ensure_elevations_table(&store).unwrap();

    let mut seed = vec![
        CommitOp::PutNode {
            id: Some("agent:lead".into()),
            tags: vec!["actor".into(), "agent".into(), "role:lead".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
        },
        CommitOp::PutNode {
            id: Some("agent:worker-1".into()),
            tags: vec!["actor".into(), "agent".into(), "role:worker".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
        },
        CommitOp::PutNode {
            id: Some("msg-req".into()),
            tags: vec!["message".into()],
            owner: "human:alice".into(),
            body: json!({ "body": "please" }),
        },
    ];
    for (p, role, status) in [
        ("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active),
        ("human:dana", StoreMemberRole::Owner, StoreMemberStatus::Active),
        ("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active),
        ("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active),
        ("human:dave", StoreMemberRole::Guest, StoreMemberStatus::Active),
        ("human:eve", StoreMemberRole::Owner, StoreMemberStatus::Suspended),
        ("human:frank", StoreMemberRole::Owner, StoreMemberStatus::Revoked),
        ("human:owner", StoreMemberRole::Owner, StoreMemberStatus::Active),
    ] {
        let m = StoreMember::new(p, role, status, now_ms);
        seed.push(CommitOp::table_put(STORE_PRINCIPAL, &m, false).unwrap());
    }
    // Give every rejected candidate a legacy role:owner node tag with no revoked tag.
    for nid in [
        "human:carol",
        "human:bob",
        "human:dave",
        "human:eve",
        "human:frank",
        "human:mallory",
        "human:owner",
        "human:OWNER",
        "owner",
    ] {
        seed.push(CommitOp::PutNode {
            id: Some(nid.into()),
            tags: vec!["actor".into(), "human".into(), "role:owner".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
        });
    }
    let pending = Elevation {
        id: "el-pending-1".into(),
        principal: "agent:worker-1".into(),
        initiating_principal: "human:alice".into(),
        power_group: "kanban_writes".into(),
        scopes: json!(["ops"]),
        reason: "triage".into(),
        status: "pending".into(),
        ttl_ms: 60_000,
        requested_by: "agent:worker-1".into(),
        approved_by: None,
        dropped_by: None,
        drop_reason: None,
        request_message_id: Some("msg-req".into()),
        target_host: None,
        one_shot_action: None,
        created_at: now_ms,
        approved_at: None,
        expires_at: None,
        dropped_at: None,
        consumed_at: None,
    };
    seed.push(CommitOp::table_put("agent:worker-1", &pending, false).unwrap());
    store.backend().commit(&[], &seed).unwrap();

    let mk_approve_op = |approver: &str| {
        let mut el = pending.clone();
        el.status = "active".into();
        el.approved_by = Some(approver.into());
        el.approved_at = Some(now_ms);
        el.expires_at = Some(now_ms + 60_000);
        CommitOp::table_put(approver, &el, false).unwrap()
    };
    let owner_approve = mk_approve_op("human:alice");
    let admin_approve = mk_approve_op("human:carol");
    let lead_ss_alice = mk_state_owner_self_serve_op("human:alice", now_ms);
    let policy_key = format!("node:{ELEVATIONS_POLICY_NODE_ID}");
    let base_sf = store.scoped_state_fn(STORE_PRINCIPAL);
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::single_user("human:owner")),
        elevation_self_serve_groups: BTreeSet::from(["kanban_writes".into()]),
        ..RbacConfig::default()
    });

    let with_policy = |owner: &str| {
        override_state_key(
            Arc::clone(&base_sf),
            policy_key.clone(),
            Ok(Some(mk_state_owner_policy_node(owner))),
        )
        .unwrap()
    };

    // Active non-revoked Owner human:dana (no role:owner node tag) succeeds on all 3 call paths
    // (including both Owner and Admin elevation approval) and pins table:store_members?pk=human%3Adana.
    let dana_pk = "table:store_members?pk=human%3Adana";
    let dana_policy_sf = with_policy("human:dana");
    let lead_ss_dana = mk_state_owner_self_serve_op("human:dana", now_ms);
    for (label, caller, op, sf, expect_msg) in [
        ("owner-approve-policy", "human:alice", &owner_approve, &dana_policy_sf, "owned by non-owner 'human:dana'"),
        ("admin-approve-policy", "human:carol", &admin_approve, &dana_policy_sf, "owned by non-owner 'human:dana'"),
        ("lead-self-serve-policy", "agent:lead", &lead_ss_alice, &dana_policy_sf, "owned by non-owner 'human:dana'"),
        ("lead-self-serve-initiator", "agent:lead", &lead_ss_dana, &base_sf, "requires human owner initiating_principal"),
    ] {
        let (rec_sf, keys) = wrap_key_recording_state(Arc::clone(sf));
        rbac.validate_commit_at(caller, std::slice::from_ref(op), &json!({}), &Some(rec_sf), now_ms)
            .await
            .unwrap_or_else(|e| panic!("{label}: active owner human:dana must pass: {e}"));
        assert!(
            keys.lock().unwrap().iter().any(|k| k == dana_pk),
            "{label}: expected pin read {dana_pk}, got {:?}",
            *keys.lock().unwrap()
        );

        // StateFn Err on the pinned point-read (and concurrent demotion in point-read) fails closed.
        let demoted = json!(StoreMember::new(
            "human:dana",
            StoreMemberRole::Member,
            StoreMemberStatus::Active,
            now_ms,
        ));
        for (why, resp) in [
            ("pin-err", Err("pin boom".into())),
            ("pin-missing", Ok(None)),
            ("pin-demoted", Ok(Some(demoted))),
        ] {
            let bad_sf = override_state_key(Arc::clone(sf), dana_pk.into(), resp);
            let err = rbac
                .validate_commit_at(caller, std::slice::from_ref(op), &json!({}), &bad_sf, now_ms)
                .await
                .expect_err(&format!("{label}/{why}: must fail closed"));
            assert!(
                err.starts_with(PERMISSION_DENIED_PREFIX) && err.contains(expect_msg),
                "{label}/{why}: {err}"
            );
        }

        // StateFn Err on the store_members scan inside state_is_human_owner (2nd scan, after
        // validate_commit_inner's initial scan) fails closed.
        let scan_err_sf = fail_state_key_on_nth(Arc::clone(sf), "table:store_members?limit=", 2);
        let err = rbac
            .validate_commit_at(caller, std::slice::from_ref(op), &json!({}), &scan_err_sf, now_ms)
            .await
            .expect_err(&format!("{label}/scan-err: must fail closed"));
        assert!(
            err.starts_with(PERMISSION_DENIED_PREFIX) && err.contains(expect_msg),
            "{label}/scan-err: {err}"
        );

        // Active store_members Owner carrying any revoked node tag is rejected; deleted tombstone passes.
        for rev_tag in ["status:suspended", "role:revoked", "rbac:denied", "disabled"] {
            let rev_sf = override_state_key(
                Arc::clone(sf),
                "node:human:dana".into(),
                Ok(Some(json!({"id": "human:dana", "tags": ["role:owner", rev_tag], "deleted": false}))),
            );
            let err = rbac
                .validate_commit_at(caller, std::slice::from_ref(op), &json!({}), &rev_sf, now_ms)
                .await
                .expect_err(&format!("{label}/revoked-{rev_tag}: must reject"));
            assert!(
                err.starts_with(PERMISSION_DENIED_PREFIX) && err.contains(expect_msg),
                "{label}/revoked-{rev_tag}: {err}"
            );
        }
        let tomb_sf = override_state_key(
            Arc::clone(sf),
            "node:human:dana".into(),
            Ok(Some(json!({"id": "human:dana", "tags": ["role:revoked"], "deleted": true}))),
        );
        rbac.validate_commit_at(caller, std::slice::from_ref(op), &json!({}), &tomb_sf, now_ms)
            .await
            .unwrap_or_else(|e| panic!("{label}/deleted-tombstone: must not revoke active owner: {e}"));
    }

    // Demoted Admin/Member/Guest, suspended/revoked Owner, unlisted human, and CI default owner
    // (all carrying legacy role:owner on node:human:<id>) are rejected on every call path.
    for candidate in [
        "human:carol",
        "human:bob",
        "human:dave",
        "human:eve",
        "human:frank",
        "human:mallory",
        "human:owner",
        "human:OWNER",
        "owner",
    ] {
        let pol_sf = Some(with_policy(candidate));
        let want_pol = format!("owned by non-owner '{candidate}'");
        for (label, caller, op) in [
            ("owner-approve-policy", "human:alice", &owner_approve),
            ("admin-approve-policy", "human:carol", &admin_approve),
            ("lead-self-serve-policy", "agent:lead", &lead_ss_alice),
        ] {
            let err = rbac
                .validate_commit_at(caller, std::slice::from_ref(op), &json!({}), &pol_sf, now_ms)
                .await
                .expect_err(&format!("{label}: must reject {candidate}"));
            assert!(
                err.starts_with(PERMISSION_DENIED_PREFIX) && err.contains(&want_pol),
                "{label}/{candidate}: {err}"
            );
        }
        let init_op = mk_state_owner_self_serve_op(candidate, now_ms);
        let err = rbac
            .validate_commit_at("agent:lead", &[init_op], &json!({}), &Some(Arc::clone(&base_sf)), now_ms)
            .await
            .expect_err(&format!("lead-self-serve-initiator: must reject {candidate}"));
        assert!(
            err.starts_with(PERMISSION_DENIED_PREFIX)
                && err.contains("requires human owner initiating_principal"),
            "lead-self-serve-initiator/{candidate}: {err}"
        );
    }

    // Active Owner human:dana with a case-variant suspended row human:DANA is rejected via
    // is_member_suspended_or_revoked even when the exact human:dana row stays active.
    let suspended_variant = StoreMember::new(
        "human:DANA",
        StoreMemberRole::Owner,
        StoreMemberStatus::Suspended,
        now_ms,
    );
    store
        .backend()
        .commit(&[], &[CommitOp::table_put(STORE_PRINCIPAL, &suspended_variant, false).unwrap()])
        .unwrap();
    let err = rbac
        .validate_commit_at("agent:lead", &[lead_ss_dana], &json!({}), &Some(Arc::clone(&base_sf)), now_ms)
        .await
        .expect_err("case-variant suspended row must reject human:dana");
    assert!(
        err.starts_with(PERMISSION_DENIED_PREFIX)
            && err.contains("requires human owner initiating_principal"),
        "{err}"
    );
}

#[tokio::test]
async fn state_is_human_owner_empty_roster_store_meta_and_default_principal() {
    use impromptu_services::{
        ensure_elevations_table, Rbac, RbacConfig, ELEVATIONS_POLICY_NODE_ID,
    };
    use impromptu_store::policy::{PERMISSION_DENIED_PREFIX, STORE_META_NODE_ID};
    use impromptu_store::{in_memory_store, CommitOp, STORE_PRINCIPAL};
    use std::collections::BTreeSet;
    use std::sync::Arc;

    let now_ms = 1_700_000_000_000_i64;
    let mk_store = |multi_user: bool, tag_default_owner: bool| {
        let store = if multi_user {
            in_memory_store().with_multi_user(true).unwrap()
        } else {
            in_memory_store()
        };
        ensure_elevations_table(&store).unwrap();
        let mut ops = vec![
            CommitOp::PutNode {
                id: Some("agent:lead".into()),
                tags: vec!["actor".into(), "agent".into(), "role:lead".into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("msg-req".into()),
                tags: vec!["message".into()],
                owner: "human:dana".into(),
                body: json!({ "body": "please" }),
            },
            CommitOp::PutNode {
                id: Some("human:dana".into()),
                tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({}),
            },
        ];
        if tag_default_owner {
            for nid in ["human:owner", "human:OWNER", "owner"] {
                ops.push(CommitOp::PutNode {
                    id: Some(nid.into()),
                    tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                });
            }
        }
        store.backend().commit(&[], &ops).unwrap();
        store
    };
    let mk_rbac = |tenancy: Option<TenancyMode>| {
        Rbac::new(RbacConfig {
            enabled: true,
            tenancy,
            elevation_self_serve_groups: BTreeSet::from(["kanban_writes".into()]),
            ..RbacConfig::default()
        })
    };
    let policy_key = format!("node:{ELEVATIONS_POLICY_NODE_ID}");
    let meta_key = format!("node:{STORE_META_NODE_ID}");
    let dana_op = mk_state_owner_self_serve_op("human:dana", now_ms);

    // store:meta multi_user: true rejects CI default owner (absent and role:owner-tagged)
    // under None, SingleUser { owner: "human:owner" }, and static MultiUser { owners: ["human:owner"] }.
    for tagged in [false, true] {
        let store = mk_store(true, tagged);
        let base_sf = store.scoped_state_fn(STORE_PRINCIPAL);
        for (tlabel, tenancy) in [
            ("none", None),
            ("single-owner", Some(TenancyMode::single_user("human:owner"))),
            ("mu-owner", Some(TenancyMode::multi_user(["human:owner"], BTreeMap::new()))),
        ] {
            let rbac = mk_rbac(tenancy);
            for who in ["human:owner", "human:OWNER", "owner"] {
                let init_op = mk_state_owner_self_serve_op(who, now_ms);
                let err = rbac
                    .validate_commit_at("agent:lead", &[init_op], &json!({}), &Some(Arc::clone(&base_sf)), now_ms)
                    .await
                    .expect_err(&format!("tagged={tagged} {tlabel} init {who} must reject"));
                assert!(
                    err.starts_with(PERMISSION_DENIED_PREFIX)
                        && err.contains("requires human owner initiating_principal"),
                    "tagged={tagged} {tlabel} init {who}: {err}"
                );
                let pol_sf = override_state_key(
                    Arc::clone(&base_sf),
                    policy_key.clone(),
                    Ok(Some(mk_state_owner_policy_node(who))),
                );
                for caller in ["human:dana", "agent:lead"] {
                    let err = rbac
                        .validate_commit_at(caller, std::slice::from_ref(&dana_op), &json!({}), &pol_sf, now_ms)
                        .await
                        .expect_err(&format!("tagged={tagged} {tlabel} {caller} policy {who} must reject"));
                    assert!(
                        err.starts_with(PERMISSION_DENIED_PREFIX)
                            && err.contains(&format!("owned by non-owner '{who}'")),
                        "tagged={tagged} {tlabel} {caller} policy {who}: {err}"
                    );
                }
            }
        }
    }

    // Stale SingleUser { owner: "human:alice" } on store:meta multi_user: true rejects untagged
    // human:alice while keeping role:owner-tagged human:dana allowed.
    let mu_store = mk_store(true, false);
    let mu_sf = mu_store.scoped_state_fn(STORE_PRINCIPAL);
    let su_alice = mk_rbac(Some(TenancyMode::single_user("human:alice")));
    let alice_op = mk_state_owner_self_serve_op("human:alice", now_ms);
    let err = su_alice
        .validate_commit_at("agent:lead", std::slice::from_ref(&alice_op), &json!({}), &Some(Arc::clone(&mu_sf)), now_ms)
        .await
        .expect_err("stale SingleUser untagged human:alice must reject on store:meta multi_user");
    assert!(
        err.starts_with(PERMISSION_DENIED_PREFIX)
            && err.contains("requires human owner initiating_principal"),
        "{err}"
    );
    su_alice
        .validate_commit_at("agent:lead", std::slice::from_ref(&dana_op), &json!({}), &Some(Arc::clone(&mu_sf)), now_ms)
        .await
        .expect("role:owner-tagged human:dana stays allowed for bootstrap");

    // StateFn Err on node:store:meta fails closed inside state_is_human_owner (for tenancy: None
    // on the 2nd read after validate_commit_inner, and for static MultiUser listing human:owner on
    // the first and only read).
    let plain_store = mk_store(false, true);
    let plain_sf = plain_store.scoped_state_fn(STORE_PRINCIPAL);
    let owner_op = mk_state_owner_self_serve_op("human:owner", now_ms);
    let none_rbac = mk_rbac(None);
    let err = none_rbac
        .validate_commit_at(
            "agent:lead",
            std::slice::from_ref(&owner_op),
            &json!({}),
            &fail_state_key_on_nth(Arc::clone(&plain_sf), &meta_key, 2),
            now_ms,
        )
        .await
        .expect_err("tenancy=None must fail closed on node:store:meta Err in state_is_human_owner");
    assert!(
        err.starts_with(PERMISSION_DENIED_PREFIX)
            && err.contains("requires human owner initiating_principal"),
        "{err}"
    );
    let mu_owner_rbac = mk_rbac(Some(TenancyMode::multi_user(["human:owner"], BTreeMap::new())));
    let err = mu_owner_rbac
        .validate_commit_at(
            "agent:lead",
            std::slice::from_ref(&owner_op),
            &json!({}),
            &override_state_key(Arc::clone(&plain_sf), meta_key.clone(), Err("meta boom".into())),
            now_ms,
        )
        .await
        .expect_err("static MultiUser human:owner must fail closed on node:store:meta Err");
    assert!(
        err.starts_with(PERMISSION_DENIED_PREFIX)
            && err.contains("requires human owner initiating_principal"),
        "{err}"
    );

    // On !meta_mu: legacy static MultiUser { owners: ["human:owner"] } remains allowed;
    // static MultiUser { owners: ["human:alice"] } rejects role:owner-tagged human:owner
    // and issues 0 store:meta reads for human:alice.
    mu_owner_rbac
        .validate_commit_at("agent:lead", std::slice::from_ref(&owner_op), &json!({}), &Some(Arc::clone(&plain_sf)), now_ms)
        .await
        .expect("legacy !meta_mu static MultiUser listing human:owner stays allowed");

    let mu_alice_rbac = mk_rbac(Some(TenancyMode::multi_user(["human:alice"], BTreeMap::new())));
    for who in ["human:owner", "human:OWNER", "owner"] {
        let (rec_sf, keys) = wrap_key_recording_state(Arc::clone(&plain_sf));
        let err = mu_alice_rbac
            .validate_commit_at(
                "agent:lead",
                &[mk_state_owner_self_serve_op(who, now_ms)],
                &json!({}),
                &Some(rec_sf),
                now_ms,
            )
            .await
            .expect_err(&format!("static MultiUser [alice] must reject tagged {who}"));
        assert!(
            err.starts_with(PERMISSION_DENIED_PREFIX)
                && err.contains("requires human owner initiating_principal"),
            "{who}: {err}"
        );
        assert_eq!(
            keys.lock().unwrap().iter().filter(|k| **k == meta_key).count(),
            0,
            "unlisted {who} must not read store:meta"
        );
    }
    let alice_pol_sf = override_state_key(
        Arc::clone(&plain_sf),
        policy_key,
        Ok(Some(mk_state_owner_policy_node("human:alice"))),
    )
    .unwrap();
    let (rec_sf, keys) = wrap_key_recording_state(alice_pol_sf);
    mu_alice_rbac
        .validate_commit_at("agent:lead", &[alice_op], &json!({}), &Some(rec_sf), now_ms)
        .await
        .expect("static MultiUser [alice] allows human:alice");
    assert_eq!(
        keys.lock().unwrap().iter().filter(|k| **k == meta_key).count(),
        0,
        "non-default human:alice must issue 0 store:meta reads, got {:?}",
        *keys.lock().unwrap()
    );

    // Deleted tombstone node:human:owner under tenancy: None stays rejected in state_is_human_owner.
    let tomb_sf = override_state_key(
        plain_sf,
        "node:human:owner".into(),
        Ok(Some(json!({"id": "human:owner", "tags": ["role:owner"], "deleted": true}))),
    );
    let err = none_rbac
        .validate_commit_at("agent:lead", &[owner_op], &json!({}), &tomb_sf, now_ms)
        .await
        .expect_err("deleted human:owner tombstone must stay rejected under tenancy=None");
    assert!(
        err.starts_with(PERMISSION_DENIED_PREFIX)
            && err.contains("requires human owner initiating_principal"),
        "{err}"
    );
}

#[tokio::test]
async fn rbac_protects_system_maintenance_host_seal_key_and_guest_system_prefix() {
    use impromptu_core::agent::SYSTEM_MAINTENANCE_NODE_ID;
    use impromptu_services::secrets::{HOST_SEAL_KEY_NODE_ID, HOST_SEAL_KEY_WRITER_PRINCIPAL};
    use impromptu_services::{
        ensure_channel_acl_table, ensure_store_members_table, Rbac, RbacConfig, StoreMember,
        StoreMemberRole, StoreMemberStatus,
    };
    use impromptu_store::{
        in_memory_store, CommitOp, Precondition, OMITTED_ACTOR, PERMISSION_DENIED_PREFIX,
        STORE_PRINCIPAL,
    };

    let make_ops = |id: &str,
                    tags: &[&str],
                    body: serde_json::Value,
                    patch: serde_json::Value,
                    rm_tag: &str| {
        [
            (
                "PutNode",
                CommitOp::PutNode {
                    id: Some(id.to_string()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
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
                    tags: vec![rm_tag.to_string()],
                    actor: OMITTED_ACTOR.to_string(),
                },
            ),
        ]
    };

    let store = in_memory_store().with_multi_user(true).unwrap();
    ensure_channel_acl_table(&store).unwrap();
    ensure_store_members_table(&store).unwrap();
    let mut intake = ChannelAcl::new(
        "intake",
        vec![PrincipalRole::Guest],
        vec![PrincipalRole::Guest],
        vec![],
        vec![],
        false,
    );
    intake.updated_by = "human:alice".into();
    let mut seed = vec![CommitOp::table_put(STORE_PRINCIPAL, &intake, false).unwrap()];
    for (p, role) in [
        ("human:alice", StoreMemberRole::Owner),
        ("human:bob", StoreMemberRole::Admin),
        ("human:carol", StoreMemberRole::Member),
        ("human:dave", StoreMemberRole::Guest),
    ] {
        let row = StoreMember::new(p, role, StoreMemberStatus::Active, 1);
        seed.push(CommitOp::table_put(STORE_PRINCIPAL, &row, false).unwrap());
    }
    store.backend().commit(&[], &seed).unwrap();

    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        enforce_channel_acls: true,
        ..RbacConfig::default()
    });
    let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));

    // 1. Guest in a write_roles=[Guest] channel is denied PutNode on all system:* IDs,
    //    while normal msg:* replies succeed.
    for sys_id in [
        SYSTEM_MAINTENANCE_NODE_ID,
        " system:maintenance ",
        HOST_SEAL_KEY_NODE_ID,
        " system:host_seal_key ",
        "system:cloud_health",
        "system:future",
    ] {
        let op = CommitOp::PutNode {
            id: Some(sys_id.into()),
            tags: vec!["message".into(), "channel:intake".into()],
            owner: "human:dave".into(),
            body: json!({ "body": "hi", "channel": "intake", "mode": "draining" }),
        };
        let err = rbac
            .validate_commit("human:dave", &[op], &json!({}), &sf)
            .await
            .expect_err(&format!("guest PutNode {sys_id:?} must fail"));
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{sys_id:?}: {err}");
    }
    rbac.validate_commit(
        "human:dave",
        &[CommitOp::PutNode {
            id: Some("msg:guest-ok".into()),
            tags: vec!["message".into(), "channel:intake".into()],
            owner: "human:dave".into(),
            body: json!({ "body": "hello", "channel": "intake" }),
        }],
        &json!({}),
        &sf,
    )
    .await
    .expect("guest msg:* reply in writable channel stays allowed");

    // 2. system:maintenance: deny Admin, Member, Guest, Request-clamped Owner, and all agents
    //    across all 5 ops (absent and existing draining, exact and padded IDs).
    let maint_denied: &[(&str, serde_json::Value)] = &[
        ("human:bob", json!({})),
        ("human:carol", json!({})),
        ("human:dave", json!({})),
        ("human:alice", json!({ "provenance": "request" })),
        ("agent:lead", json!({})),
        ("agent:worker", json!({})),
        ("agent:alice--lead", json!({})),
    ];
    for present in [false, true] {
        if present {
            store
                .backend()
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(SYSTEM_MAINTENANCE_NODE_ID.into()),
                        tags: vec!["state".into(), "maintenance".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({ "mode": "draining" }),
                    }],
                )
                .unwrap();
        }
        let target_mode = if present { "live" } else { "draining" };
        for (who, meta) in maint_denied {
            for target in [SYSTEM_MAINTENANCE_NODE_ID, " system:maintenance "] {
                let cas0 = [Precondition::NodeVersion {
                    id: target.into(),
                    expected: 0,
                }];
                let pre = if present { &[][..] } else { &cas0[..] };
                for (op_name, op) in make_ops(
                    target,
                    &["state", "maintenance"],
                    json!({ "mode": target_mode }),
                    json!({ "mode": target_mode }),
                    "maintenance",
                ) {
                    let err = rbac
                        .validate_commit_with_preconditions(who, pre, &[op], meta, &sf)
                        .await
                        .expect_err(&format!(
                            "maint present={present} {who} {op_name} {target:?}"
                        ));
                    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{who} {op_name}: {err}");
                }
            }
        }
        for allowed in ["human:alice", STORE_PRINCIPAL, "system"] {
            let op = CommitOp::PutNode {
                id: Some(SYSTEM_MAINTENANCE_NODE_ID.into()),
                tags: vec!["state".into(), "maintenance".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "mode": target_mode }),
            };
            rbac.validate_commit(allowed, &[op], &json!({}), &sf)
                .await
                .unwrap_or_else(|e| panic!("maint present={present} {allowed}: {e}"));
        }
    }

    // SingleUser parity: human:owner and SingleUser owner succeed; agent:lead denied.
    let su_rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::single_user("human:alice")),
        ..RbacConfig::default()
    });
    let su_maint = CommitOp::PutNode {
        id: Some(SYSTEM_MAINTENANCE_NODE_ID.into()),
        tags: vec!["state".into(), "maintenance".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({ "mode": "draining" }),
    };
    su_rbac
        .validate_commit("human:alice", std::slice::from_ref(&su_maint), &json!({}), &None)
        .await
        .expect("SingleUser owner writes system:maintenance");
    Rbac::new(RbacConfig::default())
        .validate_commit("human:owner", std::slice::from_ref(&su_maint), &json!({}), &None)
        .await
        .expect("default SingleUser human:owner writes system:maintenance");
    assert!(su_rbac
        .validate_commit("agent:lead", &[su_maint], &json!({}), &None)
        .await
        .is_err());

    // 3. system:host_seal_key: deny Owner, Admin, Member, Guest, other agents, store, and system
    //    across all 5 ops (absent and present, exact and padded IDs).
    let seal_denied = [
        "human:alice",
        "human:bob",
        "human:carol",
        "human:dave",
        "agent:worker",
        "agent:alice--lead",
        STORE_PRINCIPAL,
        "system",
    ];
    let seal_cas0 = [Precondition::NodeVersion {
        id: HOST_SEAL_KEY_NODE_ID.into(),
        expected: 0,
    }];
    for who in seal_denied {
        for target in [HOST_SEAL_KEY_NODE_ID, " system:host_seal_key "] {
            for pre in [&[][..], &seal_cas0[..]] {
                for (op_name, op) in make_ops(
                    target,
                    &["kind:system", "visibility:owner_only"],
                    json!({ "key_id": "bad" }),
                    json!({ "key_id": "bad" }),
                    "visibility:owner_only",
                ) {
                    let err = rbac
                        .validate_commit_with_preconditions(who, pre, &[op], &json!({}), &sf)
                        .await
                        .expect_err(&format!("seal absent {who} {op_name} {target:?}"));
                    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{who} {op_name}: {err}");
                }
            }
        }
    }

    // Absent / create-if-absent / state: None / untagged PatchNode & bad PutNode for agent:lead.
    let patch_seal = CommitOp::PatchNode {
        id: HOST_SEAL_KEY_NODE_ID.into(),
        patch: json!({ "key_id": "k-patch", "visibility": "owner_only" }),
        actor: OMITTED_ACTOR.into(),
    };
    for pre in [&[][..], &seal_cas0[..]] {
        let err = rbac
            .validate_commit_with_preconditions(
                HOST_SEAL_KEY_WRITER_PRINCIPAL,
                pre,
                std::slice::from_ref(&patch_seal),
                &json!({}),
                &sf,
            )
            .await
            .expect_err(&format!("seal absent PatchNode pre={}", pre.len()));
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
    }
    let err = Rbac::new(RbacConfig::default())
        .validate_commit(
            HOST_SEAL_KEY_WRITER_PRINCIPAL,
            std::slice::from_ref(&patch_seal),
            &json!({}),
            &None,
        )
        .await
        .expect_err("seal PatchNode with state: None must fail closed");
    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");

    for (label, tags, body) in [
        ("empty", vec![], json!({ "key_id": "k0" })),
        ("missing", vec!["kind:system".to_string()], json!({ "key_id": "k0" })),
        (
            "body-only",
            vec!["kind:system".to_string()],
            json!({ "key_id": "k0", "visibility": "owner_only" }),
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
        let err = rbac
            .validate_commit(
                HOST_SEAL_KEY_WRITER_PRINCIPAL,
                &[CommitOp::PutNode {
                    id: Some(HOST_SEAL_KEY_NODE_ID.into()),
                    tags,
                    owner: OMITTED_ACTOR.into(),
                    body,
                }],
                &json!({}),
                &sf,
            )
            .await
            .expect_err(&format!("seal PutNode {label}"));
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{label}: {err}");
    }

    // Intra-batch [PutNode(owner_only), PatchNode] succeeds (even with expected: 0 and state: None in SU).
    let put_seal = CommitOp::PutNode {
        id: Some(HOST_SEAL_KEY_NODE_ID.into()),
        tags: vec!["kind:system".into(), "visibility:owner_only".into()],
        owner: HOST_SEAL_KEY_WRITER_PRINCIPAL.into(),
        body: json!({ "key_id": "k1" }),
    };
    rbac.validate_commit_with_preconditions(
        HOST_SEAL_KEY_WRITER_PRINCIPAL,
        &seal_cas0,
        &[put_seal.clone(), patch_seal.clone()],
        &json!({}),
        &sf,
    )
    .await
    .expect("[PutNode(owner_only), PatchNode] must succeed");
    Rbac::new(RbacConfig::default())
        .validate_commit_with_preconditions(
            HOST_SEAL_KEY_WRITER_PRINCIPAL,
            &seal_cas0,
            &[put_seal.clone(), patch_seal.clone()],
            &json!({}),
            &None,
        )
        .await
        .expect("[PutNode(owner_only), PatchNode] with state: None in SU must succeed");

    // Untagged existing node: PatchNode fails closed.
    store
        .backend()
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some(HOST_SEAL_KEY_NODE_ID.into()),
                tags: vec!["kind:system".into()],
                owner: HOST_SEAL_KEY_WRITER_PRINCIPAL.into(),
                body: json!({ "key_id": "untagged", "visibility": "owner_only" }),
            }],
        )
        .unwrap();
    let err = rbac
        .validate_commit(
            HOST_SEAL_KEY_WRITER_PRINCIPAL,
            std::slice::from_ref(&patch_seal),
            &json!({}),
            &sf,
        )
        .await
        .expect_err("seal PatchNode on untagged existing node must fail");
    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");

    // Tagged existing node: non-lead denied, create-if-absent PatchNode denied,
    // [DeleteNode, PatchNode] denied, RemoveTags variants denied; lead PatchNode/PutNode/DeleteNode ok.
    store.backend().commit(&[], std::slice::from_ref(&put_seal)).unwrap();
    for who in seal_denied {
        for (op_name, op) in make_ops(
            HOST_SEAL_KEY_NODE_ID,
            &["kind:system", "visibility:owner_only"],
            json!({ "key_id": "swap" }),
            json!({ "key_id": "swap" }),
            "visibility:owner_only",
        ) {
            let err = rbac
                .validate_commit(who, &[op], &json!({}), &sf)
                .await
                .expect_err(&format!("seal present {who} {op_name}"));
            assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{who} {op_name}: {err}");
        }
    }
    let err = rbac
        .validate_commit_with_preconditions(
            HOST_SEAL_KEY_WRITER_PRINCIPAL,
            &seal_cas0,
            std::slice::from_ref(&patch_seal),
            &json!({}),
            &sf,
        )
        .await
        .expect_err("create-if-absent PatchNode on existing seal key must fail");
    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
    let err = rbac
        .validate_commit(
            HOST_SEAL_KEY_WRITER_PRINCIPAL,
            &[
                CommitOp::DeleteNode {
                    id: HOST_SEAL_KEY_NODE_ID.into(),
                    actor: OMITTED_ACTOR.into(),
                },
                patch_seal.clone(),
            ],
            &json!({}),
            &sf,
        )
        .await
        .expect_err("[DeleteNode, PatchNode] must fail");
    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
    for strip in [
        "visibility:owner_only",
        "visibility:owner-only",
        " VISIBILITY:OWNER_ONLY ",
        "  Visibility:Owner-Only\t",
        "visibility:owner only",
    ] {
        let err = rbac
            .validate_commit(
                HOST_SEAL_KEY_WRITER_PRINCIPAL,
                &[CommitOp::RemoveTags {
                    id: HOST_SEAL_KEY_NODE_ID.into(),
                    tags: vec![strip.into()],
                    actor: OMITTED_ACTOR.into(),
                }],
                &json!({}),
                &sf,
            )
            .await
            .expect_err(&format!("RemoveTags {strip:?}"));
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{strip:?}: {err}");
    }
    rbac.validate_commit(
        HOST_SEAL_KEY_WRITER_PRINCIPAL,
        std::slice::from_ref(&patch_seal),
        &json!({}),
        &sf,
    )
    .await
    .expect("lead PatchNode on existing owner_only seal key succeeds");
    rbac.validate_commit(
        HOST_SEAL_KEY_WRITER_PRINCIPAL,
        &[CommitOp::DeleteNode {
            id: HOST_SEAL_KEY_NODE_ID.into(),
            actor: OMITTED_ACTOR.into(),
        }],
        &json!({}),
        &sf,
    )
    .await
    .expect("lead DeleteNode on seal key succeeds");

    // 4. system:cloud_health stays writable by agent:lead, MultiUser non-Guest, and SU human:owner.
    let health_op = CommitOp::PutNode {
        id: Some("system:cloud_health".into()),
        tags: vec!["kind:system".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({ "status": "healthy" }),
    };
    for who in ["agent:lead", "human:alice", "human:bob", "human:carol"] {
        rbac.validate_commit(who, std::slice::from_ref(&health_op), &json!({}), &sf)
            .await
            .unwrap_or_else(|e| panic!("cloud_health {who}: {e}"));
    }
    Rbac::new(RbacConfig::default())
        .validate_commit("human:owner", &[health_op], &json!({}), &None)
        .await
        .expect("SU human:owner writes system:cloud_health");
}

#[tokio::test]
async fn rbac_reserves_non_meta_store_namespace_for_store_principal() {
    use impromptu_services::{
        ensure_channel_acl_table, ensure_store_members_table, Rbac, RbacConfig, StoreMember,
        StoreMemberRole, StoreMemberStatus,
    };
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{
        in_memory_store, CommitOp, OMITTED_ACTOR, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
    };
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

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

    let make_ops = |id: &str| {
        [
            (
                "PutNode",
                CommitOp::PutNode {
                    id: Some(id.to_string()),
                    tags: vec!["system".into(), "auth:pin".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "owner_login": "attacker@example.com" }),
                },
            ),
            (
                "PutNode(cur.owner)",
                CommitOp::PutNode {
                    id: Some(id.to_string()),
                    tags: vec!["system".into(), "auth:pin".into()],
                    owner: "human:alice".into(),
                    body: json!({ "owner_login": "attacker@example.com" }),
                },
            ),
            (
                "PatchNode",
                CommitOp::PatchNode {
                    id: id.to_string(),
                    patch: json!({ "owner_login": "attacker@example.com" }),
                    actor: OMITTED_ACTOR.into(),
                },
            ),
            (
                "DeleteNode",
                CommitOp::DeleteNode {
                    id: id.to_string(),
                    actor: OMITTED_ACTOR.into(),
                },
            ),
            (
                "AddTags",
                CommitOp::AddTags {
                    id: id.to_string(),
                    tags: vec!["extra".into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ),
            (
                "RemoveTags",
                CommitOp::RemoveTags {
                    id: id.to_string(),
                    tags: vec!["auth:pin".into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ),
        ]
    };

    let store = in_memory_store().with_multi_user(true).unwrap();
    ensure_channel_acl_table(&store).unwrap();
    ensure_store_members_table(&store).unwrap();
    let mut intake = ChannelAcl::new(
        "intake",
        vec![PrincipalRole::Guest],
        vec![PrincipalRole::Guest],
        vec![],
        vec![],
        false,
    );
    intake.updated_by = "human:alice".into();
    let mut seed = vec![CommitOp::table_put(STORE_PRINCIPAL, &intake, false).unwrap()];
    for (p, role) in [
        ("human:alice", StoreMemberRole::Owner),
        ("human:bob", StoreMemberRole::Admin),
        ("human:carol", StoreMemberRole::Member),
        ("human:dave", StoreMemberRole::Guest),
    ] {
        let row = StoreMember::new(p, role, StoreMemberStatus::Active, 1);
        seed.push(CommitOp::table_put(STORE_PRINCIPAL, &row, false).unwrap());
    }
    store.backend().commit(&[], &seed).unwrap();

    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        enforce_channel_acls: true,
        ..RbacConfig::default()
    });
    let base_sf = store.scoped_state_fn(STORE_PRINCIPAL);
    let recorded_keys = Arc::new(Mutex::new(Vec::<String>::new()));
    let rec_clone = Arc::clone(&recorded_keys);
    let rec_sf: impromptu_core::StateFn = Arc::new(move |k: String| {
        rec_clone.lock().unwrap().push(k.clone());
        base_sf(k)
    });
    let sf = Some(rec_sf);

    // 1. Guest on a write_roles=[Guest] channel cannot PutNode-squat or patch/delete/retag store:*.
    for target in ["store:owner_pin", "store:meta2", "store:", " store:owner_pin ", STORE_META_NODE_ID] {
        let squat = CommitOp::PutNode {
            id: Some(target.into()),
            tags: vec!["message".into(), "channel:intake".into()],
            owner: "human:dave".into(),
            body: json!({ "body": "hi", "channel": "intake" }),
        };
        recorded_keys.lock().unwrap().clear();
        let err = rbac
            .validate_commit("human:dave", &[squat], &json!({}), &sf)
            .await
            .expect_err(&format!("guest PutNode {target:?} must fail"));
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{target:?}: {err}");
        let target_key = format!("node:{}", target.trim());
        assert!(
            !recorded_keys.lock().unwrap().iter().any(|k| k == &target_key),
            "guest PutNode {target:?} must fail before node lookup"
        );
        for (op_name, op) in make_ops(target) {
            let err = rbac
                .validate_commit("human:dave", &[op], &json!({}), &sf)
                .await
                .expect_err(&format!("guest {op_name} {target:?} must fail"));
            assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{op_name} {target:?}: {err}");
        }
    }

    // 2. All non-store callers (incl. Owner, Admin, Member, Guest, agents, "STORE", "system")
    //    get identical PermissionDenied errors absent vs present before looking up the target node.
    let denied_callers = [
        "human:alice",
        "human:bob",
        "human:carol",
        "human:dave",
        "agent:lead",
        "agent:alice--bot",
        "STORE",
        "system",
    ];
    let mut absent_errs: BTreeMap<(&str, &str, &str), String> = BTreeMap::new();
    for present in [false, true] {
        if present {
            for id in STORE_ONLY_CANON {
                store
                    .backend()
                    .commit(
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
        for who in denied_callers {
            for target in STORE_ONLY_IDS {
                let target_key = format!("node:{}", target.trim());
                for (op_name, op) in make_ops(target) {
                    recorded_keys.lock().unwrap().clear();
                    let err = rbac
                        .validate_commit(who, &[op], &json!({}), &sf)
                        .await
                        .expect_err(&format!(
                            "present={present} {who} {op_name} {target:?}"
                        ));
                    assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{who} {op_name}: {err}");
                    assert!(
                        !recorded_keys.lock().unwrap().iter().any(|k| k == &target_key),
                        "present={present} {who} {op_name} {target:?} looked up target"
                    );
                    if present {
                        assert_eq!(
                            err,
                            absent_errs[&(who, target, op_name)],
                            "absent vs present {who} {op_name} {target:?}"
                        );
                    } else {
                        absent_errs.insert((who, target, op_name), err);
                    }
                }
            }
        }
        // STORE_PRINCIPAL succeeds across all 5 ops, including PutNode with owner "human:alice".
        for target in STORE_ONLY_IDS {
            for (op_name, op) in make_ops(target) {
                rbac.validate_commit(STORE_PRINCIPAL, &[op], &json!({}), &sf)
                    .await
                    .unwrap_or_else(|e| panic!("store present={present} {op_name} {target:?}: {e}"));
            }
        }
    }

    // 3. store:meta stays Owner/store/system-writable; denied to Admin/Member/Guest/agent:*/"STORE".
    for allowed in ["human:alice", STORE_PRINCIPAL, "system"] {
        rbac.validate_commit(
            allowed,
            &[CommitOp::PatchNode {
                id: STORE_META_NODE_ID.into(),
                patch: json!({ "note": allowed }),
                actor: OMITTED_ACTOR.into(),
            }],
            &json!({}),
            &sf,
        )
        .await
        .unwrap_or_else(|e| panic!("store:meta {allowed}: {e}"));
    }
    for denied in ["human:bob", "human:carol", "human:dave", "agent:lead", "agent:alice--bot", "STORE"] {
        let err = rbac
            .validate_commit(
                denied,
                &[CommitOp::PatchNode {
                    id: STORE_META_NODE_ID.into(),
                    patch: json!({ "note": denied }),
                    actor: OMITTED_ACTOR.into(),
                }],
                &json!({}),
                &sf,
            )
            .await
            .expect_err(&format!("store:meta {denied} must fail"));
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{denied}: {err}");
    }

    // 4. Non-matching IDs and `store:team-a` tags stay untouched; SingleUser human:owner is denied
    //    on non-meta store:* while allowed on store:meta.
    for (who, id) in [("agent:lead", "storefront:1"), ("human:carol", "my-store:1")] {
        rbac.validate_commit(
            who,
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec!["note".into(), "store:team-a".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "ok": true }),
            }],
            &json!({}),
            &sf,
        )
        .await
        .unwrap_or_else(|e| panic!("{who} {id}: {e}"));
    }
    rbac.validate_commit(
        "human:alice",
        &[CommitOp::PutNode {
            id: Some("policy:store.settings".into()),
            tags: vec!["policy".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "display_name": "Team" }),
        }],
        &json!({}),
        &sf,
    )
    .await
    .expect("owner writes policy:store.settings");

    let su_rbac = Rbac::new(RbacConfig::default());
    for target in STORE_ONLY_IDS {
        for (op_name, op) in make_ops(target) {
            let err = su_rbac
                .validate_commit("human:owner", &[op], &json!({}), &None)
                .await
                .expect_err(&format!("SU human:owner {op_name} {target:?}"));
            assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{op_name} {target:?}: {err}");
        }
    }
    su_rbac
        .validate_commit(
            "human:owner",
            &[CommitOp::PatchNode {
                id: STORE_META_NODE_ID.into(),
                patch: json!({ "profile": "personal" }),
                actor: OMITTED_ACTOR.into(),
            }],
            &json!({}),
            &None,
        )
        .await
        .expect("SU human:owner writes store:meta");
}

fn build_caller_priv_fixture(
    now_ms: i64,
    populate_members: bool,
) -> (impromptu_store::Store, impromptu_services::Elevation) {
    use impromptu_services::rbac::PROTECTED_ROOT_APPROVALS_NODE_ID;
    use impromptu_services::tool_access::{ensure_tool_grant_table, ToolGrant};
    use impromptu_services::{
        ensure_channel_acl_table, ensure_elevations_table, ensure_store_members_table, Elevation,
        StoreMember, StoreMemberRole, StoreMemberStatus, ELEVATIONS_POLICY_NODE_ID,
    };
    use impromptu_store::{
        in_memory_store, ColSpec, ColType, CommitOp, Handle, TableSpec, STORE_PRINCIPAL,
    };

    let store = in_memory_store();
    ensure_store_members_table(&store).unwrap();
    ensure_channel_acl_table(&store).unwrap();
    ensure_elevations_table(&store).unwrap();
    ensure_tool_grant_table(&store).unwrap();
    for tbl in ["reaction_catalog", "task_dispatch_entries"] {
        store
            .backend()
            .ensure_table_spec(&TableSpec {
                name: tbl.into(),
                primary_key: "id".into(),
                columns: vec![ColSpec::new("id", ColType::Text)],
                indexes: vec![],
                versioned: false,
            })
            .unwrap();
    }

    let mut seed = vec![
        CommitOp::PutNode {
            id: Some("agent:worker-1".into()),
            tags: vec!["actor".into(), "agent".into(), "role:worker".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
        },
        CommitOp::PutNode {
            id: Some("agent:triage".into()),
            tags: vec!["actor".into(), "agent".into(), "role:worker".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
        },
        CommitOp::PutNode {
            id: Some("msg-req".into()),
            tags: vec!["message".into()],
            owner: "human:alice".into(),
            body: json!({ "body": "please" }),
        },
        CommitOp::PutNode {
            id: Some("secret-owner-only".into()),
            tags: vec!["note".into(), "visibility:owner_only".into()],
            owner: "human:alice".into(),
            body: json!({ "v": 1 }),
        },
        CommitOp::PutNode {
            id: Some(ELEVATIONS_POLICY_NODE_ID.into()),
            tags: vec!["kind:policy".into()],
            owner: "human:alice".into(),
            body: json!({
                "lead_roles": ["lead"],
                "self_serve_groups": [],
                "admin_approval_groups": ["kanban_writes"],
                "require_two_person_elevation": false,
            }),
        },
        CommitOp::PutNode {
            id: Some(PROTECTED_ROOT_APPROVALS_NODE_ID.into()),
            tags: vec!["kind:policy".into()],
            owner: "human:alice".into(),
            body: json!({ "schema_version": 1, "grants": [] }),
        },
    ];
    for bare in ["alice", "carol"] {
        let human = format!("human:{bare}");
        let agent = format!("agent:{bare}--w1");
        seed.push(CommitOp::PutNode {
            id: Some(agent.clone()),
            tags: vec!["actor".into(), "agent".into(), "role:worker".into()],
            owner: human.clone(),
            body: json!({}),
        });
        seed.push(CommitOp::PutEdge {
            actor: human,
            src: agent,
            dst: Handle::Human(bare.into()),
            kind: Some("owned_by".into()),
        });
    }
    if populate_members {
        for (p, role) in [
            ("human:alice", StoreMemberRole::Owner),
            ("human:carol", StoreMemberRole::Admin),
            ("human:bob", StoreMemberRole::Member),
            ("human:dave", StoreMemberRole::Guest),
        ] {
            let m = StoreMember::new(p, role, StoreMemberStatus::Active, now_ms);
            seed.push(CommitOp::table_put(STORE_PRINCIPAL, &m, false).unwrap());
        }
    }
    let pending = Elevation {
        id: "el-cp-1".into(),
        principal: "agent:worker-1".into(),
        initiating_principal: "human:alice".into(),
        power_group: "kanban_writes".into(),
        scopes: json!(["ops"]),
        reason: "triage".into(),
        status: "pending".into(),
        ttl_ms: 60_000,
        requested_by: "agent:worker-1".into(),
        approved_by: None,
        dropped_by: None,
        drop_reason: None,
        request_message_id: Some("msg-req".into()),
        target_host: None,
        one_shot_action: None,
        created_at: now_ms,
        approved_at: None,
        expires_at: None,
        dropped_at: None,
        consumed_at: None,
    };
    seed.push(CommitOp::table_put("agent:worker-1", &pending, false).unwrap());
    let team_grant = ToolGrant {
        id: "tg-team-existing".into(),
        principal: "agent:triage".into(),
        scope: "net:team.example.com".into(),
        target: Some("team.example.com".into()),
        effect: "deny".into(),
        granted_by: "human:alice".into(),
        reason: Some("team rule".into()),
        expires_at: None,
        one_shot: false,
        revoked: false,
        created_at: now_ms,
    };
    seed.push(CommitOp::table_put("human:alice", &team_grant, false).unwrap());
    store.backend().commit(&[], &seed).unwrap();
    seed_origin_and_task(&store, "msg-cp-origin", "human:alice", "task-cp-1");
    (store, pending)
}

fn caller_priv_tool_grant_put(
    id: &str,
    principal: &str,
    actor: &str,
    now_ms: i64,
) -> impromptu_store::CommitOp {
    use impromptu_services::tool_access::ToolGrant;
    let g = ToolGrant {
        id: id.into(),
        principal: principal.into(),
        scope: "net:example.com".into(),
        target: Some("example.com".into()),
        effect: "allow".into(),
        granted_by: actor.into(),
        reason: Some("test".into()),
        expires_at: Some(now_ms + 60_000),
        one_shot: false,
        revoked: false,
        created_at: now_ms,
    };
    impromptu_store::CommitOp::table_put(actor, &g, false).unwrap()
}

fn caller_priv_admin_ops(
    caller: &str,
    bare: &str,
    now_ms: i64,
    include_store_members: bool,
) -> Vec<(&'static str, impromptu_store::CommitOp)> {
    use impromptu_services::{StoreMember, StoreMemberRole, StoreMemberStatus};
    use impromptu_store::{CommitOp, SqlVal, OMITTED_ACTOR};

    let own_agent = format!("agent:{bare}--w1");
    let acl = ChannelAcl {
        channel: "ops".into(),
        read_roles: json!(["member"]),
        write_roles: json!(["member"]),
        allow_principals: json!([]),
        deny_principals: json!([]),
        owner_only_write: false,
        updated_by: caller.into(),
    };
    let mut ops = Vec::new();
    if include_store_members {
        let frank = StoreMember::new(
            "human:frank",
            StoreMemberRole::Member,
            StoreMemberStatus::Active,
            now_ms,
        );
        let grace = StoreMember::new(
            "human:grace",
            StoreMemberRole::Guest,
            StoreMemberStatus::Active,
            now_ms,
        );
        ops.push(("store_members_member", CommitOp::table_put(caller, &frank, false).unwrap()));
        ops.push(("store_members_guest", CommitOp::table_put(caller, &grace, false).unwrap()));
    }
    ops.extend([
        (
            "dispatch_pause_policy",
            CommitOp::PutNode {
                id: Some("policy:swarm.task_dispatch.pause".into()),
                tags: vec!["kind:policy".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "paused": true }),
            },
        ),
        ("channel_acls", CommitOp::table_put(caller, &acl, false).unwrap()),
        (
            "reaction_catalog",
            CommitOp::TablePut {
                table: "reaction_catalog".into(),
                pk: SqlVal::Text("rx-1".into()),
                values: BTreeMap::from([("id".into(), SqlVal::Text("rx-1".into()))]),
                actor: caller.into(),
                silent: false,
            },
        ),
        (
            "team_table",
            CommitOp::TablePut {
                table: "task_dispatch_entries".into(),
                pk: SqlVal::Text("td-1".into()),
                values: BTreeMap::from([("id".into(), SqlVal::Text("td-1".into()))]),
                actor: caller.into(),
                silent: false,
            },
        ),
        (
            "protected_roots_imp",
            put_approvals_grants_op(json!([approval_grant_json(
                "task-cp-1",
                "msg-cp-origin",
                &["imp"],
                caller,
            )])),
        ),
        (
            "own_agent_role_put",
            CommitOp::PutNode {
                id: Some(own_agent.clone()),
                tags: vec![
                    "actor".into(),
                    "agent".into(),
                    "role:worker".into(),
                    "role:reviewer".into(),
                ],
                owner: caller.into(),
                body: json!({}),
            },
        ),
        (
            "own_agent_role_add",
            CommitOp::AddTags {
                id: own_agent.clone(),
                tags: vec!["role:reviewer".into()],
                actor: caller.into(),
            },
        ),
        (
            "own_agent_role_remove",
            CommitOp::RemoveTags {
                id: own_agent.clone(),
                tags: vec!["role:worker".into()],
                actor: caller.into(),
            },
        ),
        (
            "tool_grant_team_new",
            caller_priv_tool_grant_put("tg-team-new", "agent:triage", caller, now_ms),
        ),
        (
            "tool_grant_team_overwrite_with_self",
            caller_priv_tool_grant_put("tg-team-existing", &own_agent, caller, now_ms),
        ),
    ]);
    ops
}

fn caller_priv_approve_elev_op(
    pending: &impromptu_services::Elevation,
    approver: &str,
    now_ms: i64,
) -> impromptu_store::CommitOp {
    let mut el = pending.clone();
    el.status = "active".into();
    el.approved_by = Some(approver.into());
    el.approved_at = Some(now_ms);
    el.expires_at = Some(now_ms + 60_000);
    impromptu_store::CommitOp::table_put(approver, &el, false).unwrap()
}

fn caller_priv_static_tenancy() -> TenancyMode {
    TenancyMode::multi_user(
        ["human:alice"],
        BTreeMap::from([
            ("human:carol".into(), PrincipalRole::Admin),
            ("human:bob".into(), PrincipalRole::Member),
            ("human:dave".into(), PrincipalRole::Guest),
        ]),
    )
}

#[tokio::test]
async fn rbac_caller_privilege_clamps_admin_and_gates_initiator() {
    use impromptu_services::{Rbac, RbacConfig, StoreMember, StoreMemberRole, StoreMemberStatus};
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{CommitOp, OMITTED_ACTOR, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL};

    let now_ms = 1_700_000_000_000_i64;
    let (store, pending) = build_caller_priv_fixture(now_ms, true);
    let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));
    let rbac = Rbac::new(RbacConfig::default());

    let admin_ops = caller_priv_admin_ops("human:carol", "carol", now_ms, true);
    let approve_op = caller_priv_approve_elev_op(&pending, "human:carol", now_ms);
    let denied_metas = [
        ("priv_none", json!({ "caller_privilege": "none" })),
        (
            "priv_none_req",
            json!({
                "caller_privilege": "none",
                "provenance": "request",
                "initiating_principal": "human:carol",
            }),
        ),
        ("init_mismatch", json!({ "initiating_principal": "human:bob" })),
        ("init_int", json!({ "initiating_principal": 42 })),
        ("init_bool", json!({ "initiating_principal": true })),
        ("init_arr", json!({ "initiating_principal": ["human:carol"] })),
        ("init_obj", json!({ "initiating_principal": {} })),
    ];

    for (mlabel, meta) in &denied_metas {
        for (olabel, op) in &admin_ops {
            let err = rbac
                .validate_commit_at("human:carol", std::slice::from_ref(op), meta, &sf, now_ms)
                .await
                .expect_err(&format!("admin {mlabel} {olabel} must be denied"));
            assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{mlabel} {olabel}: {err}");
        }
        let err = rbac
            .validate_commit_at(
                "human:carol",
                std::slice::from_ref(&approve_op),
                meta,
                &sf,
                now_ms,
            )
            .await
            .expect_err(&format!("admin {mlabel} elevation approval must be denied"));
        assert!(
            err.starts_with(PERMISSION_DENIED_PREFIX)
                && err.contains("cannot approve elevation")
                && !err.contains("cannot drop elevation"),
            "{mlabel}: unexpected elevation error: {err}"
        );
    }

    // Clamped Admin retains Member-level writes on own agent and own tool_grants.
    let member_ops = [
        (
            "own_agent_non_role_add",
            CommitOp::AddTags {
                id: "agent:carol--w1".into(),
                tags: vec!["label:fast".into()],
                actor: "human:carol".into(),
            },
        ),
        (
            "own_agent_non_role_put",
            CommitOp::PutNode {
                id: Some("agent:carol--w1".into()),
                tags: vec![
                    "actor".into(),
                    "agent".into(),
                    "role:worker".into(),
                    "label:fast".into(),
                ],
                owner: "human:carol".into(),
                body: json!({}),
            },
        ),
        (
            "own_agent_tool_grant",
            caller_priv_tool_grant_put("tg-carol-own", "agent:carol--w1", "human:carol", now_ms),
        ),
    ];
    for (olabel, op) in &member_ops {
        rbac.validate_commit_at(
            "human:carol",
            std::slice::from_ref(op),
            &json!({ "caller_privilege": "none", "provenance": "request" }),
            &sf,
            now_ms,
        )
        .await
        .unwrap_or_else(|e| panic!("clamped admin member write {olabel} failed: {e}"));
    }

    // Unclamped Admin succeeds on all Admin writes; "owner" never widens Admin to Owner.
    let allowed_metas = [
        ("absent", json!({})),
        ("null", json!({ "caller_privilege": null })),
        ("admin", json!({ "caller_privilege": "admin" })),
        ("admin_ws_upper", json!({ "caller_privilege": " ADMIN " })),
        ("owner_non_widening", json!({ "caller_privilege": "owner" })),
    ];
    for (mlabel, meta) in &allowed_metas {
        for (olabel, op) in &admin_ops {
            rbac.validate_commit_at("human:carol", std::slice::from_ref(op), meta, &sf, now_ms)
                .await
                .unwrap_or_else(|e| panic!("unclamped admin {mlabel} {olabel} failed: {e}"));
        }
        rbac.validate_commit_at(
            "human:carol",
            std::slice::from_ref(&approve_op),
            meta,
            &sf,
            now_ms,
        )
        .await
        .unwrap_or_else(|e| panic!("unclamped admin {mlabel} approve failed: {e}"));
    }

    let promote_admin = StoreMember::new(
        "human:bob",
        StoreMemberRole::Admin,
        StoreMemberStatus::Active,
        now_ms,
    );
    let owner_only_ops = [
        (
            "policy_rbac",
            CommitOp::PutNode {
                id: Some("policy:rbac".into()),
                tags: vec!["kind:policy".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            },
        ),
        (
            "store_meta",
            CommitOp::PatchNode {
                id: STORE_META_NODE_ID.into(),
                patch: json!({ "note": "x" }),
                actor: OMITTED_ACTOR.into(),
            },
        ),
        (
            "promote_admin",
            CommitOp::table_put("human:carol", &promote_admin, false).unwrap(),
        ),
        (
            "protected_roots_core",
            put_approvals_grants_op(json!([approval_grant_json(
                "task-cp-1",
                "msg-cp-origin",
                &["core"],
                "human:carol",
            )])),
        ),
    ];
    for (olabel, op) in &owner_only_ops {
        let err = rbac
            .validate_commit_at(
                "human:carol",
                std::slice::from_ref(op),
                &json!({ "caller_privilege": "owner", "provenance": "directive" }),
                &sf,
                now_ms,
            )
            .await
            .expect_err(&format!("admin with owner cap must not perform {olabel}"));
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{olabel}: {err}");
    }
}

#[tokio::test]
async fn rbac_caller_privilege_clamps_owner_and_dual_listed_owner() {
    use impromptu_services::{Rbac, RbacConfig};
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{
        CommitOp, Precondition, OMITTED_ACTOR, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
    };

    let now_ms = 1_700_000_000_000_i64;
    let (store, pending) = build_caller_priv_fixture(now_ms, true);
    let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));
    let rbac = Rbac::new(RbacConfig::default());

    let admin_ops = caller_priv_admin_ops("human:alice", "alice", now_ms, true);
    let approve_op = caller_priv_approve_elev_op(&pending, "human:alice", now_ms);
    let owner_ops = [
        (
            "policy_custom",
            CommitOp::PutNode {
                id: Some("policy:custom".into()),
                tags: vec!["kind:policy".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "v": 1 }),
            },
        ),
        (
            "store_meta",
            CommitOp::PatchNode {
                id: STORE_META_NODE_ID.into(),
                patch: json!({ "note": "owner" }),
                actor: OMITTED_ACTOR.into(),
            },
        ),
        (
            "owner_only_node",
            CommitOp::PutNode {
                id: Some("secret-owner-only".into()),
                tags: vec!["note".into(), "visibility:owner_only".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "v": 2 }),
            },
        ),
    ];
    let note_op = CommitOp::PutNode {
        id: Some("note-alice-1".into()),
        tags: vec!["note".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({ "ok": true }),
    };
    let own_tg_op =
        caller_priv_tool_grant_put("tg-alice-own", "agent:alice--w1", "human:alice", now_ms);
    let secret_pre = [Precondition::NodeVersion {
        id: "secret-owner-only".into(),
        expected: 1,
    }];

    let clamped_metas = [
        ("none_omitted", json!({ "caller_privilege": "none" })),
        ("none_dir", json!({ "caller_privilege": "none", "provenance": "directive" })),
        ("admin_omitted", json!({ "caller_privilege": "admin" })),
        ("admin_dir", json!({ "caller_privilege": "admin", "provenance": "directive" })),
    ];
    for (mlabel, meta) in &clamped_metas {
        for (olabel, op) in owner_ops.iter().chain(admin_ops.iter()) {
            let err = rbac
                .validate_commit_at("human:alice", std::slice::from_ref(op), meta, &sf, now_ms)
                .await
                .expect_err(&format!("owner {mlabel} {olabel} must be denied"));
            assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{mlabel} {olabel}: {err}");
        }
        let err = rbac
            .validate_commit_at(
                "human:alice",
                std::slice::from_ref(&approve_op),
                meta,
                &sf,
                now_ms,
            )
            .await
            .expect_err(&format!("owner {mlabel} approve must be denied"));
        assert!(
            err.starts_with(PERMISSION_DENIED_PREFIX)
                && err.contains("cannot approve elevation")
                && !err.contains("cannot drop elevation"),
            "{mlabel}: {err}"
        );
        let probe_err = rbac
            .validate_commit_with_preconditions(
                "human:alice",
                &secret_pre,
                std::slice::from_ref(&note_op),
                meta,
                &sf,
            )
            .await
            .expect_err(&format!("owner {mlabel} owner_only precondition probe must fail"));
        assert!(probe_err.starts_with(PERMISSION_DENIED_PREFIX), "{mlabel}: {probe_err}");

        // Drops to Member, not Guest.
        for (olabel, op) in [("note", &note_op), ("own_tool_grant", &own_tg_op)] {
            rbac.validate_commit_at("human:alice", std::slice::from_ref(op), meta, &sf, now_ms)
                .await
                .unwrap_or_else(|e| panic!("clamped owner {mlabel} {olabel} failed: {e}"));
        }
    }

    // Unclamped Owner retains Owner authority.
    let owner_ok_metas = [
        ("absent", json!({})),
        ("null", json!({ "caller_privilege": null })),
        (
            "owner_dir",
            json!({
                "caller_privilege": "owner",
                "provenance": "directive",
                "initiating_principal": "human:alice",
            }),
        ),
        ("owner_ws_upper", json!({ "caller_privilege": " OWNER " })),
    ];
    for (mlabel, meta) in &owner_ok_metas {
        for (olabel, op) in owner_ops.iter().chain(admin_ops.iter()) {
            rbac.validate_commit_at("human:alice", std::slice::from_ref(op), meta, &sf, now_ms)
                .await
                .unwrap_or_else(|e| panic!("unclamped owner {mlabel} {olabel} failed: {e}"));
        }
        rbac.validate_commit_with_preconditions(
            "human:alice",
            &secret_pre,
            std::slice::from_ref(&note_op),
            meta,
            &sf,
        )
        .await
        .unwrap_or_else(|e| panic!("unclamped owner {mlabel} probe failed: {e}"));
    }

    // Static MultiUser dual-listing owners: ["human:alice"] and members: {"alice": Admin}
    // must not fall back to Admin when is_owner is demoted.
    let (dual_store, dual_pending) = build_caller_priv_fixture(now_ms, false);
    let dual_sf = Some(dual_store.scoped_state_fn(STORE_PRINCIPAL));
    let dual_rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(TenancyMode::multi_user(
            ["human:alice"],
            BTreeMap::from([("alice".into(), PrincipalRole::Admin)]),
        )),
        ..RbacConfig::default()
    });
    let dual_admin_ops = caller_priv_admin_ops("human:alice", "alice", now_ms, false);
    let dual_approve = caller_priv_approve_elev_op(&dual_pending, "human:alice", now_ms);
    for (mlabel, meta) in [
        ("request", json!({ "provenance": "request" })),
        ("priv_admin", json!({ "caller_privilege": "admin" })),
        ("priv_admin_dir", json!({ "caller_privilege": "admin", "provenance": "directive" })),
        ("priv_none", json!({ "caller_privilege": "none" })),
        ("priv_none_dir", json!({ "caller_privilege": "none", "provenance": "directive" })),
    ] {
        for (olabel, op) in &dual_admin_ops {
            let err = dual_rbac
                .validate_commit_at("human:alice", std::slice::from_ref(op), &meta, &dual_sf, now_ms)
                .await
                .expect_err(&format!("dual-listed owner {mlabel} {olabel} must be denied"));
            assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{mlabel} {olabel}: {err}");
        }
        let err = dual_rbac
            .validate_commit_at(
                "human:alice",
                std::slice::from_ref(&dual_approve),
                &meta,
                &dual_sf,
                now_ms,
            )
            .await
            .expect_err(&format!("dual-listed owner {mlabel} approve must be denied"));
        assert!(
            err.starts_with(PERMISSION_DENIED_PREFIX)
                && err.contains("cannot approve elevation")
                && !err.contains("cannot drop elevation"),
            "dual {mlabel}: {err}"
        );
        dual_rbac
            .validate_commit_at("human:alice", std::slice::from_ref(&note_op), &meta, &dual_sf, now_ms)
            .await
            .unwrap_or_else(|e| panic!("dual-listed owner {mlabel} note failed: {e}"));
        dual_rbac
            .validate_commit_at(
                "human:alice",
                std::slice::from_ref(&own_tg_op),
                &meta,
                &dual_sf,
                now_ms,
            )
            .await
            .unwrap_or_else(|e| panic!("dual-listed owner {mlabel} own tool_grant failed: {e}"));
    }
}

#[tokio::test]
async fn rbac_caller_privilege_malformed_fails_closed_and_never_widens() {
    use impromptu_services::{Rbac, RbacConfig};
    use impromptu_store::{CommitOp, OMITTED_ACTOR, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL};

    let now_ms = 1_700_000_000_000_i64;
    let (store, _) = build_caller_priv_fixture(now_ms, true);
    let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));
    let rbac = Rbac::new(RbacConfig::default());

    let pause_op = CommitOp::PutNode {
        id: Some("policy:swarm.task_dispatch.pause".into()),
        tags: vec!["kind:policy".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({ "paused": true }),
    };
    let owner_policy_op = CommitOp::PutNode {
        id: Some("policy:custom".into()),
        tags: vec!["kind:policy".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({ "v": 1 }),
    };
    let note_op = CommitOp::PutNode {
        id: Some("note-malformed".into()),
        tags: vec!["note".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({ "ok": true }),
    };

    let malformed = [
        json!(""),
        json!("bogus"),
        json!("member"),
        json!(123),
        json!(true),
        json!([]),
        json!({}),
    ];
    for bad in &malformed {
        let meta = json!({ "caller_privilege": bad });
        for caller in ["human:alice", "human:carol"] {
            for (olabel, op) in [("pause", &pause_op), ("owner_policy", &owner_policy_op)] {
                let err = rbac
                    .validate_commit_at(caller, std::slice::from_ref(op), &meta, &sf, now_ms)
                    .await
                    .expect_err(&format!("{caller} {olabel} with {bad} must fail closed"));
                assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{caller} {bad}: {err}");
            }
            rbac.validate_commit_at(caller, std::slice::from_ref(&note_op), &meta, &sf, now_ms)
                .await
                .unwrap_or_else(|e| panic!("{caller} note with {bad} should stay Member: {e}"));
        }
    }

    for caller in ["human:bob", "human:dave", "agent:worker-1"] {
        for priv_str in ["owner", "admin"] {
            let meta = json!({ "caller_privilege": priv_str });
            for (olabel, op) in [("pause", &pause_op), ("owner_policy", &owner_policy_op)] {
                let err = rbac
                    .validate_commit_at(caller, std::slice::from_ref(op), &meta, &sf, now_ms)
                    .await
                    .expect_err(&format!("{caller} {olabel} must not widen with {priv_str}"));
                assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{caller} {priv_str}: {err}");
            }
        }
    }
    // Listed Guest also remains barred from ordinary Member notes even with "owner"/"admin".
    for priv_str in ["owner", "admin"] {
        let err = rbac
            .validate_commit_at(
                "human:dave",
                std::slice::from_ref(&note_op),
                &json!({ "caller_privilege": priv_str }),
                &sf,
                now_ms,
            )
            .await
            .expect_err(&format!("guest note must not widen with {priv_str}"));
        assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "guest {priv_str}: {err}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rbac_caller_privilege_store_hooks_and_oop_parity() {
    use impromptu_core::plugin::{
        EventParams, HelloParams, HelloReply, HostContext, StateGetParams, StateGetResult,
        CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
        METHOD_STATE_GET,
    };
    use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
    use impromptu_core::state::EVENT_STORE_COMMIT_BEFORE;
    use impromptu_core::Plugin;
    use impromptu_services::rbac::{build_rbac_oop_plugin, RBAC_PRIORITY};
    use impromptu_services::{Rbac, RbacConfig};
    use impromptu_store::{
        Caller, CommitAuthResolver, CommitError, CommitMeta, CommitOp, CommitPrivilege,
        CommitProvenance, OMITTED_ACTOR, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
    };
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    let now_ms = 1_700_000_000_000_i64;
    let alice = Caller::human("alice").unwrap();
    let carol = Caller::human("carol").unwrap();
    let pause_op = |paused: bool| CommitOp::PutNode {
        id: Some("policy:swarm.task_dispatch.pause".into()),
        tags: vec!["kind:policy".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({ "paused": paused }),
    };
    let owner_policy_op = |v: i64| CommitOp::PutNode {
        id: Some("policy:custom".into()),
        tags: vec!["kind:policy".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({ "v": v }),
    };
    let assert_rbac_denied = |res: Result<_, CommitError>, label: &str| match res {
        Err(CommitError::Vetoed { reason, .. } | CommitError::PermissionDenied(reason)) => {
            assert!(
                reason.starts_with(PERMISSION_DENIED_PREFIX) && reason.contains("rbac:"),
                "{label}: expected rbac permission-denied veto, got: {reason}"
            );
        }
        other => panic!("{label}: expected rbac veto, got: {other:?}"),
    };

    // 1. In-proc Rbac::register on populated store_members and static MultiUser stores.
    for (mode, populate, tenancy) in [
        ("populated", true, None),
        ("static", false, Some(caller_priv_static_tenancy())),
    ] {
        let (store, _) = build_caller_priv_fixture(now_ms, populate);
        let store = store.ensure_hooks(format!("mem-cp-{mode}")).unwrap();
        let rbac = Rbac::new(RbacConfig { enabled: true, tenancy, ..RbacConfig::default() });
        store.mutate_hook_context(|hctx| rbac.register(hctx)).unwrap();

        let clamp_none = CommitMeta {
            caller_privilege: Some(CommitPrivilege::None),
            ..Default::default()
        };
        let clamp_admin = CommitMeta {
            caller_privilege: Some(CommitPrivilege::Admin),
            ..Default::default()
        };
        assert_rbac_denied(
            store
                .commit_async_with_meta(&carol, &[], &[pause_op(true)], clamp_none.clone())
                .await,
            &format!("{mode} carol pause none"),
        );
        assert_rbac_denied(
            store
                .commit_async_with_meta(&alice, &[], &[pause_op(true)], clamp_none.clone())
                .await,
            &format!("{mode} alice pause none"),
        );
        assert_rbac_denied(
            store
                .commit_async_with_meta(&alice, &[], &[owner_policy_op(1)], clamp_none)
                .await,
            &format!("{mode} alice owner_policy none"),
        );
        assert_rbac_denied(
            store
                .commit_async_with_meta(&alice, &[], &[pause_op(true)], clamp_admin.clone())
                .await,
            &format!("{mode} alice pause admin"),
        );
        store
            .commit_async_with_meta(&carol, &[], &[pause_op(true)], clamp_admin)
            .await
            .unwrap_or_else(|e| panic!("{mode} carol pause admin failed: {e:?}"));
        store
            .commit_async_with_meta(&alice, &[], &[owner_policy_op(2)], CommitMeta::default())
            .await
            .unwrap_or_else(|e| panic!("{mode} alice owner_policy unclamped failed: {e:?}"));
    }

    // 2. Resolver-less static MultiUser Admin with empty store_members.
    let (no_res_store, _) = build_caller_priv_fixture(now_ms, false);
    let no_res_store = no_res_store.ensure_hooks("mem-cp-no-resolver").unwrap();
    let static_rbac = Rbac::new(RbacConfig {
        enabled: true,
        tenancy: Some(caller_priv_static_tenancy()),
        ..RbacConfig::default()
    });
    no_res_store
        .mutate_hook_context(|hctx| {
            static_rbac.register(hctx)?;
            assert!(
                hctx.extensions.remove::<CommitAuthResolver>().is_some(),
                "Rbac::register must install CommitAuthResolver before removal"
            );
            Ok(())
        })
        .unwrap();
    no_res_store
        .commit_async_with_meta(
            &carol,
            &[],
            &[pause_op(true)],
            CommitMeta {
                provenance: Some(CommitProvenance::Request),
                caller_privilege: None,
                ..Default::default()
            },
        )
        .await
        .expect("resolver-less static Admin with Request + None must succeed");
    assert_rbac_denied(
        no_res_store
            .commit_async_with_meta(
                &carol,
                &[],
                &[pause_op(false)],
                CommitMeta {
                    provenance: Some(CommitProvenance::Request),
                    caller_privilege: Some(CommitPrivilege::None),
                    ..Default::default()
                },
            )
            .await,
        "resolver-less static Admin with Request + Some(None)",
    );

    // 3. build_rbac_oop_plugin receiving StoreHooks payload["meta"] (no resolver, empty
    //    store_members, so caller_privilege-only CommitMeta carries no provenance or initiator).
    let (oop_store, _) = build_caller_priv_fixture(now_ms, false);
    let oop_store = oop_store.ensure_hooks("mem-cp-oop").unwrap();
    let (cw, sr) = tokio::io::duplex(64 * 1024);
    let (sw, cr) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(build_rbac_oop_plugin().serve_io(sr, sw));
    let host_sf = oop_store.scoped_state_fn(STORE_PRINCIPAL);
    let mut reg = RpcRegistry::new();
    reg.register_rpc(METHOD_STATE_GET, move |params: StateGetParams| {
        let sf = Arc::clone(&host_sf);
        async move {
            let value = sf(params.key)
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
            Ok(StateGetResult { value })
        }
    })
    .unwrap();
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(cr), cw, reg);
    let timeout = Some(Duration::from_secs(5));
    let hello = HelloParams {
        rpc_version: CORE_PLUGIN_RPC_VERSION,
        agent_id: "store".into(),
        host: HostContext {
            principal: Some(STORE_PRINCIPAL.into()),
            ..Default::default()
        },
        config: serde_json::to_value(RbacConfig {
            enabled: true,
            tenancy: Some(caller_priv_static_tenancy()),
            ..RbacConfig::default()
        })
        .unwrap(),
        ..Default::default()
    };
    let reply_val = peer
        .call(METHOD_PLUGIN_HELLO, serde_json::to_value(hello).unwrap(), timeout, None)
        .await
        .expect("oop rbac hello");
    let reply: HelloReply = serde_json::from_value(reply_val).unwrap();
    assert!(reply.events.iter().any(|e| e.pattern == EVENT_STORE_COMMIT_BEFORE));

    // Forward strictly inp.event.payload (never inp.event.meta) from StoreHooks to OOP Rbac.
    let seen_meta: Arc<Mutex<Vec<Option<serde_json::Value>>>> = Arc::new(Mutex::new(Vec::new()));
    let peer_hook = peer.clone();
    let seen_hook = Arc::clone(&seen_meta);
    oop_store
        .mutate_hook_context(|hctx| {
            hctx.extensions.remove::<CommitAuthResolver>();
            hctx.func(
                Func::on("oop_rbac_bridge", [EVENT_STORE_COMMIT_BEFORE], move |inp, _state| {
                    let peer = peer_hook.clone();
                    let seen = Arc::clone(&seen_hook);
                    async move {
                        seen.lock().unwrap().push(inp.event.payload.get("meta").cloned());
                        let params = EventParams {
                            kind: EVENT_STORE_COMMIT_BEFORE.into(),
                            payload: inp.event.payload,
                            ..Default::default()
                        };
                        peer.call(
                            METHOD_EVENT_HANDLE,
                            serde_json::to_value(params).unwrap(),
                            Some(Duration::from_secs(5)),
                            None,
                        )
                        .await
                        .map_err(|e| e.message)?;
                        Ok(Output::default())
                    }
                })
                .with_priority(RBAC_PRIORITY),
            );
            Ok(())
        })
        .unwrap();

    for (label, caller, op, cap) in [
        ("oop carol pause none", &carol, pause_op(true), CommitPrivilege::None),
        ("oop alice pause none", &alice, pause_op(true), CommitPrivilege::None),
        ("oop alice owner_policy none", &alice, owner_policy_op(1), CommitPrivilege::None),
        ("oop alice pause admin", &alice, pause_op(true), CommitPrivilege::Admin),
    ] {
        seen_meta.lock().unwrap().clear();
        let res = oop_store
            .commit_async_with_meta(
                caller,
                &[],
                &[op],
                CommitMeta {
                    caller_privilege: Some(cap),
                    ..Default::default()
                },
            )
            .await;
        let captured = seen_meta.lock().unwrap().clone();
        assert_eq!(captured.len(), 1, "{label}: expected one forwarded payload");
        let meta_obj = captured[0].as_ref().expect("StoreHooks must attach payload.meta");
        assert_eq!(meta_obj.get("caller_privilege"), Some(&json!(cap.as_str())));
        assert!(meta_obj.get("provenance").is_none(), "{label}: {meta_obj}");
        assert!(meta_obj.get("initiating_principal").is_none(), "{label}: {meta_obj}");
        assert_rbac_denied(res, label);
    }

    oop_store
        .commit_async_with_meta(&carol, &[], &[pause_op(true)], CommitMeta::default())
        .await
        .expect("oop unclamped static Admin succeeds");
    oop_store
        .commit_async_with_meta(&alice, &[], &[owner_policy_op(2)], CommitMeta::default())
        .await
        .expect("oop unclamped static Owner succeeds");

    // Direct OOP event/handle call also rejects caller_privilege: "none" with Forbidden.
    let direct_err = peer
        .call(
            METHOD_EVENT_HANDLE,
            serde_json::to_value(EventParams {
                kind: EVENT_STORE_COMMIT_BEFORE.into(),
                payload: json!({
                    "caller": "human:carol",
                    "ops": [pause_op(false)],
                    "meta": { "caller_privilege": "none" },
                }),
                ..Default::default()
            })
            .unwrap(),
            timeout,
            None,
        )
        .await
        .expect_err("direct OOP carol caller_privilege=none must fail");
    assert_eq!(direct_err.code, RpcErrorCode::Forbidden.code());
    assert!(direct_err.message.contains("rbac:"), "{}", direct_err.message);

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "done" }))
        .await
        .expect("oop rbac shutdown");
    oop_store
        .mutate_hook_context(|hctx| {
            hctx.funcs.retain(|f| f.name != "oop_rbac_bridge");
            Ok(())
        })
        .unwrap();
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv).await;
}

#[tokio::test]
async fn rbac_caller_privilege_preserves_single_user_and_system_store_parity() {
    use impromptu_services::{Rbac, RbacConfig, StoreMember, StoreMemberRole, StoreMemberStatus};
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{CommitOp, OMITTED_ACTOR, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL};

    let owner_policy_op = CommitOp::PutNode {
        id: Some("policy:custom".into()),
        tags: vec!["kind:policy".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({ "v": 1 }),
    };
    let store_meta_op = CommitOp::PatchNode {
        id: STORE_META_NODE_ID.into(),
        patch: json!({ "profile": "personal" }),
        actor: OMITTED_ACTOR.into(),
    };

    for (label, tenancy) in [
        ("tenancy_none", None),
        ("single_user", Some(TenancyMode::single_user("human:owner"))),
    ] {
        let rbac = Rbac::new(RbacConfig { enabled: true, tenancy, ..RbacConfig::default() });
        for cp in ["none", "admin", "bogus"] {
            let meta = json!({
                "caller_privilege": cp,
                "initiating_principal": "human:owner",
            });
            for (olabel, op) in [("policy", &owner_policy_op), ("store_meta", &store_meta_op)] {
                rbac.validate_commit("human:owner", std::slice::from_ref(op), &meta, &None)
                    .await
                    .unwrap_or_else(|e| panic!("{label} {cp} {olabel} must stay owner: {e}"));
            }
        }
        for (mlabel, meta) in [
            ("request", json!({ "provenance": "request" })),
            ("request_owner_cap", json!({ "provenance": "request", "caller_privilege": "owner" })),
            ("init_mismatch", json!({ "initiating_principal": "human:bob" })),
            ("init_non_string", json!({ "initiating_principal": 7 })),
        ] {
            let err = rbac
                .validate_commit("human:owner", std::slice::from_ref(&owner_policy_op), &meta, &None)
                .await
                .expect_err(&format!("{label} {mlabel} must still demote human:owner"));
            assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{label} {mlabel}: {err}");
        }
    }

    // system and store callers remain unchanged on MultiUser regardless of caller_privilege.
    let now_ms = 1_700_000_000_000_i64;
    let (store, _) = build_caller_priv_fixture(now_ms, true);
    let sf = Some(store.scoped_state_fn(STORE_PRINCIPAL));
    let mu_rbac = Rbac::new(RbacConfig::default());
    let add_owner = StoreMember::new(
        "human:dana",
        StoreMemberRole::Owner,
        StoreMemberStatus::Active,
        now_ms,
    );
    let approvals_op = put_approvals_grants_op(json!([]));
    for sys in ["system", STORE_PRINCIPAL] {
        let member_op = CommitOp::table_put(sys, &add_owner, false).unwrap();
        for cp in [json!("none"), json!("admin"), json!("bogus"), json!(123)] {
            let meta = json!({ "caller_privilege": cp });
            for (olabel, op) in [
                ("policy", &owner_policy_op),
                ("store_meta", &store_meta_op),
                ("store_members", &member_op),
            ] {
                mu_rbac
                    .validate_commit(sys, std::slice::from_ref(op), &meta, &sf)
                    .await
                    .unwrap_or_else(|e| panic!("{sys} {cp} {olabel} failed: {e}"));
            }
            let err = mu_rbac
                .validate_commit(sys, std::slice::from_ref(&approvals_op), &meta, &sf)
                .await
                .expect_err(&format!("{sys} {cp} must still be denied protected_roots"));
            assert!(err.starts_with(PERMISSION_DENIED_PREFIX), "{sys} {cp}: {err}");
        }
    }
}

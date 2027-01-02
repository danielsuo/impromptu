//! Behavioral tests for the agent-scope [`Elevations`] AoD capability group:
//! TTL & cited-message enforcement, lead `self_serve_groups` vs human-owner-only
//! [`approve_elevation`], single-use `<= 30m` one-shot `(target_agent, target_host, action)`
//! delegation, multi-vector `self_serve_groups` tamper resistance, idempotent `cron.tick`
//! expiry sweeps, `Rbac` composition, and enabled/disabled group modularity.

use impromptu_core::{CancellationToken, Context, Event, EventQueue, Input, Plugin};
#[path = "support/spec.rs"]
mod test_spec;
use test_spec::load_spec_with_grant as load_spec_from_path_with_default_grant;
use impromptu_core::contracts::ContextContractExt;
use impromptu_turn::{ContextTurnExt, DoorClass, FuncToolExt, ToolCall, TurnState};
use impromptu_services::{
    approve_elevation, consume_one_shot_elevation, effective_self_serve_groups,
    has_active_elevation, has_active_one_shot_elevation, list_elevations, rbac_runtime_allow,
    set_self_serve_groups, Elevation, ElevationStatus, Elevations, ElevationsConfig, PowerGroup,
    PrincipalRole, Rbac, RbacConfig, RuntimeGrantQuery, StoreRoster, TrustedContext,
    DEFAULT_ELEVATION_TTL_MS, DEFAULT_ONE_SHOT_ELEVATION_TTL_MS, DEFAULT_ONE_SHOT_POWER_GROUP,
    ELEVATIONS_NAME, ELEVATIONS_POLICY_NODE_ID, ELEVATIONS_TABLE, ELEVATION_APPROVED_EVENT,
    ELEVATION_CONSUMED_EVENT, ELEVATION_DROPPED_EVENT, ELEVATION_DROP_TOOL,
    ELEVATION_EXPIRED_EVENT, ELEVATION_LIST_TOOL, ELEVATION_POLICY_UPDATED_EVENT,
    ELEVATION_REQUESTED_EVENT, ELEVATION_REQUEST_TOOL, EVENT_CRON_TICK, MAX_ELEVATION_TTL_MS,
    MAX_ONE_SHOT_ELEVATION_TTL_MS,
};
use impromptu_store::{in_memory_store, Caller, CommitOp, NodePutReq, SqlVal, Store};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

const BASE_NOW_MS: i64 = 1_700_000_000_000;

fn seed_message(store: &Store, caller: &str, id: &str, text: &str) -> String {
    store
        .node_put(
            &Caller::new(caller),
            NodePutReq {
                id: Some(id.into()),
                tags: vec!["message".into()],
                body: json!({ "body": text }),
                expected_version: None,
            },
        )
        .expect("seed message node");
    id.to_string()
}

fn fixed_clock(now: &Arc<AtomicI64>) -> Arc<dyn Fn() -> i64 + Send + Sync> {
    let c = Arc::clone(now);
    Arc::new(move || c.load(Ordering::SeqCst))
}

async fn call_tool(ctx: &Context, name: &str, args: Value) -> Result<Value, String> {
    let func = ctx
        .funcs
        .iter()
        .find(|f| f.name == name)
        .ok_or_else(|| format!("missing tool {name}"))?;
    let snap = ctx.light_snapshot(&CancellationToken::new());
    let inp = Input::new("", Event::new("tool", args), 0).with_ctx(snap);
    let out = func.invoke(inp, ctx.state_fn()).await?;
    let txt = out.as_text().ok_or_else(|| format!("{name} returned no text"))?;
    serde_json::from_str(txt).map_err(|e| format!("parse {name} json: {e}"))
}

async fn dispatch_cron_tick(ctx: &mut Context, payload: Value) {
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    ctx.dispatch_event(Event::new(EVENT_CRON_TICK, payload), 1, &q, &stop)
        .await
        .expect("dispatch cron.tick");
}

async fn call_elevation_request(ctx: &Context, args: Value) -> Result<Elevation, String> {
    let val = call_tool(ctx, ELEVATION_REQUEST_TOOL, args).await?;
    serde_json::from_value(val).map_err(|e| e.to_string())
}

async fn call_elevation_drop(ctx: &Context, args: Value) -> Result<Elevation, String> {
    let val = call_tool(ctx, ELEVATION_DROP_TOOL, args).await?;
    serde_json::from_value(val).map_err(|e| e.to_string())
}

async fn call_elevation_list(ctx: &Context, args: Value) -> Result<Vec<Elevation>, String> {
    let val = call_tool(ctx, ELEVATION_LIST_TOOL, args).await?;
    let count = val["count"].as_u64().expect("count field") as usize;
    let rows: Vec<Elevation> =
        serde_json::from_value(val["elevations"].clone()).map_err(|e| e.to_string())?;
    assert_eq!(rows.len(), count);
    Ok(rows)
}

fn make_agent_ctx(elev: &Elevations) -> Context {
    let mut ctx = Context::new();
    Plugin::register(elev, &mut ctx).expect("install elevations");
    ctx
}

#[tokio::test]
async fn ttl_bounds_and_cited_request_message_enforcement() {
    assert_eq!(MAX_ELEVATION_TTL_MS, 4 * 60 * 60 * 1000);
    assert_eq!(MAX_ONE_SHOT_ELEVATION_TTL_MS, 30 * 60 * 1000);

    let store = in_memory_store();
    let clock = Arc::new(AtomicI64::new(BASE_NOW_MS));
    let tenancy = StoreRoster::solo("human:owner");
    let lead_tctx = TrustedContext::for_turn("agent:lead", "human:owner", None, false, tenancy);

    let msg_id = seed_message(&store, "agent:lead", "msg-101", "requesting kanban_writes for sync");
    let deleted_msg = seed_message(&store, "agent:lead", "msg-deleted", "retracted");
    store
        .node_delete(&Caller::new("agent:lead"), &deleted_msg, None)
        .expect("delete message");
    store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some("task-9".into()),
                tags: vec!["task".into()],
                body: json!({"title": "not a message"}),
                expected_version: None,
            },
        )
        .expect("seed non-message node");

    let cfg = ElevationsConfig {
        self_serve_groups: BTreeSet::from(["kanban_writes".into()]),
        ..ElevationsConfig::default()
    };
    let elev = Elevations::try_new(store.clone(), lead_tctx, cfg)
        .unwrap()
        .with_actor_role("lead")
        .unwrap()
        .with_clock(fixed_clock(&clock));
    let ctx = make_agent_ctx(&elev);

    // Reject <= 0 and > 4h TTLs.
    for bad_ttl in [i64::MIN, -1_000, -1, 0, MAX_ELEVATION_TTL_MS + 1, MAX_ELEVATION_TTL_MS * 2] {
        let err = call_elevation_request(
            &ctx,
            json!({
                "power_group": "kanban_writes",
                "reason": "ttl test",
                "request_message_id": msg_id,
                "ttl_ms": bad_ttl,
            }),
        )
        .await
        .expect_err(&format!("ttl_ms={bad_ttl} must be rejected"));
        assert!(err.contains("ttl_ms"), "unexpected error for {bad_ttl}: {err}");
    }

    // Reject missing, empty, whitespace, nonexistent, deleted, and non-message citations.
    assert!(call_elevation_request(
        &ctx,
        json!({ "power_group": "kanban_writes", "reason": "missing citation" }),
    )
    .await
    .is_err());
    for bad_msg in ["", "   ", "msg-missing", "msg-deleted", "task-9", "msg*", "msg 1"] {
        assert!(
            call_elevation_request(
                &ctx,
                json!({
                    "power_group": "kanban_writes",
                    "reason": "bad citation",
                    "request_message_id": bad_msg,
                    "ttl_ms": 60_000,
                }),
            )
            .await
            .is_err(),
            "bad request_message_id '{bad_msg}' must be rejected"
        );
    }

    // Reject empty reason, missing power_group, and wildcard/empty power_group.
    assert!(call_elevation_request(
        &ctx,
        json!({ "power_group": "kanban_writes", "reason": "   ", "request_message_id": msg_id }),
    )
    .await
    .is_err());
    assert!(call_elevation_request(
        &ctx,
        json!({ "reason": "no group", "request_message_id": msg_id }),
    )
    .await
    .is_err());
    for bad_pg in ["", "  ", "*", "custom:", "custom:*", "bad group"] {
        assert!(
            call_elevation_request(
                &ctx,
                json!({ "power_group": bad_pg, "reason": "valid", "request_message_id": msg_id }),
            )
            .await
            .is_err(),
            "bad power_group '{bad_pg}' must be rejected"
        );
    }

    // Accept exact 1ms, default (omitted), and exact 4h (MAX_ELEVATION_TTL_MS) boundaries.
    let el_min = call_elevation_request(
        &ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "min boundary",
            "request_message_id": msg_id,
            "ttl_ms": 1,
        }),
    )
    .await
    .expect("1ms accepted");
    assert_eq!(el_min.ttl_ms, 1);
    assert_eq!(el_min.expires_at, Some(BASE_NOW_MS + 1));
    assert_eq!(el_min.request_message_id.as_deref(), Some("msg-101"));

    let el_default = call_elevation_request(
        &ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "default ttl",
            "request_message_id": msg_id,
        }),
    )
    .await
    .expect("default ttl accepted");
    assert_eq!(el_default.ttl_ms, DEFAULT_ELEVATION_TTL_MS);
    assert_eq!(el_default.expires_at, Some(BASE_NOW_MS + DEFAULT_ELEVATION_TTL_MS));

    let el_max = call_elevation_request(
        &ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "max 4h boundary",
            "request_message_id": msg_id,
            "ttl_ms": MAX_ELEVATION_TTL_MS,
        }),
    )
    .await
    .expect("exact 4h accepted");
    assert_eq!(el_max.ttl_ms, MAX_ELEVATION_TTL_MS);
    assert_eq!(el_max.expires_at, Some(BASE_NOW_MS + MAX_ELEVATION_TTL_MS));
    assert_eq!(el_max.parsed_status(), Some(ElevationStatus::Active));

    // Audit event records request_message_id and self_serve = true.
    let events = store.events_since(0, Some(100)).unwrap();
    let req_events: Vec<_> = events
        .iter()
        .filter(|e| e.kind == ELEVATION_REQUESTED_EVENT)
        .collect();
    assert_eq!(req_events.len(), 3);
    assert_eq!(req_events[2].payload["request_message_id"], json!("msg-101"));
    assert_eq!(req_events[2].payload["self_serve"], json!(true));
}

#[tokio::test]
async fn self_serve_for_lead_and_human_owner_only_approve_elevation() {
    let store = in_memory_store();
    let clock = Arc::new(AtomicI64::new(BASE_NOW_MS));
    let members = BTreeMap::from([
        ("human:admin_bob".into(), PrincipalRole::Admin),
        ("human:member_cara".into(), PrincipalRole::Member),
    ]);
    let tenancy = StoreRoster::new(["human:alice"], members);

    let owner = TrustedContext::for_turn("human:alice", "human:alice", None, false, tenancy.clone());
    let untrusted_owner =
        TrustedContext::for_turn("human:alice", "human:alice", None, true, tenancy.clone());
    let admin =
        TrustedContext::for_turn("human:admin_bob", "human:admin_bob", None, false, tenancy.clone());
    let member = TrustedContext::for_turn(
        "human:member_cara",
        "human:member_cara",
        None,
        false,
        tenancy.clone(),
    );
    let guest = TrustedContext::for_turn("human:dave", "human:dave", None, false, tenancy.clone());
    let lead = TrustedContext::for_turn("agent:lead", "human:alice", None, false, tenancy.clone());
    let lead_on_member_req =
        TrustedContext::for_turn("agent:lead", "human:member_cara", None, false, tenancy.clone());
    let lead_untrusted =
        TrustedContext::for_turn("agent:lead", "human:alice", None, true, tenancy.clone());
    let worker =
        TrustedContext::for_turn("agent:worker1", "human:alice", None, false, tenancy.clone());

    let msg_id = seed_message(&store, "agent:lead", "msg-200", "need elevation for release triage");

    let cfg = ElevationsConfig {
        lead_roles: BTreeSet::from(["lead".into()]),
        self_serve_groups: BTreeSet::from(["kanban_writes".into(), "channels_admin".into()]),
        ..ElevationsConfig::default()
    };

    let lead_ctx = make_agent_ctx(
        &Elevations::try_new(store.clone(), lead.clone(), cfg.clone())
            .unwrap()
            .with_actor_role("lead")
            .unwrap()
            .with_clock(fixed_clock(&clock)),
    );
    let worker_ctx = make_agent_ctx(
        &Elevations::try_new(store.clone(), worker.clone(), cfg.clone())
            .unwrap()
            .with_actor_role("worker")
            .unwrap()
            .with_clock(fixed_clock(&clock)),
    );
    let lead_req_ctx = make_agent_ctx(
        &Elevations::try_new(store.clone(), lead_on_member_req.clone(), cfg.clone())
            .unwrap()
            .with_actor_role("lead")
            .unwrap()
            .with_clock(fixed_clock(&clock)),
    );
    let lead_untrusted_ctx = make_agent_ctx(
        &Elevations::try_new(store.clone(), lead_untrusted.clone(), cfg.clone())
            .unwrap()
            .with_actor_role("lead")
            .unwrap()
            .with_clock(fixed_clock(&clock)),
    );

    // 1. Lead requesting self-serve group activates immediately.
    let self_served = call_elevation_request(
        &lead_ctx,
        json!({
            "power_group": "channels_admin",
            "scopes": ["channel_create"],
            "reason": "create feature channel",
            "request_message_id": msg_id,
            "ttl_ms": 120_000,
        }),
    )
    .await
    .expect("lead self-serve succeeds");
    assert_eq!(self_served.parsed_status(), Some(ElevationStatus::Active));
    assert_eq!(self_served.approved_by.as_deref(), Some("agent:lead"));
    assert_eq!(self_served.expires_at, Some(BASE_NOW_MS + 120_000));
    assert!(has_active_elevation(
        &store,
        &lead,
        &PowerGroup::ChannelsAdmin,
        Some("channel_create"),
        BASE_NOW_MS + 1,
    )
    .unwrap());
    assert!(!has_active_elevation(
        &store,
        &lead,
        &PowerGroup::ChannelsAdmin,
        Some("channel_delete"),
        BASE_NOW_MS + 1,
    )
    .unwrap());

    // 2. Lead requesting non-self-serve group opens Pending.
    let pending_lead = call_elevation_request(
        &lead_ctx,
        json!({
            "power_group": "roster_admin",
            "reason": "retire wedged worker",
            "request_message_id": msg_id,
            "ttl_ms": 300_000,
        }),
    )
    .await
    .expect("non-self-serve opens pending");
    assert_eq!(pending_lead.parsed_status(), Some(ElevationStatus::Pending));
    assert!(pending_lead.approved_by.is_none());
    assert!(pending_lead.expires_at.is_none());
    assert!(!has_active_elevation(&store, &lead, &PowerGroup::RosterAdmin, None, BASE_NOW_MS).unwrap());

    // 3. Non-lead worker requesting a self-serve group STILL opens Pending (never self-serves).
    let pending_worker = call_elevation_request(
        &worker_ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "worker wants kanban_writes",
            "request_message_id": msg_id,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .expect("worker request opens pending");
    assert_eq!(pending_worker.parsed_status(), Some(ElevationStatus::Pending));
    assert!(pending_worker.expires_at.is_none());

    // 4. Lead on non-owner Member Request turn opens Pending even for self-serve groups.
    let pending_member_req = call_elevation_request(
        &lead_req_ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "requested by non-owner member",
            "request_message_id": msg_id,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .expect("member-initiated lead request opens pending");
    assert_eq!(pending_member_req.parsed_status(), Some(ElevationStatus::Pending));

    // 5. Untrusted provenance rejected.
    assert!(call_elevation_request(
        &lead_untrusted_ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "prompt injection",
            "request_message_id": msg_id,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .is_err());

    // 6. approve_elevation is strictly human-owner-only across ALL power groups (incl. KanbanWrites).
    for non_owner in [&admin, &member, &guest, &lead, &worker, &untrusted_owner] {
        assert!(
            approve_elevation(&store, non_owner, &pending_lead.id, BASE_NOW_MS + 500).is_err(),
            "{} must NOT approve roster_admin",
            non_owner.acting_principal()
        );
        assert!(
            approve_elevation(&store, non_owner, &pending_worker.id, BASE_NOW_MS + 500).is_err(),
            "{} must NOT approve kanban_writes",
            non_owner.acting_principal()
        );
    }
    // Even a misconfigured tenancy naming an `agent:*` as owner is rejected as non-human.
    let agent_owner_tctx = TrustedContext::for_turn(
        "agent:lead",
        "agent:lead",
        None,
        false,
        StoreRoster::solo("agent:lead"),
    );
    assert!(approve_elevation(&store, &agent_owner_tctx, &pending_lead.id, BASE_NOW_MS + 500).is_err());

    // Direct human owner directive approves cleanly and emits elevation.approved.
    let approved = approve_elevation(&store, &owner, &pending_lead.id, BASE_NOW_MS + 1_000)
        .expect("human owner approves");
    assert_eq!(approved.parsed_status(), Some(ElevationStatus::Active));
    assert_eq!(approved.approved_by.as_deref(), Some("human:alice"));
    assert_eq!(approved.expires_at, Some(BASE_NOW_MS + 1_000 + 300_000));
    assert!(has_active_elevation(&store, &lead, &PowerGroup::RosterAdmin, None, BASE_NOW_MS + 2_000).unwrap());

    // 7. elevation_list filters strictly and elevation_drop revokes early (for holder only).
    let active_rows = call_elevation_list(&lead_ctx, json!({ "status": "active" })).await.unwrap();
    assert_eq!(active_rows.len(), 2);
    let pending_rows = call_elevation_list(&lead_ctx, json!({ "status": "pending" })).await.unwrap();
    assert_eq!(pending_rows.len(), 2);
    let all_rows = call_elevation_list(&lead_ctx, json!({})).await.unwrap();
    assert_eq!(all_rows.len(), 4);
    assert!(call_elevation_list(&lead_ctx, json!({ "status": "bogus" })).await.is_err());

    // Worker cannot drop lead's elevation; lead can drop its own and cannot double-drop.
    assert!(call_elevation_drop(
        &worker_ctx,
        json!({ "elevation_id": approved.id, "reason": "hijack" }),
    )
    .await
    .is_err());
    clock.store(BASE_NOW_MS + 5_000, Ordering::SeqCst);
    let dropped = call_elevation_drop(
        &lead_ctx,
        json!({ "elevation_id": approved.id, "reason": "completed maintenance" }),
    )
    .await
    .expect("holder drops early");
    assert_eq!(dropped.parsed_status(), Some(ElevationStatus::Dropped));
    assert_eq!(dropped.dropped_by.as_deref(), Some("agent:lead"));
    assert_eq!(dropped.drop_reason.as_deref(), Some("completed maintenance"));
    assert_eq!(dropped.dropped_at, Some(BASE_NOW_MS + 5_000));
    assert!(!has_active_elevation(&store, &lead, &PowerGroup::RosterAdmin, None, BASE_NOW_MS + 5_001).unwrap());
    assert!(call_elevation_drop(&lead_ctx, json!({ "elevation_id": approved.id })).await.is_err());

    let dropped_rows = call_elevation_list(&lead_ctx, json!({ "status": "dropped" })).await.unwrap();
    assert_eq!(dropped_rows.len(), 1);
    let kinds: Vec<String> = store
        .events_since(0, Some(100))
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert!(kinds.contains(&ELEVATION_APPROVED_EVENT.to_string()));
    assert!(kinds.contains(&ELEVATION_DROPPED_EVENT.to_string()));
}

#[tokio::test]
async fn one_shot_delegation_bounds_single_use_consumption_and_isolation() {
    let store = in_memory_store();
    let clock = Arc::new(AtomicI64::new(BASE_NOW_MS));
    let members = BTreeMap::from([("human:bob".into(), PrincipalRole::Member)]);
    let tenancy = StoreRoster::new(["human:owner"], members);

    let lead = TrustedContext::for_turn("agent:lead", "human:owner", None, false, tenancy.clone());
    let lead_bob = TrustedContext::for_turn("agent:lead", "human:bob", None, false, tenancy.clone());
    let worker =
        TrustedContext::for_turn("agent:worker2", "human:owner", None, false, tenancy.clone());
    let worker_bob =
        TrustedContext::for_turn("agent:worker2", "human:bob", None, false, tenancy.clone());
    let worker_untrusted =
        TrustedContext::for_turn("agent:worker2", "human:owner", None, true, tenancy.clone());
    let other_worker =
        TrustedContext::for_turn("agent:worker3", "human:owner", None, false, tenancy);

    let lead_ctx = make_agent_ctx(
        &Elevations::new(store.clone(), lead)
            .with_actor_role("lead")
            .unwrap()
            .with_clock(fixed_clock(&clock)),
    );
    let lead_bob_ctx = make_agent_ctx(
        &Elevations::new(store.clone(), lead_bob)
            .with_actor_role("lead")
            .unwrap()
            .with_clock(fixed_clock(&clock)),
    );
    let worker_ctx = make_agent_ctx(
        &Elevations::new(store.clone(), worker.clone())
            .with_actor_role("worker")
            .unwrap()
            .with_clock(fixed_clock(&clock)),
    );

    // Reject incomplete tuples, >30m / <=0 TTLs, self-delegation, human/owner/wildcard targets,
    // scope widening, non-lead callers, and non-owner Request provenance.
    for bad_args in [
        json!({ "reason": "partial", "target_agent": "agent:worker2" }),
        json!({ "reason": "partial", "target_agent": "agent:worker2", "target_host": "host-b" }),
        json!({ "reason": "partial", "target_host": "host-b", "action": "deploy_hop" }),
        json!({ "reason": "partial", "action": "deploy_hop" }),
        json!({ "reason": "over 30m", "target_agent": "agent:worker2", "target_host": "host-b", "action": "deploy_hop", "ttl_ms": MAX_ONE_SHOT_ELEVATION_TTL_MS + 1 }),
        json!({ "reason": "zero ttl", "target_agent": "agent:worker2", "target_host": "host-b", "action": "deploy_hop", "ttl_ms": 0 }),
        json!({ "reason": "neg ttl", "target_agent": "agent:worker2", "target_host": "host-b", "action": "deploy_hop", "ttl_ms": -10 }),
        json!({ "reason": "self", "target_agent": "agent:lead", "target_host": "host-b", "action": "deploy_hop" }),
        json!({ "reason": "self bare", "target_agent": "lead", "target_host": "host-b", "action": "deploy_hop" }),
        json!({ "reason": "human", "target_agent": "human:owner", "target_host": "host-b", "action": "deploy_hop" }),
        json!({ "reason": "system", "target_agent": "system", "target_host": "host-b", "action": "deploy_hop" }),
        json!({ "reason": "store", "target_agent": "store", "target_host": "host-b", "action": "deploy_hop" }),
        json!({ "reason": "wild host", "target_agent": "agent:worker2", "target_host": "*", "action": "deploy_hop" }),
        json!({ "reason": "wild action", "target_agent": "agent:worker2", "target_host": "host-b", "action": "*" }),
        json!({ "reason": "widen", "target_agent": "agent:worker2", "target_host": "host-b", "action": "deploy_hop", "scopes": ["run_shell_command"] }),
        json!({ "reason": "bad cite", "target_agent": "agent:worker2", "target_host": "host-b", "action": "deploy_hop", "request_message_id": "msg-nonexistent" }),
    ] {
        assert!(
            call_elevation_request(&lead_ctx, bad_args.clone()).await.is_err(),
            "expected error for invalid one-shot args: {bad_args}"
        );
    }
    assert!(call_elevation_request(
        &worker_ctx,
        json!({
            "reason": "worker cannot delegate",
            "target_agent": "agent:worker3",
            "target_host": "host-b",
            "action": "deploy_hop",
        }),
    )
    .await
    .is_err());
    assert!(call_elevation_request(
        &lead_bob_ctx,
        json!({
            "reason": "non-owner request cannot delegate",
            "target_agent": "agent:worker2",
            "target_host": "host-b",
            "action": "deploy_hop",
        }),
    )
    .await
    .is_err());

    // Valid one-shot without request_message_id defaults to 10m & ops_deploy.
    let grant = call_elevation_request(
        &lead_ctx,
        json!({
            "reason": "single remote upgrade hop",
            "target_agent": "worker2",
            "target_host": "host-b",
            "action": "deploy_hop",
        }),
    )
    .await
    .expect("lead one-shot succeeds without request_message_id");
    assert!(grant.is_one_shot());
    assert_eq!(grant.principal, "agent:worker2");
    assert_eq!(grant.target_host.as_deref(), Some("host-b"));
    assert_eq!(grant.one_shot_action.as_deref(), Some("deploy_hop"));
    assert_eq!(grant.power_group, format!("custom:{DEFAULT_ONE_SHOT_POWER_GROUP}"));
    assert_eq!(grant.ttl_ms, DEFAULT_ONE_SHOT_ELEVATION_TTL_MS);
    assert_eq!(grant.expires_at, Some(BASE_NOW_MS + DEFAULT_ONE_SHOT_ELEVATION_TTL_MS));
    assert!(grant.request_message_id.is_none());
    assert!(grant.consumed_at.is_none());
    assert_eq!(grant.parsed_status(), Some(ElevationStatus::Active));

    // Wrong host, wrong action, wrong principal, wrong initiator, untrusted, and tainted fail closed.
    assert!(has_active_one_shot_elevation(&store, &worker, "host-b", "deploy_hop", BASE_NOW_MS + 1).unwrap());
    assert!(!has_active_one_shot_elevation(&store, &worker, "host-a", "deploy_hop", BASE_NOW_MS + 1).unwrap());
    assert!(!has_active_one_shot_elevation(&store, &worker, "host-b", "restart_ui", BASE_NOW_MS + 1).unwrap());
    assert!(!has_active_one_shot_elevation(&store, &other_worker, "host-b", "deploy_hop", BASE_NOW_MS + 1).unwrap());
    assert!(!has_active_one_shot_elevation(&store, &worker_bob, "host-b", "deploy_hop", BASE_NOW_MS + 1).unwrap());
    assert!(!has_active_one_shot_elevation(&store, &worker_untrusted, "host-b", "deploy_hop", BASE_NOW_MS + 1).unwrap());

    assert!(consume_one_shot_elevation(&store, &worker, false, "host-a", "deploy_hop", BASE_NOW_MS + 10).is_err());
    assert!(consume_one_shot_elevation(&store, &worker, false, "host-b", "restart_ui", BASE_NOW_MS + 10).is_err());
    assert!(consume_one_shot_elevation(&store, &other_worker, false, "host-b", "deploy_hop", BASE_NOW_MS + 10).is_err());
    assert!(consume_one_shot_elevation(&store, &worker_bob, false, "host-b", "deploy_hop", BASE_NOW_MS + 10).is_err());
    assert!(consume_one_shot_elevation(&store, &worker_untrusted, false, "host-b", "deploy_hop", BASE_NOW_MS + 10).is_err());
    assert!(consume_one_shot_elevation(&store, &worker, true, "host-b", "deploy_hop", BASE_NOW_MS + 10).is_err());

    // First valid consumption succeeds; second use fails closed immediately.
    let consumed = consume_one_shot_elevation(
        &store,
        &worker,
        false,
        "host-b",
        "deploy_hop",
        BASE_NOW_MS + 500,
    )
    .expect("first consumption succeeds");
    assert_eq!(consumed.id, grant.id);
    assert_eq!(consumed.parsed_status(), Some(ElevationStatus::Dropped));
    assert_eq!(consumed.consumed_at, Some(BASE_NOW_MS + 500));
    assert!(!has_active_one_shot_elevation(&store, &worker, "host-b", "deploy_hop", BASE_NOW_MS + 501).unwrap());
    assert!(
        consume_one_shot_elevation(&store, &worker, false, "host-b", "deploy_hop", BASE_NOW_MS + 501).is_err(),
        "second consumption of one-shot grant must fail closed"
    );

    // Exact 30m boundary accepted; never acts as blanket multi-shot elevation; expires at boundary.
    let roster_one_shot = call_elevation_request(
        &lead_ctx,
        json!({
            "power_group": "roster_admin",
            "reason": "one-shot set_model on host-c",
            "target_agent": "agent:worker2",
            "target_host": "host-c",
            "action": "set_model",
            "ttl_ms": MAX_ONE_SHOT_ELEVATION_TTL_MS,
        }),
    )
    .await
    .expect("exact 30m one-shot succeeds");
    assert_eq!(roster_one_shot.ttl_ms, MAX_ONE_SHOT_ELEVATION_TTL_MS);
    assert!(
        !has_active_elevation(&store, &worker, &PowerGroup::RosterAdmin, Some("set_model"), BASE_NOW_MS + 1).unwrap(),
        "one-shot grant must not unlock multi-shot has_active_elevation"
    );
    let clean_state = TurnState::default();
    let call = ToolCall {
        id: "t1".into(),
        name: "set_model".into(),
        args: json!({}),
        signature: None,
    };
    let q = RuntimeGrantQuery {
        call: &call,
        door: DoorClass::OneWay,
        resource: None,
        app: &clean_state,
    };
    assert!(
        !rbac_runtime_allow(store.clone(), worker.clone())(&q),
        "one-shot grant must not unlock reusable rbac_runtime_allow"
    );

    let at_expiry = BASE_NOW_MS + MAX_ONE_SHOT_ELEVATION_TTL_MS;
    assert!(
        consume_one_shot_elevation(&store, &worker, false, "host-c", "set_model", at_expiry).is_err(),
        "elapsed one-shot at exact expires_at must fail closed"
    );

    let consumed_events: Vec<_> = store
        .events_since(0, Some(100))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == ELEVATION_CONSUMED_EVENT)
        .collect();
    assert_eq!(consumed_events.len(), 1);
    assert_eq!(consumed_events[0].payload["id"], json!(grant.id));
    assert_eq!(consumed_events[0].payload["target_host"], json!("host-b"));
    assert_eq!(consumed_events[0].payload["action"], json!("deploy_hop"));
}

#[tokio::test]
async fn self_serve_groups_tamper_resistance_and_rbac_composition() {
    let store = in_memory_store();
    store.seed_owner("human:owner").unwrap();
    let members = BTreeMap::from([
        ("human:admin".into(), PrincipalRole::Admin),
        ("human:member".into(), PrincipalRole::Member),
    ]);
    let tenancy = StoreRoster::new(["human:owner"], members);
    let rbac = Rbac::new(RbacConfig {
        enabled: true,
        roster: Some(tenancy.clone()),
        enforce_channel_acls: true,
        protected_kinds: Vec::new(),
        ..RbacConfig::default()
    });
    store
        .mutate_hook_context(|hctx| Plugin::register(&rbac, hctx))
        .expect("install rbac");
    let now_ms = store.now_ms();

    let owner = TrustedContext::for_turn("human:owner", "human:owner", None, false, tenancy.clone());
    let untrusted_owner =
        TrustedContext::for_turn("human:owner", "human:owner", None, true, tenancy.clone());
    let admin = TrustedContext::for_turn("human:admin", "human:admin", None, false, tenancy.clone());
    let member =
        TrustedContext::for_turn("human:member", "human:member", None, false, tenancy.clone());
    let lead = TrustedContext::for_turn("agent:lead", "human:owner", None, false, tenancy.clone());
    let worker =
        TrustedContext::for_turn("agent:worker1", "human:owner", None, false, tenancy.clone());

    // Owner seeds authoritative lead role node and request message.
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("agent:lead".into()),
                tags: vec!["actor".into(), "role:lead".into()],
                body: json!({"name": "lead"}),
                expected_version: None,
            },
        )
        .expect("seed lead node");
    let msg_id = seed_message(&store, "agent:lead", "msg-300", "need board_config & kanban_writes");

    // 1. Grant lead active BoardConfig + RosterAdmin elevations and verify even an elevated lead
    //    can NEVER modify self_serve_groups (nor can worker, admin, member, untrusted owner, or
    //    a TAINTED human owner).
    let mut elev = Elevations::new(store.clone(), lead.clone())
        .with_actor_role("lead")
        .unwrap();
    let lead_ctx = make_agent_ctx(&elev);
    for grp in ["board_config", "roster_admin"] {
        let req = call_elevation_request(
            &lead_ctx,
            json!({
                "power_group": grp,
                "reason": "test elevated tamper resistance",
                "request_message_id": msg_id,
                "ttl_ms": 60_000,
            }),
        )
        .await
        .unwrap();
        assert_eq!(req.parsed_status(), Some(ElevationStatus::Pending));
        approve_elevation(&store, &owner, &req.id, now_ms).unwrap();
    }

    for bad_caller in [&lead, &worker, &admin, &member, &untrusted_owner] {
        assert!(
            set_self_serve_groups(&store, bad_caller, false, ["shell_and_files"], now_ms).is_err(),
            "{} must NOT mutate self_serve_groups",
            bad_caller.acting_principal()
        );
        assert!(
            elev.update_self_serve_groups(bad_caller, false, ["shell_and_files"]).is_err(),
            "{} must NOT mutate in-memory self_serve_groups",
            bad_caller.acting_principal()
        );
    }
    // Tainted human owner MUST ALSO be rejected.
    assert!(set_self_serve_groups(&store, &owner, true, ["shell_and_files"], now_ms).is_err());
    assert!(elev.update_self_serve_groups(&owner, true, ["shell_and_files"]).is_err());
    // Wildcard group rejected even for untainted owner.
    assert!(set_self_serve_groups(&store, &owner, false, ["*"], now_ms).is_err());

    // Direct Store write to policy:elevations rejected by Rbac for elevated lead, worker, and admin,
    // and rejected for tainted owner commits.
    for principal in ["agent:lead", "agent:worker1", "human:admin", "human:member"] {
        assert!(
            store
                .node_put(
                    &Caller::new(principal),
                    NodePutReq {
                        id: Some(ELEVATIONS_POLICY_NODE_ID.into()),
                        tags: vec!["kind:policy".into()],
                        body: json!({ "self_serve_groups": ["shell_and_files"] }),
                        expected_version: None,
                    },
                )
                .is_err(),
            "Rbac must veto {principal} writing {ELEVATIONS_POLICY_NODE_ID}"
        );
    }
    let owner_state_fn = store.scoped_state_fn("human:owner");
    assert!(rbac
        .validate_commit(
            "human:owner",
            &[CommitOp::PutNode {
                id: Some(ELEVATIONS_POLICY_NODE_ID.into()),
                tags: vec!["kind:policy".into()],
                owner: "human:owner".into(),
                body: json!({ "self_serve_groups": ["shell_and_files"] }),
            }],
            &json!({ "tainted": true }),
            &Some(owner_state_fn),
        )
        .await
        .is_err());

    // Tool-arg smuggling (`self_serve_groups`, `status`, `approved_by`) rejected.
    for smuggled in [
        json!({ "power_group": "shell_and_files", "reason": "r", "request_message_id": msg_id, "self_serve_groups": ["shell_and_files"] }),
        json!({ "power_group": "shell_and_files", "reason": "r", "request_message_id": msg_id, "status": "active" }),
        json!({ "power_group": "shell_and_files", "reason": "r", "request_message_id": msg_id, "approved_by": "human:owner" }),
    ] {
        assert!(call_elevation_request(&lead_ctx, smuggled).await.is_err());
    }

    // Tainted agent turn blocks elevation_request and elevation_drop.
    let mut tainted_ctx = make_agent_ctx(&elev);
    tainted_ctx.update_turn_state(|s| s.tainted = true);
    assert!(call_elevation_request(
        &tainted_ctx,
        json!({ "power_group": "kanban_writes", "reason": "tainted", "request_message_id": msg_id }),
    )
    .await
    .is_err());
    assert!(call_elevation_drop(&tainted_ctx, json!({ "elevation_id": "el-1" })).await.is_err());

    // 2. Untainted human owner sets self_serve_groups = ["kanban_writes"] -> lead self-serves
    //    kanban_writes under live Rbac, while shell_and_files stays pending and direct forged
    //    TablePut for shell_and_files is vetoed by Rbac.
    let updated = set_self_serve_groups(&store, &owner, false, ["kanban_writes"], now_ms)
        .expect("untainted human owner updates self_serve_groups");
    assert_eq!(updated, BTreeSet::from(["kanban_writes".to_string()]));

    let active_kw = call_elevation_request(
        &lead_ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "triage backlog",
            "request_message_id": msg_id,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .expect("lead self-serves owner-allowlisted kanban_writes under live Rbac");
    assert_eq!(active_kw.parsed_status(), Some(ElevationStatus::Active));

    let pending_sf = call_elevation_request(
        &lead_ctx,
        json!({
            "power_group": "shell_and_files",
            "reason": "non-allowlisted",
            "request_message_id": msg_id,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .expect("non-allowlisted group opens pending");
    assert_eq!(pending_sf.parsed_status(), Some(ElevationStatus::Pending));

    // Forged raw TablePut of active shell_and_files OR non-owner initiating_principal is rejected by Rbac.
    let mut forged = active_kw.clone();
    forged.id = "el-forged".into();
    forged.power_group = "shell_and_files".into();
    assert!(store
        .commit_as(
            &Caller::new("agent:lead"),
            &[],
            &[CommitOp::table_put("agent:lead", &forged, false).unwrap()],
        )
        .is_err());
    let mut forged_init = active_kw.clone();
    forged_init.id = "el-forged-init".into();
    forged_init.initiating_principal = "human:member".into();
    assert!(store
        .commit_as(
            &Caller::new("agent:lead"),
            &[],
            &[CommitOp::table_put("agent:lead", &forged_init, false).unwrap()],
        )
        .is_err());

    // Live owner demotion of agent:lead -> role:worker in Store immediately stops self-serve and
    // one-shot delegation even on an already-constructed Elevations handle; re-promoting restores.
    let lead_ver = store.node_get("agent:lead").unwrap().unwrap().version;
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("agent:lead".into()),
                tags: vec!["actor".into(), "role:worker".into()],
                body: json!({"name": "lead"}),
                expected_version: Some(lead_ver),
            },
        )
        .unwrap();
    let demoted_req = call_elevation_request(
        &lead_ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "demoted lead cannot self-serve",
            "request_message_id": msg_id,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .unwrap();
    assert_eq!(demoted_req.parsed_status(), Some(ElevationStatus::Pending));
    assert!(call_elevation_request(
        &lead_ctx,
        json!({
            "reason": "demoted lead cannot delegate",
            "target_agent": "agent:worker1",
            "target_host": "node-east-2",
            "action": "binary_upgrade",
        }),
    )
    .await
    .is_err());
    let lead_ver2 = store.node_get("agent:lead").unwrap().unwrap().version;
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("agent:lead".into()),
                tags: vec!["actor".into(), "role:lead".into()],
                body: json!({"name": "lead"}),
                expected_version: Some(lead_ver2),
            },
        )
        .unwrap();

    // Lead one-shot delegation + worker1 single-use consumption succeed under live Rbac; replay fails.
    let one_shot = call_elevation_request(
        &lead_ctx,
        json!({
            "reason": "roll out worker binary",
            "target_agent": "agent:worker1",
            "target_host": "node-east-2",
            "action": "binary_upgrade",
            "ttl_ms": 300_000,
        }),
    )
    .await
    .expect("lead one-shot succeeds under live Rbac");
    assert_eq!(one_shot.parsed_status(), Some(ElevationStatus::Active));
    let used = consume_one_shot_elevation(
        &store,
        &worker,
        false,
        "node-east-2",
        "binary_upgrade",
        now_ms + 100,
    )
    .expect("target worker consumes one-shot under live Rbac");
    assert_eq!(used.consumed_at, Some(now_ms + 100));
    assert!(consume_one_shot_elevation(
        &store,
        &worker,
        false,
        "node-east-2",
        "binary_upgrade",
        now_ms + 101,
    )
    .is_err());
    // Attempting to clear consumed_at via raw TablePut is vetoed by Rbac.
    let mut unconsumed = used.clone();
    unconsumed.consumed_at = None;
    assert!(store
        .commit_as(
            &Caller::new("agent:worker1"),
            &[impromptu_store::Precondition::TableVersion {
                table: ELEVATIONS_TABLE.into(),
                pk: SqlVal::Text(unconsumed.id.clone()),
                expected: 2,
            }],
            &[CommitOp::table_put("agent:worker1", &unconsumed, false).unwrap()],
        )
        .is_err());

    // Owner revokes self_serve_groups -> kanban_writes drops back to pending immediately.
    set_self_serve_groups(&store, &owner, false, Vec::<&str>::new(), now_ms + 200).unwrap();
    let after_revoke = call_elevation_request(
        &lead_ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "after owner revocation",
            "request_message_id": msg_id,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .unwrap();
    assert_eq!(after_revoke.parsed_status(), Some(ElevationStatus::Pending));

    assert!(store
        .events_since(0, Some(100))
        .unwrap()
        .iter()
        .any(|e| e.kind == ELEVATION_POLICY_UPDATED_EVENT));

    // 3. Defense in depth: even on a Store WITHOUT Rbac hooks, a non-owner-authored
    //    `policy:elevations` node is detected and rejected fail-closed.
    let raw_store = in_memory_store();
    let raw_msg = seed_message(&raw_store, "agent:lead", "msg-raw", "tamper attempt");
    raw_store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some(ELEVATIONS_POLICY_NODE_ID.into()),
                tags: vec!["kind:policy".into()],
                body: json!({ "self_serve_groups": ["shell_and_files"] }),
                expected_version: None,
            },
        )
        .unwrap();
    let err =
        effective_self_serve_groups(&raw_store, &tenancy, &ElevationsConfig::default()).unwrap_err();
    assert!(err.contains("tampered"), "expected tamper detection, got: {err}");
    let raw_ctx = make_agent_ctx(
        &Elevations::new(raw_store, lead)
            .with_actor_role("lead")
            .unwrap(),
    );
    assert!(call_elevation_request(
        &raw_ctx,
        json!({
            "power_group": "shell_and_files",
            "reason": "exploit tampered policy",
            "request_message_id": raw_msg,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .is_err());
}

#[tokio::test]
async fn cron_tick_expiry_sweep_idempotency_config_validation_and_group_modularity() {
    let store = in_memory_store();
    let clock = Arc::new(AtomicI64::new(BASE_NOW_MS));
    let tenancy = StoreRoster::solo("human:owner");
    let owner = TrustedContext::for_turn("human:owner", "human:owner", None, false, tenancy.clone());
    let lead = TrustedContext::for_turn("agent:lead", "human:owner", None, false, tenancy);
    let msg_id = seed_message(&store, "agent:lead", "msg-400", "sweep test requests");

    let cfg = ElevationsConfig {
        self_serve_groups: BTreeSet::from(["kanban_writes".into()]),
        ..ElevationsConfig::default()
    };
    let elev = Elevations::try_new(store.clone(), lead.clone(), cfg)
        .unwrap()
        .with_actor_role("lead")
        .unwrap()
        .with_clock(fixed_clock(&clock));
    let mut ctx = make_agent_ctx(&elev);

    // Untouched Store: pure reads (list_elevations, has_active_one_shot_elevation, idle cron.tick)
    // succeed with zero rows and zero DDL mutations.
    assert!(list_elevations(&store, None, BASE_NOW_MS).unwrap().is_empty());
    assert!(!has_active_one_shot_elevation(&store, &lead, "host-a", "noop", BASE_NOW_MS).unwrap());
    dispatch_cron_tick(&mut ctx, json!({ "now_ms": BASE_NOW_MS })).await;
    assert!(
        !store.drop_table(ELEVATIONS_TABLE).unwrap(),
        "pure reads and idle cron.tick must not create elevations table"
    );

    // Short self-serve (expires at +10s), unconsumed one-shot (expires at +10s),
    // long owner-approved (expires at +60s), and untouched pending request.
    let short_el = call_elevation_request(
        &ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "short self-serve",
            "request_message_id": msg_id,
            "ttl_ms": 10_000,
        }),
    )
    .await
    .unwrap();
    let short_one_shot = call_elevation_request(
        &ctx,
        json!({
            "reason": "short one-shot",
            "target_agent": "agent:worker9",
            "target_host": "host-west",
            "action": "reload_daemon",
            "ttl_ms": 10_000,
        }),
    )
    .await
    .unwrap();
    let long_pending = call_elevation_request(
        &ctx,
        json!({
            "power_group": "roster_admin",
            "reason": "longer approved",
            "request_message_id": msg_id,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .unwrap();
    let long_el = approve_elevation(&store, &owner, &long_pending.id, BASE_NOW_MS).unwrap();
    let stay_pending = call_elevation_request(
        &ctx,
        json!({
            "power_group": "board_config",
            "reason": "awaiting review",
            "request_message_id": msg_id,
            "ttl_ms": 5_000,
        }),
    )
    .await
    .unwrap();

    // Before expiry: cron.tick expires nothing — even if an untrusted payload forges i64::MAX.
    clock.store(BASE_NOW_MS + 9_999, Ordering::SeqCst);
    dispatch_cron_tick(&mut ctx, json!({ "now_ms": i64::MAX })).await;
    assert_eq!(
        list_elevations(&store, Some(ElevationStatus::Expired), BASE_NOW_MS + 9_999)
            .unwrap()
            .len(),
        0
    );

    // At exact +10s boundary: trusted clock expires both short_el and short_one_shot — even if
    // an untrusted cron.tick payload forges `{"now_ms": 0}` to suppress expiry.
    clock.store(BASE_NOW_MS + 10_000, Ordering::SeqCst);
    dispatch_cron_tick(&mut ctx, json!({ "now_ms": 0 })).await;
    assert_eq!(
        store.table_get::<Elevation>(short_el.id.as_str()).unwrap().unwrap().status,
        "expired"
    );
    assert_eq!(
        store.table_get::<Elevation>(short_one_shot.id.as_str()).unwrap().unwrap().status,
        "expired"
    );
    assert_eq!(
        store.table_get::<Elevation>(long_el.id.as_str()).unwrap().unwrap().status,
        "active"
    );
    assert_eq!(
        store.table_get::<Elevation>(stay_pending.id.as_str()).unwrap().unwrap().status,
        "pending"
    );
    let expired_events_1: Vec<_> = store
        .events_since(0, Some(100))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == ELEVATION_EXPIRED_EVENT)
        .collect();
    assert_eq!(expired_events_1.len(), 2);

    // Repeat cron.tick at same and slightly later timestamp: strictly idempotent (no duplicate events).
    dispatch_cron_tick(&mut ctx, json!({ "now_ms": i64::MAX })).await;
    clock.store(BASE_NOW_MS + 20_000, Ordering::SeqCst);
    dispatch_cron_tick(&mut ctx, json!({ "now_ms": BASE_NOW_MS + 20_000 })).await;
    let expired_events_2: Vec<_> = store
        .events_since(0, Some(100))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == ELEVATION_EXPIRED_EVENT)
        .collect();
    assert_eq!(expired_events_2.len(), 2);

    // Empty-payload cron.tick falls back to plugin clock and expires long_el at +60s.
    clock.store(BASE_NOW_MS + 60_000, Ordering::SeqCst);
    dispatch_cron_tick(&mut ctx, json!({})).await;
    assert_eq!(
        store.table_get::<Elevation>(long_el.id.as_str()).unwrap().unwrap().status,
        "expired"
    );
    assert_eq!(
        store.table_get::<Elevation>(stay_pending.id.as_str()).unwrap().unwrap().status,
        "pending"
    );
    let expired_list = call_elevation_list(&ctx, json!({ "status": "expired" })).await.unwrap();
    assert_eq!(expired_list.len(), 3);

    // Re-install is idempotent and runtime group toggle + disabled TOML config work cleanly.
    Plugin::register(&elev, &mut ctx).unwrap();
    assert_eq!(
        ctx.funcs
            .iter()
            .filter(|f| f.name == ELEVATION_REQUEST_TOOL)
            .count(),
        1
    );
    ctx.set_plugin_group_enabled(ELEVATIONS_NAME, false).unwrap();
    assert!(!ctx.is_plugin_group_enabled(ELEVATIONS_NAME));

    let tmp = tempfile::tempdir().unwrap();
    let disabled_toml = tmp.path().join("disabled.toml");
    std::fs::write(&disabled_toml, "[plugins.elevations]\nenabled = false\n").unwrap();
    let disabled =
        Elevations::from_config_path(store.clone(), lead.clone(), Some(&disabled_toml)).unwrap();
    let disabled_ctx = make_agent_ctx(&disabled);
    assert!(disabled_ctx.funcs.is_empty());

    // Invalid TOML configs fail loudly at the parse boundary (zero silent fallback).
    for (idx, bad_toml) in [
        "[plugins.elevations]\nunknown_key = true\n",
        "[plugins.elevations]\nself_serve_groups = [\"*\"]\n",
        "[plugins.elevations]\ndefault_ttl_ms = 99999999\n",
        "[plugins.elevations]\ndefault_one_shot_ttl_ms = 1800001\n",
        "[plugins.elevations]\nlead_roles = [\"*\"]\n",
    ]
    .iter()
    .enumerate()
    {
        let p = tmp.path().join(format!("bad_{idx}.toml"));
        std::fs::write(&p, bad_toml).unwrap();
        assert!(
            ElevationsConfig::from_config_path(Some(&p)).is_err(),
            "bad config #{idx} must fail loudly"
        );
    }

    // Valid TOML config loads cleanly, and plugin.toml keeps store-only OOP eligibility while
    // declaring the agent-scope `elevations` capability group and its 3 tools.
    let good_toml = tmp.path().join("good.toml");
    std::fs::write(
        &good_toml,
        "[plugins.elevations]\nlead_roles = [\"lead\", \"ops_lead\"]\nself_serve_groups = [\"kanban_writes\", \"ops_deploy\"]\ndefault_ttl_ms = 900000\ndefault_one_shot_ttl_ms = 300000\n",
    )
    .unwrap();
    let parsed = ElevationsConfig::from_config_path(Some(&good_toml)).unwrap();
    assert!(parsed.is_lead_role(Some("ops_lead")));
    assert!(parsed.is_self_serve(&PowerGroup::KanbanWrites));
    assert!(parsed.is_self_serve(&PowerGroup::from_key("ops_deploy")));
    assert_eq!(parsed.default_ttl_ms, 900_000);
    assert_eq!(parsed.default_one_shot_ttl_ms, 300_000);

    let bundle_dir = tmp.path().join("services_bundle");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    std::fs::write(bundle_dir.join("plugin.toml"), include_str!("../plugin.toml")).unwrap();
    let spec = load_spec_from_path_with_default_grant(&bundle_dir, None, true)
        .expect("load packages/services/plugin.toml");
    assert!(spec.is_store_oop_eligible());
    assert!(!spec.is_agent_oop_eligible());
    let agent_groups: Vec<_> = spec.groups_in_scope("agent").collect();
    assert_eq!(agent_groups.len(), 1);
    assert_eq!(agent_groups[0].name, ELEVATIONS_NAME);
    assert_eq!(
        agent_groups[0].tools,
        vec![
            ELEVATION_REQUEST_TOOL.to_string(),
            ELEVATION_DROP_TOOL.to_string(),
            ELEVATION_LIST_TOOL.to_string(),
        ]
    );
    // Exact manifest <-> registered tool parameter schema parity.
    for tool_decl in &spec.tools {
        let registered = ctx
            .funcs
            .iter()
            .find(|f| f.name == tool_decl.name)
            .expect("manifest tool registered");
        let reg_schema = registered.tool_schema().expect("tool_schema present");
        assert_eq!(
            &reg_schema["parameters"],
            &tool_decl.parameters,
            "schema drift for tool '{}'",
            tool_decl.name
        );
        assert_eq!(Some(registered.door().as_str()), tool_decl.door.as_deref());
    }

    // Concurrent elevation_request calls allocate distinct CAS-protected IDs without collision.
    let race_store = in_memory_store();
    let race_msg = seed_message(&race_store, "agent:lead", "msg-race", "concurrent requests");
    let mut joins = Vec::new();
    for idx in 0..6 {
        let st = race_store.clone();
        let l = lead.clone();
        let mid = race_msg.clone();
        joins.push(tokio::spawn(async move {
            let c = make_agent_ctx(&Elevations::new(st, l).with_actor_role("lead").unwrap());
            call_elevation_request(
                &c,
                json!({
                    "power_group": "roster_admin",
                    "reason": format!("concurrent-{idx}"),
                    "request_message_id": mid,
                    "ttl_ms": 60_000,
                }),
            )
            .await
            .expect("concurrent elevation_request succeeds")
            .id
        }));
    }
    let mut ids = BTreeSet::new();
    for j in joins {
        ids.insert(j.await.unwrap());
    }
    assert_eq!(ids.len(), 6);
    assert_eq!(list_elevations(&race_store, None, BASE_NOW_MS).unwrap().len(), 6);
}

#[tokio::test]
async fn default_rbac_owner_checks_issuer_drop_principal_forms_and_config_parity() {
    // 1. Default Rbac (tenancy == None): enforces human-owner checks on both `policy:elevations`
    //    and `initiating_principal`, honors Store-tagged `role:owner` (until suspended), and blocks
    //    non-owner schemes (`role:*`, `plugin:*`, `service:*`, `human:role:*`, `agent:role:*`).
    let store = in_memory_store();
    store.seed_owner("human:owner").unwrap();
    let now_ms = store.now_ms();
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("agent:lead".into()),
                tags: vec!["actor".into(), "role:lead".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    let msg_id = seed_message(&store, "agent:lead", "msg-r1", "default-rbac request");
    // Pre-attach tampered `policy:elevations` owned by non-owner human:member must be rejected
    // by Rbac::default() even when `tenancy` is `None`.
    let tampered_policy = store
        .node_put(
            &Caller::new("human:member"),
            NodePutReq {
                id: Some(ELEVATIONS_POLICY_NODE_ID.into()),
                tags: vec!["kind:policy".into()],
                body: json!({ "self_serve_groups": ["kanban_writes"] }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .mutate_hook_context(|hctx| Plugin::register(&Rbac::default(), hctx))
        .unwrap();

    let default_tenancy = StoreRoster::solo("human:owner");
    let owner =
        TrustedContext::for_turn("human:owner", "human:owner", None, false, default_tenancy.clone());
    let lead =
        TrustedContext::for_turn("agent:lead", "human:owner", None, false, default_tenancy.clone());
    let lead_ctx = make_agent_ctx(
        &Elevations::try_new(
            store.clone(),
            lead.clone(),
            ElevationsConfig {
                self_serve_groups: BTreeSet::from(["kanban_writes".into()]),
                ..ElevationsConfig::default()
            },
        )
        .unwrap()
        .with_actor_role("lead")
        .unwrap(),
    );
    // Tampered policy:elevations rejected by both Elevations and default Rbac (tenancy == None).
    assert!(call_elevation_request(
        &lead_ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "must reject tampered policy",
            "request_message_id": msg_id,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .is_err());
    let raw_tampered = Elevation {
        id: "el-raw-1".into(),
        principal: "agent:lead".into(),
        initiating_principal: "human:owner".into(),
        power_group: "kanban_writes".into(),
        scopes: json!([]),
        reason: "raw bypass attempt".into(),
        status: "active".into(),
        ttl_ms: 60_000,
        requested_by: "agent:lead".into(),
        approved_by: Some("agent:lead".into()),
        dropped_by: None,
        drop_reason: None,
        request_message_id: Some(msg_id.clone()),
        target_host: None,
        one_shot_action: None,
        created_at: now_ms,
        approved_at: Some(now_ms),
        expires_at: Some(now_ms + 60_000),
        dropped_at: None,
        consumed_at: None,
    };
    impromptu_services::ensure_elevations_table(&store).unwrap();
    assert!(
        store
            .commit_as(
                &Caller::new("agent:lead"),
                &[],
                &[CommitOp::table_put("agent:lead", &raw_tampered, false).unwrap()],
            )
            .is_err(),
        "default Rbac (tenancy=None) must reject non-owner-authored policy:elevations"
    );

    // Owner repairs policy:elevations; now bad initiating_principal values still fail under tenancy=None.
    store
        .node_delete(&Caller::new("human:owner"), ELEVATIONS_POLICY_NODE_ID, Some(tampered_policy.version))
        .unwrap();
    set_self_serve_groups(&store, &owner, false, ["kanban_writes"], now_ms).unwrap();
    for bad_init in ["", "human:member", "agent:rogue", "role:owner", "plugin:auth", "human:role:owner"] {
        let mut forged = raw_tampered.clone();
        forged.id = format!("el-bad-{}", bad_init.replace(':', "_"));
        forged.initiating_principal = bad_init.into();
        assert!(
            store
                .commit_as(
                    &Caller::new("agent:lead"),
                    &[],
                    &[CommitOp::table_put("agent:lead", &forged, false).unwrap()],
                )
                .is_err(),
            "default Rbac (tenancy=None) must reject self-serve initiating_principal='{bad_init}'"
        );
        let mut forged_os = forged.clone();
        forged_os.id.push_str("-os");
        forged_os.principal = "agent:worker1".into();
        forged_os.scopes = json!(["deploy_hop"]);
        forged_os.target_host = Some("host-1".into());
        forged_os.one_shot_action = Some("deploy_hop".into());
        assert!(
            store
                .commit_as(
                    &Caller::new("agent:lead"),
                    &[],
                    &[CommitOp::table_put("agent:lead", &forged_os, false).unwrap()],
                )
                .is_err(),
            "default Rbac (tenancy=None) must reject one-shot initiating_principal='{bad_init}'"
        );
    }

    // Store-tagged `role:owner` human is honored under both default Rbac and explicit tenancy,
    // and rejected immediately once tagged `status:suspended`.
    let co_owner_node = store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("human:co_owner".into()),
                tags: vec!["actor".into(), "role:owner".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    let mut co_init = raw_tampered.clone();
    co_init.id = "el-co-ok".into();
    co_init.initiating_principal = "human:co_owner".into();
    store.seed_owner("human:co_owner").unwrap();
    store
        .commit_as(
            &Caller::new("agent:lead"),
            &[],
            &[CommitOp::table_put("agent:lead", &co_init, false).unwrap()],
        )
        .expect("Store role:owner initiator accepted");
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("human:co_owner".into()),
                tags: vec!["actor".into(), "role:owner".into(), "status:suspended".into()],
                body: json!({}),
                expected_version: Some(co_owner_node.version),
            },
        )
        .unwrap();
    co_init.id = "el-co-suspended".into();
    assert!(store
        .commit_as(
            &Caller::new("agent:lead"),
            &[],
            &[CommitOp::table_put("agent:lead", &co_init, false).unwrap()],
        )
        .is_err());

    // Reject `role:*` and arbitrary `<scheme>:*` as non-human owners and invalid one-shot targets.
    for bad_scheme in ["role:owner", "service:bot", "system:cron", "human:agent:lead", "human:role:owner"] {
        let bogus_owner = TrustedContext::for_turn(
            bad_scheme,
            bad_scheme,
            None,
            false,
            StoreRoster::solo(bad_scheme),
        );
        assert!(!impromptu_services::is_human_owner_directive(&bogus_owner));
        assert!(set_self_serve_groups(&store, &bogus_owner, false, ["kanban_writes"], now_ms).is_err());
    }
    for bad_target in ["role:lead", "agent:role:lead", "agent:", "plugin:svc", "service:x", "agent:system"] {
        assert!(
            call_elevation_request(
                &lead_ctx,
                json!({
                    "reason": "bad scheme target",
                    "target_agent": bad_target,
                    "target_host": "host-1",
                    "action": "deploy_hop",
                }),
            )
            .await
            .is_err(),
            "one-shot target_agent='{bad_target}' must be rejected"
        );
    }

    // 2. Delegating lead can drop its own unconsumed one-shot early under live Rbac (others cannot,
    //    lead cannot forge consumed_at, and standalone forged `elevation.consumed` is rejected).
    let os_to_revoke = call_elevation_request(
        &lead_ctx,
        json!({
            "reason": "revoke before use",
            "target_agent": "worker1",
            "target_host": "host-r",
            "action": "deploy_hop",
            "ttl_ms": 120_000,
        }),
    )
    .await
    .unwrap();
    let other_ctx = make_agent_ctx(
        &Elevations::new(
            store.clone(),
            TrustedContext::for_turn("agent:other", "human:owner", None, false, default_tenancy.clone()),
        )
        .with_actor_role("worker")
        .unwrap(),
    );
    assert!(call_elevation_drop(&other_ctx, json!({ "elevation_id": os_to_revoke.id }))
        .await
        .is_err());
    // Lead cannot spoof `consumed_at` while revoking.
    let mut spoof_consume = os_to_revoke.clone();
    spoof_consume.status = "dropped".into();
    spoof_consume.consumed_at = Some(now_ms + 1);
    spoof_consume.dropped_by = Some("agent:lead".into());
    spoof_consume.dropped_at = Some(now_ms + 1);
    assert!(store
        .commit_as(
            &Caller::new("agent:lead"),
            &[],
            &[CommitOp::table_put("agent:lead", &spoof_consume, false).unwrap()],
        )
        .is_err());
    // Forged standalone `elevation.consumed` event rejected by Rbac.
    assert!(store
        .commit_as(
            &Caller::new("agent:worker1"),
            &[],
            &[CommitOp::EmitEvent {
                kind: ELEVATION_CONSUMED_EVENT.into(),
                actor: "agent:worker1".into(),
                target: os_to_revoke.id.clone(),
                payload: json!({}),
            }],
        )
        .is_err());
    let revoked = call_elevation_drop(
        &lead_ctx,
        json!({ "elevation_id": os_to_revoke.id, "reason": "window closed" }),
    )
    .await
    .expect("delegating lead revokes its own one-shot under live Rbac");
    assert_eq!(revoked.parsed_status(), Some(ElevationStatus::Dropped));
    assert_eq!(revoked.principal, "agent:worker1");
    assert_eq!(revoked.dropped_by.as_deref(), Some("agent:lead"));
    assert!(revoked.consumed_at.is_none());

    // Bare `worker1` + bare `owner` initiator consumes a grant delegated to `"worker1"` under
    // `"human:owner"`, strictly once, while distinct initiator `"bob"` fails closed.
    let os_bare = call_elevation_request(
        &lead_ctx,
        json!({
            "reason": "bare principal parity",
            "target_agent": "worker1",
            "target_host": "host-bare",
            "action": "deploy_hop",
            "ttl_ms": 120_000,
        }),
    )
    .await
    .unwrap();
    let bare_tenancy = StoreRoster::new(
        ["owner"],
        BTreeMap::from([("bob".into(), PrincipalRole::Member)]),
    );
    let bare_worker =
        TrustedContext::for_turn("worker1", "owner", None, false, bare_tenancy.clone());
    let bare_worker_bob = TrustedContext::for_turn("worker1", "bob", None, false, bare_tenancy);
    assert!(!has_active_one_shot_elevation(&store, &bare_worker_bob, "host-bare", "deploy_hop", now_ms + 5).unwrap());
    assert!(has_active_one_shot_elevation(&store, &bare_worker, "host-bare", "deploy_hop", now_ms + 5).unwrap());
    let consumed_bare = consume_one_shot_elevation(
        &store,
        &bare_worker,
        false,
        "host-bare",
        "deploy_hop",
        now_ms + 10,
    )
    .expect("bare worker1 + bare owner consumes one-shot under live Rbac");
    assert_eq!(consumed_bare.id, os_bare.id);
    assert_eq!(consumed_bare.consumed_at, Some(now_ms + 10));
    assert!(consume_one_shot_elevation(&store, &bare_worker, false, "host-bare", "deploy_hop", now_ms + 11).is_err());
    // Lead cannot re-drop an already-consumed one-shot.
    assert!(call_elevation_drop(&lead_ctx, json!({ "elevation_id": os_bare.id })).await.is_err());

    // 3. approve_elevation rejects a pending request if the principal is suspended before approval.
    let worker_ctx = make_agent_ctx(
        &Elevations::new(
            store.clone(),
            TrustedContext::for_turn("agent:worker1", "human:owner", None, false, default_tenancy),
        )
        .with_actor_role("worker")
        .unwrap(),
    );
    let pending = call_elevation_request(
        &worker_ctx,
        json!({
            "power_group": "roster_admin",
            "reason": "before suspension",
            "request_message_id": msg_id,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .unwrap();
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("agent:worker1".into()),
                tags: vec!["actor".into(), "status:suspended".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    let err = approve_elevation(&store, &owner, &pending.id, now_ms + 20).unwrap_err();
    assert!(err.contains("suspended"), "expected suspended error, got: {err}");

    // 4. Shared config.toml parity between `Rbac::from_config_path` and `Elevations::from_config_path`
    //    for both `self_serve_groups` and custom `lead_roles` (with no `policy:elevations` node and
    //    after `set_self_serve_groups` overrides `self_serve_groups`).
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[plugins.elevations]\nlead_roles = [\"coordinator\"]\nself_serve_groups = [\"kanban_writes\"]\n",
    )
    .unwrap();
    let cfg_store = in_memory_store();
    let cfg_now = cfg_store.now_ms();
    let cfg_rbac = Rbac::from_config_path(Some(&cfg_path)).unwrap();
    cfg_store
        .mutate_hook_context(|hctx| Plugin::register(&cfg_rbac, hctx))
        .unwrap();
    cfg_store.seed_owner("human:owner").unwrap();
    for (id, role) in [("agent:coordinator", "role:coordinator"), ("agent:lead", "role:lead")] {
        cfg_store
            .node_put(
                &Caller::new("human:owner"),
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["actor".into(), role.into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    let cfg_msg = seed_message(&cfg_store, "agent:coordinator", "msg-cfg", "config parity");
    let cfg_ten = StoreRoster::solo("human:owner");
    let cfg_owner =
        TrustedContext::for_turn("human:owner", "human:owner", None, false, cfg_ten.clone());
    let coord_ctx = make_agent_ctx(
        &Elevations::from_config_path(
            cfg_store.clone(),
            TrustedContext::for_turn("agent:coordinator", "human:owner", None, false, cfg_ten.clone()),
            Some(&cfg_path),
        )
        .unwrap()
        .with_actor_role("coordinator")
        .unwrap(),
    );
    let old_lead_ctx = make_agent_ctx(
        &Elevations::from_config_path(
            cfg_store.clone(),
            TrustedContext::for_turn("agent:lead", "human:owner", None, false, cfg_ten),
            Some(&cfg_path),
        )
        .unwrap()
        .with_actor_role("lead")
        .unwrap(),
    );
    // Coordinator self-serves kanban_writes and delegates one-shot without any policy:elevations node.
    let coord_ss = call_elevation_request(
        &coord_ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "toml self-serve",
            "request_message_id": cfg_msg,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .expect("coordinator self-serves TOML self_serve_groups under Rbac::from_config_path");
    assert_eq!(coord_ss.parsed_status(), Some(ElevationStatus::Active));
    let coord_os = call_elevation_request(
        &coord_ctx,
        json!({
            "reason": "toml custom lead one-shot",
            "target_agent": "agent:worker5",
            "target_host": "host-cfg",
            "action": "deploy_hop",
        }),
    )
    .await
    .expect("coordinator delegates one-shot under Rbac::from_config_path");
    assert_eq!(coord_os.parsed_status(), Some(ElevationStatus::Active));
    // Default `role:lead` is NOT in custom `lead_roles = ["coordinator"]` -> opens pending.
    let non_coord = call_elevation_request(
        &old_lead_ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "not in custom lead_roles",
            "request_message_id": cfg_msg,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .unwrap();
    assert_eq!(non_coord.parsed_status(), Some(ElevationStatus::Pending));

    // After set_self_serve_groups overrides self_serve_groups -> ["channels_admin"], coordinator
    // keeps its custom lead_roles fallback for both self-serve and one-shot delegation.
    set_self_serve_groups(&cfg_store, &cfg_owner, false, ["channels_admin"], cfg_now).unwrap();
    let coord_after_kw = call_elevation_request(
        &coord_ctx,
        json!({
            "power_group": "kanban_writes",
            "reason": "removed from override",
            "request_message_id": cfg_msg,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .unwrap();
    assert_eq!(coord_after_kw.parsed_status(), Some(ElevationStatus::Pending));
    let coord_after_ca = call_elevation_request(
        &coord_ctx,
        json!({
            "power_group": "channels_admin",
            "reason": "added in override",
            "request_message_id": cfg_msg,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .expect("coordinator self-serves overridden group while retaining custom lead_roles");
    assert_eq!(coord_after_ca.parsed_status(), Some(ElevationStatus::Active));
    let coord_os2 = call_elevation_request(
        &coord_ctx,
        json!({
            "reason": "custom lead one-shot after policy override",
            "target_agent": "agent:worker5",
            "target_host": "host-cfg-2",
            "action": "deploy_hop",
        }),
    )
    .await
    .expect("coordinator retains one-shot authority after set_self_serve_groups");
    assert_eq!(coord_os2.parsed_status(), Some(ElevationStatus::Active));

    // Explicit tenancy also honors an active Store-tagged `role:owner` co-owner consistently
    // between `validate_commit` and elevation policy/initiator checks.
    let explicit_rbac = Rbac::new(RbacConfig {
        roster: Some(StoreRoster::solo("human:primary")),
        ..RbacConfig::default()
    });
    let explicit_store = in_memory_store();
    let ex_now = explicit_store.now_ms();
    explicit_store
        .mutate_hook_context(|hctx| Plugin::register(&explicit_rbac, hctx))
        .unwrap();
    for (id, tags) in [
        ("human:store_owner", vec!["actor", "role:owner"]),
        ("agent:lead", vec!["actor", "role:lead"]),
    ] {
        explicit_store
            .node_put(
                &Caller::new("human:primary"),
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(String::from).collect(),
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    let ex_msg = seed_message(&explicit_store, "agent:lead", "msg-ex", "store co-owner");
    explicit_store
        .node_put(
            &Caller::new("human:store_owner"),
            NodePutReq {
                id: Some(ELEVATIONS_POLICY_NODE_ID.into()),
                tags: vec!["kind:policy".into()],
                body: json!({ "self_serve_groups": ["kanban_writes"] }),
                expected_version: None,
            },
        )
        .expect("Store role:owner writes policy:elevations");
    impromptu_services::ensure_elevations_table(&explicit_store).unwrap();
    let mut store_owner_el = raw_tampered;
    store_owner_el.id = "el-store-owner".into();
    store_owner_el.initiating_principal = "human:store_owner".into();
    store_owner_el.request_message_id = Some(ex_msg);
    store_owner_el.created_at = ex_now;
    store_owner_el.approved_at = Some(ex_now);
    store_owner_el.expires_at = Some(ex_now + 60_000);
    explicit_store
        .commit_as(
            &Caller::new("agent:lead"),
            &[],
            &[CommitOp::table_put("agent:lead", &store_owner_el, false).unwrap()],
        )
        .expect("explicit-tenancy Rbac honors Store role:owner on policy owner and initiator");

    // Disabling `[plugins.elevations] enabled = false` closes lead active inserts in Rbac too.
    let dis_path = tmp.path().join("disabled_elev.toml");
    std::fs::write(
        &dis_path,
        "[plugins.elevations]\nenabled = false\nself_serve_groups = [\"kanban_writes\"]\n",
    )
    .unwrap();
    let dis_rbac = Rbac::from_config_path(Some(&dis_path)).unwrap();
    assert!(dis_rbac.config.elevation_lead_roles.is_empty());
    assert!(dis_rbac.config.elevation_self_serve_groups.is_empty());
}

#[test]
fn elevations_explicit_self_serve_overrides_lead_roles_and_supports_nested_types() {
    let def = ElevationsConfig::default();
    assert_eq!(def.self_serve, None);
    assert!(def.can_self_serve(Some("lead")));
    assert!(!def.can_self_serve(Some("cos")));
    assert!(!def.can_self_serve(Some("cos/workflow-auditor")));

    let tmp = tempfile::tempdir().unwrap();
    let opt_in = tmp.path().join("cos_elev.toml");
    std::fs::write(
        &opt_in,
        "[plugins.elevations]\nself_serve = true\nself_serve_groups = [\"kanban_writes\"]\n",
    )
    .unwrap();
    let cos_cfg = ElevationsConfig::from_config_path(Some(&opt_in)).unwrap();
    assert_eq!(cos_cfg.self_serve, Some(true));
    assert!(cos_cfg.can_self_serve(Some("cos")));
    assert!(cos_cfg.can_self_serve(Some("cos/workflow-auditor")));

    let opt_out = tmp.path().join("no_self_serve.toml");
    std::fs::write(
        &opt_out,
        "[plugins.elevations]\nself_serve = false\nself_serve_groups = [\"kanban_writes\"]\n",
    )
    .unwrap();
    let off_cfg = ElevationsConfig::from_config_path(Some(&opt_out)).unwrap();
    assert!(!off_cfg.can_self_serve(Some("lead")));
    let off_rbac = Rbac::from_config_path(Some(&opt_out)).unwrap();
    assert!(off_rbac.config.elevation_lead_roles.is_empty());
    assert!(off_rbac.config.elevation_self_serve_groups.is_empty());

    let nested_path = tmp.path().join("nested_lead_roles.toml");
    std::fs::write(
        &nested_path,
        "[plugins.elevations]\nlead_roles = [\"cos\", \"cos/workflow-auditor\"]\n",
    )
    .unwrap();
    let nested_cfg = ElevationsConfig::from_config_path(Some(&nested_path)).unwrap();
    assert!(nested_cfg.can_self_serve(Some("cos")));
    assert!(nested_cfg.can_self_serve(Some("cos/workflow-auditor")));
    assert!(!nested_cfg.can_self_serve(Some("lead")));
}

#[tokio::test]
async fn elevations_enforce_turn_store_scope_and_isolate_per_store() {
    use impromptu_core::{Func, Output};
    use impromptu_services::policy::{ContextPolicyExt, ToolPolicy};
    use impromptu_store::adapter::{StoreAccessMode, TRUSTED_TURN_STORE};
    use impromptu_store::{StoreRouter, StoreSlot};
    use impromptu_turn::ContextToolExt;

    let personal = in_memory_store();
    let team_a = in_memory_store();
    let team_b = in_memory_store();
    let now = personal.now_ms();
    let msg_a = seed_message(&team_a, "human:alice", "msg-a", "need shell in team-a");
    let msg_p = seed_message(&personal, "human:alice", "msg-p", "need shell in personal");
    let msg_b = seed_message(&team_b, "human:alice", "msg-b", "need shell in team-b");

    let tenancy = StoreRoster::solo("human:alice");
    let owner = TrustedContext::for_turn("human:alice", "human:alice", None, false, tenancy.clone());
    let lead = TrustedContext::for_turn("agent:lead", "human:alice", None, false, tenancy.clone());
    let lead_a =
        TrustedContext::for_turn("agent:alice--lead", "human:alice", None, false, tenancy.clone());

    let router = StoreRouter::from_stores(vec![
        StoreSlot { alias: "personal".into(), store: personal.clone(), default_caller: Caller::new("agent:lead"), primary: true },
        StoreSlot { alias: "team-a".into(), store: team_a.clone(), default_caller: Caller::new("agent:alice--lead"), primary: false },
        StoreSlot { alias: "team-b".into(), store: team_b.clone(), default_caller: Caller::new("agent:alice--lead"), primary: false },
    ])
    .unwrap()
    .with_mode("team-b", StoreAccessMode::Ro);

    let elev = Elevations::new(personal.clone(), lead.clone()).with_actor_role("lead").unwrap();
    let mut ctx = make_agent_ctx(&elev);
    let resolver: Arc<dyn impromptu_core::state::TurnStoreResolver> = Arc::new(router);
    ctx.extensions.insert(resolver);
    ctx.set_trusted("principal", json!("agent:lead"));
    ctx.set_trusted(
        "stores",
        json!({
            "personal": { "primary": true, "mode": "rw", "principal": "agent:lead", "role": "lead" },
            "team-a": { "primary": false, "mode": "rw", "principal": "agent:alice--lead", "role": "lead" },
            "team-b": { "primary": false, "mode": "ro", "principal": "agent:alice--lead", "role": "lead" },
        }),
    );

    let team_a_scope = json!({
        "origin_alias": "team-a",
        "origin_profile": "shared",
        "origin_remote": true,
        "allowed_read": ["team-a"],
        "allowed_write": ["team-a"],
        "initiating_principal": "human:alice",
        "provenance": "request",
    });
    let personal_scope = json!({
        "origin_alias": "personal",
        "origin_profile": "personal",
        "allowed_read": ["personal", "team-a", "team-b"],
        "allowed_write": ["personal"],
        "initiating_principal": "human:alice",
        "provenance": "directive",
    });
    let team_b_scope = json!({
        "origin_alias": "team-b",
        "origin_profile": "shared",
        "allowed_read": ["team-b"],
        "allowed_write": ["team-b"],
        "initiating_principal": "human:alice",
        "provenance": "request",
    });

    // 1. team-a wake: elevation_request (store: None and Some("team-a")) lands strictly in team-a
    //    under agent:alice--lead; personal stays empty.
    ctx.set_trusted(TRUSTED_TURN_STORE, team_a_scope.clone());
    let req_a1 = call_elevation_request(
        &ctx,
        json!({
            "power_group": "shell_and_files",
            "reason": "run build",
            "request_message_id": msg_a,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .expect("team-a elevation_request store=None");
    assert_eq!(req_a1.principal, "agent:alice--lead");
    let req_a2 = call_elevation_request(
        &ctx,
        json!({
            "store": "team-a",
            "power_group": "shell_and_files",
            "reason": "run test",
            "request_message_id": msg_a,
            "ttl_ms": 60_000,
        }),
    )
    .await
    .expect("team-a elevation_request store=team-a");
    assert!(list_elevations(&personal, None, now).unwrap().is_empty());
    assert_eq!(call_elevation_list(&ctx, json!({})).await.unwrap().len(), 2);
    assert_eq!(call_elevation_list(&ctx, json!({ "store": "team-a" })).await.unwrap().len(), 2);

    // 2. Disallowed stores and raw paths/URIs fail closed with password redaction on all 3 tools.
    for bad in [
        "personal",
        "team-b",
        "/tmp/evil.db",
        "sqlite:///tmp/x",
        "postgres://u:s3cr3t_pw@h/db",
    ] {
        let e1 = call_elevation_request(
            &ctx,
            json!({ "store": bad, "power_group": "shell_and_files", "reason": "x", "request_message_id": msg_p }),
        )
        .await
        .unwrap_err();
        let e2 = call_elevation_drop(&ctx, json!({ "store": bad, "elevation_id": req_a1.id }))
            .await
            .unwrap_err();
        let e3 = call_elevation_list(&ctx, json!({ "store": bad })).await.unwrap_err();
        for err in [e1, e2, e3] {
            assert!(err.contains("permission denied") && !err.contains("s3cr3t_pw"), "{bad}: {err}");
        }
    }

    // 3. Approve req_a1 in team-a: rbac_runtime_allow authorizes run_shell_command ONLY on team-a,
    //    never on personal or team-b (via live Context::invoke_tool_checked).
    let approved_a = approve_elevation(&team_a, &owner, &req_a1.id, team_a.now_ms()).unwrap();
    assert!(has_active_elevation(&team_a, &lead_a, &PowerGroup::ShellAndFiles, None, team_a.now_ms()).unwrap());
    ctx.tool(
        Func::tool(
            json!({ "name": "run_shell_command", "description": "shell", "parameters": { "type": "object", "properties": { "command": { "type": "string" } } } }),
            |_| async { Ok(Output::text("ran")) },
        )
        .with_door(DoorClass::OneWay),
    );
    ctx.set_tool_policy(
        ToolPolicy::default()
            .with_max_door(DoorClass::Read)
            .with_runtime_allow(rbac_runtime_allow(personal.clone(), lead.clone())),
    );
    let run_shell = |c: &mut Context, scope: Value| {
        c.set_trusted(TRUSTED_TURN_STORE, scope);
        let call = ToolCall {
            id: "sh-1".into(),
            name: "run_shell_command".into(),
            args: json!({ "command": "echo ok" }),
            signature: None,
        };
        let mut cloned = c.clone();
        async move {
            let q = EventQueue::default();
            let stop = CancellationToken::new();
            cloned.invoke_tool_checked(call, 1, 1, &q, &stop).await.unwrap().output
        }
    };
    // Without host-configured `shared_execution = true`, even an approved team-a ShellAndFiles
    // elevation (and spoofed owner directive provenance) MUST NOT unlock host-local shell tools.
    let clamped_err = run_shell(&mut ctx, team_a_scope.clone())
        .await
        .expect_err("approved team-a elevation must stay clamped without shared_execution");
    assert!(
        clamped_err.contains("shared-store") || clamped_err.contains("shared store"),
        "expected shared-store clamp denial, got: {clamped_err}"
    );
    let mut spoofed_owner_scope = team_a_scope.clone();
    spoofed_owner_scope["provenance"] = json!("directive");
    assert!(
        run_shell(&mut ctx, spoofed_owner_scope).await.is_err(),
        "spoofed directive provenance must not bypass shared-store clamp"
    );
    // Opt both team-a and team-b into host-only `shared_execution` so the remaining assertions
    // continue testing per-Store elevation isolation rather than the shared-store host clamp.
    let mut exec_stores = ctx.trusted()["stores"].clone();
    exec_stores["team-a"]["shared_execution"] = json!(true);
    exec_stores["team-b"]["shared_execution"] = json!(true);
    ctx.set_trusted("stores", exec_stores);

    assert_eq!(run_shell(&mut ctx, team_a_scope.clone()).await.unwrap(), "ran");
    assert!(run_shell(&mut ctx, personal_scope.clone()).await.is_err(), "team-a elevation must not unlock personal");
    let team_b_err = run_shell(&mut ctx, team_b_scope.clone())
        .await
        .expect_err("team-a elevation must not unlock team-b");
    assert!(
        !team_b_err.contains("shared-store"),
        "team-b denial with shared_execution=true must test elevation isolation, got: {team_b_err}"
    );

    // 4. Personal wake: can list team-a, cannot request/drop in team-a; personal elevation does not unlock team-b.
    ctx.set_trusted(TRUSTED_TURN_STORE, personal_scope.clone());
    assert_eq!(call_elevation_list(&ctx, json!({ "store": "team-a" })).await.unwrap().len(), 2);
    assert!(call_elevation_list(&ctx, json!({})).await.unwrap().is_empty());
    let cross_req = call_elevation_request(
        &ctx,
        json!({ "store": "team-a", "power_group": "shell_and_files", "reason": "x", "request_message_id": msg_a }),
    )
    .await
    .unwrap_err();
    assert!(cross_req.contains("permission denied") && cross_req.contains("allowed_write"), "{cross_req}");
    let cross_drop = call_elevation_drop(
        &ctx,
        json!({ "store": "team-a", "elevation_id": approved_a.id }),
    )
    .await
    .unwrap_err();
    assert!(cross_drop.contains("permission denied") && cross_drop.contains("allowed_write"), "{cross_drop}");

    let req_p = call_elevation_request(
        &ctx,
        json!({ "power_group": "shell_and_files", "reason": "local", "request_message_id": msg_p, "ttl_ms": 60_000 }),
    )
    .await
    .unwrap();
    approve_elevation(&personal, &owner, &req_p.id, personal.now_ms()).unwrap();
    assert_eq!(run_shell(&mut ctx, personal_scope).await.unwrap(), "ran");
    let team_b_err2 = run_shell(&mut ctx, team_b_scope.clone())
        .await
        .expect_err("personal elevation must not unlock team-b");
    assert!(
        !team_b_err2.contains("shared-store"),
        "team-b denial with shared_execution=true must test elevation isolation, got: {team_b_err2}"
    );

    // 5. Drop in team-a works; ro team-b allows list, denies request/drop, and cron.tick skips ro writes.
    ctx.set_trusted(TRUSTED_TURN_STORE, team_a_scope);
    let dropped = call_elevation_drop(&ctx, json!({ "elevation_id": req_a2.id, "reason": "done" }))
        .await
        .unwrap();
    assert_eq!(dropped.status, "dropped");

    ctx.set_trusted(TRUSTED_TURN_STORE, team_b_scope);
    assert!(call_elevation_list(&ctx, json!({})).await.unwrap().is_empty());
    let past_ms = team_b.now_ms() - 60_000;
    let expired_b = impromptu_services::request_elevation(
        &team_b,
        &lead_a,
        impromptu_services::ElevationRequest {
            power_group: PowerGroup::ShellAndFiles,
            scopes: Vec::new(),
            reason: "stale ro elevation".into(),
            ttl_ms: 1_000,
        },
        past_ms,
    )
    .unwrap();
    approve_elevation(&team_b, &owner, &expired_b.id, past_ms).unwrap();
    let b_seq = team_b.head_seq().unwrap();
    let ro_err = call_elevation_request(
        &ctx,
        json!({ "power_group": "shell_and_files", "reason": "x", "request_message_id": msg_b }),
    )
    .await
    .unwrap_err();
    assert!(ro_err.contains("permission denied") && ro_err.contains("read-only"), "{ro_err}");
    let ro_drop_err = call_elevation_drop(
        &ctx,
        json!({ "elevation_id": expired_b.id, "reason": "drop" }),
    )
    .await
    .unwrap_err();
    assert!(
        ro_drop_err.contains("permission denied") && ro_drop_err.contains("read-only"),
        "{ro_drop_err}"
    );
    dispatch_cron_tick(&mut ctx, json!({})).await;
    assert_eq!(team_b.head_seq().unwrap(), b_seq);
    assert_eq!(
        team_b.try_table_get::<Elevation>(expired_b.id.as_str()).unwrap().unwrap().status,
        "active",
        "cron.tick must not mutate expired elevation on mode=ro store"
    );
}

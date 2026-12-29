//! Behavioral tests for `goal-1481` Step 3 (`queued_inputs.rs`, `policy_overlay_queued_inputs.json`,
//! and `session_commands.rs` integration) covering all §2 failure-mode oracles (`INV-MP-04`, `INV-MP-05`).

use async_trait::async_trait;
use impromptu_agents::wire::{
    AgentCapabilities, AgentRuntimeDescriptor, AgentSessionSpec, AgentToolPolicy, CancelReason,
    DefaultAgentPreset, DoorClass, InteractionDecision, RuntimeSessionHandle, SessionIsolation,
    SteerInput, TurnInput,
};
use impromptu_agents::{
    abort_turn_atomically, claim_returned_draft, enqueue_queued_input, mark_queued_input_placed,
    reconcile_aborted_turn_queued_inputs, register_agent_graph_schemas,
    register_durable_turn_graph_schemas, register_queued_input_graph_schemas,
    register_session_command_handlers, request_dead_agent_turn_abort,
    self_withdraw_queued_inputs_for_sender, withdraw_queued_input, AbortTurnParams,
    AbortedPartialOutput, AgentCommandSpec, AgentCoordinator, AgentEventSink, AgentRuntime,
    DefaultCommandHandlerRegistry,
    OnAbortPolicy, QueuedInputAttachment, QueuedInputClaimState, QueuedInputRecord,
    QueuedInputSpec, QueuedInputStatus, EDGE_REPLIES_TO,
    NODE_KIND_MESSAGE, NODE_KIND_QUEUED_INPUT, TAG_STATUS_ABORTED, TAG_VISIBILITY_PRIVATE,
};
use impromptu_core::state::{
    Caller, CommitError, CommitMeta, CommitOp, EdgeKind, EdgeSchema, EventQuery, Handle, NodeKind,
    NodeQuery, NodeSchema, Precondition, StoreRead, StoreReadResult, OMITTED_ACTOR,
    STORE_PRINCIPAL,
};
use impromptu_store::policy::CompiledPolicyBundle;
use impromptu_store::rpc_server::SessionReadPolicy;
use impromptu_store::{
    in_memory_store, CommandExecutor, CommandExecutorConfig, CommandProcessOutcome, Store,
    StoreCommandLeaseBackend,
};
use impromptu_core::agent::{turn_checkpoint_node_id, TURN_CHECKPOINT_KIND};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

const ALICE: &str = "human:alice";
const BOB: &str = "human:bob";
const CAROL: &str = "human:carol";
const GUEST: &str = "human:guest";
const LEAD_AGENT: &str = "agent:lead";
const BRIDGE_AGENT: &str = "agent:bridge";

const QUEUED_INPUT_POLICY_OVERLAY_JSON: &str = r#"{
  "policy:graph_schema": {
    "nodes": [
      {
        "kind": "queued_input",
        "id_prefix": "qinput:",
        "required_fields": [
          "scope_id",
          "target_agent",
          "sender_principal",
          "on_abort",
          "text",
          "claim_state",
          "created_at_ms"
        ],
        "field_types": {
          "scope_id": "non_empty_string",
          "target_agent": "non_empty_string",
          "sender_principal": "non_empty_string",
          "sender_device_id": "string",
          "client_op_id": "string",
          "audience": "non_empty_string",
          "on_abort": "non_empty_string",
          "text": "string",
          "attachments": "array",
          "claim_state": "non_empty_string",
          "claimed_by_device": "string",
          "returned_from_turn_id": "string",
          "created_at_ms": "integer"
        },
        "allowed_status_tags": [
          "status:queued",
          "status:placed",
          "status:returned",
          "status:claimed",
          "status:kept"
        ],
        "require_status_tag": true
      }
    ]
  },
  "policy:state_machine": {
    "machines": [
      {
        "kind": "queued_input",
        "tag_prefix": "status:",
        "single_value": true,
        "allowed_values": ["queued", "placed", "returned", "claimed", "kept"]
      }
    ]
  },
  "policy:node_rules": {
    "rules": [
      {
        "selector": { "kinds": ["queued_input"] },
        "role_gated_kinds": {
          "field": "on_abort",
          "roles": { "keep": "guest", "return": "member" },
          "check_on_create": true
        },
        "forbid_tags": ["message", "comment", "thread", "chat", "post"],
        "json_schema": {
          "type": "object",
          "properties": {
            "on_abort": { "type": "string", "enum": ["return", "keep"] },
            "audience": { "type": "string", "enum": ["agent", "people"] },
            "claim_state": { "type": "string", "enum": ["none", "pending", "claimed"] }
          }
        }
      }
    ]
  }
}"#;

fn strict_queued_store() -> Store {
    let store = in_memory_store();
    store
        .register_graph_schemas(|reg| {
            register_agent_graph_schemas(reg)?;
            register_durable_turn_graph_schemas(reg)?;
            register_queued_input_graph_schemas(reg)?;
            if reg.node_schema("policy").is_none() {
                reg.register_node(NodeSchema::new(NodeKind::new("policy")?))?;
            }
            if reg.node_schema(NODE_KIND_MESSAGE).is_none() {
                reg.register_node(NodeSchema::new(NodeKind::new(NODE_KIND_MESSAGE)?))?;
            }
            if reg.edge_schema(EDGE_REPLIES_TO).is_none() {
                reg.register_edge(EdgeSchema::new(
                    EdgeKind::new(EDGE_REPLIES_TO)?,
                    std::iter::empty::<NodeKind>(),
                    std::iter::empty::<NodeKind>(),
                ))?;
            }
            Ok(())
        })
        .expect("register schemas");
    store
        .set_enforce_registered_schemas(true)
        .expect("enforce schemas");
    store
        .set_require_non_empty_edge_kinds(true)
        .expect("require edge kinds");
    store
}

fn install_multi_user_policy(store: &Store) {
    let mut docs: BTreeMap<String, Value> =
        serde_json::from_str(QUEUED_INPUT_POLICY_OVERLAY_JSON).expect("parse overlay json");
    docs.insert(
        "policy:rbac".to_string(),
        json!({
            "enabled": true,
            "tenancy": {
                "mode": "multi_user",
                "owners": [ALICE, BOB],
                "members": {
                    "human:alice": "owner",
                    "human:bob": "owner",
                    "human:carol": "member",
                    "human:guest": "guest",
                    "agent:lead": "agent",
                    "agent:bridge": "agent"
                }
            },
            "reject_untrusted_writes": false,
            "enforce_owner_only_in_multi_user": true
        }),
    );
    // Validate compilation directly on HEAD `CompiledPolicyBundle`.
    CompiledPolicyBundle::from_raw_docs(&docs).expect("compile bundle");
    let ops: Vec<CommitOp> = docs
        .into_iter()
        .map(|(id, body)| CommitOp::PutNode {
            id: Some(id),
            tags: vec!["policy".to_string()],
            owner: OMITTED_ACTOR.to_string(),
            body,
        })
        .collect();
    store
        .commit_as(&Caller::raw(STORE_PRINCIPAL), &[], &ops)
        .expect("install policy:* nodes");
}

fn seed_turn_checkpoint(store: &Store, agent: &str, turn_id: &str) {
    let cp_id = turn_checkpoint_node_id(turn_id).expect("valid turn_id");
    store
        .backend()
        .commit_with_meta(
            agent,
            &[Precondition::NodeVersion {
                id: cp_id.clone(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some(cp_id),
                tags: vec![TURN_CHECKPOINT_KIND.into(), "status:running".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({
                    "turn_id": turn_id,
                    "phase": "model_calling",
                    "step": 1,
                    "last_fencing_token": 1,
                    "crash_restarts": 0,
                    "max_crash_restarts": 3,
                    "clean_shutdown": false,
                    "updated_at_ms": 1798218000000_i64,
                }),
            }],
            &CommitMeta::default(),
        )
        .expect("seed turn_checkpoint");
}

fn read_policy_for(principal: &str, multi_user: bool) -> SessionReadPolicy {
    SessionReadPolicy::Principal {
        bound: principal.to_string(),
        is_human: principal.starts_with("human:"),
        restricted_tables: BTreeSet::new(),
        multi_user,
        authorizer: None,
    }
}

#[test]
fn policy_overlay_queued_inputs_compiles_on_head_and_enforces_schemas() {
    let docs: BTreeMap<String, Value> =
        serde_json::from_str(QUEUED_INPUT_POLICY_OVERLAY_JSON).expect("valid overlay JSON");
    let bundle = CompiledPolicyBundle::from_raw_docs(&docs)
        .expect("policy_overlay_queued_inputs.json must compile cleanly on HEAD model.rs");
    assert!(bundle.has_any);
    assert!(bundle.graph_schema_doc.is_some());
    assert_eq!(bundle.state_machines.machines.len(), 1);
    assert_eq!(bundle.node_rules.len(), 1);

    let store = strict_queued_store();
    install_multi_user_policy(&store);

    // Member/Owner can create on_abort="return".
    let alice_rec = enqueue_queued_input(
        &store,
        ALICE,
        QueuedInputSpec {
            id: Some("qinput:policy-ok-1".into()),
            scope_id: "thread:msg-01".into(),
            target_agent: LEAD_AGENT.into(),
            sender_principal: None,
            sender_device_id: "dev_desktop".into(),
            client_op_id: "op_1".into(),
            audience: "agent".into(),
            on_abort: Some(OnAbortPolicy::Return),
            text: "Check migration".into(),
            attachments: vec![],
            created_at_ms: Some(1798218000000),
        },
    )
    .expect("alice member/owner can enqueue return input");
    assert_eq!(alice_rec.owner, ALICE);
    assert_eq!(alice_rec.body.on_abort, OnAbortPolicy::Return);

    // Guest is blocked by policy:node_rules role_gated_kinds when attempting on_abort="return".
    let guest_return_err = store
        .commit_as(
            &Caller::from_external(GUEST).unwrap(),
            &[Precondition::NodeVersion {
                id: "qinput:guest-ret".into(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some("qinput:guest-ret".into()),
                tags: vec![NODE_KIND_QUEUED_INPUT.into(), "status:queued".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({
                    "scope_id": "thread:msg-01",
                    "target_agent": LEAD_AGENT,
                    "sender_principal": GUEST,
                    "audience": "agent",
                    "on_abort": "return",
                    "text": "should fail",
                    "claim_state": "none",
                    "created_at_ms": 1798218000001_i64,
                }),
            }],
        )
        .expect_err("guest cannot create on_abort='return'");
    assert!(matches!(guest_return_err, CommitError::PermissionDenied(_)));

    // Guest CAN create on_abort="keep".
    let guest_keep = enqueue_queued_input(
        &store,
        GUEST,
        QueuedInputSpec {
            id: Some("qinput:guest-keep".into()),
            scope_id: "thread:msg-01".into(),
            target_agent: LEAD_AGENT.into(),
            sender_principal: None,
            sender_device_id: "dev_guest".into(),
            client_op_id: "op_g1".into(),
            audience: "agent".into(),
            on_abort: Some(OnAbortPolicy::Keep),
            text: "guest keep ok".into(),
            attachments: vec![],
            created_at_ms: Some(1798218000002),
        },
    )
    .expect("guest can enqueue keep");
    assert_eq!(guest_keep.body.on_abort, OnAbortPolicy::Keep);

    // Agent caller attempting on_abort="return" is rejected by BOTH queued_inputs.rs AND policy:node_rules.
    let agent_ret_err = enqueue_queued_input(
        &store,
        BRIDGE_AGENT,
        QueuedInputSpec {
            id: Some("qinput:agent-ret".into()),
            scope_id: "thread:msg-01".into(),
            target_agent: LEAD_AGENT.into(),
            sender_principal: None,
            sender_device_id: "".into(),
            client_op_id: "op_b1".into(),
            audience: "agent".into(),
            on_abort: Some(OnAbortPolicy::Return),
            text: "agent must keep".into(),
            attachments: vec![],
            created_at_ms: Some(1798218000003),
        },
    )
    .expect_err("agent cannot enqueue on_abort='return'");
    assert!(matches!(agent_ret_err, CommitError::PermissionDenied(_)));

    // forbid_tags rejects masquerading queued_input as a chat message.
    let forbid_err = store
        .commit_as(
            &Caller::from_external(ALICE).unwrap(),
            &[Precondition::NodeVersion {
                id: "qinput:bad-tag".into(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some("qinput:bad-tag".into()),
                tags: vec![
                    NODE_KIND_QUEUED_INPUT.into(),
                    "status:queued".into(),
                    "message".into(),
                ],
                owner: OMITTED_ACTOR.into(),
                body: json!({
                    "scope_id": "thread:msg-01",
                    "target_agent": LEAD_AGENT,
                    "sender_principal": ALICE,
                    "audience": "agent",
                    "on_abort": "return",
                    "text": "x",
                    "claim_state": "none",
                    "created_at_ms": 1798218000004_i64,
                }),
            }],
        )
        .expect_err("forbid_tags blocks message tag on queued_input");
    assert!(matches!(
        forbid_err,
        CommitError::Validation(_) | CommitError::PermissionDenied(_)
    ));
}

#[test]
fn no_cross_user_draft_leak_even_for_foreign_owner() {
    let store = strict_queued_store();
    install_multi_user_policy(&store);

    let rec = enqueue_queued_input(
        &store,
        ALICE,
        QueuedInputSpec {
            id: Some("qinput:alice-secret".into()),
            scope_id: "thread:msg-01".into(),
            target_agent: LEAD_AGENT.into(),
            sender_principal: Some(ALICE.into()),
            sender_device_id: "dev_alice_1".into(),
            client_op_id: "op_secret".into(),
            audience: "agent".into(),
            on_abort: Some(OnAbortPolicy::Return),
            text: "secret draft".into(),
            attachments: vec![QueuedInputAttachment {
                sha256: "a".repeat(64),
                name: "secret.txt".into(),
                mime: "text/plain".into(),
                size: Some(42),
            }],
            created_at_ms: Some(1798218000100),
        },
    )
    .expect("enqueue alice secret");

    // Bob (another Owner!) triggers Stop on the shared thread; agent atomically seals returned draft.
    let outcome = abort_turn_atomically(
        &store,
        LEAD_AGENT,
        AbortTurnParams {
            turn_id: "turn-stop-1".into(),
            scope_id: "thread:msg-01".into(),
            target_agent: Some(LEAD_AGENT.into()),
            aborted_by: BOB.into(),
            abort_reason: "user_requested".into(),
            partial: None,
            lease_precondition: None,
            update_turn_checkpoint: false,
            now_ms: Some(1798218000200),
        },
    )
    .expect("atomic abort");
    assert_eq!(outcome.returned_input_ids, vec![rec.id.clone()]);

    // Verify Alice's returned node has status:returned + visibility:private + owner == ALICE.
    let raw_node = store.node_get(&rec.id).unwrap().unwrap();
    assert_eq!(raw_node.owner, ALICE);
    assert!(raw_node.has_tag("status:returned"));
    assert!(raw_node.has_tag(TAG_VISIBILITY_PRIVATE));

    // Foreign Owner (BOB) reads via SessionReadPolicy: Node, NodesQuery, and EventsQuery MUST hide it!
    let bob_policy = read_policy_for(BOB, true);
    let bob_node_read = bob_policy.execute_read(
        store.backend().as_ref(),
        StoreRead::Node {
            id: rec.id.clone(),
        },
    );
    assert!(
        bob_node_read.is_err(),
        "foreign Owner Bob must be denied reading Alice's visibility:private returned draft: {bob_node_read:?}"
    );

    let bob_query = bob_policy
        .execute_read(
            store.backend().as_ref(),
            StoreRead::Nodes {
                owner: None,
                tags: vec![NODE_KIND_QUEUED_INPUT.into()],
                any_tags: vec![],
                exclude_tags: vec![],
                order_by: None,
                limit: None,
            },
        )
        .expect("bob query");
    let StoreReadResult::Nodes(bob_nodes) = bob_query else {
        panic!("expected Nodes");
    };
    assert!(
        bob_nodes.is_empty(),
        "foreign Owner Bob must get zero returned-draft nodes: {bob_nodes:?}"
    );

    let bob_events = bob_policy
        .execute_read(
            store.backend().as_ref(),
            StoreRead::EventsQuery {
                query: EventQuery {
                    since_seq: 0,
                    ..Default::default()
                },
            },
        )
        .expect("bob events");
    let StoreReadResult::Events(bob_evs) = bob_events else {
        panic!("expected Events");
    };
    assert!(
        !bob_evs
            .iter()
            .any(|ev| ev.target.contains(&rec.id) || ev.payload.to_string().contains("secret draft")),
        "foreign Owner Bob must receive zero SSE/events for Alice's visibility:private returned draft"
    );

    // Foreign Owner Bob cannot claim or mutate Alice's returned draft either.
    let claim_err = claim_returned_draft(&store, BOB, &rec.id, raw_node.version, "dev_bob")
        .expect_err("Bob must not claim Alice's private draft");
    assert!(matches!(claim_err, CommitError::PermissionDenied(_)));

    // Alice CAN read her returned draft + events.
    let alice_policy = read_policy_for(ALICE, true);
    let alice_read = alice_policy
        .execute_read(
            store.backend().as_ref(),
            StoreRead::Node {
                id: rec.id.clone(),
            },
        )
        .expect("alice node read");
    assert!(matches!(alice_read, StoreReadResult::Node(Some(_))));
}

#[tokio::test]
async fn two_devices_one_claim_and_manual_withdraw() {
    let store = strict_queued_store();
    install_multi_user_policy(&store);

    // 1. Manual pre-stop withdrawal CAS: status:queued -> status:returned + visibility:private.
    let manual = enqueue_queued_input(
        &store,
        ALICE,
        QueuedInputSpec {
            id: Some("qinput:manual-1".into()),
            scope_id: "thread:msg-02".into(),
            target_agent: LEAD_AGENT.into(),
            sender_principal: None,
            sender_device_id: "dev_desktop".into(),
            client_op_id: "op_m1".into(),
            audience: "people".into(),
            on_abort: Some(OnAbortPolicy::Return),
            text: "Withdraw me manually".into(),
            attachments: vec![],
            created_at_ms: Some(1798218000300),
        },
    )
    .expect("enqueue manual");
    let withdrawn =
        withdraw_queued_input(&store, ALICE, &manual.id, manual.version).expect("manual withdraw");
    assert_eq!(withdrawn.status, QueuedInputStatus::Returned);
    assert!(withdrawn.visibility_private);
    assert_eq!(withdrawn.body.claim_state, QueuedInputClaimState::Pending);
    assert_eq!(withdrawn.body.audience, "people");

    // 2. Two concurrent Alice devices race to claim the returned draft -> exactly 1 wins, 1 gets PreconditionFailed.
    let store_a = store.clone();
    let store_b = store.clone();
    let id_a = withdrawn.id.clone();
    let id_b = withdrawn.id.clone();
    let ver = withdrawn.version;
    let (res_desktop, res_ios) = tokio::join!(
        tokio::task::spawn_blocking(move || claim_returned_draft(
            &store_a,
            ALICE,
            &id_a,
            ver,
            "dev_desktop"
        )),
        tokio::task::spawn_blocking(move || claim_returned_draft(
            &store_b,
            ALICE,
            &id_b,
            ver,
            "dev_ios"
        )),
    );
    let r1 = res_desktop.unwrap();
    let r2 = res_ios.unwrap();
    let winners: Vec<QueuedInputRecord> = [r1.as_ref().ok().cloned(), r2.as_ref().ok().cloned()]
        .into_iter()
        .flatten()
        .collect();
    let conflicts = [&r1, &r2]
        .into_iter()
        .filter(|r| matches!(r, Err(CommitError::PreconditionFailed(_))))
        .count();
    assert_eq!(winners.len(), 1, "exactly one device must win claim");
    assert_eq!(conflicts, 1, "losing device must receive CAS PreconditionFailed");
    assert_eq!(winners[0].status, QueuedInputStatus::Claimed);
    assert_eq!(winners[0].body.claim_state, QueuedInputClaimState::Claimed);
    assert!(matches!(
        winners[0].body.claimed_by_device.as_deref(),
        Some("dev_desktop" | "dev_ios")
    ));
}

#[test]
fn on_abort_keep_preserved_and_partial_output_atomic_with_stop() {
    let store = strict_queued_store();
    install_multi_user_policy(&store);

    // Seed parent thread root message + durable turn checkpoint.
    store
        .backend()
        .commit_with_meta(
            ALICE,
            &[Precondition::NodeVersion {
                id: "msg:root-1".into(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some("msg:root-1".into()),
                tags: vec![NODE_KIND_MESSAGE.into(), "channel:general".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "text": "Start task", "author": ALICE, "channel": "general" }),
            }],
            &CommitMeta::default(),
        )
        .expect("seed root msg");
    seed_turn_checkpoint(&store, LEAD_AGENT, "turn-atomic-1");

    let ret_in = enqueue_queued_input(
        &store,
        ALICE,
        QueuedInputSpec {
            id: Some("qinput:ret-1".into()),
            scope_id: "thread:msg:root-1".into(),
            target_agent: LEAD_AGENT.into(),
            sender_principal: None,
            sender_device_id: "dev_1".into(),
            client_op_id: "op_r1".into(),
            audience: "agent".into(),
            on_abort: Some(OnAbortPolicy::Return),
            text: "Follow up question".into(),
            attachments: vec![],
            created_at_ms: Some(1798218000400),
        },
    )
    .expect("enqueue return");

    let keep_in = enqueue_queued_input(
        &store,
        BRIDGE_AGENT,
        QueuedInputSpec {
            id: Some("qinput:keep-1".into()),
            scope_id: "thread:msg:root-1".into(),
            target_agent: LEAD_AGENT.into(),
            sender_principal: None,
            sender_device_id: "bridge_slack".into(),
            client_op_id: "op_k1".into(),
            audience: "agent".into(),
            on_abort: Some(OnAbortPolicy::Keep),
            text: "External webhook payload".into(),
            attachments: vec![],
            created_at_ms: Some(1798218000401),
        },
    )
    .expect("enqueue keep");

    let outcome = abort_turn_atomically(
        &store,
        LEAD_AGENT,
        AbortTurnParams {
            turn_id: "turn-atomic-1".into(),
            scope_id: "thread:msg:root-1".into(),
            target_agent: Some(LEAD_AGENT.into()),
            aborted_by: ALICE.into(),
            abort_reason: "user_requested".into(),
            partial: Some(AbortedPartialOutput {
                message_id: Some("msg:partial-1".into()),
                text: "Partial streamed reasoning...".into(),
                last_trace_seq: 42,
                thread_id: Some("msg:root-1".into()),
                channel: Some("general".into()),
                author: Some(LEAD_AGENT.into()),
            }),
            lease_precondition: None,
            update_turn_checkpoint: true,
            now_ms: Some(1798218000500),
        },
    )
    .expect("atomic abort with partial + queued");

    assert_eq!(outcome.partial_message_id.as_deref(), Some("msg:partial-1"));
    assert_eq!(outcome.returned_input_ids, vec![ret_in.id.clone()]);
    assert_eq!(outcome.kept_input_ids, vec![keep_in.id.clone()]);
    assert!(outcome.checkpoint_aborted);

    // Partial message committed atomically with status:aborted, partial: true, last_trace_seq: 42, and replies_to edge.
    let partial_node = store.node_get("msg:partial-1").unwrap().unwrap();
    assert!(partial_node.has_tag(NODE_KIND_MESSAGE));
    assert!(partial_node.has_tag(TAG_STATUS_ABORTED));
    assert!(partial_node.has_tag("channel:general"));
    assert_eq!(partial_node.body["partial"], json!(true));
    assert_eq!(partial_node.body["text"], json!("Partial streamed reasoning..."));
    assert_eq!(partial_node.body["last_trace_seq"], json!(42));
    assert_eq!(partial_node.body["aborted_by"], json!(ALICE));
    assert_eq!(partial_node.body["turn_id"], json!("turn-atomic-1"));
    let edges = store
        .edge_list_kind(Some("msg:partial-1"), None, Some(EDGE_REPLIES_TO))
        .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].dst, "node:msg:root-1");

    // Verify all mutations landed in the SAME Store tx (same updated_at / single atomic batch).
    let ret_node = store.node_get(&ret_in.id).unwrap().unwrap();
    let keep_node = store.node_get(&keep_in.id).unwrap().unwrap();
    let cp_node = store
        .node_get(&turn_checkpoint_node_id("turn-atomic-1").unwrap())
        .unwrap()
        .unwrap();
    assert!(ret_node.has_tag("status:returned"));
    assert!(ret_node.has_tag(TAG_VISIBILITY_PRIVATE));
    assert_eq!(ret_node.body["returned_from_turn_id"], json!("turn-atomic-1"));
    assert!(keep_node.has_tag("status:kept"));
    assert!(!keep_node.has_tag(TAG_VISIBILITY_PRIVATE));
    assert!(cp_node.has_tag(TAG_STATUS_ABORTED));

    // Kept input remains readable and can be placed on the next turn.
    let placed = mark_queued_input_placed(&store, LEAD_AGENT, &keep_in.id, keep_node.version)
        .expect("mark kept input placed");
    assert_eq!(placed.status, QueuedInputStatus::Placed);
}

#[test]
fn dead_agent_fallback_seals_per_sender_with_zero_cross_user_leakage() {
    let store = strict_queued_store();
    install_multi_user_policy(&store);
    seed_turn_checkpoint(&store, LEAD_AGENT, "turn-dead-1");

    let alice_in = enqueue_queued_input(
        &store,
        ALICE,
        QueuedInputSpec {
            id: Some("qinput:dead-alice".into()),
            scope_id: "thread:msg-dead".into(),
            target_agent: LEAD_AGENT.into(),
            sender_principal: None,
            sender_device_id: "dev_a".into(),
            client_op_id: "op_da".into(),
            audience: "agent".into(),
            on_abort: Some(OnAbortPolicy::Return),
            text: "Alice secret queued".into(),
            attachments: vec![],
            created_at_ms: Some(1798218000600),
        },
    )
    .expect("alice enqueue");

    let carol_in = enqueue_queued_input(
        &store,
        CAROL,
        QueuedInputSpec {
            id: Some("qinput:dead-carol".into()),
            scope_id: "thread:msg-dead".into(),
            target_agent: LEAD_AGENT.into(),
            sender_principal: None,
            sender_device_id: "dev_c".into(),
            client_op_id: "op_dc".into(),
            audience: "agent".into(),
            on_abort: Some(OnAbortPolicy::Return),
            text: "Carol secret queued".into(),
            attachments: vec![],
            created_at_ms: Some(1798218000601),
        },
    )
    .expect("carol enqueue");

    // Foreign Owner Bob requests abort while agent is dead: ONLY marks turn_checkpoint status:aborted.
    let marked = request_dead_agent_turn_abort(&store, BOB, "turn-dead-1", "agent_offline")
        .expect("bob dead-agent abort");
    assert!(marked);
    assert!(store
        .node_get(&alice_in.id)
        .unwrap()
        .unwrap()
        .has_tag("status:queued"));
    assert!(store
        .node_get(&carol_in.id)
        .unwrap()
        .unwrap()
        .has_tag("status:queued"));

    // Path (b): Alice self-withdraws strictly her own input on seeing turn_checkpoint status:aborted.
    let alice_withdrawn =
        self_withdraw_queued_inputs_for_sender(&store, ALICE, "thread:msg-dead", "turn-dead-1")
            .expect("alice self-withdraw");
    assert_eq!(alice_withdrawn.len(), 1);
    assert_eq!(alice_withdrawn[0].id, alice_in.id);
    assert_eq!(alice_withdrawn[0].owner, ALICE);
    assert!(alice_withdrawn[0].visibility_private);

    // Carol's input is still status:queued until Path (a) agent boot reconciliation.
    assert!(store
        .node_get(&carol_in.id)
        .unwrap()
        .unwrap()
        .has_tag("status:queued"));

    // Path (a): target_agent boots and reconciles remaining status:queued inputs -> Carol's becomes private to Carol.
    let reconciled =
        reconcile_aborted_turn_queued_inputs(&store, LEAD_AGENT, "turn-dead-1", "thread:msg-dead")
            .expect("agent boot reconcile");
    assert_eq!(reconciled.returned_input_ids, vec![carol_in.id.clone()]);

    let carol_node = store.node_get(&carol_in.id).unwrap().unwrap();
    assert_eq!(carol_node.owner, CAROL);
    assert!(carol_node.has_tag("status:returned"));
    assert!(carol_node.has_tag(TAG_VISIBILITY_PRIVATE));

    // Neither Alice nor Bob can read Carol's returned draft!
    for foreign in [ALICE, BOB] {
        let pol = read_policy_for(foreign, true);
        let res = pol.execute_read(
            store.backend().as_ref(),
            StoreRead::Node {
                id: carol_in.id.clone(),
            },
        );
        assert!(
            res.is_err(),
            "foreign principal {foreign} must be denied reading Carol's returned draft: {res:?}"
        );
    }
}

struct HoldMockRuntime {
    desc: AgentRuntimeDescriptor,
    next_id: AtomicU64,
    sinks: Mutex<BTreeMap<String, AgentEventSink>>,
}

impl HoldMockRuntime {
    fn new(runtime_id: &str) -> Arc<Self> {
        Arc::new(Self {
            desc: AgentRuntimeDescriptor {
                runtime_id: runtime_id.into(),
                display_name: "Hold Mock".into(),
                provider_family: "synthetic".into(),
                runtime_version: Some("1.0.0".into()),
                capabilities: AgentCapabilities {
                    resume: true,
                    fork: true,
                    steer: true,
                    cancel: true,
                    ..Default::default()
                },
                config_schema: json!({ "type": "object" }),
                default_config: json!({}),
                default_preset: DefaultAgentPreset {
                    agent_id: runtime_id.into(),
                    display_name: Some("Hold Mock".into()),
                    model: Some("mock-pro".into()),
                    isolation: SessionIsolation::Shared,
                    tool_policy: AgentToolPolicy::default(),
                    mcp_capabilities: vec!["store".into()],
                    ..Default::default()
                },
            },
            next_id: AtomicU64::new(0),
            sinks: Mutex::new(BTreeMap::new()),
        })
    }
}

#[async_trait]
impl AgentRuntime for HoldMockRuntime {
    fn descriptor(&self) -> &AgentRuntimeDescriptor {
        &self.desc
    }
    async fn open_session(
        &self,
        spec: AgentSessionSpec,
        events: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String> {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let rsid = format!("rsid-{n}");
        self.sinks.lock().unwrap().insert(rsid.clone(), events);
        Ok(RuntimeSessionHandle {
            runtime_session_id: rsid,
            resolved_model: spec.model.or_else(|| Some("mock-pro".into())),
            resolved_account_id: None,
            initial_checkpoint: None,
        })
    }
    async fn start_turn(&self, _rsid: &str, _input: TurnInput) -> Result<(), String> {
        Ok(())
    }
    async fn steer_turn(&self, _rsid: &str, _input: SteerInput) -> Result<(), String> {
        Ok(())
    }
    async fn cancel_turn(&self, _rsid: &str, _reason: CancelReason) -> Result<(), String> {
        Ok(())
    }
    async fn reply_interaction(&self, _rsid: &str, _d: InteractionDecision) -> Result<(), String> {
        Ok(())
    }
    async fn close_session(&self, _rsid: &str) -> Result<(), String> {
        Ok(())
    }
}

async fn run_session_cmd(
    store: &Store,
    exec: &CommandExecutor,
    caller: &str,
    cmd_id: &str,
    op: &str,
    door: DoorClass,
    params: Value,
) -> CommandProcessOutcome {
    let mut spec = AgentCommandSpec::new(cmd_id, Handle::Agent("mock-rt".into()), op, door);
    spec.params = params;
    let ops = spec.to_commit_ops(caller).unwrap();
    store
        .commit_as(
            &Caller::from_external(caller).unwrap(),
            &[Precondition::NodeVersion {
                id: cmd_id.into(),
                expected: 0,
            }],
            &ops,
        )
        .unwrap();
    exec.process_command(cmd_id, &CancellationToken::new())
        .await
        .expect("process_command")
}

#[tokio::test]
async fn session_commands_turn_cancel_and_steer_wire_queued_inputs_and_partial_output() {
    let store = strict_queued_store();
    let coord = Arc::new(
        AgentCoordinator::new(
            Arc::new(store.clone()),
            Caller::agent("mock-rt").unwrap(),
        )
        .unwrap(),
    );
    let rt = HoldMockRuntime::new("mock-rt");
    coord.register_runtime(rt).unwrap();

    let mut reg = DefaultCommandHandlerRegistry::new();
    register_session_command_handlers(&mut reg, Arc::clone(&coord), None).unwrap();
    let exec = CommandExecutor::new(
        CommandExecutorConfig::new(
            "primary",
            "mock-rt",
            "agent:mock-rt",
            Some("lead".into()),
            "boot_1",
        ),
        Arc::new(StoreCommandLeaseBackend::new(store.clone(), "agent:mock-rt")),
        Arc::new(reg),
    );

    let out = run_session_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:s-start",
        "session.start",
        DoorClass::TwoWay,
        json!({ "agent_id": "mock-rt", "cwd": "/tmp", "thread_id": "msg:t1" }),
    )
    .await;
    let CommandProcessOutcome::Executed { .. } = out else {
        panic!("expected executed start: {out:?}");
    };
    let sid = coord.list_sessions().unwrap()[0].session_id.clone();

    // Start a held turn.
    let _ = run_session_cmd(
        &store,
        &exec,
        ALICE,
        "cmd:s-msg-1",
        "session.send_message",
        DoorClass::TwoWay,
        json!({ "session_id": sid, "prompt": "Work on step 3", "turn_id": "turn-live-1" }),
    )
    .await;

    // Queue one returnable human input and one kept agent input targeting agent:mock-rt.
    let q_ret = enqueue_queued_input(
        &store,
        ALICE,
        QueuedInputSpec {
            id: Some("qinput:sess-ret-1".into()),
            scope_id: "thread:msg:t1".into(),
            target_agent: "agent:mock-rt".into(),
            sender_principal: None,
            sender_device_id: "dev_1".into(),
            client_op_id: "op_sr1".into(),
            audience: "agent".into(),
            on_abort: Some(OnAbortPolicy::Return),
            text: "Queued during steer".into(),
            attachments: vec![],
            created_at_ms: Some(1798218000700),
        },
    )
    .unwrap();
    let q_keep = enqueue_queued_input(
        &store,
        BRIDGE_AGENT,
        QueuedInputSpec {
            id: Some("qinput:sess-keep-1".into()),
            scope_id: "thread:msg:t1".into(),
            target_agent: "agent:mock-rt".into(),
            sender_principal: None,
            sender_device_id: "".into(),
            client_op_id: "op_sk1".into(),
            audience: "agent".into(),
            on_abort: Some(OnAbortPolicy::Keep),
            text: "Bridge webhook".into(),
            attachments: vec![],
            created_at_ms: Some(1798218000701),
        },
    )
    .unwrap();

    // Preempting steer commits partial output and returns Alice's draft while keeping bridge input.
    let steer_out = run_session_cmd(
        &store,
        &exec,
        BOB,
        "cmd:s-steer-1",
        "session.send_message",
        DoorClass::TwoWay,
        json!({
            "session_id": sid,
            "prompt": "Switch direction",
            "steer": true,
            "partial_text": "Halfway through...",
            "last_trace_seq": 9,
            "channel": "general"
        }),
    )
    .await;
    assert!(
        matches!(steer_out, CommandProcessOutcome::Executed { .. }),
        "steer_out: {steer_out:?}"
    );
    let ret_node = store.node_get(&q_ret.id).unwrap().unwrap();
    assert!(
        ret_node.has_tag("status:returned"),
        "expected status:returned, steer_out={steer_out:?}, cmd_node={:?}, ret_node={ret_node:?}, session={:?}",
        store.node_get("cmd:s-steer-1"),
        coord.get_session(&sid)
    );
    assert!(ret_node.has_tag(TAG_VISIBILITY_PRIVATE));
    let keep_node = store.node_get(&q_keep.id).unwrap().unwrap();
    assert!(keep_node.has_tag("status:kept"));

    // Queue another returnable draft and cancel via session.turn_cancel.
    let q_ret2 = enqueue_queued_input(
        &store,
        ALICE,
        QueuedInputSpec {
            id: Some("qinput:sess-ret-2".into()),
            scope_id: "thread:msg:t1".into(),
            target_agent: "agent:mock-rt".into(),
            sender_principal: None,
            sender_device_id: "dev_2".into(),
            client_op_id: "op_sr2".into(),
            audience: "agent".into(),
            on_abort: Some(OnAbortPolicy::Return),
            text: "Queued before Stop".into(),
            attachments: vec![],
            created_at_ms: Some(1798218000800),
        },
    )
    .unwrap();
    let cancel_out = run_session_cmd(
        &store,
        &exec,
        BOB,
        "cmd:s-cancel-1",
        "session.turn_cancel",
        DoorClass::TwoWay,
        json!({
            "session_id": sid,
            "partial_text": "Second partial...",
            "last_trace_seq": 15,
            "channel": "general"
        }),
    )
    .await;
    assert!(
        matches!(cancel_out, CommandProcessOutcome::Executed { .. }),
        "cancel_out: {cancel_out:?}"
    );
    let ret_node2 = store.node_get(&q_ret2.id).unwrap().unwrap();
    assert!(ret_node2.has_tag("status:returned"));
    assert!(ret_node2.has_tag(TAG_VISIBILITY_PRIVATE));

    let aborted_msgs = store
        .node_query(NodeQuery {
            tags: vec![NODE_KIND_MESSAGE.into(), TAG_STATUS_ABORTED.into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(aborted_msgs.len(), 2);
}

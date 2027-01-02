//! Behavioral integration tests verifying `InboxBroker` + `AgentCoordinator` + `AcpRuntime`
//! (`agy` preset) user requests and approvals round-trip over canonical Store `decision:v1`
//! nodes validated by `InboxResponseValidator`.

use async_trait::async_trait;
use impromptu_acp::AcpRuntime;
use impromptu_agents::wire::{
    AgentRuntimeDescriptor, AgentSessionSpec, AgentToolPolicy, CancelReason, DoorClass,
    ElicitationMode, InteractionDecision, InteractionPayload, InteractionRequest,
    InteractionVerdict, QuestionOption, QuestionPrompt, RuntimeSessionHandle,
    RuntimeUsageSnapshot, TurnCompletionStatus, TurnInput,
};
use impromptu_agents::{
    register_agent_graph_schemas, AgentCoordinator, AgentEventSink, AgentProfileConfig,
    AgentRuntime, AgentsConfigSet, CreateSessionRequest, InboxBroker, InteractionContext,
    PendingInteractionInfo, PolicyEvaluation, DECISION_NODE_TAG, INBOX_KIND_DECISION_REQUEST,
    INBOX_KIND_INPUT_REQUEST, INBOX_KIND_TOOL_ACCESS_REQUEST,
};
use impromptu_core::state::{
    Caller, CommitOp, Precondition, StoreBackend, StoreBackendExt,
};
use impromptu_services::decision::{
    apply_decision_mutation, decide_decision_node, is_canonical_decision_node,
    start_decision_discussion, Decision, DecisionChoice, DecisionMutation, DecisionMutationOpts,
    DecisionStatus, StartDiscussionReq,
};
use impromptu_services::inbox::{
    register_inbox_graph_schemas, InboxResponseValidator,
};
use impromptu_store::{in_memory_store, Store};
use impromptu_swarm::{
    configure_swarm_backend, register_waiting_graph_schemas, Swarm, SWARM_MUTABLE_TAG_PREFIXES,
};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn validated_store() -> (Arc<Store>, Arc<dyn StoreBackend>) {
    let store = in_memory_store();
    store.seed_owner("human:owner").unwrap();
    configure_swarm_backend(&store);
    store
        .register_graph_schemas(register_agent_graph_schemas)
        .expect("register agent graph schemas");
    store
        .register_graph_schemas(register_inbox_graph_schemas)
        .expect("register inbox graph schemas");
    store
        .register_graph_schemas(|reg| register_waiting_graph_schemas(reg))
        .expect("register waiting graph schemas");
    store
        .update_protected_writes(|pw| {
            for p in SWARM_MUTABLE_TAG_PREFIXES {
                if !pw.mutable_tag_prefixes.iter().any(|x| x == p) {
                    pw.mutable_tag_prefixes.push((*p).to_string());
                }
                if !pw.store_mutable_tag_prefixes.iter().any(|x| x == p) {
                    pw.store_mutable_tag_prefixes.push((*p).to_string());
                }
            }
        })
        .expect("apply swarm mutable tag prefixes");
    store
        .register_commit_validator(Arc::new(InboxResponseValidator::default()))
        .expect("register InboxResponseValidator");
    store
        .install_hook_plugin(&Swarm::default())
        .expect("install Swarm waiting reconciler");
    let backend = store.as_hooked_backend();
    (Arc::new(store), backend)
}

fn write_executable(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, body).expect("write script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
    }
    path
}

fn ix_ctx(session_id: &str) -> InteractionContext {
    InteractionContext {
        session_id: session_id.into(),
        agent_id: "agy".into(),
        runtime_id: "acp".into(),
        turn_id: Some("t1".into()),
    }
}

fn add_store_wait_tags(backend: &dyn StoreBackend, node_id: &str, tags: &[&str]) {
    let cur = backend.node_get(node_id).unwrap().unwrap();
    let store_caller = Caller::store();
    backend
        .commit_as(
            &store_caller,
            &[Precondition::NodeVersion {
                id: node_id.into(),
                expected: cur.version,
            }],
            &[CommitOp::AddTags {
                id: node_id.into(),
                actor: store_caller.principal.clone(),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
            }],
        )
        .expect("add waiting tags");
}

struct AcpAdapter(Arc<AcpRuntime>);

#[async_trait]
impl AgentRuntime for AcpAdapter {
    fn descriptor(&self) -> &AgentRuntimeDescriptor {
        self.0.descriptor()
    }

    async fn open_session(
        &self,
        spec: AgentSessionSpec,
        events: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String> {
        let ev_emit = events.clone();
        let ev_disc = events;
        let sink = impromptu_acp::AgentEventSink::new(
            Arc::new(move |tid, ev| {
                let s = ev_emit.clone();
                Box::pin(async move { s.emit(tid.as_deref(), ev).await })
            }),
            Arc::new(move |reason| {
                let s = ev_disc.clone();
                Box::pin(async move { s.notify_disconnected(reason).await })
            }),
        );
        self.0.open_session(spec, sink).await
    }

    async fn start_turn(&self, rsid: &str, input: TurnInput) -> Result<(), String> {
        self.0.start_turn(rsid, input).await
    }

    async fn cancel_turn(&self, rsid: &str, reason: CancelReason) -> Result<(), String> {
        self.0.cancel_turn(rsid, reason).await
    }

    async fn reply_interaction(&self, rsid: &str, d: InteractionDecision) -> Result<(), String> {
        self.0.reply_interaction(rsid, d).await
    }

    async fn close_session(&self, rsid: &str) -> Result<(), String> {
        self.0.close_session(rsid).await
    }

    async fn usage_snapshot(&self, rsid: &str) -> Result<RuntimeUsageSnapshot, String> {
        self.0.usage_snapshot(rsid).await
    }
}

async fn wait_pending(coord: &AgentCoordinator, sid: &str) -> PendingInteractionInfo {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(item) = coord.inbox_broker().pending_for_session(sid).into_iter().next() {
            return item;
        }
        assert!(Instant::now() < deadline, "timed out waiting for pending interaction");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_decision_status(backend: &dyn StoreBackend, node_id: &str, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let n = backend.node_get(node_id).unwrap().unwrap();
        if n.body["decision_status"].as_str() == Some(want) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {node_id} decision_status={want}, got {:?}",
            n.body["decision_status"]
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_agy_runtime_decision_v1_end_to_end_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let reply_log = tmp.path().join("replies.ndjson");
    let fake_agy = write_executable(
        tmp.path(),
        "fake-agy",
        &format!(
            r#"#!/bin/sh
extract_id() {{
  printf '%s\n' "$1" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p'
}}
prompt_id=""
while IFS= read -r line; do
  [ -z "$line" ] && continue
  case "$line" in
    *'"method":"initialize"'*)
      mid=$(extract_id "$line")
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":1,"agentCapabilities":{{}}}}}}\n' "$mid"
      ;;
    *'"method":"session/new"'*)
      mid=$(extract_id "$line")
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"sessionId":"agy-s1"}}}}\n' "$mid"
      ;;
    *'"method":"session/prompt"'*)
      prompt_id=$(extract_id "$line")
      case "$line" in
        *'"perm_one_way"'*)
          printf '{{"jsonrpc":"2.0","id":9101,"method":"session/request_permission","params":{{"sessionId":"agy-s1","toolCall":{{"toolCallId":"tc-1","name":"run_shell","title":"Run deploy","kind":"execute","rawInput":{{"cmd":"make deploy"}}}},"options":[{{"optionId":"allow","name":"Allow once","kind":"allow_once"}},{{"optionId":"reject","name":"Deny","kind":"reject_once"}}]}}}}\n'
          ;;
        *'"perm_other"'*)
          printf '{{"jsonrpc":"2.0","id":9102,"method":"session/request_permission","params":{{"sessionId":"agy-s1","toolCall":{{"toolCallId":"tc-2","name":"edit_file","title":"Edit config","kind":"edit","rawInput":{{"path":"app.toml"}}}},"options":[{{"optionId":"allow","name":"Allow once","kind":"allow_once"}},{{"optionId":"allow_all","name":"Always allow","kind":"allow_always"}},{{"optionId":"reject","name":"Deny","kind":"reject_once"}}]}}}}\n'
          ;;
        *'"elicit_choice"'*)
          printf '{{"jsonrpc":"2.0","id":9103,"method":"elicitation/create","params":{{"sessionId":"agy-s1","mode":"form","message":"The agent has a question.","requestedSchema":{{"type":"object","properties":{{"q1":{{"type":"string","title":"Which database?","oneOf":[{{"const":"sqlite","title":"SQLite"}},{{"const":"postgres","title":"PostgreSQL"}}]}},"q1_other":{{"type":"string","title":"Other","description":"Optional free-form answer"}}}}}}}}}}\n'
          ;;
        *'"perm_cancel"'*)
          printf '{{"jsonrpc":"2.0","id":9104,"method":"session/request_permission","params":{{"sessionId":"agy-s1","toolCall":{{"toolCallId":"tc-4","name":"run_shell","title":"Run cleanup","kind":"execute"}},"options":[{{"optionId":"allow","name":"Allow once","kind":"allow_once"}},{{"optionId":"reject","name":"Deny","kind":"reject_once"}}]}}}}\n'
          ;;
      esac
      ;;
    *'"method":"session/cancel"'*)
      if [ -n "$prompt_id" ]; then
        printf '{{"jsonrpc":"2.0","id":%s,"result":{{"stopReason":"cancelled"}}}}\n' "$prompt_id"
        prompt_id=""
      fi
      ;;
    *'"id":9101'*|*'"id":9102'*|*'"id":9103'*|*'"id":9104'*)
      printf '%s\n' "$line" >> '{log}'
      if [ -n "$prompt_id" ]; then
        printf '{{"jsonrpc":"2.0","id":%s,"result":{{"stopReason":"end_turn"}}}}\n' "$prompt_id"
        prompt_id=""
      fi
      ;;
  esac
done
"#,
            log = reply_log.display(),
        ),
    );

    let (store, backend) = validated_store();
    let coord = AgentCoordinator::new(Arc::clone(&store), Caller::agent("agents").unwrap()).unwrap();
    let acp = Arc::new(AcpRuntime::with_host_salt(b"decision-test-salt".to_vec()).unwrap());
    coord.register_runtime(Arc::new(AcpAdapter(acp))).unwrap();
    let mut cfg = AgentsConfigSet::default();
    cfg.agents.insert(
        "agy".into(),
        AgentProfileConfig {
            runtime: "acp".into(),
            runtime_config: json!({
                "preset": "agy",
                "agy_binary_path": fake_agy.to_string_lossy(),
                "client_capabilities": { "elicitation": true },
                "interaction_timeout_ms": 10_000,
            }),
            ..AgentProfileConfig::default()
        },
    );
    coord.apply_config(cfg).unwrap();

    let mut req = CreateSessionRequest::new("agy", tmp.path().display().to_string());
    req.thread_id = Some("msg-root-1".into());
    let sess = coord.create_session(req).await.expect("open agy session");
    // Attach `task_id` on the session body (avoiding the pre-existing `working_on`
    // actor-subject edge veto in `swarm::store_rules` when `src == asess-*`) to verify
    // `InboxBroker::open` propagates both `task_id` and `thread_id` onto `decision:v1`.
    let sess_node = backend.node_get(&sess.session_id).unwrap().unwrap();
    backend
        .commit_as(
            &Caller::agent("agents").unwrap(),
            &[Precondition::NodeVersion {
                id: sess.session_id.clone(),
                expected: sess_node.version,
            }],
            &[CommitOp::PatchNode {
                id: sess.session_id.clone(),
                actor: "agent:agents".into(),
                patch: json!({ "task_id": "task-42" }),
            }],
        )
        .expect("attach task_id on session");
    let human = Caller::human("owner").unwrap();

    // 1. OneWay permission: valid canonical decision:v1, omits always_allow, Discuss -> clarifying
    //    keeps agent waiting, then option pick wakes & unblocks and advances answered -> resolved.
    let t1 = coord
        .start_turn(&sess.session_id, TurnInput::new("t1", "perm_one_way"))
        .await
        .unwrap();
    let p1 = wait_pending(&coord, &sess.session_id).await;
    assert_eq!(p1.inbox_kind, INBOX_KIND_DECISION_REQUEST);
    let n1 = backend.node_get(&p1.inbox_node_id).unwrap().unwrap();
    assert!(is_canonical_decision_node(&n1));
    assert!(n1.has_tag(DECISION_NODE_TAG));
    assert_eq!(n1.body["blocked_kind"], INBOX_KIND_TOOL_ACCESS_REQUEST);
    assert_eq!(n1.body["task_id"], "task-42");
    assert_eq!(n1.body["thread_id"], "msg-root-1");
    assert!(n1.body.pointer("/metadata/source").is_none());
    let d1 = Decision::from_inbox_node_compat(&n1).unwrap();
    assert_eq!(d1.status, DecisionStatus::Open);
    let opt_ids: Vec<&str> = d1.packet.options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(opt_ids, vec!["allow_once", "deny"]);
    assert!(d1.packet.recommended_option_id.is_none());

    // Swarm's `store.commit.after` reconciler opens `waiting:human:owner` automatically
    // from the paired `decision.requested` event (no manual tag injection).
    assert!(n1.has_tag("waiting:human:owner"), "expected Swarm to open waiting tag: {:?}", n1.tags);

    // Non-human resolve_as is rejected by InboxResponseValidator and leaves waiter pending.
    assert!(coord
        .resolve_interaction(&p1.interaction_id, InteractionDecision::allow_once(&p1.interaction_id))
        .is_err());
    assert_eq!(coord.inbox_broker().pending_count(), 1);

    // StartDiscussion moves open -> clarifying with seeded thread; agent stays waiting.
    let disc = start_decision_discussion(
        backend.as_ref(),
        &human,
        &p1.inbox_node_id,
        StartDiscussionReq::default(),
        DecisionMutationOpts::default(),
    )
    .expect("start discussion");
    assert!(disc.created);
    assert_eq!(disc.node.body["decision_status"], "clarifying");
    assert_eq!(disc.node.body["status"], "pending");
    assert!(disc.node.has_tag("waiting:human:owner"));
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        coord.inbox_broker().pending_for_session(&sess.session_id).len(),
        1,
        "clarifying must not abort waiting agent"
    );

    // Resolve via option pick with optional note after discussing.
    decide_decision_node(
        backend.as_ref(),
        &human,
        &p1.inbox_node_id,
        DecisionChoice::Option {
            option_id: "allow_once".into(),
            note: Some("verified in thread".into()),
        },
        DecisionMutationOpts::default(),
    )
    .expect("decide allow_once");
    let out1 = tokio::time::timeout(Duration::from_secs(5), t1.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out1.status, TurnCompletionStatus::Completed);
    wait_decision_status(backend.as_ref(), &p1.inbox_node_id, "resolved").await;
    let n1_done = backend.node_get(&p1.inbox_node_id).unwrap().unwrap();
    assert_eq!(n1_done.body["status"], "responded");
    assert_eq!(n1_done.body["discussion_thread_id"], disc.thread_id);
    assert!(!n1_done.tags.iter().any(|t| t.starts_with("waiting:") || t.starts_with("attention:")));

    // 2. TwoWay permission: offers always_allow; `Something else…` denies fail-closed with _meta.reason.
    let t2 = coord
        .start_turn(&sess.session_id, TurnInput::new("t2", "perm_other"))
        .await
        .unwrap();
    let p2 = wait_pending(&coord, &sess.session_id).await;
    let d2 = Decision::from_inbox_node_compat(&backend.node_get(&p2.inbox_node_id).unwrap().unwrap())
        .unwrap();
    let opt_ids2: Vec<&str> = d2.packet.options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(opt_ids2, vec!["allow_once", "always_allow", "deny"]);
    decide_decision_node(
        backend.as_ref(),
        &human,
        &p2.inbox_node_id,
        DecisionChoice::OtherDirection {
            text: "Edit staging.toml instead".into(),
        },
        DecisionMutationOpts::default(),
    )
    .expect("decide other direction");
    let out2 = tokio::time::timeout(Duration::from_secs(5), t2.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out2.status, TurnCompletionStatus::Completed);

    // 3. Form elicitation (`q1` oneOf + `q1_other` write-in): `Something else…` delivers q1_other.
    let t3 = coord
        .start_turn(&sess.session_id, TurnInput::new("t3", "elicit_choice"))
        .await
        .unwrap();
    let p3 = wait_pending(&coord, &sess.session_id).await;
    let n3 = backend.node_get(&p3.inbox_node_id).unwrap().unwrap();
    assert_eq!(n3.body["blocked_kind"], INBOX_KIND_INPUT_REQUEST);
    let d3 = Decision::from_inbox_node_compat(&n3).unwrap();
    assert_eq!(d3.packet.headline, "Which database?");
    let opt_ids3: Vec<&str> = d3.packet.options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(opt_ids3, vec!["sqlite", "postgres"]);
    decide_decision_node(
        backend.as_ref(),
        &human,
        &p3.inbox_node_id,
        DecisionChoice::OtherDirection {
            text: "DuckDB for local analytics".into(),
        },
        DecisionMutationOpts::default(),
    )
    .expect("decide elicitation write-in");
    let out3 = tokio::time::timeout(Duration::from_secs(5), t3.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out3.status, TurnCompletionStatus::Completed);

    // 4. Turn cancellation while pending clears waiting:human:* and attention:* tags.
    let t4 = coord
        .start_turn(&sess.session_id, TurnInput::new("t4", "perm_cancel"))
        .await
        .unwrap();
    let p4 = wait_pending(&coord, &sess.session_id).await;
    add_store_wait_tags(
        backend.as_ref(),
        &p4.inbox_node_id,
        &["waiting:human:owner", "waiting:role:human"],
    );
    coord
        .cancel_turn(&sess.session_id, CancelReason::UserRequested)
        .await
        .unwrap();
    let out4 = tokio::time::timeout(Duration::from_secs(5), t4.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out4.status, TurnCompletionStatus::Interrupted);
    let n4 = backend.node_get(&p4.inbox_node_id).unwrap().unwrap();
    assert_eq!(n4.body["status"], "cancelled");
    assert_eq!(n4.body["decision_status"], "cancelled");
    assert!(!n4.tags.iter().any(|t| t.starts_with("waiting:") || t.starts_with("attention:")));
    assert_eq!(coord.inbox_broker().pending_count(), 0);

    // Verify exact ACP JSON-RPC replies received by the `agy` subprocess.
    let replies: Vec<Value> = fs::read_to_string(&reply_log)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let by_id = |id: u64| replies.iter().find(|r| r["id"] == id).expect("reply present");
    assert_eq!(
        by_id(9101)["result"],
        json!({
            "outcome": { "outcome": "selected", "optionId": "allow" },
            "_meta": { "reason": "verified in thread" }
        })
    );
    assert_eq!(
        by_id(9102)["result"],
        json!({
            "outcome": { "outcome": "selected", "optionId": "reject" },
            "_meta": { "reason": "Edit staging.toml instead" }
        })
    );
    assert_eq!(
        by_id(9103)["result"],
        json!({
            "action": "accept",
            "content": { "q1_other": "DuckDB for local analytics" }
        })
    );

    coord.close_session(&sess.session_id).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn broker_handles_edge_cases_sanitization_grants_supersede_and_timeout() {
    let (_store, backend) = validated_store();
    let broker = InboxBroker::new(Arc::clone(&backend), Caller::agent("agents").unwrap(), 5_000);
    let human = Caller::human("owner").unwrap();
    let secret = format!("{}{}", "sk-", "ant-api03-fixture0123456789abcdefghij");

    // (a) Multi-line control chars, raw machine IDs, and secrets in headline/context pass
    //     InboxResponseValidator prose hygiene, Read door recommends allow_once, and external
    //     always_allow grants session scope.
    let read_req = InteractionRequest {
        interaction_id: "ix-san".into(),
        title: format!("Inspect msg-1700000000123 with {secret}\nInput: {{\"cmd\":\"status\"}}"),
        timeout_ms: Some(5_000),
        payload: InteractionPayload::Permission {
            tool_name: "read_file".into(),
            door: DoorClass::Read,
            scope: Some("docs/".into()),
            input_preview: json!({ "token": secret }),
            reason: Some("Triggered by\tnode-1700000000999-a\nsecond line".into()),
        },
    };
    let p_san = broker
        .open(ix_ctx("s-edge"), read_req.clone(), CancellationToken::new())
        .expect("sanitized decision:v1 must pass InboxResponseValidator");
    let n_san = backend.node_get(&p_san.info().inbox_node_id).unwrap().unwrap();
    assert!(!serde_json::to_string(&n_san.body).unwrap().contains(&secret));
    let d_san = Decision::from_inbox_node_compat(&n_san).unwrap();
    assert!(d_san.packet.headline.contains("[message]"));
    assert!(!d_san.packet.headline.contains("Input:"));
    assert!(!d_san.packet.headline.chars().any(char::is_control));
    assert_eq!(d_san.packet.context, "Triggered by [node] second line");
    let tech = d_san.packet.technical_details.as_deref().unwrap();
    assert!(
        tech.contains("msg-1700000000123")
            && tech.contains("node-1700000000999-a")
            && tech.contains("Input: {\"cmd\":\"status\"}")
            && tech.contains("second line")
    );
    assert_eq!(d_san.packet.recommended_option_id.as_deref(), Some("allow_once"));

    let san_id = p_san.info().inbox_node_id.clone();
    let wait_san = tokio::spawn(p_san.wait());
    decide_decision_node(
        backend.as_ref(),
        &human,
        &san_id,
        DecisionChoice::Option {
            option_id: "always_allow".into(),
            note: None,
        },
        DecisionMutationOpts::default(),
    )
    .unwrap();
    let dec_san = tokio::time::timeout(Duration::from_secs(2), wait_san)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(dec_san.verdict, InteractionVerdict::AlwaysAllow);
    assert_eq!(dec_san.decided_by.as_deref(), Some("human:owner"));
    let ask_read = AgentToolPolicy {
        read_only: impromptu_agents::wire::PolicyAction::Ask,
        ..Default::default()
    };
    assert!(matches!(
        broker.evaluate_policy("s-edge", &ask_read, &read_req),
        PolicyEvaluation::Immediate(d) if d.verdict == InteractionVerdict::AllowOnce
    ));

    // (b) Question with padded/duplicate/empty option IDs recovers raw option ID on pick.
    let q_dup = InteractionRequest {
        interaction_id: "ix-qdup".into(),
        title: "Pick slot".into(),
        timeout_ms: Some(5_000),
        payload: InteractionPayload::Question {
            questions: vec![QuestionPrompt {
                id: "slot".into(),
                prompt: "Choose one".into(),
                options: vec![
                    QuestionOption { id: " a ".into(), label: "First".into(), description: None },
                    QuestionOption { id: "a".into(), label: "Second".into(), description: None },
                    QuestionOption { id: "".into(), label: "Empty".into(), description: None },
                ],
                multi_select: false,
                allow_free_text: false,
            }],
        },
    };
    let p_qdup = broker.open(ix_ctx("s-edge"), q_dup, CancellationToken::new()).unwrap();
    let qdup_id = p_qdup.info().inbox_node_id.clone();
    let d_qdup = Decision::from_inbox_node_compat(&backend.node_get(&qdup_id).unwrap().unwrap()).unwrap();
    let ids: Vec<&str> = d_qdup.packet.options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(ids, vec!["a", "opt_1", "opt_2"]);
    let wait_qdup = tokio::spawn(p_qdup.wait());
    decide_decision_node(
        backend.as_ref(),
        &human,
        &qdup_id,
        DecisionChoice::Option { option_id: "a".into(), note: None },
        DecisionMutationOpts::default(),
    )
    .unwrap();
    let dec_qdup = tokio::time::timeout(Duration::from_secs(2), wait_qdup).await.unwrap().unwrap();
    assert_eq!(dec_qdup.verdict, InteractionVerdict::Answer);
    assert_eq!(dec_qdup.answers["slot"], vec![" a ".to_string()]);

    // (c) Closed question + OtherDirection -> Decline(reason); free-text question -> Answer.
    let q_closed = InteractionRequest {
        interaction_id: "ix-qclosed".into(),
        title: "Pick env".into(),
        timeout_ms: Some(5_000),
        payload: InteractionPayload::Question {
            questions: vec![QuestionPrompt {
                id: "env".into(),
                prompt: "Env?".into(),
                options: vec![QuestionOption { id: "prod".into(), label: "Prod".into(), description: None }],
                multi_select: false,
                allow_free_text: false,
            }],
        },
    };
    let p_qc = broker.open(ix_ctx("s-edge"), q_closed, CancellationToken::new()).unwrap();
    let qc_id = p_qc.info().inbox_node_id.clone();
    let wait_qc = tokio::spawn(p_qc.wait());
    decide_decision_node(
        backend.as_ref(),
        &human,
        &qc_id,
        DecisionChoice::OtherDirection { text: "canary please".into() },
        DecisionMutationOpts::default(),
    )
    .unwrap();
    let dec_qc = tokio::time::timeout(Duration::from_secs(2), wait_qc).await.unwrap().unwrap();
    assert_eq!(dec_qc.verdict, InteractionVerdict::Decline);
    assert_eq!(dec_qc.reason.as_deref(), Some("canary please"));

    let q_free = InteractionRequest {
        interaction_id: "ix-qfree".into(),
        title: "Name branch".into(),
        timeout_ms: Some(5_000),
        payload: InteractionPayload::Question {
            questions: vec![QuestionPrompt {
                id: "branch".into(),
                prompt: "Branch?".into(),
                options: vec![QuestionOption { id: "main".into(), label: "Main".into(), description: None }],
                multi_select: false,
                allow_free_text: true,
            }],
        },
    };
    let p_qf = broker.open(ix_ctx("s-edge"), q_free, CancellationToken::new()).unwrap();
    let qf_id = p_qf.info().inbox_node_id.clone();
    let wait_qf = tokio::spawn(p_qf.wait());
    decide_decision_node(
        backend.as_ref(),
        &human,
        &qf_id,
        DecisionChoice::OtherDirection { text: "feat/custom".into() },
        DecisionMutationOpts::default(),
    )
    .unwrap();
    let dec_qf = tokio::time::timeout(Duration::from_secs(2), wait_qf).await.unwrap().unwrap();
    assert_eq!(dec_qf.verdict, InteractionVerdict::Answer);
    assert_eq!(dec_qf.answers["branch"], vec!["feat/custom".to_string()]);

    // (d) Elicitation with schema option literally named "decline" + default recommendation,
    //     and programmatic human `resolve_as(Decline)` does NOT falsely pick that option.
    let el_schema = json!({
        "type": "object",
        "properties": {
            "q1": {
                "type": "string",
                "title": "Action?",
                "default": "keep",
                "oneOf": [
                    { "const": "keep", "title": "Keep" },
                    { "const": "decline", "title": "Mark declined" }
                ]
            }
        }
    });
    let p_el = broker
        .open(
            ix_ctx("s-edge"),
            InteractionRequest {
                interaction_id: "ix-el-col".into(),
                title: "Input".into(),
                timeout_ms: Some(5_000),
                payload: InteractionPayload::Elicitation {
                    server_name: "acp".into(),
                    message: "Choose action".into(),
                    mode: ElicitationMode::Form,
                    requested_schema: Some(el_schema.clone()),
                    url: None,
                },
            },
            CancellationToken::new(),
        )
        .unwrap();
    let el_id = p_el.info().inbox_node_id.clone();
    let d_el = Decision::from_inbox_node_compat(&backend.node_get(&el_id).unwrap().unwrap()).unwrap();
    assert_eq!(d_el.packet.recommended_option_id.as_deref(), Some("keep"));
    let wait_el = tokio::spawn(p_el.wait());
    decide_decision_node(
        backend.as_ref(),
        &human,
        &el_id,
        DecisionChoice::Option { option_id: "decline".into(), note: None },
        DecisionMutationOpts::default(),
    )
    .unwrap();
    let dec_el = tokio::time::timeout(Duration::from_secs(2), wait_el).await.unwrap().unwrap();
    assert_eq!(dec_el.verdict, InteractionVerdict::Accept);
    assert_eq!(dec_el.content, Some(json!({ "q1": "decline" })));

    let p_el2 = broker
        .open(
            ix_ctx("s-edge"),
            InteractionRequest {
                interaction_id: "ix-el-decl".into(),
                title: "Input".into(),
                timeout_ms: Some(5_000),
                payload: InteractionPayload::Elicitation {
                    server_name: "acp".into(),
                    message: "Choose action".into(),
                    mode: ElicitationMode::Form,
                    requested_schema: Some(el_schema),
                    url: None,
                },
            },
            CancellationToken::new(),
        )
        .unwrap();
    let el2_id = p_el2.info().inbox_node_id.clone();
    broker
        .resolve_as(&human, "ix-el-decl", InteractionDecision::decline("ix-el-decl", Some("later".into())))
        .expect("human resolve_as accepted by InboxResponseValidator");
    let n_el2 = backend.node_get(&el2_id).unwrap().unwrap();
    assert!(n_el2.body.get("chosen_option_id").is_none());
    assert_eq!(n_el2.body["answer_text"], "later");
    assert_eq!(p_el2.wait().await.verdict, InteractionVerdict::Decline);

    // (e) External Supersede wakes waiter fail-closed as Cancel with close_reason.
    let p_sup = broker
        .open(
            ix_ctx("s-edge"),
            InteractionRequest {
                interaction_id: "ix-sup".into(),
                title: "Old prompt".into(),
                timeout_ms: Some(5_000),
                payload: InteractionPayload::Elicitation {
                    server_name: "acp".into(),
                    message: "Open login".into(),
                    mode: ElicitationMode::Url,
                    requested_schema: None,
                    url: Some("https://example.com/auth".into()),
                },
            },
            CancellationToken::new(),
        )
        .unwrap();
    let sup_id = p_sup.info().inbox_node_id.clone();
    let wait_sup = tokio::spawn(p_sup.wait());
    apply_decision_mutation(
        backend.as_ref(),
        &human,
        &sup_id,
        DecisionMutation::Supersede {
            reason: Some("replaced by newer prompt".into()),
            replacement_id: None,
        },
        DecisionMutationOpts::default(),
    )
    .unwrap();
    let dec_sup = tokio::time::timeout(Duration::from_secs(2), wait_sup).await.unwrap().unwrap();
    assert_eq!(dec_sup.verdict, InteractionVerdict::Cancel);
    assert_eq!(dec_sup.reason.as_deref(), Some("replaced by newer prompt"));

    // (f) Timeout while clarifying cancels fail-closed, preserves discussion_thread_id,
    //     clears waiting:human:* and attention:* tags, and passes InboxResponseValidator.
    let p_to = broker
        .open(
            ix_ctx("s-edge"),
            InteractionRequest {
                interaction_id: "ix-to".into(),
                title: "Approve edit".into(),
                timeout_ms: Some(80),
                payload: InteractionPayload::Permission {
                    tool_name: "edit_file".into(),
                    door: DoorClass::TwoWay,
                    scope: None,
                    input_preview: json!({}),
                    reason: None,
                },
            },
            CancellationToken::new(),
        )
        .unwrap();
    let to_id = p_to.info().inbox_node_id.clone();
    add_store_wait_tags(backend.as_ref(), &to_id, &["waiting:human:owner"]);
    let disc_to = start_decision_discussion(
        backend.as_ref(),
        &human,
        &to_id,
        StartDiscussionReq::default(),
        DecisionMutationOpts::default(),
    )
    .unwrap();
    let dec_to = tokio::time::timeout(Duration::from_secs(2), p_to.wait())
        .await
        .unwrap();
    assert_eq!(dec_to.verdict, InteractionVerdict::Timeout);
    let n_to = backend.node_get(&to_id).unwrap().unwrap();
    assert_eq!(n_to.body["status"], "cancelled");
    assert_eq!(n_to.body["decision_status"], "cancelled");
    assert_eq!(n_to.body["close_reason"], "timed out after 80ms");
    assert_eq!(n_to.body["timed_out"], true);
    assert!(n_to.body["expired_at_ms"].as_i64().is_some());
    assert_eq!(
        n_to.body["deadline_ms"].as_i64(),
        n_to.body["created_at_ms"].as_i64().map(|c| c + 80)
    );
    assert_eq!(n_to.body["discussion_thread_id"], disc_to.thread_id);
    assert!(!n_to.tags.iter().any(|t| t.starts_with("waiting:") || t.starts_with("attention:")));
    assert_eq!(broker.pending_count(), 0);

    // (7) Permission timeout hint larger than `default_timeout_ms` (e.g. ACP 300s) is capped,
    //     and turn-scoped `thread_id` + `channel` + `deadline_ms` pass InboxResponseValidator.
    broker.set_session_turn_context(
        "s-edge",
        Some("t-cap"),
        impromptu_agents::TurnContext {
            thread_id: Some("node:msg-root-cap".into()),
            channel: Some("channel:infra".into()),
            ..Default::default()
        },
    );
    let mut cap_ctx = ix_ctx("s-edge");
    cap_ctx.turn_id = Some("t-cap".into());
    let p_cap = broker
        .open(
            cap_ctx,
            InteractionRequest {
                interaction_id: "ix-cap".into(),
                title: "Approve deploy".into(),
                timeout_ms: Some(300_000),
                payload: InteractionPayload::Permission {
                    tool_name: "run_shell".into(),
                    door: DoorClass::OneWay,
                    scope: None,
                    input_preview: json!({ "cmd": "make deploy" }),
                    reason: None,
                },
            },
            CancellationToken::new(),
        )
        .expect("turn-scoped permission node must pass InboxResponseValidator");
    assert_eq!(p_cap.info().timeout_ms, 5_000);
    assert_eq!(p_cap.info().deadline_ms, p_cap.info().created_at_ms + 5_000);
    assert_eq!(p_cap.info().thread_id.as_deref(), Some("msg-root-cap"));
    assert_eq!(p_cap.info().channel.as_deref(), Some("infra"));
    let n_cap = backend.node_get(&p_cap.info().inbox_node_id).unwrap().unwrap();
    assert_eq!(n_cap.body["thread_id"], "msg-root-cap");
    assert_eq!(n_cap.body["channel"], "infra");
    assert_eq!(n_cap.body["metadata"]["thread_id"], "msg-root-cap");
    assert_eq!(n_cap.body["metadata"]["channel"], "infra");
    assert_eq!(n_cap.body["timeout_ms"], 5_000);
    assert_eq!(n_cap.body["deadline_ms"], p_cap.info().deadline_ms);
    // Mismatched turn_id must not inherit `t-cap`'s thread context.
    assert!(broker.session_turn_context("s-edge", Some("t-other")).is_empty());
    broker.clear_session_turn_context("s-edge", Some("t-other"));
    assert_eq!(
        broker.session_turn_context("s-edge", Some("t-cap")).thread_id.as_deref(),
        Some("msg-root-cap")
    );
    broker.clear_session_turn_context("s-edge", Some("t-cap"));
    assert!(broker.session_turn_context("s-edge", Some("t-cap")).is_empty());
    drop(p_cap);
    assert_eq!(broker.pending_count(), 0);
}

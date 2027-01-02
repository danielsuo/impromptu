//! Behavioral and integration tests for `tool_access` task-level `waiting:human:*`
//! propagation, durable `swarm.waiting.aod.*` ownership ledgers, `WakeRouter`
//! async resume and spoof guards, watchdog handling, `TaskDispatcher`
//! same-principal pause/resume, and worker network-escalation prompt guidance.

mod support;
#[allow(unused_imports)]
use support::configure_swarm_store;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use impromptu_core::{Context, Event, Func, Input, Output, Plugin};
use impromptu_services::inbox::{
    create_inbox_node_and_emit, InboxCreateSpec, INBOX_KIND_INPUT_REQUEST,
    INBOX_KIND_TOOL_ACCESS_REQUEST, TOOL_ACCESS_REQUESTED_EVENT, TOOL_ACCESS_RESOLVED_EVENT,
};
use impromptu_services::input_bridge::store_get_input_handler;
use impromptu_services::tool_access::{
    ensure_tool_grant_table, list_active_tool_grants, new_session_grant_cache,
    register_request_tool_access, resolve_tool_access_inbox_node, AoDDecision,
};
use impromptu_store::{
    format_state_node_id, human_caller, in_memory_store, store_caller, Caller, CommitOp, Handle,
    NodePutReq, NodeQuery, Precondition, RpcStoreOpener, Store, StoreEvent, StoreOpener,
    StoreTarget, STORE_PRINCIPAL,
};
use impromptu_swarm::store_util::sanitize_state_segment;
use impromptu_swarm::{
    actor_upsert, classify_human_attention, collect_waiting_tags,
    list_active_waits, set_waiting_on, set_working_on, status_of,
    ActorBridge, ActorBridgeConfig, ActorUpsertReq, AttentionCap, AttentionReason,
    CapacityWatchdogConfig, DispatchLedger, NudgeKind, RoleSlotState, RunOutcome, SetWaitingOnReq,
    Spawn, SpawnConfig, Swarm, SwarmCapacityWatchdog, TaskDispatchConfig, TaskDispatcher,
    EDGE_KIND_ASSIGNED_TO, EDGE_KIND_AWAITS, EVENT_WAIT_OPENED, EVENT_WAIT_RESOLVED,
    EVENT_WAKE_DELIVER, MAX_WAIT_REASON_LEN, STATE_TASK_DISPATCH_STATE,
    WAKE_REASON_TOOL_ACCESS_RESOLVED,
};
use impromptu_tasks::{create_task_in_store, TaskCreateReq, TaskStatus};
use impromptu_core::tool::{ContextToolExt, DoorClass, FuncToolExt};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn agent(id: &str) -> Caller {
    Caller::new(id)
}

fn human(id: &str) -> Caller {
    Caller::human(id).expect("valid human caller")
}

fn setup_swarm_store(disabled: Vec<String>, window_ms: i64) -> Store {
    let st = in_memory_store();
    configure_swarm_store(&st);
    let swarm = Swarm {
        disabled,
        attention_cap: AttentionCap {
            enabled: true,
            window_ms,
            deliver_leading_edge: true,
        },
        ..Swarm::default()
    };
    st.install_hook_plugin(&swarm).expect("install Swarm hooks");
    st
}

fn register_agent(st: &Store, id: &str, roles: &[&str]) {
    let mut handles = vec![format!("agent:{id}")];
    handles.extend(roles.iter().map(|r| format!("role:{r}")));
    let caller = if st.backend().is_remote_rpc() {
        if let Some(p) = st.path() {
            impromptu_store::seed_store_owner_path(p, "human:owner").unwrap();
        }
        Caller::new("human:owner")
    } else {
        Caller::store()
    };
    actor_upsert(
        st,
        &caller,
        ActorUpsertReq { id: Some(id.into()), handles, ..Default::default() },
    )
    .expect("register agent");
}

fn register_human(st: &Store, id: &str) {
    if id == "owner" && !st.backend().is_remote_rpc() {
        st.seed_owner("human:owner").unwrap();
    }
    actor_upsert(
        st,
        &human(id),
        ActorUpsertReq {
            id: Some(format!("human:{id}")),
            handles: vec![format!("human:{id}")],
            ..Default::default()
        },
    )
    .expect("register human");
}

fn create_task(st: &Store, id: &str, title: &str, status: TaskStatus, priority: u8) {
    create_task_in_store(
        st,
        &agent("lead"),
        TaskCreateReq {
            id: Some(id.into()),
            title: title.into(),
            status: Some(status),
            priority: Some(priority),
            channel: Some("main".into()),
            ..Default::default()
        },
    )
    .expect("create task");
}

fn mk_net_aod(
    st: &Store,
    principal: &str,
    domain: &str,
    handles: Vec<String>,
    reason: &str,
) -> String {
    create_inbox_node_and_emit(
        st,
        InboxCreateSpec {
            id_prefix: "inbox_aod",
            node_owner: principal.to_string(),
            event_kind: TOOL_ACCESS_REQUESTED_EVENT.to_string(),
            event_actor: principal.to_string(),
            handles,
        },
        |_| {
            json!({
                "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "blocked_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "status": "pending",
                "principal": principal,
                "tool": "run_shell_command",
                "action": "net",
                "scope": format!("net:{domain}"),
                "target": domain,
                "domain": domain,
                "command": format!("curl -fsSL https://{domain}/health"),
                "reason": reason,
                "ttl_secs": 1800,
                "choices": ["allow_once", "allow_session", "amend", "deny"],
            })
        },
    )
    .expect("create net tool_access_request")
    .0
}

fn events_of<'a>(evs: &'a [StoreEvent], kind: &str) -> Vec<&'a StoreEvent> {
    evs.iter().filter(|e| e.kind == kind).collect()
}

fn wake_pairs(evs: &[StoreEvent]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = evs
        .iter()
        .filter(|e| e.kind == EVENT_WAKE_DELIVER)
        .map(|e| (e.target.clone(), e.payload["reason"].as_str().unwrap_or("").to_string()))
        .collect();
    out.sort();
    out
}

fn awaits_dsts(st: &Store, node_id: &str) -> BTreeSet<String> {
    st.edge_list_by_kind(Some(node_id), None, Some(EDGE_KIND_AWAITS))
        .expect("list awaits edges")
        .into_iter()
        .map(|e| e.dst)
        .collect()
}

fn task_ledger_sid(task_id: &str) -> String {
    format_state_node_id(
        STORE_PRINCIPAL,
        &format!("swarm.waiting.aod.task.{}", sanitize_state_segment(task_id)),
    )
    .unwrap()
}

fn inbox_link_sid(inbox_id: &str) -> String {
    format_state_node_id(
        STORE_PRINCIPAL,
        &format!("swarm.waiting.aod.inbox.{}", sanitize_state_segment(inbox_id)),
    )
    .unwrap()
}

fn has_live_node(st: &Store, id: &str) -> bool {
    st.node_get(id).unwrap().is_some_and(|n| !n.deleted)
}

fn mark_inbox_status_without_event(st: &Store, caller: &Caller, inbox_id: &str, status: &str) {
    let cur = st.node_get(inbox_id).unwrap().expect("inbox node exists");
    let mut tags: Vec<String> = cur
        .tags
        .into_iter()
        .filter(|t| !t.starts_with("status:") && !t.starts_with("attention:"))
        .collect();
    tags.push(format!("status:{status}"));
    let mut body = cur.body;
    body["status"] = json!(status);
    body["resolved_by"] = json!(caller.principal);
    st.commit_as(
        caller,
        &[Precondition::NodeVersion { id: inbox_id.to_string(), expected: cur.version }],
        &[CommitOp::PutNode {
            id: Some(inbox_id.to_string()),
            tags,
            owner: cur.owner,
            body,
        }],
    )
    .expect("mark inbox terminal");
}

fn locate_swarm_bin() -> PathBuf {
    for p in [option_env!("CARGO_BIN_EXE_impromptu-swarm"), option_env!("IMP_SWARM_BIN_REL")]
        .into_iter()
        .flatten()
    {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return fs::canonicalize(&pb).unwrap_or(pb);
        }
    }
    let self_exe = std::env::current_exe().unwrap();
    let dir = self_exe.parent().unwrap();
    for base in [Some(dir), dir.parent()].into_iter().flatten() {
        for name in ["impromptu-swarm", "impromptu_swarm_bin", "impromptu_swarm"] {
            let candidate = base.join(name);
            if candidate.exists() {
                return candidate;
            }
        }
    }
    panic!("could not locate impromptu-swarm binary next to {}", self_exe.display());
}

fn read_swarm_plugin_toml() -> String {
    if let Some(rel) = option_env!("IMP_SWARM_MANIFEST_REL") {
        let p = PathBuf::from(rel);
        if p.exists() {
            return fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
        }
    }
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    fs::read_to_string(&p).expect("read packages/swarm/plugin.toml")
}

#[test]
fn propagates_net_wait_handles_concurrent_approvals_and_clears_on_terminal_paths() {
    let st = setup_swarm_store(Vec::new(), 0);
    st.seed_owner("human:owner").unwrap();
    register_human(&st, "owner");
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker1", &["worker"]);
    create_task(&st, "task-1", "Fetch upstream schema", TaskStatus::InProgress, 1);
    set_working_on(&st, &agent("worker1"), Some("task-1")).unwrap();
    set_waiting_on(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: "task-1".into(),
            add: vec!["external:ci".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // 1. First net approval (`inbox_aod1`, no underscore) propagates to task-1 without resetting
    //    `status:in_progress` or double-waking `human:owner`.
    let before_open = st.head_seq().unwrap();
    let aod1 = mk_net_aod(
        &st,
        "worker1",
        "api.example.com",
        vec!["role:human".into(), "agent:worker1".into()],
        "download schema",
    );
    assert_eq!(aod1, "inbox_aod1");
    let inbox1 = st.node_get(&aod1).unwrap().unwrap();
    let task = st.node_get("task-1").unwrap().unwrap();
    assert!(inbox1.has_tag("waiting:human:owner"));
    assert_eq!(status_of(&task.tags, &task.body).as_deref(), Some("in_progress"));
    assert_eq!(
        collect_waiting_tags(&task.tags),
        BTreeSet::from(["waiting:external:ci".into(), "waiting:human:owner".into()])
    );
    assert_eq!(classify_human_attention(&task), Some(AttentionReason::Decision));
    assert!(task.has_tag("attention:decision"));
    assert_eq!(awaits_dsts(&st, "task-1"), BTreeSet::from(["human:owner".into()]));

    let active = list_active_waits(&st).unwrap();
    let active_task = active.items.iter().find(|i| i.node_id == "task-1").expect("task visible");
    assert_eq!(active_task.attention_reason, Some(AttentionReason::Decision));
    assert!(active_task
        .waiting_on
        .iter()
        .any(|w| w.wait_target.as_target_string() == "human:owner"));

    let open_evs = st.events_since(before_open, None).unwrap();
    let opened = events_of(&open_evs, EVENT_WAIT_OPENED);
    assert_eq!(opened.len(), 2);
    let task_open = opened.iter().find(|e| e.target == "task-1").expect("task wait.opened");
    assert_eq!(task_open.payload["wait_target"], "human:owner");
    assert_eq!(task_open.payload["reason"], "tool_access.requested: net:api.example.com");
    assert_eq!(task_open.payload["requester"], "agent:worker1");
    assert_eq!(task_open.payload["wake_via_lifecycle"], true);
    assert_eq!(
        wake_pairs(&open_evs),
        vec![("human:owner".into(), "wait_opened".into())],
        "inbox wait.opened notifies human once; propagated task wait must not double-wake"
    );

    // 2. Second concurrent approval using a custom non-`inbox_aod_` ID matches on tag + kind,
    //    records both inbox IDs, and does not emit a duplicate task `wait.opened`.
    let before_second = st.head_seq().unwrap();
    let aod2 = "approval-custom-2";
    st.commit_as(
        &agent("worker1"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some(aod2.into()),
                tags: vec!["inbox".into(), "status:pending".into(), "attention:decision".into()],
                owner: "agent:worker1".into(),
                body: json!({
                    "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                    "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                    "status": "pending",
                    "principal": "worker1",
                    "tool": "run_shell_command",
                    "action": "net",
                    "scope": "net:cdn.example.com",
                    "target": "cdn.example.com",
                    "reason": "fetch checksum",
                }),
            },
            CommitOp::EmitEvent {
                kind: TOOL_ACCESS_REQUESTED_EVENT.into(),
                actor: "agent:worker1".into(),
                target: aod2.into(),
                payload: json!({
                    "node_id": aod2,
                    "status": "pending",
                    "handles": ["role:human", "agent:worker1"],
                }),
            },
        ],
    )
    .unwrap();
    let second_evs = st.events_since(before_second, None).unwrap();
    assert!(events_of(&second_evs, EVENT_WAIT_OPENED).iter().all(|e| e.target != "task-1"));
    let ledger = st.node_get(&task_ledger_sid("task-1")).unwrap().unwrap().body;
    assert_eq!(ledger["waiting:human:owner"]["owned"], true);
    assert_eq!(ledger["waiting:human:owner"]["inbox_ids"], json!([aod2, aod1]));
    assert!(has_live_node(&st, &inbox_link_sid(&aod1)));
    assert!(has_live_node(&st, &inbox_link_sid(aod2)));

    // 3. Resolving the first approval clears `aod1` and wakes `worker1` once, while keeping
    //    `waiting:human:owner` + `attention:decision` + `awaits` on `task-1`.
    let before_res1 = st.head_seq().unwrap();
    resolve_tool_access_inbox_node(
        &st,
        &human_caller(),
        &aod1,
        AoDDecision::AllowOnce,
        None,
        None,
    )
    .unwrap();
    assert!(!st.node_get(&aod1).unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(!has_live_node(&st, &inbox_link_sid(&aod1)));
    let task_mid = st.node_get("task-1").unwrap().unwrap();
    assert!(task_mid.has_tag("waiting:human:owner"));
    assert!(task_mid.has_tag("waiting:external:ci"));
    assert!(task_mid.has_tag("attention:decision"));
    assert_eq!(awaits_dsts(&st, "task-1"), BTreeSet::from(["human:owner".into()]));
    let res1_evs = st.events_since(before_res1, None).unwrap();
    assert!(events_of(&res1_evs, EVENT_WAIT_RESOLVED).iter().all(|e| e.target != "task-1"));
    assert_eq!(
        wake_pairs(&res1_evs),
        vec![("agent:worker1".into(), WAKE_REASON_TOOL_ACCESS_RESOLVED.into())]
    );

    // 4. Expiring the second approval via terminal `node.put` (no `tool_access.resolved` event)
    //    clears `waiting:human:owner` (even after `working_on` was dropped), preserves
    //    `waiting:external:ci`, drops `attention:decision` + `awaits` + ledger, and emits no wake.
    set_working_on(&st, &agent("worker1"), None).unwrap();
    let before_exp = st.head_seq().unwrap();
    mark_inbox_status_without_event(&st, &store_caller(), aod2, "expired");
    let task_after = st.node_get("task-1").unwrap().unwrap();
    assert_eq!(collect_waiting_tags(&task_after.tags), BTreeSet::from(["waiting:external:ci".into()]));
    assert!(!task_after.has_tag("attention:decision"));
    assert!(awaits_dsts(&st, "task-1").is_empty());
    assert!(!has_live_node(&st, &task_ledger_sid("task-1")));
    assert!(!has_live_node(&st, &inbox_link_sid(aod2)));
    let exp_evs = st.events_since(before_exp, None).unwrap();
    let task_res = events_of(&exp_evs, EVENT_WAIT_RESOLVED)
        .into_iter()
        .find(|e| e.target == "task-1")
        .expect("task wait.resolved on expiry");
    assert_eq!(task_res.payload["reason"], "expired");
    assert_eq!(task_res.payload["wake_via_lifecycle"], true);
    assert!(wake_pairs(&exp_evs).is_empty());

    // 5. Cancellation via terminal `node.put`, deletion via `node.deleted`, and stale sibling
    //    pruning (when a sibling vanished without firing hooks) all clear cleanly; long net domain
    //    reasons sanitize control chars and stay `<= MAX_WAIT_REASON_LEN`.
    set_working_on(&st, &agent("worker1"), Some("task-1")).unwrap();
    let long_domain = format!("{}\n.example.com", "a".repeat(300));
    let before_long = st.head_seq().unwrap();
    let aod_cancel = mk_net_aod(
        &st,
        "worker1",
        &long_domain,
        vec!["role:human".into(), "agent:worker1".into()],
        "long host",
    );
    let long_evs = st.events_since(before_long, None).unwrap();
    let long_reason = events_of(&long_evs, EVENT_WAIT_OPENED)
        .into_iter()
        .find(|e| e.target == "task-1")
        .unwrap()
        .payload["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(long_reason.starts_with("tool_access.requested: net:"));
    assert!(long_reason.len() <= MAX_WAIT_REASON_LEN);
    assert!(!long_reason.chars().any(char::is_control));

    let aod_stale = mk_net_aod(
        &st,
        "worker1",
        "stale.example.com",
        vec!["role:human".into(), "agent:worker1".into()],
        "stale sibling",
    );
    assert!(has_live_node(&st, &inbox_link_sid(&aod_stale)));
    st.backend()
        .commit(
            &[],
            &[CommitOp::DeleteNode { id: aod_stale.clone(), actor: STORE_PRINCIPAL.into() }],
        )
        .unwrap();
    let before_cancel = st.head_seq().unwrap();
    mark_inbox_status_without_event(&st, &agent("worker1"), &aod_cancel, "cancelled");
    assert!(!st.node_get("task-1").unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(!has_live_node(&st, &task_ledger_sid("task-1")));
    assert!(!has_live_node(&st, &inbox_link_sid(&aod_stale)));
    let cancel_evs = st.events_since(before_cancel, None).unwrap();
    let cancel_res = events_of(&cancel_evs, EVENT_WAIT_RESOLVED)
        .into_iter()
        .find(|e| e.target == "task-1")
        .expect("task wait.resolved on cancel");
    assert_eq!(cancel_res.payload["reason"], "cancelled");
    assert!(wake_pairs(&cancel_evs).is_empty());

    // Direct `DeleteNode` of pending inbox clears propagated wait, and non-net uses bare reason.
    let before_del_open = st.head_seq().unwrap();
    let (aod_del, _) = create_inbox_node_and_emit(
        &st,
        InboxCreateSpec {
            id_prefix: "inbox_aod",
            node_owner: "worker1".into(),
            event_kind: TOOL_ACCESS_REQUESTED_EVENT.into(),
            event_actor: "worker1".into(),
            handles: vec!["role:human".into(), "agent:worker1".into()],
        },
        |_| {
            json!({
                "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                "status": "pending",
                "principal": "worker1",
                "tool": "read_file",
                "action": "read",
                "scope": "tool:read_file",
                "reason": "inspect config",
            })
        },
    )
    .unwrap();
    let del_open_evs = st.events_since(before_del_open, None).unwrap();
    assert_eq!(
        events_of(&del_open_evs, EVENT_WAIT_OPENED)
            .into_iter()
            .find(|e| e.target == "task-1")
            .unwrap()
            .payload["reason"],
        "tool_access.requested"
    );
    st.commit_as(
        &human_caller(),
        &[],
        &[CommitOp::DeleteNode { id: aod_del.clone(), actor: "human:owner".into() }],
    )
    .unwrap();
    assert!(!st.node_get("task-1").unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(!has_live_node(&st, &task_ledger_sid("task-1")));
    assert!(!has_live_node(&st, &inbox_link_sid(&aod_del)));
}

#[test]
fn preserves_preexisting_and_midflight_explicit_waits_and_multi_user_handles() {
    let st = setup_swarm_store(Vec::new(), 0);
    st.seed_owner("human:owner").unwrap();
    register_human(&st, "owner");
    register_human(&st, "alice");
    register_human(&st, "bob");
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker1", &["worker"]);

    // 1. Pre-existing explicit `waiting:human:owner` + `attention:review` + `waiting:external:pr`
    //    must survive AoD open and resolve untouched.
    create_task(&st, "task-pre", "Pre-existing wait", TaskStatus::InProgress, 1);
    set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: "task-pre".into(),
            add: vec!["human:owner".into(), "external:pr".into()],
            attention_reason: Some(AttentionReason::Review),
            reason: Some("confirm API shape".into()),
            ..Default::default()
        },
    )
    .unwrap();
    set_working_on(&st, &agent("worker1"), Some("task-pre")).unwrap();
    let aod_pre = mk_net_aod(
        &st,
        "worker1",
        "pre.example.com",
        vec!["role:human".into(), "agent:worker1".into()],
        "check docs",
    );
    let ledger_pre = st.node_get(&task_ledger_sid("task-pre")).unwrap().unwrap().body;
    assert_eq!(ledger_pre["waiting:human:owner"]["owned"], false);
    assert!(st.node_get("task-pre").unwrap().unwrap().has_tag("attention:review"));
    let before_res = st.head_seq().unwrap();
    resolve_tool_access_inbox_node(
        &st,
        &human_caller(),
        &aod_pre,
        AoDDecision::Deny,
        None,
        None,
    )
    .unwrap();
    let task_pre = st.node_get("task-pre").unwrap().unwrap();
    assert_eq!(
        collect_waiting_tags(&task_pre.tags),
        BTreeSet::from(["waiting:external:pr".into(), "waiting:human:owner".into()])
    );
    assert!(task_pre.has_tag("attention:review"));
    assert!(events_of(&st.events_since(before_res, None).unwrap(), EVENT_WAIT_RESOLVED)
        .iter()
        .all(|e| e.target != "task-pre"));
    assert!(!has_live_node(&st, &task_ledger_sid("task-pre")));

    // 2. Mid-flight explicit `set_waiting_on(add: ["human:owner"])` flips `owned = false` without
    //    emitting a spurious wake, so resolving the AoD preserves the explicit human wait.
    create_task(&st, "task-claim", "Mid-flight claim", TaskStatus::InProgress, 1);
    set_working_on(&st, &agent("worker1"), Some("task-claim")).unwrap();
    let aod_claim = mk_net_aod(
        &st,
        "worker1",
        "claim.example.com",
        vec!["role:human".into(), "agent:worker1".into()],
        "fetch spec",
    );
    let before_claim = st.head_seq().unwrap();
    let claim_res = set_waiting_on(
        &st,
        &agent("worker1"),
        SetWaitingOnReq {
            node_id: "task-claim".into(),
            add: vec!["human:owner".into()],
            reason: Some("also need schema decision".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!claim_res.changed);
    assert!(wake_pairs(&st.events_since(before_claim, None).unwrap()).is_empty());
    assert_eq!(
        st.node_get(&task_ledger_sid("task-claim")).unwrap().unwrap().body["waiting:human:owner"]
            ["owned"],
        false
    );
    resolve_tool_access_inbox_node(
        &st,
        &human_caller(),
        &aod_claim,
        AoDDecision::AllowSession,
        None,
        Some(600),
    )
    .unwrap();
    assert!(st.node_get("task-claim").unwrap().unwrap().has_tag("waiting:human:owner"));

    // 3. Mid-flight `task.needs_decision` also relinquishes AoD ownership for its target human.
    create_task(&st, "task-dec", "Mid-flight decision", TaskStatus::InProgress, 1);
    set_working_on(&st, &agent("worker1"), Some("task-dec")).unwrap();
    let aod_dec = mk_net_aod(
        &st,
        "worker1",
        "dec.example.com",
        vec!["human:alice".into(), "agent:worker1".into()],
        "fetch index",
    );
    st.commit_as(
        &agent("worker1"),
        &[],
        &[CommitOp::EmitEvent {
            kind: "task.needs_decision".into(),
            actor: "agent:worker1".into(),
            target: "task-dec".into(),
            payload: json!({
                "task_id": "task-dec",
                "status": "needs_decision",
                "from": "human:alice",
            }),
        }],
    )
    .unwrap();
    st.seed_owner("human:alice").unwrap();
    resolve_tool_access_inbox_node(&st, &human("alice"), &aod_dec, AoDDecision::Deny, None, None)
        .unwrap();
    assert!(st.node_get("task-dec").unwrap().unwrap().has_tag("waiting:human:alice"));

    // 4. Multi-user / non-default handles (`human:alice` and mixed-case `human:Bob`) resolve to
    //    exact canonical tags (never `waiting:human:owner`) and clear independently; also verify
    //    `inbox.body.handles` fallback when event payload omits `human:*`.
    create_task(&st, "task-multi", "Multi-user task", TaskStatus::InProgress, 1);
    set_working_on(&st, &agent("worker1"), Some("task-multi")).unwrap();
    let aod_alice = mk_net_aod(
        &st,
        "worker1",
        "alice.example.com",
        vec!["human:alice".into(), "agent:worker1".into()],
        "alice check",
    );
    let aod_bob = "inbox_aod_99";
    st.commit_as(
        &agent("worker1"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some(aod_bob.into()),
                tags: vec!["inbox".into(), "status:pending".into(), "attention:decision".into()],
                owner: "agent:worker1".into(),
                body: json!({
                    "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                    "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                    "status": "pending",
                    "principal": "worker1",
                    "tool": "run_shell_command",
                    "action": "net",
                    "scope": "net:bob.example.com",
                    "target": "bob.example.com",
                    "handles": ["human:Bob", "role:human"],
                }),
            },
            CommitOp::EmitEvent {
                kind: TOOL_ACCESS_REQUESTED_EVENT.into(),
                actor: "agent:worker1".into(),
                target: aod_bob.into(),
                payload: json!({ "node_id": aod_bob, "status": "pending", "handles": ["role:human"] }),
            },
        ],
    )
    .unwrap();
    assert_eq!(
        collect_waiting_tags(&st.node_get(&aod_alice).unwrap().unwrap().tags),
        BTreeSet::from(["waiting:human:alice".into()])
    );
    assert_eq!(
        collect_waiting_tags(&st.node_get(aod_bob).unwrap().unwrap().tags),
        BTreeSet::from(["waiting:human:bob".into()])
    );
    assert_eq!(
        collect_waiting_tags(&st.node_get("task-multi").unwrap().unwrap().tags),
        BTreeSet::from(["waiting:human:alice".into(), "waiting:human:bob".into()])
    );
    resolve_tool_access_inbox_node(
        &st,
        &human("alice"),
        &aod_alice,
        AoDDecision::AllowOnce,
        None,
        None,
    )
    .unwrap();
    let multi_mid = st.node_get("task-multi").unwrap().unwrap();
    assert_eq!(
        collect_waiting_tags(&multi_mid.tags),
        BTreeSet::from(["waiting:human:bob".into()])
    );
    assert!(multi_mid.has_tag("attention:decision"));
    st.seed_owner("human:bob").unwrap();
    resolve_tool_access_inbox_node(&st, &human("bob"), aod_bob, AoDDecision::Deny, None, None)
        .unwrap();
    let multi_end = st.node_get("task-multi").unwrap().unwrap();
    assert!(collect_waiting_tags(&multi_end.tags).is_empty());
    assert!(!multi_end.has_tag("attention:decision"));

    // 5. `wake_router`-disabled fallback (`swarm.waiting_reconcile`) preserves full propagation,
    //    concurrent tracking, and auto-clear with zero `wake.deliver`.
    let no_wr = setup_swarm_store(vec!["wake_router".into()], 0);
    register_human(&no_wr, "owner");
    register_agent(&no_wr, "lead", &["lead"]);
    register_agent(&no_wr, "worker1", &["worker"]);
    create_task(&no_wr, "task-nw", "No wake router", TaskStatus::InProgress, 1);
    set_working_on(&no_wr, &agent("worker1"), Some("task-nw")).unwrap();
    let nw1 = mk_net_aod(
        &no_wr,
        "worker1",
        "nw1.example.com",
        vec!["role:human".into(), "agent:worker1".into()],
        "first",
    );
    let nw2 = mk_net_aod(
        &no_wr,
        "worker1",
        "nw2.example.com",
        vec!["role:human".into(), "agent:worker1".into()],
        "second",
    );
    assert!(no_wr.node_get("task-nw").unwrap().unwrap().has_tag("waiting:human:owner"));
    let before_nw_res = no_wr.head_seq().unwrap();
    resolve_tool_access_inbox_node(&no_wr, &human_caller(), &nw1, AoDDecision::Deny, None, None)
        .unwrap();
    assert!(no_wr.node_get("task-nw").unwrap().unwrap().has_tag("waiting:human:owner"));
    resolve_tool_access_inbox_node(
        &no_wr,
        &human_caller(),
        &nw2,
        AoDDecision::AllowOnce,
        None,
        None,
    )
    .unwrap();
    assert!(!no_wr.node_get("task-nw").unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(wake_pairs(&no_wr.events_since(before_nw_res, None).unwrap()).is_empty());
}

#[test]
fn task_correlation_verifies_hints_blocks_spoofing_and_cleans_terminal_tasks() {
    let st = setup_swarm_store(Vec::new(), 0);
    register_human(&st, "owner");
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker1", &["worker"]);
    register_agent(&st, "worker2", &["worker"]);
    create_task(&st, "task-assigned", "Assigned", TaskStatus::InProgress, 1);
    create_task(&st, "task-victim", "Victim", TaskStatus::InProgress, 1);
    create_task_in_store(
        &st,
        &agent("lead"),
        TaskCreateReq {
            id: Some("task-done".into()),
            title: "Done".into(),
            status: Some(TaskStatus::Done),
            priority: Some(1),
            channel: Some("main".into()),
            required_approvals: Some(0),
            ..Default::default()
        },
    )
    .expect("create done task");
    create_task(&st, "task-eph", "Ephemeral", TaskStatus::InProgress, 1);

    st.edge_put_kind(
        &agent("worker1"),
        "agent:worker1",
        &Handle::Node("task-assigned".into()),
        EDGE_KIND_ASSIGNED_TO,
    )
    .unwrap();
    set_working_on(&st, &agent("worker2"), Some("task-victim")).unwrap();

    // 1. Explicit `payload.task_id` verified via `assigned_to`, with `inbox_node_id`/`node_id`
    //    omitted so `ev.target` must be resolved as the inbox ID (not masked by `task_id`).
    let aod_hint = "inbox-hint-1";
    st.commit_as(
        &agent("worker1"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some(aod_hint.into()),
                tags: vec!["inbox".into(), "status:pending".into(), "attention:decision".into()],
                owner: "agent:worker1".into(),
                body: json!({
                    "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                    "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                    "status": "pending",
                    "principal": "worker1",
                    "tool": "run_shell_command",
                    "action": "net",
                    "scope": "net:hint.example.com",
                    "target": "hint.example.com",
                    "task_id": "task-assigned",
                }),
            },
            CommitOp::EmitEvent {
                kind: TOOL_ACCESS_REQUESTED_EVENT.into(),
                actor: "agent:worker1".into(),
                target: aod_hint.into(),
                payload: json!({ "status": "pending", "task_id": "task-assigned" }),
            },
        ],
    )
    .unwrap();
    assert!(st.node_get(aod_hint).unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(st.node_get("task-assigned").unwrap().unwrap().has_tag("waiting:human:owner"));

    // 2. Cross-task spoofed `payload.task_id` and cross-agent spoofed `principal` are ignored.
    for (id, principal) in [("inbox-spoof-task", "worker1"), ("inbox-spoof-agent", "worker2")] {
        st.commit_as(
            &agent("worker1"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["inbox".into(), "status:pending".into()],
                    owner: "agent:worker1".into(),
                    body: json!({
                        "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                        "inbox_kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                        "status": "pending",
                        "principal": principal,
                        "tool": "run_shell_command",
                        "scope": "net:spoof.example.com",
                        "task_id": "task-victim",
                    }),
                },
                CommitOp::EmitEvent {
                    kind: TOOL_ACCESS_REQUESTED_EVENT.into(),
                    actor: "agent:worker1".into(),
                    target: id.into(),
                    payload: json!({ "node_id": id, "status": "pending", "task_id": "task-victim" }),
                },
            ],
        )
        .unwrap();
    }
    assert!(!st.node_get("task-victim").unwrap().unwrap().has_tag("waiting:human:owner"));

    // 3. Terminal `task-done` is never stamped even when `working_on` points to it.
    set_working_on(&st, &agent("worker1"), Some("task-done")).unwrap();
    let aod_done = mk_net_aod(
        &st,
        "worker1",
        "done.example.com",
        vec!["role:human".into(), "agent:worker1".into()],
        "on done task",
    );
    assert!(st.node_get(&aod_done).unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(!st.node_get("task-done").unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(!has_live_node(&st, &task_ledger_sid("task-done")));

    // 4. `ephemeral_for:<task_id>` fallback links when `working_on` is absent, and closing the
    //    task cleans up both its `waiting:*` tag and its `swarm.waiting.aod.*` ledger nodes.
    actor_upsert(
        &st,
        &Caller::store(),
        ActorUpsertReq {
            id: Some("worker-eph".into()),
            handles: vec!["agent:worker-eph".into(), "role:worker".into()],
            tags: vec!["ephemeral".into(), "ephemeral_for:task-eph".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let aod_eph = mk_net_aod(
        &st,
        "worker-eph",
        "eph.example.com",
        vec!["role:human".into(), "agent:worker-eph".into()],
        "ephemeral fetch",
    );
    assert!(st.node_get("task-eph").unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(has_live_node(&st, &inbox_link_sid(&aod_eph)));
    let cur = st.node_get("task-eph").unwrap().unwrap();
    let mut tags: Vec<String> =
        cur.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
    tags.push("status:cancelled".into());
    let mut body = cur.body;
    body["status"] = json!("cancelled");
    st.node_put(
        &human("owner"),
        NodePutReq {
            id: Some("task-eph".into()),
            tags,
            body,
            expected_version: Some(cur.version),
        },
    )
    .unwrap();
    assert!(!st.node_get("task-eph").unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(!has_live_node(&st, &task_ledger_sid("task-eph")));
    assert!(!has_live_node(&st, &inbox_link_sid(&aod_eph)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_pending_approval_resume_wakes_only_requester_and_rejects_spoofs() {
    // Use the real 30s `AttentionCap` window to prove human-authored `tool_access_resolved`
    // wakes bypass burst coalescing immediately while keeping `urgent: false`.
    let st = setup_swarm_store(Vec::new(), 30_000);
    ensure_tool_grant_table(&st).unwrap();
    register_human(&st, "owner");
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker1", &["worker"]);
    register_agent(&st, "worker2", &["worker"]);
    create_task(&st, "task-net", "Async network task", TaskStatus::InProgress, 1);
    set_working_on(&st, &agent("worker1"), Some("task-net")).unwrap();

    // Prime `worker1`'s coalescing window with a leading-edge agent wake.
    st.emit_event(&agent("lead"), "ping", "agent:worker1", Some(json!({ "text": "hi" })))
        .unwrap();

    let mk_tool = |gi: impromptu_services::GetInput| {
        let mut ctx = Context::default();
        ctx.tool(
            Func::tool(
                json!({"name": "run_shell_command", "description": "shell", "parameters": {"type": "object"}}),
                |_| async { Ok(Output::text("ok")) },
            )
            .with_door(DoorClass::OneWay),
        );
        register_request_tool_access(
            &mut ctx,
            st.clone(),
            new_session_grant_cache(),
            "worker1",
            gi,
            BTreeSet::new(),
        );
        let tool = ctx.funcs.iter().find(|f| f.name == "request_tool_access").unwrap().clone();
        (Arc::new(ctx), tool)
    };

    let cases = [
        (
            "once.example.com",
            AoDDecision::AllowOnce,
            None,
            "approved",
            "allow_once",
            "net:once.example.com",
            "once.example.com",
            Some(true),
        ),
        (
            "sess.example.com",
            AoDDecision::AllowSession,
            None,
            "approved",
            "allow_session",
            "net:sess.example.com",
            "sess.example.com",
            Some(false),
        ),
        (
            "*.example.com",
            AoDDecision::Amend,
            Some("sub.example.com"),
            "approved",
            "amend",
            "net:sub.example.com",
            "sub.example.com",
            Some(false),
        ),
        (
            "deny.example.com",
            AoDDecision::Deny,
            None,
            "denied",
            "deny",
            "net:deny.example.com",
            "deny.example.com",
            None,
        ),
    ];

    for (
        idx,
        (req_target, decision, amended, exp_status, exp_decision, exp_scope, exp_target, exp_os),
    ) in cases.into_iter().enumerate()
    {
        let gi = store_get_input_handler(st.clone(), "worker1", None)
            .with_aod_wait_timeout(Duration::from_millis(40));
        let (ctx, tool) = mk_tool(gi);
        let before_req = st.head_seq().unwrap();
        let out = tool
            .invoke(
                Input::new(
                    "request_tool_access",
                    Event::new(
                        "tool",
                        json!({
                            "tool": "run_shell_command",
                            "action": "net",
                            "target": req_target,
                            "command": "curl -fsSL https://example.com/data",
                            "reason": "needed for @lead and @role:lead and @worker2 check",
                        }),
                    ),
                    1,
                )
                .with_ctx(ctx),
                None,
            )
            .await
            .unwrap();
        let resp: Value = serde_json::from_str(out.as_text().unwrap()).unwrap();
        assert_eq!(resp["status"], "pending_human_approval");
        let inbox_id = resp["inbox_node_id"].as_str().unwrap().to_string();
        assert!(st.node_get(&inbox_id).unwrap().unwrap().has_tag("waiting:role:owner"));
        assert!(st.node_get("task-net").unwrap().unwrap().has_tag("waiting:role:owner"));
        let req_wakes = wake_pairs(&st.events_since(before_req, None).unwrap());
        if idx == 0 {
            assert!(
                req_wakes.iter().all(|(t, r)| (t == "human:owner" || t == "role:owner") && r == "wait_opened"),
                "prose @mentions inside tool_access_request must not wake lead or worker2: {req_wakes:?}"
            );
        } else {
            assert!(
                req_wakes.iter().all(|(t, r)| (t == "human:owner" || t == "role:owner") && r == "wait_opened"),
                "unexpected request wakes: {req_wakes:?}"
            );
        }

        let before_res = st.head_seq().unwrap();
        let res = resolve_tool_access_inbox_node(
            &st,
            &human_caller(),
            &inbox_id,
            decision,
            amended,
            Some(900),
        )
        .unwrap();
        assert!(!st.node_get(&inbox_id).unwrap().unwrap().has_tag("waiting:role:owner"));
        assert!(!st.node_get("task-net").unwrap().unwrap().has_tag("waiting:role:owner"));

        let evs = st.events_since(before_res, None).unwrap();
        assert_eq!(
            wake_pairs(&evs),
            vec![("agent:worker1".into(), WAKE_REASON_TOOL_ACCESS_RESOLVED.into())],
            "expected exactly one direct wake for {exp_decision} (no double-wake or broadcast)"
        );
        let wake = events_of(&evs, EVENT_WAKE_DELIVER)[0];
        assert_eq!(wake.payload["urgent"], false);
        assert_eq!(wake.payload["node_id"], inbox_id);
        let detail = &wake.payload["tool_access"];
        assert_eq!(detail["inbox_id"], inbox_id);
        assert_eq!(detail["status"], exp_status);
        assert_eq!(detail["decision"], exp_decision);
        assert_eq!(detail["tool"], "run_shell_command");
        assert_eq!(detail["action"], "net");
        assert_eq!(detail["scope"], exp_scope);
        assert_eq!(detail["target"], exp_target);
        assert_eq!(detail["one_shot"], json!(exp_os));
        let summary = wake.payload["summary"].as_str().unwrap();
        for needle in [
            &format!("tool_access {exp_decision} ({inbox_id})"),
            "tool=run_shell_command",
            "action=net",
            &format!("scope={exp_scope}"),
            &format!("target={exp_target}"),
        ] {
            assert!(summary.contains(needle), "summary '{summary}' missing '{needle}'");
        }
        if let Some(os) = exp_os {
            let gid = res["grant_id"].as_str().unwrap();
            let exp = res["expires_at"].as_i64().unwrap();
            assert_eq!(detail["grant_id"], gid);
            assert_eq!(detail["expires_at"], exp);
            assert!(summary.contains(&format!("grant_id={gid}")));
            assert!(summary.contains(&format!("one_shot={os}")));
            assert!(summary.contains(&format!("expires_at={exp}")));
        } else {
            assert!(detail["grant_id"].is_null());
            assert!(detail["expires_at"].is_null());
        }

        // Duplicate replay of the human `tool_access.resolved` event is deduped per `inbox_id`.
        let before_dup = st.head_seq().unwrap();
        st.commit_as(
            &human_caller(),
            &[],
            &[CommitOp::EmitEvent {
                kind: TOOL_ACCESS_RESOLVED_EVENT.into(),
                actor: "human:owner".into(),
                target: inbox_id.clone(),
                payload: json!({
                    "inbox_node_id": inbox_id,
                    "status": exp_status,
                    "decision": exp_decision,
                }),
            }],
        )
        .unwrap();
        assert!(wake_pairs(&st.events_since(before_dup, None).unwrap()).is_empty());
    }

    // Turn cancellation via `CancellationToken` clears both inbox and task waits with zero wake.
    let cancel_tok = CancellationToken::new();
    let gi = store_get_input_handler(st.clone(), "worker1", Some(cancel_tok.clone()));
    let (ctx_c, tool_c) = mk_tool(gi);
    let st_bg = st.clone();
    let waiter = tokio::spawn(async move {
        for _ in 0..200 {
            let found = st_bg
                .node_query(NodeQuery { tags: vec!["inbox".into()], ..Default::default() })
                .unwrap()
                .into_iter()
                .find(|n| n.body["scope"] == "net:cancel.example.com");
            if let Some(n) = found {
                let task_waiting = st_bg
                    .node_get("task-net")
                    .unwrap()
                    .unwrap()
                    .has_tag("waiting:role:owner");
                if n.has_tag("waiting:role:owner") && task_waiting {
                    let seq = st_bg.head_seq().unwrap();
                    cancel_tok.cancel();
                    return (n.id, seq);
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("timed out waiting for cancel inbox node");
    });
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        tool_c.invoke(
            Input::new(
                "request_tool_access",
                Event::new(
                    "tool",
                    json!({
                        "tool": "run_shell_command",
                        "action": "net",
                        "target": "cancel.example.com",
                        "reason": "abort test",
                    }),
                ),
                2,
            )
            .with_ctx(ctx_c),
            None,
        ),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(err.contains("cancel"), "unexpected cancel err: {err}");
    let (cancel_id, before_cancel) = waiter.await.unwrap();
    assert!(!st.node_get(&cancel_id).unwrap().unwrap().has_tag("waiting:role:owner"));
    assert!(!st.node_get("task-net").unwrap().unwrap().has_tag("waiting:role:owner"));
    assert!(wake_pairs(&st.events_since(before_cancel, None).unwrap()).is_empty());

    // Spoof & rejection guards (use a fresh `window_ms = 0` store so nothing is hidden by buffering).
    let sg = setup_swarm_store(Vec::new(), 0);
    register_human(&sg, "owner");
    register_agent(&sg, "lead", &["lead"]);
    register_agent(&sg, "worker1", &["worker"]);
    register_agent(&sg, "worker2", &["worker"]);
    create_task(&sg, "task-sg", "Spoof guard", TaskStatus::InProgress, 1);
    set_working_on(&sg, &agent("worker1"), Some("task-sg")).unwrap();
    let pending_id = mk_net_aod(
        &sg,
        "worker1",
        "guard.example.com",
        vec!["role:human".into(), "agent:worker1".into()],
        "guard",
    );

    // Self, peer agent, and mixed-case `TOOL_ACCESS.RESOLVED` targeting `agent:worker1`/`role:lead`
    // must neither wake anyone nor clear the pending wait.
    let before_spoof = sg.head_seq().unwrap();
    for (caller, kind, target) in [
        (agent("worker1"), TOOL_ACCESS_RESOLVED_EVENT, pending_id.as_str()),
        (agent("worker2"), TOOL_ACCESS_RESOLVED_EVENT, pending_id.as_str()),
        (agent("worker1"), "TOOL_ACCESS.RESOLVED", "agent:worker1"),
        (agent("worker2"), "Tool_Access.Resolved", "role:lead"),
    ] {
        let actor = caller.principal.clone();
        sg.commit_as(
            &caller,
            &[],
            &[CommitOp::EmitEvent {
                kind: kind.into(),
                actor,
                target: target.into(),
                payload: json!({
                    "inbox_node_id": pending_id,
                    "status": "approved",
                    "decision": "allow_session",
                    "principal": "worker1",
                }),
            }],
        )
        .unwrap();
    }
    assert!(wake_pairs(&sg.events_since(before_spoof, None).unwrap()).is_empty());
    assert!(sg.node_get(&pending_id).unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(sg.node_get("task-sg").unwrap().unwrap().has_tag("waiting:human:owner"));

    // Agent-forged approved inbox node + `store` or human event (with non-human `resolved_by`),
    // conflicting status/decision, cancelled/expired, wrong kind, task tagged `inbox`, and
    // non-agent principals must all emit zero wakes.
    let bad_nodes = vec![
        (
            "bad-store-actor",
            vec!["inbox", "status:approved"],
            json!({"kind": INBOX_KIND_TOOL_ACCESS_REQUEST, "status": "approved", "decision": "allow_once", "principal": "worker1", "resolved_by": "human:owner"}),
            store_caller(),
            json!({"status": "approved", "decision": "allow_once"}),
        ),
        (
            "bad-resolved-by",
            vec!["inbox", "status:approved"],
            json!({"kind": INBOX_KIND_TOOL_ACCESS_REQUEST, "status": "approved", "decision": "allow_once", "principal": "worker1", "resolved_by": "agent:worker1"}),
            human_caller(),
            json!({"status": "approved", "decision": "allow_once"}),
        ),
        (
            "bad-tag-mismatch",
            vec!["inbox", "status:denied"],
            json!({"kind": INBOX_KIND_TOOL_ACCESS_REQUEST, "status": "approved", "decision": "allow_once", "principal": "worker1"}),
            human_caller(),
            json!({"status": "approved", "decision": "allow_once"}),
        ),
        (
            "bad-ev-mismatch",
            vec!["inbox", "status:denied"],
            json!({"kind": INBOX_KIND_TOOL_ACCESS_REQUEST, "status": "denied", "decision": "deny", "principal": "worker1"}),
            human_caller(),
            json!({"status": "approved", "decision": "allow_once"}),
        ),
        (
            "bad-decision-mismatch",
            vec!["inbox", "status:approved"],
            json!({"kind": INBOX_KIND_TOOL_ACCESS_REQUEST, "status": "approved", "decision": "deny", "principal": "worker1"}),
            human_caller(),
            json!({"status": "approved", "decision": "deny"}),
        ),
        (
            "bad-cancelled",
            vec!["inbox", "status:cancelled"],
            json!({"kind": INBOX_KIND_TOOL_ACCESS_REQUEST, "status": "cancelled", "decision": "cancelled", "principal": "worker1"}),
            human_caller(),
            json!({"status": "cancelled", "decision": "cancelled"}),
        ),
        (
            "bad-expired",
            vec!["inbox", "status:expired"],
            json!({"kind": INBOX_KIND_TOOL_ACCESS_REQUEST, "status": "expired", "principal": "worker1"}),
            human_caller(),
            json!({"status": "expired"}),
        ),
        (
            "bad-kind",
            vec!["inbox", "status:approved"],
            json!({"kind": INBOX_KIND_INPUT_REQUEST, "status": "approved", "principal": "worker1"}),
            human_caller(),
            json!({"status": "approved"}),
        ),
        (
            "bad-task-inbox",
            vec!["task", "inbox", "status:approved"],
            json!({"kind": INBOX_KIND_TOOL_ACCESS_REQUEST, "status": "approved", "principal": "worker1", "title": "not inbox"}),
            human_caller(),
            json!({"status": "approved"}),
        ),
    ];
    for (id, tags, body, caller, mut payload) in bad_nodes {
        sg.backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    owner: "agent:worker1".into(),
                    body,
                }],
            )
            .unwrap();
        payload["inbox_node_id"] = json!(id);
        let seq = sg.head_seq().unwrap();
        let actor = caller.principal.clone();
        sg.commit_as(
            &caller,
            &[],
            &[CommitOp::EmitEvent {
                kind: TOOL_ACCESS_RESOLVED_EVENT.into(),
                actor,
                target: id.into(),
                payload,
            }],
        )
        .unwrap();
        assert!(
            wake_pairs(&sg.events_since(seq, None).unwrap()).is_empty(),
            "unexpected wake for {id}"
        );
    }
    for (idx, bad_principal) in ["role:lead", "human:owner", "*", "all", "store", "human"]
        .into_iter()
        .enumerate()
    {
        let id = format!("bad-principal-{idx}");
        sg.backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags: vec!["inbox".into(), "status:approved".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "kind": INBOX_KIND_TOOL_ACCESS_REQUEST,
                        "status": "approved",
                        "decision": "allow_once",
                        "principal": bad_principal,
                    }),
                }],
            )
            .unwrap();
        let seq = sg.head_seq().unwrap();
        sg.commit_as(
            &human_caller(),
            &[],
            &[CommitOp::EmitEvent {
                kind: TOOL_ACCESS_RESOLVED_EVENT.into(),
                actor: "human:owner".into(),
                target: id.clone(),
                payload: json!({ "inbox_node_id": id, "status": "approved" }),
            }],
        )
        .unwrap();
        assert!(
            wake_pairs(&sg.events_since(seq, None).unwrap()).is_empty(),
            "unexpected wake for principal '{bad_principal}'"
        );
    }
}

#[test]
fn watchdog_honors_human_wait_on_tool_access_request() {
    let st = setup_swarm_store(Vec::new(), 0);
    st.seed_owner("human:owner").unwrap();
    register_human(&st, "owner");
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker1", &["worker"]);
    register_agent(&st, "worker2", &["worker"]);

    // P0 task with owned AoD wait.
    create_task(&st, "task-p0", "Urgent release fix", TaskStatus::InProgress, 0);
    set_working_on(&st, &agent("worker1"), Some("task-p0")).unwrap();
    let aod_p0 = mk_net_aod(
        &st,
        "worker1",
        "pkg.example.com",
        vec!["role:human".into(), "agent:worker1".into()],
        "fetch crate",
    );

    // P2 task with pre-existing explicit wait (`owned = false`).
    create_task(&st, "task-exp", "Needs decision too", TaskStatus::InProgress, 2);
    set_waiting_on(
        &st,
        &agent("lead"),
        SetWaitingOnReq {
            node_id: "task-exp".into(),
            add: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .unwrap();
    set_working_on(&st, &agent("worker2"), Some("task-exp")).unwrap();
    let _aod_exp = mk_net_aod(
        &st,
        "worker2",
        "docs.example.com",
        vec!["role:human".into(), "agent:worker2".into()],
        "read docs",
    );

    // Watchdog skips stall nudges (checkpoint & escalate) and never retires workers while their
    // `in_progress` task carries `waiting:human:*`, then resumes nudging once the AoD resolves.
    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        agent_stale_secs: 90,
        stall_checkpoint_secs: 300,
        stall_escalate_secs: 600,
        nudge_cooldown_secs: 180,
        ephemeral_idle_grace_secs: 60,
        escalation_target: "role:lead".into(),
        ..Default::default()
    });
    let base_ms = st.node_get("task-p0").unwrap().unwrap().updated_at;
    let r_waiting = wd.sweep(&st, &agent("lead"), base_ms + 900_000).unwrap();
    assert!(r_waiting.nudges.is_empty(), "waiting tasks must not get stall nudges");
    assert!(r_waiting.retired_workers.is_empty());

    resolve_tool_access_inbox_node(
        &st,
        &human_caller(),
        &aod_p0,
        AoDDecision::AllowOnce,
        None,
        None,
    )
    .unwrap();
    let after_ms = st.node_get("task-p0").unwrap().unwrap().updated_at;
    let r_after = wd.sweep(&st, &agent("lead"), after_ms + 350_000).unwrap();
    assert_eq!(r_after.nudges.len(), 1);
    assert_eq!(r_after.nudges[0].node_id, "task-p0");
    assert_eq!(r_after.nudges[0].kind, NudgeKind::Checkpoint);
    assert_eq!(r_after.nudges[0].target, "agent:worker1");
}

#[test]
fn oop_rpc_swarm_persists_aod_ledger_and_explicit_claim_across_sqlite_restart() {
    let bin = locate_swarm_bin();
    let dir = TempDir::new().unwrap();
    let plug_dir = dir.path().join("swarm");
    fs::create_dir_all(&plug_dir).unwrap();
    let rewritten = read_swarm_plugin_toml()
        .replace("cmd = [\"impromptu-swarm\"]", &format!("cmd = [\"{}\"]", bin.display()));
    fs::write(plug_dir.join("plugin.toml"), rewritten).unwrap();
    let cfg_path = dir.path().join("config.toml");
    fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.swarm]\nenabled = true\ngrant_manifest = true\n",
            plug_dir.display()
        ),
    )
    .unwrap();

    let db = dir.path().join("oop_aod_wait.db");
    let open = || {
        RpcStoreOpener::default()
            .with_config_path(Some(cfg_path.as_path()))
            .open(&StoreTarget::Sqlite(db.clone()))
            .expect("open OOP RPC SQLite store")
    };

    let (aod_owned, aod_claimed) = {
        let st = open();
        register_human(&st, "owner");
        register_agent(&st, "lead", &["lead"]);
        register_agent(&st, "worker1", &["worker"]);
        register_agent(&st, "worker2", &["worker"]);
        create_task(&st, "task-owned", "Owned AoD", TaskStatus::InProgress, 1);
        create_task(&st, "task-claimed", "Claimed AoD", TaskStatus::InProgress, 1);
        set_working_on(&st, &agent("worker1"), Some("task-owned")).unwrap();
        set_working_on(&st, &agent("worker2"), Some("task-claimed")).unwrap();
        let a1 = mk_net_aod(
            &st,
            "worker1",
            "rpc1.example.com",
            vec!["role:human".into(), "agent:worker1".into()],
            "rpc owned",
        );
        let a2 = mk_net_aod(
            &st,
            "worker2",
            "rpc2.example.com",
            vec!["role:human".into(), "agent:worker2".into()],
            "rpc claimed",
        );
        set_waiting_on(
            &st,
            &agent("worker2"),
            SetWaitingOnReq {
                node_id: "task-claimed".into(),
                add: vec!["human:owner".into()],
                reason: Some("explicit question over RPC".into()),
                ..Default::default()
            },
        )
        .unwrap();
        (a1, a2)
    };

    let reopened = open();
    assert!(reopened.node_get("task-owned").unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(reopened.node_get("task-claimed").unwrap().unwrap().has_tag("waiting:human:owner"));

    let before_res = reopened.head_seq().unwrap();
    resolve_tool_access_inbox_node(
        &reopened,
        &human_caller(),
        &aod_owned,
        AoDDecision::Amend,
        Some("api.rpc1.example.com"),
        Some(600),
    )
    .unwrap();
    resolve_tool_access_inbox_node(
        &reopened,
        &human_caller(),
        &aod_claimed,
        AoDDecision::Deny,
        None,
        None,
    )
    .unwrap();

    assert!(!reopened.node_get("task-owned").unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(reopened.node_get("task-claimed").unwrap().unwrap().has_tag("waiting:human:owner"));
    assert!(!has_live_node(&reopened, &task_ledger_sid("task-owned")));
    assert!(!has_live_node(&reopened, &task_ledger_sid("task-claimed")));
    let evs = reopened.events_since(before_res, None).unwrap();
    assert_eq!(
        wake_pairs(&evs),
        vec![
            ("agent:worker1".into(), WAKE_REASON_TOOL_ACCESS_RESOLVED.into()),
            ("agent:worker2".into(), WAKE_REASON_TOOL_ACCESS_RESOLVED.into()),
        ]
    );
    let w1_wake = events_of(&evs, EVENT_WAKE_DELIVER)
        .into_iter()
        .find(|e| e.target == "agent:worker1")
        .unwrap();
    assert_eq!(w1_wake.payload["tool_access"]["decision"], "amend");
    assert_eq!(w1_wake.payload["tool_access"]["scope"], "net:api.rpc1.example.com");
}

fn write_stub_imp(dir: &Path) -> (PathBuf, PathBuf) {
    let log_dir = dir.join("invocations");
    fs::create_dir_all(&log_dir).unwrap();
    let bin = dir.join("stub-imp.sh");
    let script = format!(
        r#"#!/bin/sh
set -eu
LOG_DIR="{log_dir}"
PRINCIPAL=""
RESUME=""
PROMPT=""
prev=""
expect_val=0
for a in "$@"; do
  if [ "$expect_val" = "1" ]; then
    case "$prev" in
      --principal) PRINCIPAL="$a" ;;
      --resume) RESUME="$a" ;;
      -p|--prompt) PROMPT="$a" ;;
    esac
    expect_val=0
    prev=""
    continue
  fi
  case "$a" in
    --principal|--role|--model|--stack|--resume|--state|--states|--store|--stores|--fork|--config|--skills|-p|--prompt)
      prev="$a"; expect_val=1 ;;
    *) prev="" ;;
  esac
done
ROUND="${{IMP_ROUND:-1}}"
OUT="$LOG_DIR/${{PRINCIPAL}}-r${{ROUND}}.log"
{{
  echo "PRINCIPAL=$PRINCIPAL"
  echo "RESUME=$RESUME"
  echo "ROUND=$ROUND"
  echo "ATTEMPT=${{IMP_ATTEMPT:-}}"
}} > "${{OUT}}.$$.tmp"
mv -f "${{OUT}}.$$.tmp" "$OUT"
PROMPT_OUT="$LOG_DIR/${{PRINCIPAL}}-r${{ROUND}}.prompt"
printf '%s' "$PROMPT" > "${{PROMPT_OUT}}.$$.tmp"
mv -f "${{PROMPT_OUT}}.$$.tmp" "$PROMPT_OUT"
if [ -n "${{XDG_STATE_HOME:-}}" ] && [ -n "$PRINCIPAL" ]; then
  TDIR="$XDG_STATE_HOME/impromptu/trajectories/2026-12-23"
  mkdir -p "$TDIR"
  TAPE="${{RESUME:-$TDIR/$PRINCIPAL.jsonl}}"
  printf '{{"round":%s,"principal":"%s"}}\n' "$ROUND" "$PRINCIPAL" >> "$TAPE"
fi
HOLD="$LOG_DIR/hold-${{PRINCIPAL}}"
while [ -f "$HOLD" ]; do
  sleep 0.02
done
RC_FILE="$LOG_DIR/rc-${{PRINCIPAL}}"
if [ -f "$RC_FILE" ]; then
  exit "$(cat "$RC_FILE")"
fi
exit 0
"#,
        log_dir = log_dir.display()
    );
    fs::write(&bin, script).unwrap();
    let mut perms = fs::metadata(&bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&bin, perms).unwrap();
    (bin, log_dir)
}

async fn wait_stopped(spawn: &Spawn, principal: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if !spawn.handle().is_running(principal) {
            tokio::time::sleep(Duration::from_millis(30)).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for '{principal}' to stop");
}

fn load_ledger(st: &Store) -> (Value, DispatchLedger) {
    let sid = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    let node = st.node_get(&sid).unwrap().expect("dispatch ledger exists");
    assert!(
        serde_json::to_vec(&node.body).unwrap().len()
            <= impromptu_swarm::MAX_DISPATCH_STATE_NODE_BYTES,
        "dispatch state header exceeded 2 KiB cap"
    );
    let parsed =
        impromptu_swarm::load_dispatch_ledger_from_node(st, &node, "agent:lead").unwrap();
    let raw = serde_json::to_value(&parsed).unwrap();
    (raw, parsed)
}

fn put_dispatch_task(st: &Store, id: &str, scope: &str) {
    st.node_put(
        &agent("lead"),
        NodePutReq {
            id: Some(id.into()),
            tags: vec!["task".into(), "status:todo".into(), "swarm".into()],
            body: json!({
                "title": format!("Task {id}"),
                "description": format!("Run {id}"),
                "status": "todo",
                "priority": 1,
                "channel": "main",
                "file_scopes": [scope],
                "created_ms": 1_000,
            }),
            expected_version: None,
        },
    )
    .unwrap();
}

#[tokio::test]
async fn task_dispatcher_pauses_and_resumes_same_principal_and_includes_prompt_guidance() {
    // Rollback safety: `awaiting_tool_access` is omitted when `false`.
    let default_slot_json = serde_json::to_value(RoleSlotState::default()).unwrap();
    assert!(default_slot_json.get("awaiting_tool_access").is_none());

    let root = TempDir::new().unwrap();
    let (stub_imp, log_dir) = write_stub_imp(root.path());
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[roles.worker]
model = "model-worker-v1"

[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
require_review_approval = true

[swarm.pools.lead]
lifecycle = "standing"

[swarm.pools.worker]
lifecycle = "scoped"
scope = "task"
binding = "task_claim"
max_concurrent = 4
workspace_mode = "none"
"#,
    )
    .unwrap();

    let st = setup_swarm_store(Vec::new(), 0);
    st.seed_owner("human:owner").unwrap();
    register_human(&st, "owner");
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: "proc".into(),
        imp_binary: stub_imp,
        config_path: Some(cfg_path.clone()),
        allow_custom_cmd: false,
        state_dir: Some(root.path().join("spawn_state")),
        ..SpawnConfig::default()
    });
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(st.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host()));
    let mut ctx = Context::new();
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();
    let mut cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    cfg.auto_promote_approved = false;
    let dispatcher = TaskDispatcher::new(st.clone(), spawn.handle(), cfg).unwrap();

    // 1. Dispatch `t1`, hold worker while it opens a pending `tool_access_request`, then exit 0.
    put_dispatch_task(&st, "t1", "packages/swarm/a.rs");
    let hold_t1 = log_dir.join("hold-worker-t1");
    fs::write(&hold_t1, "").unwrap();
    let s1 = dispatcher.run_once().await.unwrap();
    assert_eq!(s1.dispatched.len(), 1);
    assert_eq!(s1.dispatched[0].worker_id, "worker-t1");

    let aod_t1 = mk_net_aod(
        &st,
        "worker-t1",
        "registry.example.com",
        vec!["role:human".into(), "agent:worker-t1".into()],
        "fetch package metadata",
    );
    assert!(st.node_get("t1").unwrap().unwrap().has_tag("waiting:human:owner"));
    fs::remove_file(&hold_t1).unwrap();
    wait_stopped(&spawn, "worker-t1").await;

    // Verify worker prompt includes the concise single-sentence network escalation rule.
    let r1_prompt = fs::read_to_string(log_dir.join("worker-t1-r1.prompt")).unwrap();
    for needle in [
        "[safe_shell:network_blocked]",
        "request_tool_access(tool=\"run_shell_command\", action=\"net\", target=\"<domain>\", command=\"...\", reason=\"...\")",
        "wait(kinds=[\"tool_access.resolved\"], targets=[\"node:<inbox_node_id>\"], since_seq=...)",
        "without looping or bypassing the sandbox",
    ] {
        assert!(r1_prompt.contains(needle), "worker prompt missing '{needle}'");
    }

    // Sweeping while pending holds `t1` without charging `consecutive_failures` or spawning `-a2`.
    let s2 = dispatcher.run_once().await.unwrap();
    assert!(s2.dispatched.is_empty());
    assert!(!s2.retired_principals.iter().any(|p| p == "worker-t1"));
    let t1_node = st.node_get("t1").unwrap().unwrap();
    assert_eq!(status_of(&t1_node.tags, &t1_node.body).as_deref(), Some("in_progress"));
    assert!(t1_node.has_tag("waiting:human:owner"));
    let (_, ledger2) = load_ledger(&st);
    let rec1 = &ledger2.tasks["t1"];
    assert_eq!(rec1.consecutive_failures, 0);
    let slot1 = rec1.role_slots.values().next().unwrap();
    assert!(slot1.awaiting_tool_access);
    assert!(slot1.resumable);
    assert!(!slot1.pending_resume);
    assert_eq!(slot1.last_outcome, Some(RunOutcome::Interrupted));

    // A second sweep while still pending stays paused.
    let s2b = dispatcher.run_once().await.unwrap();
    assert!(s2b.dispatched.is_empty());
    assert_eq!(load_ledger(&st).1.tasks["t1"].consecutive_failures, 0);

    // Human approves `AllowSession`: grant is bound to `worker-t1`, and next sweep resumes the
    // exact same principal `worker-t1` (round 2, attempt 1, same tape, 0 failures).
    resolve_tool_access_inbox_node(
        &st,
        &human_caller(),
        &aod_t1,
        AoDDecision::AllowSession,
        None,
        Some(1800),
    )
    .unwrap();
    let grants = list_active_tool_grants(&st, Some("worker-t1"), st.now_ms()).unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].scope, "net:registry.example.com");

    let s3 = dispatcher.run_once().await.unwrap();
    assert_eq!(s3.dispatched.len(), 1);
    assert_eq!(s3.dispatched[0].worker_id, "worker-t1");
    assert!(s3.dispatched[0].resumed);
    let (raw3, ledger3) = load_ledger(&st);
    assert_eq!(ledger3.tasks["t1"].consecutive_failures, 0);
    let slot3_raw = raw3["tasks"]["t1"]["role_slots"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    assert!(slot3_raw.get("awaiting_tool_access").is_none());
    wait_stopped(&spawn, "worker-t1").await;

    let r2_log = fs::read_to_string(log_dir.join("worker-t1-r2.log")).unwrap();
    assert!(r2_log.contains("ATTEMPT=1"), "got: {r2_log}");
    assert!(r2_log.contains("worker-t1.jsonl"), "expected --resume same tape, got: {r2_log}");
    let r2_prompt = fs::read_to_string(log_dir.join("worker-t1-r2.prompt")).unwrap();
    assert!(r2_prompt.contains("Pending `tool_access_request` approval is no longer open"));

    let cancel_task = |id: &str| {
        let cur = st.node_get(id).unwrap().unwrap();
        let mut tags: Vec<String> =
            cur.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
        tags.push("status:cancelled".into());
        let mut body = cur.body;
        body["status"] = json!("cancelled");
        st.node_put(
            &human("owner"),
            NodePutReq { id: Some(id.into()), tags, body, expected_version: Some(cur.version) },
        )
        .unwrap();
    };

    // Exiting cleanly again with no new approval records a normal failure (no infinite loop).
    let _ = dispatcher.run_once().await.unwrap();
    assert_eq!(load_ledger(&st).1.tasks["t1"].consecutive_failures, 1);
    cancel_task("t1");

    // 2. Race: human approves after clean exit BEFORE `run_once()` sweeps -> still resumes `worker-t2`.
    put_dispatch_task(&st, "t2", "packages/swarm/b.rs");
    let hold_t2 = log_dir.join("hold-worker-t2");
    fs::write(&hold_t2, "").unwrap();
    let s4 = dispatcher.run_once().await.unwrap();
    assert!(s4.dispatched.iter().any(|d| d.worker_id == "worker-t2"));
    let aod_t2 = mk_net_aod(
        &st,
        "worker-t2",
        "race.example.com",
        vec!["role:human".into(), "agent:worker-t2".into()],
        "race approval",
    );
    fs::remove_file(&hold_t2).unwrap();
    wait_stopped(&spawn, "worker-t2").await;
    resolve_tool_access_inbox_node(
        &st,
        &human_caller(),
        &aod_t2,
        AoDDecision::AllowOnce,
        None,
        None,
    )
    .unwrap();
    let s5 = dispatcher.run_once().await.unwrap();
    let t2_disp = s5.dispatched.iter().find(|d| d.task_id == "t2").expect("t2 resumed");
    assert_eq!(t2_disp.worker_id, "worker-t2");
    assert!(t2_disp.resumed);
    assert_eq!(load_ledger(&st).1.tasks["t2"].consecutive_failures, 0);
    wait_stopped(&spawn, "worker-t2").await;
    cancel_task("t2");

    // 3. Unclean crash (`rc = 1`) while a `tool_access_request` is pending still counts as failure.
    put_dispatch_task(&st, "t3", "packages/swarm/c.rs");
    let hold_t3 = log_dir.join("hold-worker-t3");
    fs::write(&hold_t3, "").unwrap();
    fs::write(log_dir.join("rc-worker-t3"), "1").unwrap();
    let s6 = dispatcher.run_once().await.unwrap();
    assert!(s6.dispatched.iter().any(|d| d.worker_id == "worker-t3"));
    let _ = mk_net_aod(
        &st,
        "worker-t3",
        "crash.example.com",
        vec!["role:human".into(), "agent:worker-t3".into()],
        "crash while pending",
    );
    fs::remove_file(&hold_t3).unwrap();
    wait_stopped(&spawn, "worker-t3").await;
    let _ = dispatcher.run_once().await.unwrap();
    let rec3 = &load_ledger(&st).1.tasks["t3"];
    assert_eq!(rec3.consecutive_failures, 1);
    assert!(!rec3.role_slots.values().next().unwrap().awaiting_tool_access);
}

#[test]
fn brokered_inbox_decision_request_does_not_wake_as_human_post_or_mention() {
    let st = setup_swarm_store(Vec::new(), 0);
    register_human(&st, "owner");
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker2", &["worker"]);
    st.node_put(
        &store_caller(),
        NodePutReq {
            id: Some("channel:main".into()),
            tags: vec!["channel".into()],
            body: json!({
                "name": "main",
                "wake_on_human_posts": true,
                "lead": "agent:lead",
            }),
            expected_version: None,
        },
    )
    .unwrap();

    let inbox_id = "inbox-sess-lead-1-ix-1";
    let before_open = st.head_seq().unwrap();
    let open_body = json!({
        "inbox_kind": "decision_request",
        "blocked_kind": "tool_access_request",
        "status": "pending",
        "decision_status": "open",
        "interaction_id": "ix-1",
        "session_id": "sess-lead-1",
        "agent_id": "lead-claude",
        "runtime_id": "claude",
        "principal": "agent:lead",
        "requested_by": "agent:lead",
        "thread_id": "msg-1",
        "channel": "main",
        "title": "Run shell command",
        "prompt": "echo hi @lead @worker2",
        "context": "Agent 'lead-claude' requested permission for @lead and @worker2",
        "payload": {
            "tool_name": "Bash",
            "input_preview": { "command": "echo hi @lead @worker2" }
        }
    });
    st.node_put(
        &agent("lead"),
        NodePutReq {
            id: Some(inbox_id.into()),
            tags: vec![
                "inbox".into(),
                "decision:v1".into(),
                "inbox_kind:decision_request".into(),
                "status:pending".into(),
                "attention:decision".into(),
                "thread:msg-1".into(),
            ],
            body: open_body.clone(),
            expected_version: None,
        },
    )
    .unwrap();
    let open_wakes = wake_pairs(&st.events_since(before_open, None).unwrap());
    assert!(
        open_wakes.iter().all(|(t, _)| t != "agent:lead" && t != "agent:worker2"),
        "opening brokered permission decision must not wake agents via prose mentions: {open_wakes:?}"
    );

    // Human clicks Allow once (PatchNode / PutNode transitioning to responded).
    let before_resolve = st.head_seq().unwrap();
    let mut resolved_body = open_body;
    resolved_body["status"] = json!("responded");
    resolved_body["decision_status"] = json!("answered");
    resolved_body["chosen_option_id"] = json!("allow_once");
    resolved_body["answered_by"] = json!("human:owner");
    resolved_body["text"] = json!("allow_once @worker2");
    st.node_put(
        &human_caller(),
        NodePutReq {
            id: Some(inbox_id.into()),
            tags: vec![
                "inbox".into(),
                "decision:v1".into(),
                "inbox_kind:decision_request".into(),
                "status:responded".into(),
                "thread:msg-1".into(),
            ],
            body: resolved_body,
            expected_version: None,
        },
    )
    .unwrap();
    let resolve_wakes = wake_pairs(&st.events_since(before_resolve, None).unwrap());
    assert!(
        resolve_wakes
            .iter()
            .all(|(t, r)| (t != "agent:lead" && t != "agent:worker2") || (r != "human_post" && r != "mention")),
        "resolving brokered permission decision must not emit spurious human_post/mention wake: {resolve_wakes:?}"
    );

    // Also cover non-permission brokered interaction (question with interaction_id + session_id).
    let q_id = "inbox-sess-lead-1-ix-q";
    let before_q = st.head_seq().unwrap();
    st.node_put(
        &human_caller(),
        NodePutReq {
            id: Some(q_id.into()),
            tags: vec![
                "inbox".into(),
                "decision:v1".into(),
                "inbox_kind:decision_request".into(),
                "status:responded".into(),
            ],
            body: json!({
                "inbox_kind": "decision_request",
                "blocked_kind": "input_request",
                "status": "responded",
                "decision_status": "answered",
                "interaction_id": "ix-q",
                "session_id": "sess-lead-1",
                "channel": "main",
                "text": "yes @lead",
            }),
            expected_version: None,
        },
    )
    .unwrap();
    let q_wakes = wake_pairs(&st.events_since(before_q, None).unwrap());
    assert!(
        q_wakes
            .iter()
            .all(|(t, r)| t != "agent:lead" || (r != "human_post" && r != "mention")),
        "resolving brokered interaction question must not emit spurious human_post/mention wake: {q_wakes:?}"
    );
}

#[test]
fn paused_resumable_decision_answered_wakes_owner_once_while_live_stays_silent() {
    // Use real 30s AttentionCap window to verify human-authored paused decision wakes bypass coalescing.
    let st = setup_swarm_store(Vec::new(), 30_000);
    register_human(&st, "owner");
    register_agent(&st, "lead", &["lead"]);
    register_agent(&st, "worker2", &["worker"]);
    st.node_put(
        &store_caller(),
        NodePutReq {
            id: Some("channel:main".into()),
            tags: vec!["channel".into()],
            body: json!({ "name": "main", "wake_on_human_posts": true, "lead": "agent:lead" }),
            expected_version: None,
        },
    )
    .unwrap();
    st.node_put(
        &human_caller(),
        NodePutReq {
            id: Some("msg-1".into()),
            tags: vec!["message".into(), "channel:main".into()],
            body: json!({ "body": "run it", "channel": "main" }),
            expected_version: None,
        },
    )
    .unwrap();

    let mk_answered = |id: &str, mode: &str, dec_status: &str, opt: &str, answered_by: &str| {
        json!({
            "inbox_kind": "decision_request",
            "blocked_kind": "tool_access_request",
            "status": "responded",
            "decision_status": dec_status,
            "resumable": true,
            "delivery_mode": mode,
            "interaction_id": id,
            "session_id": "sess-lead-1",
            "agent_id": "lead-claude",
            "runtime_id": "claude",
            "principal": "agent:agents",
            "requested_by": "agent:agents",
            "thread_id": "msg-1",
            "channel": "main",
            "chosen_option_id": opt,
            "answered_by": answered_by,
            "resolved_by": answered_by,
            "prompt": "echo hi @worker2",
            "resume_context": {
                "agent_principal": "agent:lead",
                "runtime_id": "claude",
                "session_id": "sess-lead-1",
                "thread_id": "msg-1",
                "channel": "main",
                "origin_message_id": "msg-1",
                "tool": "Bash",
                "scope_key": "Bash:exact:touch /tmp/x"
            }
        })
    };
    let commit_answer = |id: &str, caller: &Caller, body: Value, opt: &str| {
        let mut seed = body.clone();
        seed["status"] = json!("pending");
        seed["decision_status"] = json!("open");
        if let Some(m) = seed.as_object_mut() {
            m.remove("chosen_option_id");
            m.remove("answered_by");
            m.remove("resolved_by");
        }
        st.node_put(
            &agent("agents"),
            NodePutReq {
                id: Some(id.into()),
                tags: vec![
                    "inbox".into(),
                    "decision:v1".into(),
                    "inbox_kind:decision_request".into(),
                    "status:pending".into(),
                    "attention:decision".into(),
                    "thread:msg-1".into(),
                ],
                body: seed,
                expected_version: None,
            },
        )
        .unwrap();
        st.commit_as(
            caller,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec![
                        "inbox".into(),
                        "decision:v1".into(),
                        "inbox_kind:decision_request".into(),
                        "status:responded".into(),
                        "thread:msg-1".into(),
                    ],
                    owner: "agent:agents".into(),
                    body,
                },
                CommitOp::EmitEvent {
                    kind: "decision.answered".into(),
                    actor: caller.principal.clone(),
                    target: id.into(),
                    payload: json!({
                        "node_id": id,
                        "request_id": id,
                        "status": "responded",
                        "decision_status": "answered",
                        "chosen_option_id": opt,
                        "actor": caller.principal,
                    }),
                },
                CommitOp::EmitEvent {
                    kind: "decision.resolved".into(),
                    actor: caller.principal.clone(),
                    target: id.into(),
                    payload: json!({
                        "node_id": id,
                        "request_id": id,
                        "status": "responded",
                        "decision_status": "answered",
                        "chosen_option_id": opt,
                        "resolved_by": caller.principal,
                    }),
                },
            ],
        )
        .unwrap();
    };

    // 1. Live fast-path resolution -> ZERO wakes to lead or worker2 (RC-5 invariant).
    let b_live = st.head_seq().unwrap();
    commit_answer(
        "inbox-live-1",
        &human_caller(),
        mk_answered("ix-live", "live", "answered", "allow_once", "human:owner"),
        "allow_once",
    );
    let live_wakes: Vec<_> = wake_pairs(&st.events_since(b_live, None).unwrap())
        .into_iter()
        .filter(|(t, _)| t == "agent:lead" || t == "agent:worker2")
        .collect();
    assert!(live_wakes.is_empty(), "live resolution must emit zero agent wakes: {live_wakes:?}");

    // 2. Paused resumable resolution by human -> exactly ONE tool_access_resolved wake to agent:lead
    //    (even though principal is agent:agents and prompt mentions @worker2).
    let b_paused = st.head_seq().unwrap();
    commit_answer(
        "inbox-paused-1",
        &human_caller(),
        mk_answered("ix-paused", "paused", "answered", "allow_once", "human:owner"),
        "allow_once",
    );
    let paused_evs = st.events_since(b_paused, None).unwrap();
    let paused_wakes: Vec<_> = wake_pairs(&paused_evs)
        .into_iter()
        .filter(|(t, _)| t == "agent:lead" || t == "agent:worker2")
        .collect();
    assert_eq!(
        paused_wakes,
        vec![("agent:lead".into(), WAKE_REASON_TOOL_ACCESS_RESOLVED.into())]
    );
    let deliver = paused_evs
        .iter()
        .find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:lead")
        .expect("wake.deliver");
    assert_eq!(deliver.payload["node_id"], "inbox-paused-1");
    assert_eq!(deliver.payload["thread_id"], "msg-1");
    assert_eq!(deliver.payload["tool_access"]["decision"], "allow_once");
    assert_eq!(deliver.payload["tool_access"]["resumed"], true);
    assert_eq!(deliver.payload["tool_access"]["one_shot"], true);

    // 3. Replayed decision.answered + paired wait.resolved -> ZERO duplicate wakes.
    let b_dup = st.head_seq().unwrap();
    st.commit_as(
        &human_caller(),
        &[],
        &[CommitOp::EmitEvent {
            kind: "decision.answered".into(),
            actor: "human:owner".into(),
            target: "inbox-paused-1".into(),
            payload: json!({
                "node_id": "inbox-paused-1",
                "status": "responded",
                "decision_status": "answered",
                "chosen_option_id": "allow_once",
            }),
        }],
    )
    .unwrap();
    st.commit_as(
        &store_caller(),
        &[],
        &[CommitOp::EmitEvent {
            kind: EVENT_WAIT_RESOLVED.into(),
            actor: STORE_PRINCIPAL.into(),
            target: "inbox-paused-1".into(),
            payload: json!({
                "node_id": "inbox-paused-1",
                "requester": "agent:lead",
                "resolved_by": "human:owner",
                "reason": "decided",
            }),
        }],
    )
    .unwrap();
    let dup_wakes: Vec<_> = wake_pairs(&st.events_since(b_dup, None).unwrap())
        .into_iter()
        .filter(|(t, _)| t == "agent:lead")
        .collect();
    assert!(dup_wakes.is_empty(), "duplicate/wait.resolved must not re-wake: {dup_wakes:?}");

    // 4. Spoofed non-human actor and already-resolved decision -> ZERO wakes.
    let b_spoof = st.head_seq().unwrap();
    commit_answer(
        "inbox-spoof-1",
        &agent("worker2"),
        mk_answered("ix-spoof", "paused", "answered", "allow_once", "agent:worker2"),
        "allow_once",
    );
    commit_answer(
        "inbox-done-1",
        &human_caller(),
        mk_answered("ix-done", "paused", "resolved", "deny", "human:owner"),
        "deny",
    );
    let spoof_wakes: Vec<_> = wake_pairs(&st.events_since(b_spoof, None).unwrap())
        .into_iter()
        .filter(|(t, _)| t == "agent:lead")
        .collect();
    assert!(spoof_wakes.is_empty(), "spoofed/already-resolved must not wake: {spoof_wakes:?}");
}

#[test]
fn brokered_permission_decision_opens_owner_wait_links_thread_propagates_task_and_clears() {
    let st = setup_swarm_store(vec!["wake_router".into()], 60_000);
    register_human(&st, "owner");
    register_human(&st, "alice");
    register_agent(&st, "lead", &["lead"]);
    st.node_put(
        &human("alice"),
        NodePutReq {
            id: Some("msg-root".into()),
            tags: vec!["message".into(), "channel:ops".into()],
            body: json!({ "text": "please edit foo", "channel": "ops", "author": "human:alice" }),
            expected_version: None,
        },
    )
    .unwrap();
    create_task(&st, "task-perm", "Edit foo", TaskStatus::InProgress, 1);
    set_working_on(&st, &agent("lead"), Some("task-perm")).unwrap();

    let open_perm = |id: &str, iid: &str, with_task: bool| {
        let mut body = json!({
            "inbox_kind": "decision_request",
            "blocked_kind": "tool_access_request",
            "status": "pending",
            "decision_status": "open",
            "attention_reason": "decision",
            "request_id": id,
            "interaction_id": iid,
            "session_id": "asess-1",
            "agent_id": "lead-claude",
            "runtime_id": "claude",
            "principal": "agent:lead",
            "requested_by": "agent:lead",
            "thread_id": "msg-root",
            "origin_message_id": "msg-root",
            "channel": "ops",
        });
        if with_task {
            body["task_id"] = json!("task-perm");
        }
        let mut ev_payload = body.clone();
        ev_payload["node_id"] = json!(id);
        ev_payload["handles"] = json!(["role:human", "agent:lead", format!("node:{id}")]);
        st.commit_as(
            &agent("lead"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(id.into()),
                    owner: "agent:lead".into(),
                    tags: vec![
                        "inbox".into(),
                        "decision:v1".into(),
                        "inbox_kind:decision_request".into(),
                        "status:pending".into(),
                        "attention:decision".into(),
                        "thread:msg-root".into(),
                    ],
                    body,
                },
                CommitOp::EmitEvent {
                    kind: "decision.requested".into(),
                    actor: "agent:lead".into(),
                    target: id.into(),
                    payload: ev_payload,
                },
            ],
        )
        .unwrap();
    };

    // 1. Open brokered permission -> solo fallback is waiting:human:owner (not origin author alice),
    //    list_active_waits links it to msg-root in channel ops, and linked active task gets wait.
    open_perm("inbox-asess-1-p1", "p1", true);
    let inbox = st.node_get("inbox-asess-1-p1").unwrap().unwrap();
    assert_eq!(
        collect_waiting_tags(&inbox.tags),
        BTreeSet::from(["waiting:human:owner".to_string()]),
        "brokered permission must fall back to waiting:human:owner on solo store"
    );
    let task = st.node_get("task-perm").unwrap().unwrap();
    assert_eq!(
        collect_waiting_tags(&task.tags),
        BTreeSet::from(["waiting:human:owner".to_string()]),
        "brokered permission must propagate wait to linked active task"
    );
    assert_eq!(classify_human_attention(&task), Some(AttentionReason::Decision));
    let snap = list_active_waits(&st).unwrap();
    let item = snap.items.iter().find(|i| i.node_id == "inbox-asess-1-p1").expect("inbox in list_active_waits");
    assert_eq!(item.thread_id.as_deref(), Some("msg-root"));
    assert_eq!(item.linked_message_ids, vec!["msg-root".to_string()]);
    assert_eq!(item.channel.as_deref(), Some("ops"));

    // 2. Answer via decision.answered -> clears both inbox and task waits.
    let mut answered = inbox.body.clone();
    answered["status"] = json!("responded");
    answered["decision_status"] = json!("answered");
    answered["resolved_by"] = json!("human:owner");
    st.commit_as(
        &human_caller(),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("inbox-asess-1-p1".into()),
                owner: inbox.owner.clone(),
                tags: vec!["inbox".into(), "decision:v1".into(), "status:responded".into(), "waiting:human:owner".into()],
                body: answered,
            },
            CommitOp::EmitEvent {
                kind: "decision.answered".into(),
                actor: "human:owner".into(),
                target: "inbox-asess-1-p1".into(),
                payload: json!({ "node_id": "inbox-asess-1-p1", "status": "responded", "decision_status": "answered", "actor": "human:owner" }),
            },
        ],
    )
    .unwrap();
    assert!(collect_waiting_tags(&st.node_get("inbox-asess-1-p1").unwrap().unwrap().tags).is_empty());
    assert!(collect_waiting_tags(&st.node_get("task-perm").unwrap().unwrap().tags).is_empty());
    assert!(list_active_waits(&st).unwrap().items.is_empty());

    // 3. Open second permission and expire/cancel via decision.closed -> clears cleanly.
    open_perm("inbox-asess-1-p2", "p2", true);
    assert!(!collect_waiting_tags(&st.node_get("task-perm").unwrap().unwrap().tags).is_empty());
    let inbox2 = st.node_get("inbox-asess-1-p2").unwrap().unwrap();
    let mut closed = inbox2.body.clone();
    closed["status"] = json!("cancelled");
    closed["decision_status"] = json!("cancelled");
    st.commit_as(
        &agent("lead"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("inbox-asess-1-p2".into()),
                owner: inbox2.owner.clone(),
                tags: vec!["inbox".into(), "decision:v1".into(), "status:cancelled".into(), "waiting:human:owner".into()],
                body: closed,
            },
            CommitOp::EmitEvent {
                kind: "decision.closed".into(),
                actor: "agent:lead".into(),
                target: "inbox-asess-1-p2".into(),
                payload: json!({ "node_id": "inbox-asess-1-p2", "status": "cancelled", "decision_status": "cancelled" }),
            },
        ],
    )
    .unwrap();
    assert!(collect_waiting_tags(&st.node_get("inbox-asess-1-p2").unwrap().unwrap().tags).is_empty());
    assert!(collect_waiting_tags(&st.node_get("task-perm").unwrap().unwrap().tags).is_empty());
    assert!(list_active_waits(&st).unwrap().items.is_empty());
}

//! Behavioral tests for `WakeRouter` (S1.2): `@role:lead` escalation filtering and non-waking
//! `wake.preview` emission, unmentioned `human:*` channel-lead routing, sticky `actor_opt_outs`
//! parity across `mentions_only` and `hybrid` modes, no auto-subscribe, self-suppression,
//! fail-closed config parsing, and OOP `impromptu-swarm` parity with unmodified `plugin.toml`.

mod support;
#[allow(unused_imports)]
use support::configure_swarm_store;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use impromptu_core::Event;
use impromptu_core::plugin::HostContext;
use impromptu_store::{
    in_memory_store, watch_since, Caller, Handle, NodePutReq, Store, StoreEvent, StoreWatchFilter,
    EVENT_STORE_COMMIT_AFTER,
};
use impromptu_swarm::edges::{channel_subscribe, channel_unsubscribe, ChannelSubReq};
use impromptu_tasks::{TaskCreateReq, TaskStatus, TaskUpdateReq};
#[derive(Debug, Clone)]
#[allow(dead_code)]
struct TestTaskOut {
    task: impromptu_store::Node,
    thread_id: Option<String>,
    owner: Option<String>,
    reviewers: Vec<String>,
    origins: Vec<String>,
    origin_message_id: Option<String>,
    origin_thread_id: Option<String>,
    audit_post_id: Option<String>,
}
fn parse_task_err(e: String) -> impromptu_store::CommitError {
    if let Some(rest) = e.strip_prefix("commit vetoed by '") {
        if let Some((plugin, reason)) = rest.split_once("': ") {
            return impromptu_store::CommitError::Vetoed { func: plugin.into(), reason: reason.into() };
        }
    }
    if let Some(m) = e.strip_prefix("PermissionDenied: ") {
        impromptu_store::CommitError::PermissionDenied(m.into())
    } else if let Some(m) = e.strip_prefix("PreconditionFailed: ") {
        impromptu_store::CommitError::PreconditionFailed(m.into())
    } else if let Some(m) = e.strip_prefix("Validation: ") {
        impromptu_store::CommitError::Validation(m.into())
    } else if let Some(m) = e.strip_prefix("NotFound: ") {
        impromptu_store::CommitError::Validation(m.into())
    } else if e.contains("version mismatch") || e.contains("already exists") || e.contains("already owned") || e.contains("cannot claim") {
        impromptu_store::CommitError::PreconditionFailed(e)
    } else if e.contains("not permitted") || e.contains("permission") || e.contains("ChannelPolicy") || e.contains("ReviewGate") {
        impromptu_store::CommitError::PermissionDenied(e)
    } else {
        impromptu_store::CommitError::Validation(e)
    }
}
fn wrap_task_resp(view: impromptu_tasks::TaskView, node: impromptu_store::Node) -> TestTaskOut {
    let thread_id = view.thread_id.or_else(|| Some(node.id.clone()));
    TestTaskOut {
        thread_id,
        owner: view.owner,
        reviewers: view.reviewers,
        origins: node
            .body
            .get("origins")
            .and_then(serde_json::Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        origin_message_id: view.origin_message_id,
        origin_thread_id: view.origin_thread_id,
        audit_post_id: None,
        task: node,
    }
}
fn task_create(
    store: &Store,
    caller: &Caller,
    req: impromptu_tasks::TaskCreateReq,
) -> Result<TestTaskOut, impromptu_store::CommitError> {
    impromptu_tasks::create_task_in_store(store, caller, req)
        .map(|r| wrap_task_resp(r.task, r.node))
        .map_err(parse_task_err)
}
#[allow(dead_code)]
fn task_update(
    store: &Store,
    caller: &Caller,
    req: impromptu_tasks::TaskUpdateReq,
) -> Result<TestTaskOut, impromptu_store::CommitError> {
    impromptu_tasks::update_task_in_store(store, caller, &impromptu_tasks::TasksConfig::default(), req)
        .map(|r| wrap_task_resp(r.task, r.node))
        .map_err(parse_task_err)
}

use impromptu_swarm::wake_router::{
    parse_actor_wake_mode, WakeDelivery, WakeMode, EDGE_LEADS, EVENT_WAKE_PREVIEW,
    PREVIEW_TARGET_PREFIX,
};
use impromptu_swarm::{
    actor_upsert, mark_actor_offline, now_epoch_ms, reply_in_store,
    with_swarm_watch_defaults, ActorUpsertReq, AttentionCap, ReplyReq, WakeRouter, EDGE_SUBSCRIBES,
    EVENT_CRON_TICK, EVENT_WAKE_DELIVER, EVENT_WAKE_DISPATCH,
};
use serde_json::{json, Value};
use std::path::PathBuf;

fn agent(id: &str) -> Caller {
    Caller::new(format!("agent:{id}"))
}

fn human(id: &str) -> Caller {
    Caller::human(id).expect("valid human caller")
}

/// Installs `WakeRouter` + `AttentionCap` with `window_ms = 0` so every `wake.dispatch` produces
/// an immediate `wake.deliver` in the Store event log (no coalescing delay hiding a wake).
fn immediate_store() -> Store {
    let st = in_memory_store();
    st.seed_owner("human:admin").unwrap();
    configure_swarm_store(&st);
    st.install_hook_plugin(&WakeRouter::default()).unwrap();
    st.install_hook_plugin(&AttentionCap {
        enabled: true,
        window_ms: 0,
        deliver_leading_edge: true,
    })
    .unwrap();
    st
}

fn register_agent(st: &Store, id: &str, roles: &[&str], meta: Option<Value>) {
    let mut handles = vec![format!("agent:{id}")];
    handles.extend(roles.iter().map(|r| format!("role:{r}")));
    actor_upsert(
        st,
        &Caller::store(),
        ActorUpsertReq { id: Some(id.into()), handles, meta, ..Default::default() },
    )
    .unwrap();
}

fn register_human(st: &Store, id: &str, roles: &[&str], meta: Option<Value>) {
    if id == "owner" && !st.backend().is_remote_rpc() {
        st.seed_owner("human:owner").unwrap();
    }
    let mut handles = vec![format!("human:{id}")];
    handles.extend(roles.iter().map(|r| format!("role:{r}")));
    actor_upsert(
        st,
        &Caller::store(),
        ActorUpsertReq {
            id: Some(format!("human:{id}")),
            handles,
            meta,
            ..Default::default()
        },
    )
    .unwrap();
}

fn put_node(st: &Store, caller: &Caller, id: &str, tags: &[&str], body: Value) {
    st.node_put(
        caller,
        NodePutReq {
            id: Some(id.into()),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            body,
            expected_version: None,
        },
    )
    .unwrap();
}

fn bind_channel_lead(st: &Store, lead_actor: &str, channel: &str) {
    st.edge_put_kind(
        &Caller::new(lead_actor),
        lead_actor,
        &Handle::Node(format!("channel:{channel}")),
        EDGE_LEADS,
    )
    .unwrap();
}

fn delivered_targets(evs: &[StoreEvent]) -> Vec<String> {
    let mut out: Vec<String> =
        evs.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER).map(|e| e.target.clone()).collect();
    out.sort();
    out
}

fn preview_targets(evs: &[StoreEvent]) -> Vec<String> {
    let mut out: Vec<String> = evs
        .iter()
        .filter(|e| e.kind == EVENT_WAKE_PREVIEW)
        .map(|e| {
            let payload_target = e.payload["target"].as_str().unwrap_or("").to_string();
            assert_eq!(
                e.target,
                format!("{PREVIEW_TARGET_PREFIX}{payload_target}"),
                "preview event target must be prefixed to avoid waking StoreWatcher: {e:?}"
            );
            assert_eq!(
                e.payload["delivery"],
                json!(WakeDelivery::Preview),
                "preview payload must carry typed delivery='preview': {e:?}"
            );
            payload_target
        })
        .collect();
    out.sort();
    out
}

fn assert_no_after_errors(st: &Store) {
    let errs = st.hooks().expect("hooked store").after_errors();
    assert!(errs.is_empty(), "unexpected StoreHooks after_errors: {errs:?}");
}

async fn flush_cron(st: &Store) {
    // Past `AttentionCap`'s 30s default coalescing window, below `DEFAULT_ACTOR_TTL_MS` (120s)
    // so `ActorLiveness` does not sweep freshly registered test actors offline.
    let flush_ms = now_epoch_ms() + 45_000;
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({"now_ms": flush_ms})))
        .await
        .unwrap();
}

fn swarm_bin() -> PathBuf {
    for p in [option_env!("CARGO_BIN_EXE_impromptu-swarm"), option_env!("IMP_SWARM_BIN_REL")]
        .into_iter()
        .flatten()
    {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return std::fs::canonicalize(&pb).unwrap_or(pb);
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

fn raw_plugin_toml() -> String {
    if let Some(rel) = option_env!("IMP_SWARM_MANIFEST_REL") {
        let p = PathBuf::from(rel);
        if p.exists() {
            return std::fs::read_to_string(&p).unwrap();
        }
    }
    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    std::fs::read_to_string(&manifest_path).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prose_role_lead_in_routine_task_thread_reply_emits_preview_without_waking() {
    let st = immediate_store();
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "lead-ui", &["lead"], None);
    register_agent(&st, "w1", &["worker"], None);
    register_human(&st, "alice", &[], None);
    let w1 = agent("w1");

    // (a) Direct task node as thread root.
    put_node(
        &st,
        &agent("lead"),
        "t-direct",
        &["task", "status:in_progress"],
        json!({"title": "A"}),
    );
    // (b) S0.1 `task_create` creating its own root thread message.
    let created = task_create(
        &st,
        &agent("lead"),
        TaskCreateReq {
            title: "Created via workflow".into(),
            channel: Some("ui".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let created_tid = created.task.id.clone();
    // (c) S0.1 `task_create` attached to an existing thread root.
    put_node(
        &st,
        &agent("lead"),
        "th-attached",
        &["message", "channel:ui"],
        json!({"text": "root"}),
    );
    task_create(
        &st,
        &agent("lead"),
        TaskCreateReq {
            title: "Attached task".into(),
            origin_message_id: Some("th-attached".into()),
            channel: Some("ui".into()),
            ..Default::default()
        },
    )
    .unwrap();
    // (d) Edgeless task node referencing `body.thread_id`.
    put_node(
        &st,
        &agent("lead"),
        "th-edgeless",
        &["message", "channel:ui"],
        json!({"text": "root"}),
    );
    put_node(
        &st,
        &agent("lead"),
        "t-edgeless",
        &["task", "status:todo", "channel:ui"],
        json!({"title": "Edgeless", "thread_id": "th-edgeless"}),
    );
    // (e) Non-task discussion thread.
    put_node(&st, &agent("lead"), "th-chat", &["message", "channel:ui"], json!({"text": "hello"}));

    let expected_leads = vec!["agent:lead".to_string(), "agent:lead-ui".to_string()];
    let lead_watch = with_swarm_watch_defaults(StoreWatchFilter {
        targets: vec!["agent:lead".into(), "role:lead".into()],
        ..Default::default()
    });
    let preview_watch = StoreWatchFilter {
        targets: vec![WakeRouter::preview_target("agent:lead")],
        kinds: vec![EVENT_WAKE_PREVIEW.into()],
        ..Default::default()
    };

    let routine_cases = [
        ("r-direct", json!({"text": "FYI @role:lead tests compiled", "thread_id": "t-direct"})),
        ("r-nested", json!({"text": "FYI @role:lead still green", "parent_id": "r-direct"})),
        (
            "r-created",
            json!({"body": "FYI @role:lead started work", "thread_id": created_tid, "channel": "ui"}),
        ),
        (
            "r-attached",
            json!({"text": "FYI @role:lead minor update", "thread_id": "th-attached", "needs_decision": false}),
        ),
        (
            "r-edgeless",
            json!({"text": "FYI @role:lead progress note", "thread_id": "th-edgeless", "channel": "ui"}),
        ),
        ("r-conv-node", json!({"body": "FYI @role:lead linked note", "node_id": "t-direct"})),
        (
            "r-code-markers",
            json!({
                "text": "FYI @role:lead checked `[blocker]` `ruling` `sign-off` `scope change` and\n```\n[security]\n```",
                "thread_id": "t-direct"
            }),
        ),
        (
            "r-substrings",
            json!({
                "text": "FYI @role:lead fixed unblocker, overruling, and blocker_id helpers",
                "thread_id": "t-direct"
            }),
        ),
    ];

    for (id, body) in routine_cases {
        let before = st.head_seq().unwrap();
        put_node(&st, &w1, id, &["message"], body);
        flush_cron(&st).await;
        let evs = st.events_since(before, None).unwrap();
        assert!(delivered_targets(&evs).is_empty(), "case {id} must NOT wake leads, got {evs:?}");
        assert!(
            !evs.iter().any(|e| e.kind == EVENT_WAKE_DISPATCH),
            "case {id} must NOT emit wake.dispatch"
        );
        assert_eq!(preview_targets(&evs), expected_leads, "case {id} must preview all leads");

        // Default `StoreWatcher` (empty `watch_kinds`) must NOT wake `agent:lead` on `wake.preview`.
        let (watched, _) = watch_since(&st, &agent("lead"), &lead_watch, before).unwrap();
        assert!(
            watched.is_empty(),
            "case {id} preview must not match lead's StoreWatcher: {watched:?}"
        );
        let (previews_seen, _) = watch_since(&st, &agent("lead"), &preview_watch, before).unwrap();
        assert_eq!(
            previews_seen.len(),
            1,
            "case {id} preview should be readable via preview target"
        );
    }

    // Real `reply_in_store` on a task thread also stays preview-only.
    let before = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &w1,
        ReplyReq {
            body: "FYI @role:lead via reply_in_store".into(),
            thread_id: Some(created_tid),
            ..Default::default()
        },
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert!(delivered_targets(&evs).is_empty(), "reply_in_store routine reply woke leads: {evs:?}");
    assert_eq!(preview_targets(&evs), expected_leads);

    // Root post, non-task discussion thread reply, and human task-thread reply DO wake all leads.
    for (id, caller, body) in [
        ("root-1", &w1, json!({"text": "Hey @role:lead new question", "channel": "ui"})),
        ("root-self-tid", &w1, json!({"text": "Hey @role:lead", "thread_id": "root-self-tid"})),
        ("chat-reply", &w1, json!({"text": "Hey @role:lead thoughts?", "thread_id": "th-chat"})),
        (
            "human-reply",
            &human("alice"),
            json!({"text": "@role:lead status?", "thread_id": "t-direct"}),
        ),
    ] {
        let before = st.head_seq().unwrap();
        put_node(&st, caller, id, &["message"], body);
        let evs = st.events_since(before, None).unwrap();
        assert_eq!(delivered_targets(&evs), expected_leads, "case {id} must wake all leads");
        assert!(preview_targets(&evs).is_empty(), "case {id} must not emit preview");
    }

    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn escalated_and_explicit_role_lead_wakes_all_lead_actors_and_merges_cleanly() {
    let st = immediate_store();
    register_agent(&st, "lead-a", &["lead"], None);
    register_agent(&st, "lead-b", &["lead"], None);
    register_agent(&st, "w1", &["worker"], None);
    register_human(&st, "alice", &[], None);
    let w1 = agent("w1");

    put_node(
        &st,
        &agent("lead-a"),
        "t-1",
        &["task", "status:in_progress", "channel:core"],
        json!({}),
    );
    let all_leads = vec!["agent:lead-a".to_string(), "agent:lead-b".to_string()];

    // English prose markers/keywords never trigger `@role:lead` wakes (structured-only WakeRouter);
    // prose-only `@role:lead` stays preview-only without `needs_decision` / `notify` / `agents_to_notify`.
    let prose_only_cases = [
        ("m-blocker", json!({"text": "@role:lead [blocker] stuck", "thread_id": "t-1"})),
        ("m-upper", json!({"text": "@role:lead [BLOCKER] stuck", "thread_id": "t-1"})),
        ("m-esc", json!({"text": "@role:lead [escalation] help", "thread_id": "t-1"})),
        ("m-sec", json!({"text": "@role:lead [security] leak", "thread_id": "t-1"})),
        ("m-signoff", json!({"text": "@role:lead [needs-signoff] ready", "thread_id": "t-1"})),
        ("m-scope", json!({"text": "@role:lead [scope-change] extra file", "thread_id": "t-1"})),
        ("m-timebox", json!({"text": "@role:lead [time-box] 30m up", "thread_id": "t-1"})),
        ("m-nd", json!({"text": "@role:lead [needs-decision] pick A/B", "thread_id": "t-1"})),
        ("m-bo", json!({"text": "@role:lead [blocked-on: t-0]", "thread_id": "t-1"})),
        ("p-blocker", json!({"text": "@role:lead hit a blocker", "thread_id": "t-1"})),
        ("p-blockers", json!({"text": "@role:lead hit two blockers", "thread_id": "t-1"})),
        ("p-ruling", json!({"text": "@role:lead need a ruling here", "thread_id": "t-1"})),
        ("p-signoff", json!({"text": "@role:lead ready for sign-off.", "thread_id": "t-1"})),
        ("p-scope", json!({"text": "@role:lead requesting scope change", "thread_id": "t-1"})),
        ("p-scope-nl", json!({"text": "@role:lead requesting scope\nchange", "thread_id": "t-1"})),
    ];
    for (id, body) in prose_only_cases {
        let before = st.head_seq().unwrap();
        put_node(&st, &w1, id, &["message", "channel:core"], body);
        let evs = st.events_since(before, None).unwrap();
        assert!(delivered_targets(&evs).is_empty(), "prose-only case {id} must not wake leads");
        assert_eq!(preview_targets(&evs), all_leads, "prose-only case {id} stores preview only");
    }

    let wake_cases = [
        (
            "nd-bool",
            json!({"text": "@role:lead pick one", "thread_id": "t-1", "needs_decision": true}),
        ),
        (
            "nd-obj",
            json!({"text": "@role:lead pick one", "thread_id": "t-1", "needs_decision": {"from": null}}),
        ),
        (
            "notify",
            json!({"text": "routine @role:lead", "thread_id": "t-1", "notify": ["role:lead"]}),
        ),
        (
            "agents-notify",
            json!({"text": "routine", "thread_id": "t-1", "agents_to_notify": ["@role:lead"]}),
        ),
    ];

    for (id, body) in wake_cases {
        let before = st.head_seq().unwrap();
        put_node(&st, &w1, id, &["message", "channel:core"], body);
        let evs = st.events_since(before, None).unwrap();
        assert_eq!(delivered_targets(&evs), all_leads, "case {id} must wake all leads");
        assert!(preview_targets(&evs).is_empty(), "case {id} must not downgrade to preview");
    }

    // `needs_decision: {"from": "alice"}` wakes both alice and all leads.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &w1,
        "nd-alice",
        &["message"],
        json!({"text": "@role:lead FYI", "thread_id": "t-1", "needs_decision": {"from": "alice"}}),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(delivered_targets(&evs), vec!["agent:lead-a", "agent:lead-b", "human:alice"]);

    // Mixed direct mention + routine prose `@role:lead`: `lead-a` wakes, `lead-b` gets preview only.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &w1,
        "mixed-direct",
        &["message"],
        json!({"text": "FYI @role:lead and specifically @lead-a", "thread_id": "t-1"}),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(delivered_targets(&evs), vec!["agent:lead-a"]);
    assert_eq!(preview_targets(&evs), vec!["agent:lead-b"]);

    // Candidate collapse happens AFTER `WakeMode` filtering:
    // - `lead-a` (`mentions_only` + subscribed) drops subscription wake, keeps `wake.preview`.
    // - `lead-b` (`hybrid` + subscribed) keeps subscription wake instead of downgrading to preview.
    register_agent(&st, "lead-b", &["lead"], Some(json!({"wake_mode": "hybrid"})));
    channel_subscribe(
        &st,
        &agent("lead-a"),
        ChannelSubReq { thread_id: Some("t-1".into()), ..Default::default() },
    )
    .unwrap();
    channel_subscribe(
        &st,
        &agent("lead-b"),
        ChannelSubReq { thread_id: Some("t-1".into()), ..Default::default() },
    )
    .unwrap();

    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &w1,
        "collapse-order",
        &["message"],
        json!({"text": "routine @role:lead ping", "thread_id": "t-1"}),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(delivered_targets(&evs), vec!["agent:lead-b"]);
    assert_eq!(preview_targets(&evs), vec!["agent:lead-a"]);

    // Replaying the same `node.put` `store.commit.after` event is deduplicated for both wake & preview.
    let node_put_ev =
        evs.iter().find(|e| e.kind == "node.put" && e.target == "collapse-order").cloned().unwrap();
    let replay_before = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_STORE_COMMIT_AFTER, json!({"event": node_put_ev})))
        .await
        .unwrap();
    let replay_evs = st.events_since(replay_before, None).unwrap();
    assert!(delivered_targets(&replay_evs).is_empty(), "duplicate wake on replay: {replay_evs:?}");
    assert!(preview_targets(&replay_evs).is_empty(), "duplicate preview on replay: {replay_evs:?}");

    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn renamed_channel_keeps_waking_agents_that_followed_its_old_name() {
    let st = immediate_store();
    register_human(&st, "alice", &[], None);
    register_agent(&st, "w1", &["worker"], Some(json!({ "wake_mode": "hybrid" })));
    register_agent(&st, "w2", &["worker"], Some(json!({ "wake_mode": "hybrid" })));
    let alice = human("alice");
    let follow = |who: &str, channel: &str| {
        st.edge_put_kind(
            &agent(who),
            &format!("agent:{who}"),
            &Handle::Node(format!("channel:{channel}")),
            EDGE_SUBSCRIBES,
        )
        .unwrap();
    };
    let post = |id: &str, channel: &str| {
        let before = st.head_seq().unwrap();
        let tag = format!("channel:{channel}");
        put_node(&st, &alice, id, &["message", tag.as_str()], json!({"text": "hi", "channel": channel}));
        delivered_targets(&st.events_since(before, None).unwrap())
    };
    follow("w1", "design");

    let renamed_at = st.now_ms();
    put_node(
        &st,
        &alice,
        "channel:design-v2",
        &["channel", "user_channel", "channel:design-v2"],
        json!({"name": "design-v2", "source": "user", "previous_names": [{"name": "design", "until_ms": renamed_at}]}),
    );
    assert_eq!(post("r-1", "design-v2"), vec!["agent:w1"]);
    let before = st.head_seq().unwrap();
    put_node(&st, &alice, "r-1", &["message", "channel:design-v2"], json!({"text": "moved", "channel": "design-v2"}));
    assert!(
        delivered_targets(&st.events_since(before, None).unwrap()).is_empty(),
        "rewriting a message, as a rename does, wakes nobody"
    );

    // Someone starts a new channel under the old name: its later followers stay out of the renamed one.
    std::thread::sleep(std::time::Duration::from_millis(5));
    put_node(&st, &alice, "channel:design", &["channel", "user_channel", "channel:design"], json!({"name": "design", "source": "user"}));
    follow("w2", "design");
    assert_eq!(post("r-2", "design-v2"), vec!["agent:w1"]);

    // Leaving the renamed channel under its new name works even though the edge is on the old one.
    channel_unsubscribe(
        &st,
        &agent("w1"),
        ChannelSubReq { channel: Some("design-v2".into()), ..Default::default() },
    )
    .unwrap();
    assert!(post("r-3", "design-v2").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn human_post_routes_to_channel_leads_responder_and_primary_fallback() {
    let st = immediate_store();
    register_human(&st, "alice", &[], None);
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "lead-other", &["lead"], None);
    register_agent(&st, "triage-bot", &["worker"], None);
    register_agent(&st, "w1", &["worker"], None);
    let alice = human("alice");

    bind_channel_lead(&st, "agent:lead", "main");
    bind_channel_lead(&st, "agent:lead-other", "legacy-other");

    // 1. Unmentioned human post (legacy `#UI`, explicit `channel:main`, or untagged Omni-Chat) wakes
    //    `agent:lead` on the single main channel (even in `mentions_only` mode).
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &alice,
        "hp-1",
        &["message"],
        json!({"text": "Button is misaligned", "channel": "#UI"}),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(delivered_targets(&evs), vec!["agent:lead"]);
    assert_eq!(
        evs.iter().find(|e| e.kind == EVENT_WAKE_DELIVER).unwrap().payload["reason"],
        json!("human_post")
    );

    let before = st.head_seq().unwrap();
    put_node(&st, &alice, "hp-untagged", &["message"], json!({"text": "Omni-Chat direct post"}));
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:lead"]);

    // 2. Nested human reply omitting `channel` inherits scope across `parent_id -> thread_id`.
    put_node(
        &st,
        &agent("w1"),
        "hp-1-r1",
        &["message"],
        json!({"text": "checking", "thread_id": "hp-1"}),
    );
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &alice,
        "hp-1-r2",
        &["message"],
        json!({"text": "also check mobile", "parent_id": "hp-1-r1"}),
    );
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:lead"]);

    // 3. Unresolved `@HEAD` and self-mention `@alice` still count as unmentioned.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &alice,
        "hp-head",
        &["message", "channel:main"],
        json!({"text": "Broken at @HEAD, cc @alice"}),
    );
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:lead"]);

    // 4. Human post explicitly mentioning `@w1` wakes only `w1`, not `lead`.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &alice,
        "hp-mention",
        &["message", "channel:main"],
        json!({"text": "@w1 take a look"}),
    );
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:w1"]);

    // 5. Configured `channel:main` `responder` / `responders` wakes responder alongside bound lead.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &alice,
        "channel:main",
        &["channel"],
        json!({"responder": "agent:triage-bot", "meta": {"responders": ["w1"]}}),
    );
    // Updating a channel config node itself must NOT wake any lead.
    assert!(delivered_targets(&st.events_since(before, None).unwrap()).is_empty());

    let before = st.head_seq().unwrap();
    put_node(&st, &alice, "hp-sup", &["message", "channel:main"], json!({"text": "need help"}));
    assert_eq!(
        delivered_targets(&st.events_since(before, None).unwrap()),
        vec!["agent:lead", "agent:triage-bot", "agent:w1"]
    );

    // 6. `wake_on_human_posts = false` (top-level, `/meta`, or conflicting true/false) suppresses
    //    unmentioned wakes for `leads`, `responder`, and primary-lead fallback, while explicit
    //    `@lead` still wakes.
    for body in [
        json!({"wake_on_human_posts": false}),
        json!({"wake_on_human_posts": true, "meta": {"wake_on_human_posts": false}}),
        json!({"responder": "agent:triage-bot", "wake_on_human_posts": false}),
    ] {
        put_node(&st, &alice, "channel:main", &["channel"], body);
        let before = st.head_seq().unwrap();
        put_node(&st, &alice, "hp-q", &["message"], json!({"text": "just chatting"}));
        assert!(
            delivered_targets(&st.events_since(before, None).unwrap()).is_empty(),
            "channel:main with wake_on_human_posts=false must suppress unmentioned human posts"
        );
    }
    let before = st.head_seq().unwrap();
    put_node(&st, &alice, "q-direct", &["message"], json!({"text": "@lead urgent"}));
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:lead"]);

    // Restore default `channel:main` config and verify primary lead routing + offline lead isolation.
    put_node(&st, &alice, "channel:main", &["channel"], json!({}));
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &alice,
        "hp-misc",
        &["message", "channel:misc"],
        json!({"text": "where does this go?"}),
    );
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:lead"]);

    // 7. Non-post nodes, `[task]`/`[goal]` audit messages (including `task_create`), and agent posts
    //    do NOT trigger `human_post` routing (tested while `agent:lead` is still online so
    //    wake-absence checks are non-vacuous).
    let before = st.head_seq().unwrap();
    for (id, tag) in
        [("np-t", "task"), ("np-g", "goal"), ("np-i", "idea"), ("np-r", "review"), ("np-l", "lock")]
    {
        put_node(&st, &alice, id, &[tag, "channel:main"], json!({"title": "not a post"}));
    }
    put_node(
        &st,
        &alice,
        "np-audit",
        &["message", "channel:main"],
        json!({"text": "[goal] goal-1 updated"}),
    );
    task_create(&st, &alice, TaskCreateReq { title: "Human card".into(), ..Default::default() })
        .unwrap();
    put_node(
        &st,
        &agent("w1"),
        "np-agent",
        &["message", "channel:main"],
        json!({"text": "agent chatter"}),
    );
    // Private isolated branch fork & reply inside it do not leak `human_post` to parent channel lead.
    put_node(
        &st,
        &alice,
        "br-priv",
        &["branch", "channel:main"],
        json!({"parent_id": "hp-misc", "isolated": true, "title": "side exploration"}),
    );
    put_node(
        &st,
        &alice,
        "br-priv-r1",
        &["message"],
        json!({"text": "private note", "thread_id": "br-priv"}),
    );
    reply_in_store(
        &st,
        &alice,
        ReplyReq {
            body: "private reply via reply_in_store".into(),
            thread_id: Some("br-priv".into()),
            ..Default::default()
        },
    )
    .unwrap();
    reply_in_store(
        &st,
        &agent("w1"),
        ReplyReq {
            body: "agent private reply via reply_in_store".into(),
            thread_id: Some("br-priv".into()),
            ..Default::default()
        },
    )
    .unwrap();
    // Even if a message on an isolated branch is explicitly tagged `channel:main`, it must not leak.
    put_node(
        &st,
        &alice,
        "br-priv-r2",
        &["message", "channel:main"],
        json!({"text": "tagged private note", "thread_id": "br-priv"}),
    );
    assert!(
        delivered_targets(&st.events_since(before, None).unwrap()).is_empty(),
        "non-post/branch/audit/agent/isolated-branch writes must not trigger human_post or channel:main wakes"
    );
    // And an isolated store with just `br-priv` + `reply_in_store` has `migrated_messages == 0`.
    {
        let st2 = in_memory_store();
        let alice2 = Caller::new("human:alice");
        put_node(
            &st2,
            &alice2,
            "br-priv",
            &["branch", "channel:main"],
            json!({"parent_id": "hp-misc", "isolated": true, "title": "side exploration"}),
        );
        let r = reply_in_store(
            &st2,
            &alice2,
            ReplyReq {
                body: "private reply via reply_in_store".into(),
                thread_id: Some("br-priv".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!r.message.has_tag("channel:main"));
        assert!(r.message.body.get("channel").is_none());
        let rep = impromptu_swarm::consolidate_main_channel(&st2.clone().with_caller(Caller::store())).unwrap();
        assert_eq!(rep.migrated_messages, 0);
    }

    // Addressed `reply_in_store(to=["agent:w1"])` on a thread does not also wake `agent:lead`.
    let before = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &alice,
        ReplyReq {
            body: "please take this one".into(),
            thread_id: Some("hp-misc".into()),
            to: vec!["agent:w1".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:w1"]);

    // 8. Bound offline lead does NOT silently leak to `lead-other`.
    mark_actor_offline(&st, "lead");
    assert!(st.node_get("agent:lead").unwrap().unwrap().has_tag("offline"));
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &alice,
        "hp-offline",
        &["message", "channel:main"],
        json!({"text": "anyone there?"}),
    );
    assert!(delivered_targets(&st.events_since(before, None).unwrap()).is_empty());

    // Unclosed inline `<code>` does not swallow trailing mentions (same or next paragraph);
    // closed `<code>` across blank lines suppresses `@triage-bot`; mixed-case `@Role:lead` wakes online `role:lead`.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("w1"),
        "html-code-reset",
        &["message"],
        json!({"text": "prefix <code>@triage-bot\n\nnext para @Role:lead ping"}),
    );
    assert_eq!(
        delivered_targets(&st.events_since(before, None).unwrap()),
        vec!["agent:lead-other", "agent:triage-bot"]
    );
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("w1"),
        "html-code-blank-line",
        &["message"],
        json!({"text": "prefix <code>line1\n\n@triage-bot</code>\n\nnext para @Role:lead ping"}),
    );
    assert_eq!(
        delivered_targets(&st.events_since(before, None).unwrap()),
        vec!["agent:lead-other"]
    );
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("w1"),
        "notify-role-ci",
        &["message"],
        json!({"text": "explicit mixed-case", "notify": ["Role:LEAD"]}),
    );
    assert_eq!(
        delivered_targets(&st.events_since(before, None).unwrap()),
        vec!["agent:lead-other"]
    );
    assert_no_after_errors(&st);

    // 9. Fallback precedence when `agent:lead` is absent:
    //    (a) `channel:main` lead -> (b) unbound `role:lead` -> (c) none (no leak to stale scoped lead).
    let st2 = immediate_store();
    register_human(&st2, "alice", &[], None);
    register_agent(&st2, "lead-stale", &["lead"], None);
    bind_channel_lead(&st2, "agent:lead-stale", "legacy-other");

    let before = st2.head_seq().unwrap();
    put_node(&st2, &alice, "f-none", &["message"], json!({"text": "hi"}));
    assert!(delivered_targets(&st2.events_since(before, None).unwrap()).is_empty());

    register_agent(&st2, "lead-unbound", &["lead"], None);
    let before = st2.head_seq().unwrap();
    put_node(&st2, &alice, "f-unbound", &["message"], json!({"text": "hi"}));
    assert_eq!(
        delivered_targets(&st2.events_since(before, None).unwrap()),
        vec!["agent:lead-unbound"]
    );

    register_agent(&st2, "lead-main", &["lead"], None);
    bind_channel_lead(&st2, "agent:lead-main", "main");
    let before = st2.head_seq().unwrap();
    put_node(&st2, &alice, "f-main", &["message"], json!({"text": "hi"}));
    assert_eq!(
        delivered_targets(&st2.events_since(before, None).unwrap()),
        vec!["agent:lead-main"]
    );
    assert_no_after_errors(&st2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sticky_opt_out_parity_hybrid_vs_mentions_only_and_no_auto_subscribe() {
    let st = immediate_store();
    register_agent(&st, "poster", &["worker"], None);
    register_agent(&st, "w-codex", &["worker"], None); // default `mentions_only`
    register_agent(&st, "w-hyb", &["worker", "reviewer"], Some(json!({"wake_mode": "hybrid"})));
    register_agent(&st, "w-legacy", &["worker"], Some(json!({"mentions_only": false})));
    register_agent(&st, "lead-opt", &["lead"], Some(json!({"opt_out": ["#UI"]})));
    let poster = agent("poster");

    // Posting and replying in default `mentions_only` mode NEVER auto-subscribes the author.
    put_node(&st, &poster, "th-1", &["message", "channel:ui"], json!({"text": "root"}));
    put_node(
        &st,
        &agent("w-codex"),
        "th-1-r0",
        &["message", "channel:ui"],
        json!({"text": "reply", "thread_id": "th-1"}),
    );
    assert!(
        st.edge_list_kind(Some("agent:poster"), None, Some(EDGE_SUBSCRIBES)).unwrap().is_empty(),
        "posting must not auto-subscribe author"
    );
    assert!(
        st.edge_list_kind(Some("agent:w-codex"), None, Some(EDGE_SUBSCRIBES)).unwrap().is_empty(),
        "replying must not auto-subscribe author"
    );

    // Subscribe all three workers to `channel:ui` via S0.1 `channel_subscribe`.
    for id in ["w-codex", "w-hyb", "w-legacy"] {
        channel_subscribe(
            &st,
            &agent(id),
            ChannelSubReq { channel: Some("ui".into()), ..Default::default() },
        )
        .unwrap();
    }
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &poster,
        "th-1-r1",
        &["message"],
        json!({"text": "unmentioned", "parent_id": "th-1"}),
    );
    assert_eq!(
        delivered_targets(&st.events_since(before, None).unwrap()),
        vec!["agent:w-hyb", "agent:w-legacy"],
        "only hybrid actors wake on passive subscription (with inherited channel scope)"
    );

    // Unsubscribe `w-hyb` via S0.1 `channel_unsubscribe` (removes edge + writes sticky `/meta/opt_out`).
    channel_unsubscribe(
        &st,
        &agent("w-hyb"),
        ChannelSubReq { channel: Some("ui".into()), ..Default::default() },
    )
    .unwrap();
    // `w-hyb` replies to `th-1` -> must NOT be auto-resubscribed, and opt-out stays sticky.
    put_node(
        &st,
        &agent("w-hyb"),
        "th-1-r2",
        &["message", "channel:ui"],
        json!({"text": "stepping out", "thread_id": "th-1"}),
    );
    assert!(
        st.edge_list_kind(Some("agent:w-hyb"), None, Some(EDGE_SUBSCRIBES)).unwrap().is_empty(),
        "replying must never auto-resubscribe an opted-out actor"
    );
    let opt_out =
        st.node_get("agent:w-hyb").unwrap().unwrap().body.pointer("/meta/opt_out").cloned();
    assert_eq!(opt_out, Some(json!(["channel:main"])));

    // Even if a stale `subscribes` edge is re-inserted while `/meta/opt_out` holds, subscription
    // wakes (even urgent ones!) and non-urgent prose `@role:reviewer` remain suppressed.
    st.edge_put_kind(
        &agent("w-hyb"),
        "agent:w-hyb",
        &Handle::Node("channel:main".into()),
        EDGE_SUBSCRIBES,
    )
    .unwrap();
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &poster,
        "th-1-r3",
        &["message", "priority:0"],
        json!({"text": "urgent unmentioned", "channel": "#UI", "thread_id": "th-1", "urgent": true}),
    );
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:w-legacy"]);

    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &poster,
        "th-1-r4",
        &["message", "channel:ui"],
        json!({"text": "hi @role:reviewer"}),
    );
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:w-legacy"]);

    // Direct `@w-hyb`, explicit `notify`, `agents_to_notify`, and explicit `notify: ["role:reviewer"]`
    // STILL deliver to opted-out `w-hyb`.
    for (id, body) in [
        ("d-mention", json!({"text": "hey @w-hyb", "channel": "ui"})),
        ("d-notify", json!({"text": "ping", "channel": "ui", "notify": ["w-hyb"]})),
        (
            "d-anotify",
            json!({"text": "ping", "channel": "ui", "agents_to_notify": ["agent:w-hyb"]}),
        ),
        ("d-role", json!({"text": "ping", "channel": "ui", "notify": ["role:reviewer"]})),
    ] {
        let before = st.head_seq().unwrap();
        put_node(&st, &poster, id, &["message"], body);
        assert!(
            delivered_targets(&st.events_since(before, None).unwrap())
                .contains(&"agent:w-hyb".to_string()),
            "case {id} must still deliver to opted-out actor"
        );
    }

    // Opted-out lead (`#UI` normalized to `channel:ui`) still wakes on escalated `@role:lead` and
    // explicit `notify: ["role:lead"]`, while routine prose `@role:lead` is suppressed.
    put_node(&st, &poster, "t-ui", &["task", "channel:ui"], json!({}));
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &poster,
        "lo-routine",
        &["message", "channel:ui"],
        json!({"text": "@role:lead fyi", "thread_id": "t-ui"}),
    );
    let evs = st.events_since(before, None).unwrap();
    assert!(!delivered_targets(&evs).contains(&"agent:lead-opt".to_string()));
    assert!(!preview_targets(&evs).contains(&"agent:lead-opt".to_string()));

    for (id, body) in [
        ("lo-decision", json!({"text": "@role:lead need a ruling", "thread_id": "t-ui", "needs_decision": true})),
        ("lo-notify", json!({"text": "fyi", "thread_id": "t-ui", "notify": ["role:lead"]})),
    ] {
        let before = st.head_seq().unwrap();
        put_node(&st, &poster, id, &["message", "channel:ui"], body);
        assert!(
            delivered_targets(&st.events_since(before, None).unwrap())
                .contains(&"agent:lead-opt".to_string()),
            "case {id} must wake opted-out lead"
        );
    }

    // Thread-level opt-out via `/meta/unsubscribed` with `node:` prefix suppresses nested reply.
    register_agent(
        &st,
        "w-legacy",
        &["worker"],
        Some(json!({"mentions_only": false, "unsubscribed": ["node:th-1"]})),
    );
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &poster,
        "th-1-r5",
        &["message"],
        json!({"text": "nested", "parent_id": "th-1-r2"}),
    );
    assert!(delivered_targets(&st.events_since(before, None).unwrap()).is_empty());

    // Explicit `channel_subscribe` clears sticky opt-out and resumes hybrid wakes.
    channel_subscribe(
        &st,
        &agent("w-hyb"),
        ChannelSubReq { channel: Some("ui".into()), ..Default::default() },
    )
    .unwrap();
    let before = st.head_seq().unwrap();
    put_node(&st, &poster, "th-2", &["message", "channel:ui"], json!({"text": "back online"}));
    assert_eq!(
        delivered_targets(&st.events_since(before, None).unwrap()),
        vec!["agent:w-hyb", "agent:w-legacy"]
    );

    // Colon-containing thread IDs (`msg:42`) map cleanly to `node:msg:42` for subscriptions.
    channel_unsubscribe(
        &st,
        &agent("w-legacy"),
        ChannelSubReq { channel: Some("main".into()), ..Default::default() },
    )
    .unwrap();
    st.edge_put_kind(
        &agent("w-hyb"),
        "agent:w-hyb",
        &Handle::Node("msg:42".into()),
        EDGE_SUBSCRIBES,
    )
    .unwrap();
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &poster,
        "msg:43",
        &["message"],
        json!({"text": "colon reply", "thread_id": "msg:42"}),
    );
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:w-hyb"]);

    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn self_suppression_holds_for_role_lead_and_channel_leads() {
    let st = immediate_store();
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "lead-b", &["lead"], None);
    register_human(&st, "alice", &["lead"], None);
    bind_channel_lead(&st, "human:alice", "main");
    put_node(
        &st,
        &human("alice"),
        "channel:main",
        &["channel"],
        json!({"responder": "human:alice"}),
    );
    put_node(&st, &agent("lead"), "t-self", &["task"], json!({}));

    // Escalated + explicit `notify` by `agent:lead` wakes `lead-b` and `human:alice`, never `lead`.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "s-1",
        &["message"],
        json!({"text": "@role:lead [blocker] @lead", "thread_id": "t-self", "notify": ["role:lead", "lead"]}),
    );
    assert_eq!(
        delivered_targets(&st.events_since(before, None).unwrap()),
        vec!["agent:lead-b", "human:alice"]
    );

    // Routine prose `@role:lead` by `agent:lead` previews others, never `agent:lead`.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "s-2",
        &["message"],
        json!({"text": "FYI @role:lead", "thread_id": "t-self"}),
    );
    let evs = st.events_since(before, None).unwrap();
    assert!(delivered_targets(&evs).is_empty());
    assert_eq!(preview_targets(&evs), vec!["agent:lead-b", "human:alice"]);

    // `human:alice` bound via `leads` + `responder` on `channel:main` never wakes herself.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &human("alice"),
        "s-3",
        &["message", "channel:main"],
        json!({"text": "note to self"}),
    );
    assert!(delivered_targets(&st.events_since(before, None).unwrap()).is_empty());

    // `human:alice` as sole unbound `role:lead` posting in an unbound channel never wakes herself.
    let st2 = immediate_store();
    register_human(&st2, "alice", &["lead"], None);
    let before = st2.head_seq().unwrap();
    put_node(&st2, &human("alice"), "s-4", &["message", "channel:misc"], json!({"text": "solo"}));
    assert!(delivered_targets(&st2.events_since(before, None).unwrap()).is_empty());

    assert_no_after_errors(&st);
    assert_no_after_errors(&st2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typed_enums_and_malformed_config_fail_closed() {
    // Strict `WakeRouter`, `WakeMode`, and `WakeDelivery` parsing.
    assert!(serde_json::from_value::<WakeRouter>(json!({"unknown": true})).is_err());
    assert!(
        serde_json::from_value::<WakeRouter>(json!({"default_agent_mentions_only": "no"})).is_err()
    );
    assert_eq!(WakeMode::parse("mentions_only").unwrap(), WakeMode::MentionsOnly);
    assert_eq!(WakeMode::parse("HYBRID").unwrap(), WakeMode::Hybrid);
    assert!(WakeMode::parse("everything").is_err());
    assert!(serde_json::from_value::<WakeMode>(json!("all")).is_err());
    assert!(serde_json::from_value::<WakeDelivery>(json!("push")).is_err());
    assert_eq!(json!(WakeDelivery::Wake), json!("wake"));
    assert_eq!(json!(WakeDelivery::Preview), json!("preview"));

    let st = immediate_store();
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "poster", &["worker"], None);
    register_human(&st, "good", &[], None); // default human mode is `hybrid`
    register_human(&st, "bad-mode", &[], Some(json!({"wake_mode": "everything"})));
    register_human(&st, "bad-type", &[], Some(json!({"wake_mode": 42})));
    register_human(&st, "bad-flag", &[], Some(json!({"mentions_only": "false"})));
    register_human(
        &st,
        "conflict",
        &[],
        Some(json!({"wake_mode": "hybrid", "mentions_only": true})),
    );
    register_human(&st, "bad-opt-str", &[], Some(json!({"opt_out": "channel:dev"})));
    register_human(&st, "bad-opt-elem", &[], Some(json!({"unsubscribed": [123]})));

    for id in ["bad-mode", "bad-type", "bad-flag", "conflict"] {
        let n = st.node_get(&format!("human:{id}")).unwrap().unwrap();
        assert!(parse_actor_wake_mode(&n, false).is_err(), "{id} must return parse error");
    }

    for id in
        ["good", "bad-mode", "bad-type", "bad-flag", "conflict", "bad-opt-str", "bad-opt-elem"]
    {
        channel_subscribe(
            &st,
            &human(id),
            ChannelSubReq { channel: Some("dev".into()), ..Default::default() },
        )
        .unwrap();
    }

    // Malformed actors fail closed (no subscription wake) without poisoning `human:good`.
    let before = st.head_seq().unwrap();
    put_node(&st, &agent("poster"), "mc-1", &["message", "channel:dev"], json!({"text": "hello"}));
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["human:good"]);

    // Direct mentions still reach malformed-meta actors.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("poster"),
        "mc-2",
        &["message", "channel:dev"],
        json!({"text": "@bad-mode @bad-opt-str"}),
    );
    assert_eq!(
        delivered_targets(&st.events_since(before, None).unwrap()),
        vec!["human:bad-mode", "human:bad-opt-str", "human:good"]
    );

    // Malformed channel routing config on `channel:main` fails closed (no wake, no fallback to primary `agent:lead`).
    let bad_channels = [
        ("c-bool", json!({"wake_on_human_posts": "false"})),
        ("c-resp-num", json!({"responder": 42})),
        ("c-resp-empty", json!({"responder": "   "})),
        ("c-resps-str", json!({"responders": "agent:lead"})),
        ("c-resps-elem", json!({"responders": [""]})),
    ];
    for (case_name, body) in bad_channels {
        put_node(&st, &human("good"), "channel:main", &["channel"], body);
        let before = st.head_seq().unwrap();
        put_node(
            &st,
            &human("good"),
            &format!("p-{case_name}"),
            &["message"],
            json!({"text": "hi"}),
        );
        assert!(
            delivered_targets(&st.events_since(before, None).unwrap()).is_empty(),
            "malformed channel:main config ({case_name}) must fail closed"
        );
    }

    // Untrusted query-delimiter characters in `channel` / `notify` do not error or drop valid wakes.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("poster"),
        "mc-inject",
        &["message"],
        json!({
            "text": "hi @good",
            "channel": "dev&bogus=1",
            "thread_id": "th&bogus=2",
            "notify": ["role:lead&bogus=3"]
        }),
    );
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["human:good"]);

    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_impromptu_swarm_emits_wake_preview_and_routes_human_posts_without_manifest_drift() {
    let bin = swarm_bin();
    let dir = tempfile::tempdir().unwrap();
    let plug_dir = dir.path().join("swarm");
    std::fs::create_dir_all(&plug_dir).unwrap();
    let rewritten = raw_plugin_toml()
        .replace("cmd = [\"impromptu-swarm\"]", &format!("cmd = [\"{}\"]", bin.display()));
    std::fs::write(plug_dir.join("plugin.toml"), rewritten).unwrap();

    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.swarm]\nenabled = true\ngrant_manifest = true\n",
            plug_dir.display()
        ),
    )
    .unwrap();

    let st = in_memory_store();
    configure_swarm_store(&st);
    let loaded = st
        .hooks()
        .unwrap()
        .load_oop_store_plugins(Some(&cfg_path), &[], HostContext::default())
        .await
        .expect("load OOP swarm plugin");
    assert_eq!(loaded, 1);

    register_human(&st, "alice", &[], None);
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "lead-ui", &["lead"], None);
    register_agent(&st, "w1", &["worker"], None);
    register_agent(&st, "w2", &["worker"], None);
    bind_channel_lead(&st, "agent:lead-ui", "main");
    put_node(&st, &agent("lead"), "t-oop", &["task", "status:in_progress"], json!({}));

    // 1. Routine task-thread reply with prose `@role:lead` + direct `@w2`:
    //    `w2` wakes, both leads receive `wake.preview` via `store.commit.apply` (zero `wake.deliver`).
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("w1"),
        "oop-r1",
        &["message"],
        json!({"text": "FYI @role:lead, handoff to @w2", "thread_id": "t-oop"}),
    );
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(delivered_targets(&evs), vec!["agent:w2"]);
    assert_eq!(preview_targets(&evs), vec!["agent:lead", "agent:lead-ui"]);

    // 2. Structured `agents_to_notify: ["role:lead"]` wakes both leads immediately over OOP.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("w1"),
        "oop-r2",
        &["message"],
        json!({"text": "@role:lead build broken", "thread_id": "t-oop", "agents_to_notify": ["role:lead"]}),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(delivered_targets(&evs), vec!["agent:lead", "agent:lead-ui"]);
    assert!(preview_targets(&evs).is_empty());

    // 3. Unmentioned `human:alice` post routes to `agent:lead-ui` bound to `channel:main` over OOP.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &human("alice"),
        "oop-hp",
        &["message", "channel:ui"],
        json!({"text": "hello main"}),
    );
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(delivered_targets(&evs), vec!["agent:lead-ui"]);

    // 4. Forged `_consolidated_at_version: 1` on a new `version == 1` message cannot suppress wakes.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("w2"),
        "oop-spoof",
        &["message", "channel:main"],
        json!({"text": "hi @w1", "_consolidated_at_version": 1}),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(delivered_targets(&evs), vec!["agent:w1"]);

    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn human_omnibox_messages_wake_immediately_without_coalescing_and_trace_stays_silent() {
    use impromptu_store::CommitOp;
    use impromptu_swarm::attention_cap::{EVENT_TRACE_WAKE_COALESCED, TRACE_TARGET_PREFIX};

    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&WakeRouter::default()).unwrap();
    // Default 30s coalescing window, leading-edge enabled (matches live `imp store --listen`).
    st.install_hook_plugin(&AttentionCap::default()).unwrap();

    register_human(&st, "owner", &["owner"], None);
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "worker1", &["worker"], None);
    register_agent(&st, "reviewer", &["reviewer"], None);

    // 1. Two back-to-back edgeless UI `POST /api/commit` human messages (exact
    //    `buildSendMessageOps` shape: `tags: ["message"]`, zero edges, `kind: "message"` event)
    //    must BOTH deliver `wake.deliver` to `agent:lead` immediately with `urgent: false`.
    for (id, text) in [
        ("msg-omni-1", "Are you capable of responding?"),
        ("msg-omni-2", "Test?"),
    ] {
        let before = st.head_seq().unwrap();
        st.commit_as(
            &human("owner"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["message".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "body": text,
                        "author": "human",
                        "created_at": now_epoch_ms(),
                        "client_op_id": id,
                    }),
                },
                CommitOp::EmitEvent {
                    actor: "human:owner".into(),
                    kind: "message".into(),
                    target: id.into(),
                    payload: json!({"message_id": id, "client_op_id": id}),
                },
            ],
        )
        .unwrap();
        let evs = st.events_since(before, None).unwrap();
        let delivers: Vec<_> = evs.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER).collect();
        assert_eq!(delivers.len(), 1, "expected immediate wake.deliver for {id}, got {evs:?}");
        assert_eq!(delivers[0].target, "agent:lead");
        assert_eq!(delivers[0].payload["reason"], json!("human_post"));
        assert_eq!(delivers[0].payload["urgent"], json!(false));
        assert!(
            !evs.iter().any(|e| e.kind == EVENT_TRACE_WAKE_COALESCED),
            "human message {id} must not be coalesced: {evs:?}"
        );
    }

    // 2. Unmentioned human thread reply carrying only `reply_to` also wakes `agent:lead` immediately.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &human("owner"),
        "msg-omni-reply",
        &["message"],
        json!({"body": "Follow-up question", "author": "human", "reply_to": "msg-omni-1"}),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(delivered_targets(&evs), vec!["agent:lead"]);

    // 3. Human message with explicit `@worker1` routes immediately to `agent:worker1` only.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &human("owner"),
        "msg-omni-mention",
        &["message"],
        json!({"body": "Hey @worker1 check this", "author": "human", "to": ["worker1"]}),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(delivered_targets(&evs), vec!["agent:worker1"]);

    // 4. Human `feedback` node (even with `channel:main`) does NOT trigger a `human_post` wake.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &human("owner"),
        "fb-1",
        &["feedback", "channel:main", "status:open"],
        json!({"title": "Reload button", "body": "Please add reload"}),
    );
    let evs = st.events_since(before, None).unwrap();
    assert!(delivered_targets(&evs).is_empty(), "feedback must not wake lead: {evs:?}");

    // 5. Agent-to-agent burst still coalesces, and `trace.wake_coalesced` uses `trace:` prefix so
    //    `StoreWatcher` for `agent:lead` does NOT spuriously wake on the trace event.
    let before = st.head_seq().unwrap();
    put_node(&st, &agent("worker1"), "ag-1", &["message"], json!({"body": "ping 1 @lead"}));
    put_node(&st, &agent("worker1"), "ag-2", &["message"], json!({"body": "ping 2 @lead"}));
    let evs = st.events_since(before, None).unwrap();
    let trace = evs
        .iter()
        .find(|e| e.kind == EVENT_TRACE_WAKE_COALESCED)
        .expect("second agent message in window should emit trace.wake_coalesced");
    assert_eq!(trace.target, format!("{TRACE_TARGET_PREFIX}agent:lead"));
    let filter = with_swarm_watch_defaults(StoreWatchFilter {
        targets: vec!["lead".into(), "agent:lead".into()],
        exclude_actor: Some("agent:lead".into()),
        ..Default::default()
    });
    let (matched, _) = watch_since(&st, &agent("lead"), &filter, before).unwrap();
    assert!(
        !matched.iter().any(|e| e.kind == EVENT_TRACE_WAKE_COALESCED),
        "StoreWatcher must not wake on trace.wake_coalesced: {matched:?}"
    );
    assert_eq!(
        matched.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER).count(),
        1,
        "only leading-edge wake.deliver should match before cron.tick: {matched:?}"
    );

    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_lead_worker_reviewer_changes_approve_done_wake_cycle() {
    use impromptu_tasks::{review_task_in_store as task_review, ReviewVerdict, TaskReviewReq};
    use impromptu_swarm::review_gate::{ReviewGate, ReviewMode};
    use impromptu_swarm::Swarm;

    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm {
        review_gate: ReviewGate {
            default_required_approvals: 1,
            mode: ReviewMode::Pool,
            ..Default::default()
        },
        ..Default::default()
    })
    .unwrap();

    register_human(&st, "owner", &["owner"], None);
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "worker1", &["worker"], None);
    register_agent(&st, "reviewer", &["reviewer"], None);

    // 1. Lead creates a `todo` task assigned to `worker1` -> wakes `worker1`.
    let before = st.head_seq().unwrap();
    let created = task_create(
        &st,
        &agent("lead"),
        TaskCreateReq {
            title: "Fix divide by zero".into(),
            description: Some("Raise ValueError when b == 0".into()),
            owner: Some("worker1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let tid = created.task.id.clone();
    let evs = st.events_since(before, None).unwrap();
    assert!(
        evs.iter().any(|e| e.kind == EVENT_WAKE_DELIVER
            && e.target == "agent:worker1"
            && e.payload["reason"] == json!("assigned")),
        "worker1 must wake on assignment: {evs:?}"
    );

    // 2. Worker flips `in_progress`, posts report, flips `in_review` -> `review_gate` auto-assigns
    //    `agent:reviewer` from the pool and wakes `reviewer`.
    task_update(
        &st,
        &agent("worker1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    reply_in_store(
        &st,
        &agent("worker1"),
        ReplyReq {
            node_id: Some(tid.clone()),
            body: "Updated calc.py (round 1)".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let before = st.head_seq().unwrap();
    task_update(
        &st,
        &agent("worker1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert!(
        evs.iter().any(|e| e.kind == EVENT_WAKE_DELIVER
            && e.target == "agent:reviewer"
            && e.payload["reason"] == json!("review_requested")),
        "reviewer must be auto-assigned and woken on in_review: {evs:?}"
    );

    // 3. Self-review by `worker1` is rejected by `review_gate`.
    let self_rev = task_review(
        &st,
        &agent("worker1"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("LGTM myself".into()),
            store: None,
            defect_class: None,
        },
    );
    assert!(self_rev.is_err(), "worker1 self-review must be rejected");

    // 4. Reviewer requests changes -> `in_progress`, wakes `worker1` only (not `lead`).
    let before = st.head_seq().unwrap();
    let ch = task_review(
        &st,
        &agent("reviewer"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("Missing test for b == 0".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert!(ch.node.has_tag("status:in_progress"));
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:worker1"],
        "changes_requested must wake assignee worker1 without waking creator lead: {evs:?}"
    );

    // 5. Worker fixes and re-submits `in_review` -> wakes `reviewer` again.
    let before = st.head_seq().unwrap();
    task_update(
        &st,
        &agent("worker1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert!(delivered_targets(&evs).contains(&"agent:reviewer".to_string()), "{evs:?}");

    // 6. Reviewer approves -> `status:approved` -> wakes `lead` (`task_approved`).
    let before = st.head_seq().unwrap();
    let app = task_review(
        &st,
        &agent("reviewer"),
        TaskReviewReq {
            task_id: tid.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("Verified".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert!(app.node.has_tag("status:approved"));
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert!(
        evs.iter().any(|e| e.kind == EVENT_WAKE_DELIVER
            && e.target == "agent:lead"
            && e.payload["reason"] == json!("task_approved")),
        "lead must wake on task.approved: {evs:?}"
    );

    // 7. Lead closes `done`.
    let done = task_update(
        &st,
        &agent("lead"),
        TaskUpdateReq {
            task_id: tid,
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(done.task.has_tag("status:done"));

    // 8. Human-created task reaching `approved` also wakes primary `agent:lead`.
    let htask = task_create(
        &st,
        &human("owner"),
        TaskCreateReq {
            title: "Human-created task".into(),
            owner: Some("worker1".into()),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let before = st.head_seq().unwrap();
    task_review(
        &st,
        &agent("reviewer"),
        TaskReviewReq {
            task_id: htask.task.id,
            verdict: ReviewVerdict::Approve,
            comment: Some("Looks good".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert!(
        evs.iter().any(|e| e.kind == EVENT_WAKE_DELIVER
            && e.target == "agent:lead"
            && e.payload["reason"] == json!("task_approved")),
        "lead must wake when human-created task is approved: {evs:?}"
    );

    assert_no_after_errors(&st);
}

/// Simulates the exact two-commit human feedback submission + promotion sequence emitted by
/// `submit_feedback_with_attachments` + `FeedbackFlywheel` (`feedback` v1 `status:open`, then
/// atomic `task-fb-<id>` `status:todo` + `promotes` + `addresses` + `feedback` v2 `status:triaged`
/// + `trace.feedback_promoted`).
fn commit_promoted_human_feedback(
    st: &Store,
    submitter: &Caller,
    fb_id: &str,
    title: &str,
    body: &str,
    trace_actor: &str,
) -> String {
    use impromptu_store::CommitOp;

    let text = if body.is_empty() { title.to_string() } else { format!("{title}\n\n{body}") };
    st.node_put(
        submitter,
        NodePutReq {
            id: Some(fb_id.into()),
            tags: vec!["feedback".into(), "status:open".into()],
            body: json!({
                "title": title,
                "body": body,
                "text": text,
                "status": "open",
                "context": { "scope": "viewport" },
            }),
            expected_version: None,
        },
    )
    .unwrap();
    let source_seq = st.head_seq().unwrap();

    let task_id = format!("task-fb-{fb_id}");
    let desc = if body.is_empty() { title } else { body };
    let mut trace_payload = json!({
        "feedback_id": fb_id,
        "task_id": task_id,
        "store_id": "default",
        "priority": 0,
        "scopes": [],
        "source": "human_feedback",
    });
    if trace_actor == impromptu_store::STORE_PRINCIPAL {
        trace_payload["source_seq"] = json!(source_seq);
    }
    let commit_caller = if trace_actor == impromptu_store::STORE_PRINCIPAL {
        Caller::store()
    } else {
        Caller::new(trace_actor)
    };
    st.commit_as(
        &commit_caller,
        &[],
        &[
            CommitOp::PutNode {
                id: Some(task_id.clone()),
                tags: vec![
                    "priority:0".into(),
                    "source:human_feedback".into(),
                    "status:todo".into(),
                    "task".into(),
                ],
                owner: submitter.principal.clone(),
                body: json!({
                    "kind": "task",
                    "title": title,
                    "description": desc,
                    "status": "todo",
                    "priority": 0,
                    "source": "human_feedback",
                    "feedback_id": fb_id,
                    "store_id": "default",
                    "file_scopes": [],
                    "acceptance": [format!("Address human UI feedback '{title}' ({fb_id})")],
                }),
            },
            CommitOp::PutEdge {
                src: fb_id.into(),
                dst: Handle::Node(task_id.clone()),
                kind: Some("promotes".into()),
                actor: trace_actor.into(),
            },
            CommitOp::PutEdge {
                src: task_id.clone(),
                dst: Handle::Node(fb_id.into()),
                kind: Some("addresses".into()),
                actor: trace_actor.into(),
            },
            CommitOp::PutNode {
                id: Some(fb_id.into()),
                tags: vec!["feedback".into(), "status:triaged".into()],
                owner: submitter.principal.clone(),
                body: json!({
                    "title": title,
                    "body": body,
                    "text": text,
                    "status": "triaged",
                    "promoted_task_id": task_id,
                    "context": { "scope": "viewport" },
                }),
            },
            CommitOp::EmitEvent {
                kind: "trace.feedback_promoted".into(),
                actor: trace_actor.into(),
                target: task_id.clone(),
                payload: trace_payload,
            },
        ],
    )
    .unwrap();
    task_id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standing_mode_promoted_human_feedback_wakes_lead_once_and_coalesces_mentions() {
    use impromptu_store::CommitOp;
    use impromptu_tasks::{review_task_in_store as task_review, ReviewVerdict, TaskReviewReq};
    use impromptu_swarm::Swarm;

    let st = in_memory_store();
    configure_swarm_store(&st);
    // Full default Swarm (including WakeRouter + default 30s AttentionCap + GoalSync + ReviewGate)
    // matching live `--dispatch-mode standing` (`task_dispatch.enabled = false`).
    st.install_hook_plugin(&Swarm::default()).unwrap();

    register_human(&st, "owner", &["owner"], None);
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "worker1", &["worker"], None);
    register_agent(&st, "reviewer", &["reviewer"], None);

    // 1. Three consecutive human feedback submissions with NO `@lead` mention (exact live
    //    `post-128032` dead-drop shape: both `store`-actor flywheel and `human:owner` direct
    //    promotion) MUST each deliver exactly one immediate `wake.deliver` to `agent:lead`
    //    referencing the promoted `task-fb-*` (no 30s delay, no `cron.tick`, no multi-wake storm).
    for (fb_id, title, body, trace_actor) in [
        (
            "node-fb-1",
            "Fit table without horizontal scroll",
            "Mobile viewport clips the rightmost columns",
            impromptu_store::STORE_PRINCIPAL,
        ),
        (
            "node-fb-2",
            "Allow zoom and pan on attached screenshot",
            "Cannot inspect fine details on feedback preview modal",
            impromptu_store::STORE_PRINCIPAL,
        ),
        (
            "node-fb-3",
            "Add attachment paperclip left of microphone",
            "Composer toolbar should expose file picker directly",
            "human:owner",
        ),
    ] {
        let before = st.head_seq().unwrap();
        let task_id =
            commit_promoted_human_feedback(&st, &human("owner"), fb_id, title, body, trace_actor);
        let evs = st.events_since(before, None).unwrap();
        let wakes: Vec<&StoreEvent> =
            evs.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER).collect();
        assert_eq!(
            wakes.len(),
            1,
            "expected exactly 1 immediate wake.deliver for {fb_id} ({task_id}), got: {wakes:?}"
        );
        assert_eq!(wakes[0].target, "agent:lead");
        assert_eq!(wakes[0].payload["target"], json!("agent:lead"));
        assert_eq!(wakes[0].payload["node_id"], json!(task_id));
        assert_eq!(wakes[0].payload["reason"], json!("feedback_promoted"));
        assert_eq!(wakes[0].payload["urgent"], json!(false));
        assert_eq!(wakes[0].payload["actor"], json!("human:owner"));
        assert!(
            wakes[0].payload["summary"].as_str().is_some_and(|s| s.contains(title)),
            "summary should carry feedback title: {:?}",
            wakes[0].payload
        );

        // Trailing `cron.tick` must not flush any hidden duplicate wake.
        let before_tick = st.head_seq().unwrap();
        flush_cron(&st).await;
        assert!(delivered_targets(&st.events_since(before_tick, None).unwrap()).is_empty());
    }

    // 2. Duplicate `trace.feedback_promoted` for an already-promoted `task-fb-*` does NOT re-wake.
    let before = st.head_seq().unwrap();
    st.commit_as(
        &Caller::store(),
        &[],
        &[CommitOp::EmitEvent {
            kind: "trace.feedback_promoted".into(),
            actor: impromptu_store::STORE_PRINCIPAL.into(),
            target: "task-fb-node-fb-1".into(),
            payload: json!({
                "feedback_id": "node-fb-1",
                "task_id": "task-fb-node-fb-1",
                "store_id": "default",
                "priority": 0,
                "scopes": [],
                "source": "human_feedback",
            }),
        }],
    )
    .unwrap();
    flush_cron(&st).await;
    assert!(
        delivered_targets(&st.events_since(before, None).unwrap()).is_empty(),
        "duplicate trace.feedback_promoted for same task must not re-wake lead"
    );

    // 3. Feedback text that happens to mention `@lead`, `@role:lead`, and `@worker1` (including
    //    `GoalSync` auto-goal creation, async v3 hook status update, and `resolved` update) MUST
    //    deliver exactly ONE wake to `agent:lead` referencing `task-fb-*` (zero multi-wake storm
    //    and zero premature `@worker1` wake).
    let before = st.head_seq().unwrap();
    let mention_task_id = commit_promoted_human_feedback(
        &st,
        &human("owner"),
        "node-fb-mention",
        "Duplicate header on Agents > @lead detail view",
        "Navigating from @role:lead to @worker1 repeats the @lead breadcrumb",
        impromptu_store::STORE_PRINCIPAL,
    );
    // Simulate async `[ui.feedback].script` hook v3 node.put on the triaged feedback node.
    put_node(
        &st,
        &human("owner"),
        "node-fb-mention",
        &["feedback", "status:triaged"],
        json!({
            "title": "Duplicate header on Agents > @lead detail view",
            "body": "Navigating from @role:lead to @worker1 repeats the @lead breadcrumb",
            "status": "triaged",
            "promoted_task_id": mention_task_id,
            "hook": { "configured": true, "executed": true, "status": "sent" },
        }),
    );
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    let wakes: Vec<&StoreEvent> = evs.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER).collect();
    assert_eq!(
        wakes.len(),
        1,
        "feedback containing @lead/@role:lead/@worker1 must coalesce to 1 lead wake: {wakes:?}"
    );
    assert_eq!(wakes[0].target, "agent:lead");
    assert_eq!(wakes[0].payload["node_id"], json!(mention_task_id));
    assert_eq!(wakes[0].payload["reason"], json!("feedback_promoted"));

    // Subsequent task lifecycle + feedback `resolved` back-sync keep standard review/approval wakes
    // without re-firing `@lead` prose mentions on status transitions or resolution.
    let before = st.head_seq().unwrap();
    task_update(
        &st,
        &agent("lead"),
        TaskUpdateReq {
            task_id: mention_task_id.clone(),
            owner: Some("worker1".into()),
            reviewers: Some(vec!["reviewer".into()]),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    flush_cron(&st).await;
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:worker1"]);

    let before = st.head_seq().unwrap();
    task_update(
        &st,
        &agent("worker1"),
        TaskUpdateReq {
            task_id: mention_task_id.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    flush_cron(&st).await;
    assert_eq!(
        delivered_targets(&st.events_since(before, None).unwrap()),
        vec!["agent:reviewer"],
        "moving @lead-titled task-fb-* to in_review must wake reviewer only, not re-wake lead"
    );

    task_review(
        &st,
        &agent("reviewer"),
        TaskReviewReq {
            task_id: mention_task_id.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("LGTM".into()),
            store: None,
            defect_class: None,
        },
    )
    .unwrap();
    let before = st.head_seq().unwrap();
    task_update(
        &st,
        &agent("lead"),
        TaskUpdateReq {
            task_id: mention_task_id.clone(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    // Simulate `FeedbackFlywheel` resolving the originating feedback node.
    st.commit_as(
        &Caller::store(),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("node-fb-mention".into()),
                tags: vec!["feedback".into(), "status:resolved".into()],
                owner: "human:owner".into(),
                body: json!({
                    "title": "Duplicate header on Agents > @lead detail view",
                    "body": "Navigating from @role:lead to @worker1 repeats the @lead breadcrumb",
                    "status": "resolved",
                    "resolved_by_task": mention_task_id,
                }),
            },
            CommitOp::EmitEvent {
                kind: "trace.feedback_resolved".into(),
                actor: impromptu_store::STORE_PRINCIPAL.into(),
                target: "node-fb-mention".into(),
                payload: json!({
                    "feedback_id": "node-fb-mention",
                    "task_id": mention_task_id,
                    "status": "resolved",
                }),
            },
        ],
    )
    .unwrap();
    flush_cron(&st).await;
    assert!(
        delivered_targets(&st.events_since(before, None).unwrap()).is_empty(),
        "resolving feedback (even containing @lead) must emit zero wakes"
    );

    // 4. Automated audit feedback (`auto_audit: true` or `context.check_id`) and non-human agent
    //    feedback must NOT wake `agent:lead`.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &human("owner"),
        "node-fb-audit",
        &["feedback", "source:auto_audit", "status:triaged"],
        json!({
            "title": "Audit finding",
            "status": "triaged",
            "auto_audit": true,
            "context": { "check_id": "layout.overflow" },
        }),
    );
    st.commit_as(
        &Caller::store(),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("task-fb-node-fb-audit".into()),
                tags: vec![
                    "priority:0".into(),
                    "source:human_feedback".into(),
                    "status:todo".into(),
                    "task".into(),
                ],
                owner: "human:owner".into(),
                body: json!({
                    "kind": "task",
                    "title": "Audit finding",
                    "status": "todo",
                    "priority": 0,
                    "source": "human_feedback",
                    "feedback_id": "node-fb-audit",
                }),
            },
            CommitOp::EmitEvent {
                kind: "trace.feedback_promoted".into(),
                actor: impromptu_store::STORE_PRINCIPAL.into(),
                target: "task-fb-node-fb-audit".into(),
                payload: json!({
                    "feedback_id": "node-fb-audit",
                    "task_id": "task-fb-node-fb-audit",
                    "source": "human_feedback",
                }),
            },
        ],
    )
    .unwrap();
    commit_promoted_human_feedback(
        &st,
        &agent("worker1"),
        "node-fb-agent",
        "Agent-authored synthetic feedback",
        "Not from a human",
        "agent:worker1",
    );
    flush_cron(&st).await;
    assert!(
        delivered_targets(&st.events_since(before, None).unwrap()).is_empty(),
        "automated audit or non-human feedback must not wake lead"
    );

    // 5. Already-claimed (`status:in_progress`) or parked task at `trace.feedback_promoted` time
    //    must NOT wake `agent:lead`.
    let before = st.head_seq().unwrap();
    for (tid, tags) in [
        ("task-fb-claimed", vec!["task", "status:in_progress", "source:human_feedback"]),
        ("task-fb-parked", vec!["task", "status:todo", "parked", "source:human_feedback"]),
    ] {
        put_node(
            &st,
            &human("owner"),
            tid,
            &tags,
            json!({ "kind": "task", "title": tid, "source": "human_feedback" }),
        );
        st.commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::EmitEvent {
                kind: "trace.feedback_promoted".into(),
                actor: impromptu_store::STORE_PRINCIPAL.into(),
                target: tid.into(),
                payload: json!({ "task_id": tid, "source": "human_feedback" }),
            }],
        )
        .unwrap();
    }
    flush_cron(&st).await;
    assert!(delivered_targets(&st.events_since(before, None).unwrap()).is_empty());

    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_impromptu_swarm_routes_feedback_in_standing_mode_and_yields_to_task_dispatcher_in_ephemeral_mode(
) {
    use impromptu_core::Plugin;
    use impromptu_swarm::{Spawn, SpawnConfig, TaskDispatchConfig, TaskDispatcher, PROC_SCHEME};

    let bin = swarm_bin();
    let dir = tempfile::tempdir().unwrap();
    let plug_dir = dir.path().join("swarm");
    std::fs::create_dir_all(&plug_dir).unwrap();
    let rewritten = raw_plugin_toml()
        .replace("cmd = [\"impromptu-swarm\"]", &format!("cmd = [\"{}\"]", bin.display()));
    std::fs::write(plug_dir.join("plugin.toml"), rewritten).unwrap();

    let write_cfg = |path: &std::path::Path, td_enabled: bool| {
        std::fs::write(
            path,
            format!(
                "[plugins]\npaths = [\"{}\"]\n\n[plugins.swarm]\nenabled = true\ngrant_manifest = true\n\n[swarm.task_dispatch]\nenabled = {td_enabled}\n",
                plug_dir.display()
            ),
        )
        .unwrap();
    };

    // 1. Standing mode (`[swarm.task_dispatch].enabled = false`): OOP `impromptu-swarm` emits
    //    exactly one `wake.deliver` to `agent:lead` (and honors bound channel lead on `channel:main`).
    let cfg_path = dir.path().join("config.toml");
    write_cfg(&cfg_path, false);

    let st = in_memory_store();
    configure_swarm_store(&st);
    assert_eq!(
        st.hooks()
            .unwrap()
            .load_oop_store_plugins(Some(&cfg_path), &[], HostContext::default())
            .await
            .unwrap(),
        1
    );
    register_human(&st, "owner", &["owner"], None);
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "worker1", &["worker"], None);

    let before = st.head_seq().unwrap();
    let standing_tid = commit_promoted_human_feedback(
        &st,
        &human("owner"),
        "oop-standing-1",
        "Sidebar collapses unexpectedly",
        "No mention of any agent handle in this feedback",
        impromptu_store::STORE_PRINCIPAL,
    );
    let evs = st.events_since(before, None).unwrap();
    let wakes: Vec<&StoreEvent> = evs.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER).collect();
    assert_eq!(wakes.len(), 1, "OOP standing mode must wake agent:lead once: {evs:?}");
    assert_eq!(wakes[0].target, "agent:lead");
    assert_eq!(wakes[0].payload["node_id"], json!(standing_tid));
    assert_eq!(wakes[0].payload["reason"], json!("feedback_promoted"));

    // Explicit `leads` binding on `channel:main` routes promoted feedback to that channel lead.
    register_agent(&st, "lead-ui", &["lead"], None);
    bind_channel_lead(&st, "agent:lead-ui", "main");
    let before = st.head_seq().unwrap();
    let ch_tid = commit_promoted_human_feedback(
        &st,
        &human("owner"),
        "oop-standing-2",
        "Toolbar spacing off by 4px",
        "Still no agent mention",
        impromptu_store::STORE_PRINCIPAL,
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(delivered_targets(&evs), vec!["agent:lead-ui"]);
    let wake = evs.iter().find(|e| e.kind == EVENT_WAKE_DELIVER).unwrap();
    assert_eq!(wake.payload["node_id"], json!(ch_tid));

    // 2. Live `config/reload` flipping `[swarm.task_dispatch].enabled = true` (ephemeral mode):
    //    OOP `impromptu-swarm` suppresses the lead wake (both without and with `@lead` in body)
    //    and `TaskDispatcher` claims both promoted `task-fb-*` tasks cleanly with zero lead fights.
    write_cfg(&cfg_path, true);
    st.hooks().unwrap().reload_oop_configs(&cfg_path).await.unwrap();

    let before = st.head_seq().unwrap();
    let _eph_tid_1 = commit_promoted_human_feedback(
        &st,
        &human("owner"),
        "oop-eph-1",
        "Quota chart tooltip clipped",
        "Clips on narrow screens",
        impromptu_store::STORE_PRINCIPAL,
    );
    let _eph_tid_2 = commit_promoted_human_feedback(
        &st,
        &human("owner"),
        "oop-eph-2",
        "Agents > @lead card padding uneven",
        "Compare @lead row with other rows",
        impromptu_store::STORE_PRINCIPAL,
    );
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert!(
        delivered_targets(&evs).is_empty(),
        "ephemeral mode (task_dispatch.enabled = true) must not wake lead to fight TaskDispatcher: {evs:?}"
    );

    // 3. Cold-boot OOP `impromptu-swarm` with `[swarm.task_dispatch].enabled = true` also yields
    //    (both without and with `@lead` in body), real `TaskDispatcher` claims promoted tasks into
    //    `status:in_progress` with zero lead wakes, and malformed config fails closed on startup.
    let eph_st = in_memory_store();
    configure_swarm_store(&eph_st);
    eph_st
        .hooks()
        .unwrap()
        .load_oop_store_plugins(Some(&cfg_path), &[], HostContext::default())
        .await
        .unwrap();
    register_human(&eph_st, "owner", &["owner"], None);
    register_agent(&eph_st, "lead", &["lead"], None);
    let before = eph_st.head_seq().unwrap();
    let cold_tid = commit_promoted_human_feedback(
        &eph_st,
        &human("owner"),
        "oop-eph-cold",
        "Cold ephemeral feedback without mention",
        "Body",
        impromptu_store::STORE_PRINCIPAL,
    );
    let _cold_mention_tid = commit_promoted_human_feedback(
        &eph_st,
        &human("owner"),
        "oop-eph-cold-mention",
        "Cold ephemeral feedback on Agents > @lead",
        "Mentions @lead in body",
        impromptu_store::STORE_PRINCIPAL,
    );
    flush_cron(&eph_st).await;
    assert!(delivered_targets(&eph_st.events_since(before, None).unwrap()).is_empty());

    let worker_sh = dir.path().join("worker_stub.sh");
    std::fs::write(&worker_sh, "#!/bin/sh\nsleep 10\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&worker_sh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut parent_ctx = impromptu_core::Context::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        cwd: dir.path().to_path_buf(),
        default_scheme: PROC_SCHEME.into(),
        imp_binary: worker_sh,
        ..SpawnConfig::default()
    });
    spawn.register(&mut parent_ctx).unwrap();
    let handle = spawn.handle();
    handle.sync_context(&parent_ctx);
    let td = TaskDispatcher::new(
        eph_st.clone(),
        handle.clone(),
        TaskDispatchConfig {
            enabled: true,
            max_concurrent_tasks: 2,
            require_review_approval: false,
            worker_target_scheme: PROC_SCHEME.into(),
            dev_workspace: None,
            ..Default::default()
        },
    )
    .unwrap();
    let before_td = eph_st.head_seq().unwrap();
    let rep = td.run_once().await.unwrap();
    let claimed: Vec<String> = rep.dispatched.iter().map(|d| d.task_id.clone()).collect();
    assert_eq!(claimed, vec![cold_tid.clone()]);
    let claimed_node = eph_st.node_get(&cold_tid).unwrap().unwrap();
    assert!(
        claimed_node.tags.iter().any(|t| t == "status:in_progress"),
        "TaskDispatcher must transition {cold_tid} to status:in_progress: {:?}",
        claimed_node.tags
    );
    let lead_wakes_during_td: Vec<StoreEvent> = eph_st
        .events_since(before_td, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:lead")
        .collect();
    assert!(
        lead_wakes_during_td.is_empty(),
        "TaskDispatcher claim must not wake lead: {lead_wakes_during_td:?}"
    );
    handle.shutdown_all().await;
    assert_no_after_errors(&eph_st);

    let bad_cfg = dir.path().join("bad.toml");
    std::fs::write(
        &bad_cfg,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.swarm]\nenabled = true\ngrant_manifest = true\n\n[swarm.task_dispatch]\nenabled = \"yes\"\n",
            plug_dir.display()
        ),
    )
    .unwrap();
    let bad_st = in_memory_store();
    let bad_res = bad_st
        .hooks()
        .unwrap()
        .load_oop_store_plugins(Some(&bad_cfg), &[], HostContext::default())
        .await;
    assert!(bad_res.is_err(), "malformed task_dispatch.enabled must fail closed");

    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paged_out_reviewer_is_assigned_and_woken_while_unrespawnable_actors_stay_silent() {
    use impromptu_store::CommitOp;
    use impromptu_swarm::actor_bridge::{
        EVENT_AGENT_PAGED_IN, EVENT_AGENT_PAGED_OUT, EVENT_AGENT_RETIRED,
    };
    use impromptu_swarm::edges::EDGE_KIND_REVIEW_BY;
    use impromptu_swarm::review_gate::{ReviewGate, ReviewMode};
    use impromptu_swarm::{
        actor_patch_meta, delivered_wake_node_id, Swarm, META_MANUALLY_STOPPED, TAG_OFFLINE,
        TAG_RETIRED, TAG_SWARM_WAKE,
    };

    let st = in_memory_store();
    st.seed_owner("human:admin").unwrap();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm {
        review_gate: ReviewGate {
            default_required_approvals: 1,
            mode: ReviewMode::Pool,
            ..Default::default()
        },
        attention_cap: AttentionCap {
            enabled: true,
            window_ms: 0,
            deliver_leading_edge: true,
        },
        ..Default::default()
    })
    .unwrap();

    st.seed_owner("human:admin").unwrap();
    let admin = human("admin");
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "worker1", &["worker"], None);

    let register_offline_reviewer =
        |st: &Store, id: &str, extra_tags: &[&str], spec: Option<Value>, meta: Value| {
            actor_upsert(
                st,
                &Caller::store(),
                ActorUpsertReq {
                    id: Some(id.into()),
                    handles: vec![format!("agent:{id}"), "role:reviewer".into()],
                    spec,
                    meta: Some(meta),
                    ..Default::default()
                },
            )
            .unwrap();
            if !extra_tags.is_empty() {
                st.commit_as(
                    &Caller::store(),
                    &[],
                    &[CommitOp::AddTags {
                        id: format!("agent:{id}"),
                        tags: extra_tags.iter().map(|t| (*t).to_string()).collect(),
                        actor: admin.principal.clone(),
                    }],
                )
                .unwrap();
            }
            mark_actor_offline(st, id);
        };

    // Valid idle-paged-out standing reviewer.
    let valid_spec = |id: &str| {
        json!({
            "role": "reviewer",
            "model": "test-model-high",
            "target": format!("proc://{id}"),
            "keep_alive": false,
        })
    };
    register_offline_reviewer(
        &st,
        "reviewer",
        &[],
        Some(valid_spec("reviewer")),
        json!({ "paged_out": true, "paged_out_reason": "idle_page_out", "parent_agent_id": "lead" }),
    );

    // Non-wakeable offline reviewers (must NEVER be selected by ReviewGate or woken by WakeRouter).
    register_offline_reviewer(&st, "rev-crashed", &[], Some(valid_spec("rev-crashed")), json!({}));
    register_offline_reviewer(
        &st,
        "rev-stopped",
        &[],
        Some(valid_spec("rev-stopped")),
        json!({ "paged_out": true, META_MANUALLY_STOPPED: true }),
    );
    register_offline_reviewer(
        &st,
        "rev-retired-tag",
        &[TAG_RETIRED],
        Some(valid_spec("rev-retired-tag")),
        json!({ "paged_out": true }),
    );
    register_offline_reviewer(
        &st,
        "rev-retired-meta",
        &[],
        Some(valid_spec("rev-retired-meta")),
        json!({ "paged_out": true }),
    );
    // `actor_upsert` strips `meta.retired`, so patch it on after upsert to test stale metadata.
    actor_patch_meta(
        &st,
        &agent("rev-retired-meta"),
        "rev-retired-meta",
        [("retired".into(), Some(json!(true)))],
        None,
    )
    .unwrap();
    register_offline_reviewer(&st, "rev-no-spec", &[], Some(json!({})), json!({ "paged_out": true }));
    register_offline_reviewer(
        &st,
        "rev-empty-args",
        &[],
        Some(json!({ "args": [] })),
        json!({ "paged_out": true }),
    );
    register_offline_reviewer(
        &st,
        "rev-bad-target",
        &[],
        Some(json!({ "target": "not-a-uri" })),
        json!({ "paged_out": true }),
    );
    register_offline_reviewer(
        &st,
        "rev-ext-target",
        &[],
        Some(json!({ "target": "https://hooks.example.com/rev" })),
        json!({ "paged_out": true }),
    );
    register_offline_reviewer(
        &st,
        "rev-agent-target",
        &[],
        Some(json!({ "target": "agent://rev-agent-target" })),
        json!({ "paged_out": true }),
    );
    // Offline human with stale `paged_out` + `spec` can never be respawned.
    actor_upsert(
        &st,
        &admin,
        ActorUpsertReq {
            id: Some("human:bob".into()),
            handles: vec!["human:bob".into(), "role:reviewer".into()],
            spec: Some(json!({ "role": "reviewer" })),
            meta: Some(json!({ "paged_out": true })),
            ..Default::default()
        },
    )
    .unwrap();
    st.commit_as(
        &admin,
        &[],
        &[CommitOp::AddTags {
            id: "human:bob".into(),
            tags: vec![TAG_OFFLINE.into()],
            actor: admin.principal.clone(),
        }],
    )
    .unwrap();

    // 1. Supervisor lifecycle/error events targeting `agent:reviewer` MUST NOT self-wake it.
    let before = st.head_seq().unwrap();
    for kind in [EVENT_AGENT_PAGED_OUT, EVENT_AGENT_PAGED_IN, EVENT_AGENT_RETIRED, "agent.error"] {
        st.emit_event(
            &agent("lead"),
            kind,
            "agent:reviewer",
            Some(json!({ "principal": "reviewer", "reason": "idle_page_out" })),
        )
        .unwrap();
    }
    let evs = st.events_since(before, None).unwrap();
    assert!(
        delivered_targets(&evs).is_empty(),
        "lifecycle/error events must never wake a paged-out actor: {evs:?}"
    );

    // 2. `task_update(status=in_review)` with `reviewers` omitted picks `agent:reviewer` from pool
    //    and emits `wake.deliver` + `swarm_wake` projection (ignoring all unrespawnable reviewers).
    let created = task_create(
        &st,
        &agent("lead"),
        TaskCreateReq {
            title: "Embed channels.js".into(),
            owner: Some("worker1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let tid = created.task.id.clone();
    let before = st.head_seq().unwrap();
    task_update(
        &st,
        &agent("worker1"),
        TaskUpdateReq {
            task_id: tid.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let task_reviewers = |st: &Store, task_id: &str| -> Vec<String> {
        let mut out: Vec<String> = st
            .edge_list_by_kind(Some(task_id), None, Some(EDGE_KIND_REVIEW_BY))
            .unwrap()
            .into_iter()
            .map(|e| e.dst)
            .collect();
        out.sort();
        out
    };
    let assigned = task_reviewers(&st, &tid);
    assert_eq!(assigned, vec!["agent:reviewer"], "pool mode must pick paged-out reviewer");
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(delivered_targets(&evs), vec!["agent:reviewer"]);
    let wake_node = st
        .node_get(&delivered_wake_node_id("agent:reviewer"))
        .unwrap()
        .expect("swarm_wake projection must be written for paged-out reviewer");
    assert!(wake_node.has_tag(TAG_SWARM_WAKE));

    // 3. Explicit `reviewers: ["agent:reviewer"]` (and unrespawnable explicit reviewer stays silent).
    let created2 = task_create(
        &st,
        &agent("lead"),
        TaskCreateReq {
            title: "Explicit reviewer".into(),
            owner: Some("worker1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let before = st.head_seq().unwrap();
    task_update(
        &st,
        &agent("worker1"),
        TaskUpdateReq {
            task_id: created2.task.id.clone(),
            status: Some(TaskStatus::InReview),
            reviewers: Some(vec!["agent:reviewer".into(), "agent:rev-crashed".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    let mut targets = delivered_targets(&st.events_since(before, None).unwrap());
    targets.dedup();
    assert_eq!(targets, vec!["agent:reviewer"]);

    // 4. `store_reply` with `to=["agent:reviewer"]`, `to=["role:reviewer"]`, and multi-`to`
    //    all emit `wake.deliver` AND project `swarm_wake` with the referenced thread/message node.
    put_node(
        &st,
        &agent("lead"),
        "thread-rev",
        &["message", "channel:main"],
        json!({ "body": "root" }),
    );
    for to in [
        vec!["agent:reviewer".to_string()],
        vec!["role:reviewer".to_string()],
        vec!["agent:worker1".to_string(), "agent:reviewer".to_string()],
    ] {
        let before = st.head_seq().unwrap();
        reply_in_store(
            &st,
            &agent("lead"),
            ReplyReq {
                body: "Please review when ready".into(),
                thread_id: Some("thread-rev".into()),
                to: to.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        let evs = st.events_since(before, None).unwrap();
        let rev_wakes: Vec<&StoreEvent> = evs
            .iter()
            .filter(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:reviewer")
            .collect();
        assert_eq!(rev_wakes.len(), 1, "to={to:?} must wake paged-out reviewer once: {evs:?}");
        assert_eq!(rev_wakes[0].payload["node_id"], json!("thread-rev"));
        let got = delivered_targets(&evs);
        assert!(
            got.iter().all(|t| t == "agent:reviewer" || t == "agent:worker1"),
            "to={to:?} must not wake unrespawnable reviewers: {got:?}"
        );
    }

    // 5. `@reviewer` mention, `@role:reviewer` mention, and urgent escalation wake paged-out reviewer.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("worker1"),
        "m-mention",
        &["message", "channel:main"],
        json!({ "body": "ping @reviewer @rev-crashed @rev-retired-tag @rev-retired-meta @rev-no-spec @rev-stopped @bob" }),
    );
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:reviewer"]);

    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("worker1"),
        "m-role",
        &["message", "channel:main"],
        json!({ "body": "need @role:reviewer right now", "needs_decision": true }),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(delivered_targets(&evs), vec!["agent:reviewer"]);
    assert!(evs.iter().any(|e| e.kind == EVENT_WAKE_DELIVER && e.payload["urgent"] == json!(true)));

    let before = st.head_seq().unwrap();
    st.emit_event(
        &agent("lead"),
        "nudge.escalate",
        "agent:reviewer",
        Some(json!({ "node_id": tid, "text": "[escalate] stalled review" })),
    )
    .unwrap();
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:reviewer"]);

    // 6. `agent.page_in_failed` targeting `role:reviewer` must not self-wake the failed actor,
    //    while `role:lead` (from another actor) is woken urgently.
    let before = st.head_seq().unwrap();
    st.emit_event(
        &agent("lead"),
        "agent.page_in_failed",
        "role:reviewer",
        Some(json!({
            "actor_id": "agent:reviewer",
            "principal": "reviewer",
            "urgent": true,
            "text": "[escalation] failed to page in @reviewer",
        })),
    )
    .unwrap();
    assert!(
        delivered_targets(&st.events_since(before, None).unwrap()).is_empty(),
        "agent.page_in_failed must not wake its own failed actor_id"
    );
    let before = st.head_seq().unwrap();
    st.emit_event(
        &agent("worker1"),
        "agent.page_in_failed",
        "role:lead",
        Some(json!({
            "actor_id": "agent:reviewer",
            "principal": "reviewer",
            "urgent": true,
            "text": "[escalation] failed to page in @reviewer",
        })),
    )
    .unwrap();
    assert_eq!(delivered_targets(&st.events_since(before, None).unwrap()), vec!["agent:lead"]);

    // 7. Paged-out worker with `role`/`model` (no `target`) or `command` spec is also wakeable.
    for (id, spec) in [
        ("w-role-spec", json!({ "role": "worker", "model": "m1" })),
        ("w-cmd-spec", json!({ "command": "/usr/bin/env", "args": [] })),
    ] {
        actor_upsert(
            &st,
            &admin,
            ActorUpsertReq {
                id: Some(id.into()),
                handles: vec![format!("agent:{id}"), "role:worker".into()],
                spec: Some(spec),
                ..Default::default()
            },
        )
        .unwrap();
        actor_patch_meta(&st, &agent(id), id, [("paged_out".into(), Some(json!(true)))], None)
            .unwrap();
        mark_actor_offline(&st, id);
    }
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "m-workers",
        &["message", "channel:main"],
        json!({ "body": "hey @w-role-spec and @w-cmd-spec" }),
    );
    assert_eq!(
        delivered_targets(&st.events_since(before, None).unwrap()),
        vec!["agent:w-cmd-spec", "agent:w-role-spec"]
    );

    // 8. Explicit configured `ReviewGate` pool also includes paged-out reviewer and skips
    //    crashed/retired/missing-spec/manually-stopped entries.
    let st_exp = in_memory_store();
    configure_swarm_store(&st_exp);
    st_exp
        .install_hook_plugin(&ReviewGate {
            default_required_approvals: 1,
            mode: ReviewMode::Pool,
            reviewers: vec![
                "agent:rev-crashed".into(),
                "agent:rev-retired-tag".into(),
                "agent:rev-no-spec".into(),
                "agent:rev-stopped".into(),
                "agent:reviewer".into(),
            ],
            ..Default::default()
        })
        .unwrap();
    register_offline_reviewer(&st_exp, "rev-crashed", &[], Some(valid_spec("rev-crashed")), json!({}));
    register_offline_reviewer(
        &st_exp,
        "rev-retired-tag",
        &[TAG_RETIRED],
        Some(valid_spec("rev-retired-tag")),
        json!({ "paged_out": true }),
    );
    register_offline_reviewer(
        &st_exp,
        "rev-no-spec",
        &[],
        Some(json!({})),
        json!({ "paged_out": true }),
    );
    register_offline_reviewer(
        &st_exp,
        "rev-stopped",
        &[],
        Some(valid_spec("rev-stopped")),
        json!({ "paged_out": true, META_MANUALLY_STOPPED: true }),
    );
    register_offline_reviewer(
        &st_exp,
        "reviewer",
        &[],
        Some(valid_spec("reviewer")),
        json!({ "paged_out": true }),
    );
    put_node(&st_exp, &agent("lead"), "t-exp", &["task", "status:in_review"], json!({}));
    assert_eq!(task_reviewers(&st_exp, "t-exp"), vec!["agent:reviewer"]);

    assert_no_after_errors(&st);
    assert_no_after_errors(&st_exp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn channel_posted_human_feedback_wakes_lead_once_in_plugin_channel() {
    use impromptu_store::{CommitOp, Handle};
    use impromptu_swarm::{ConversationMessage, Swarm, EVENT_KIND_MESSAGE};

    let st = in_memory_store();
    st.seed_owner("human:owner").unwrap();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm::default()).unwrap();

    register_human(&st, "owner", &["owner"], None);
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "worker1", &["worker"], Some(json!({ "wake_mode": "hybrid" })));
    register_agent(&st, "reviewer", &["reviewer"], None);

    // Subscribe hybrid `worker1` to `channel:main` to verify `channel:imp::flywheel` scope stays
    // isolated from `channel:main` and never wakes `worker1` on flywheel feedback.
    st.commit_as(
        &human("owner"),
        &[],
        &[CommitOp::PutNode {
            id: Some("channel:imp::flywheel".into()),
            tags: vec![
                "channel".into(),
                "plugin_channel".into(),
                "plugin:flywheel".into(),
                "channel:imp::flywheel".into(),
            ],
            owner: "human:owner".into(),
            body: json!({
                "name": "imp::flywheel",
                "label": "imp::flywheel",
                "plugin": "flywheel",
                "kind": "agent",
                "source": "plugin",
                "enabled": true,
                "show_in_chat": true,
                "visible": true,
                "route_about_tags": ["task"],
                "order": 10,
            }),
        }],
    )
    .unwrap();
    st.commit_as(
        &agent("worker1"),
        &[],
        &[CommitOp::PutEdge {
            src: "agent:worker1".into(),
            dst: Handle::Node("channel:main".into()),
            kind: Some("subscribes".into()),
            actor: "agent:worker1".into(),
        }],
    )
    .unwrap();

    // 1. v1 human `feedback` + `message` in `channel:imp::flywheel` (with prose @mentions of
    //    worker/reviewer/lead and companion `message` event) delivers strictly 1 immediate
    //    `human_post` wake to `agent:lead` with zero `cron.tick` delay.
    let before = st.head_seq().unwrap();
    let fb_tags = vec![
        "channel:imp::flywheel".to_string(),
        "feedback".to_string(),
        "has-attachments".to_string(),
        "message".to_string(),
        "status:open".to_string(),
    ];
    let fb_text = "**Feedback: Post feedback to flywheel**\n\nCc @worker1 @role:worker @role:reviewer @lead\n\n_Context:_ url=/";
    st.commit_as(
        &human("owner"),
        &[],
        &[
            CommitOp::PutNode {
                id: Some("fb-msg-1".into()),
                tags: fb_tags.clone(),
                owner: "human:owner".into(),
                body: json!({
                    "title": "Post feedback to flywheel",
                    "body": "Cc @worker1 @role:worker @role:reviewer @lead",
                    "text": fb_text,
                    "status": "open",
                    "channel": "imp::flywheel",
                    "author": "human:alice",
                    "created_at": 1_000,
                }),
            },
            CommitOp::EmitEvent {
                kind: EVENT_KIND_MESSAGE.into(),
                actor: "human:owner".into(),
                target: "fb-msg-1".into(),
                payload: json!({
                    "tags": fb_tags,
                    "message_id": "fb-msg-1",
                    "author": "human:alice",
                    "body": fb_text,
                    "channel": "imp::flywheel",
                }),
            },
        ],
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    let wakes: Vec<&StoreEvent> = evs.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER).collect();
    assert_eq!(wakes.len(), 1, "expected 1 immediate human_post wake: {wakes:?}");
    assert_eq!(wakes[0].target, "agent:lead");
    assert_eq!(wakes[0].payload["reason"], json!("human_post"));
    assert_eq!(wakes[0].payload["node_id"], json!("fb-msg-1"));
    assert_eq!(wakes[0].payload["urgent"], json!(false));

    // 2. Subsequent v2 (async hook) and v3 (`status:resolved`) writes + explicit
    //    `trace.feedback_promoted` on the `message`-tagged feedback do NOT re-wake.
    let before_upd = st.head_seq().unwrap();
    put_node(
        &st,
        &human("owner"),
        "fb-msg-1",
        &["channel:imp::flywheel", "feedback", "has-attachments", "message", "status:open"],
        json!({
            "title": "Post feedback to flywheel",
            "body": "",
            "text": fb_text,
            "status": "open",
            "channel": "imp::flywheel",
            "author": "human:alice",
            "hook": { "configured": true, "executed": true, "status": "sent" },
        }),
    );
    put_node(
        &st,
        &human("owner"),
        "fb-msg-1",
        &["channel:imp::flywheel", "feedback", "has-attachments", "message", "status:resolved"],
        json!({
            "title": "Post feedback to flywheel",
            "body": "",
            "text": fb_text,
            "status": "resolved",
            "channel": "imp::flywheel",
            "author": "human:alice",
        }),
    );
    put_node(
        &st,
        &human("owner"),
        "task-fb-fb-msg-1",
        &["task", "status:todo", "source:human_feedback", "channel:imp::flywheel"],
        json!({ "title": "Post feedback to flywheel", "feedback_id": "fb-msg-1" }),
    );
    st.commit_as(
        &Caller::store(),
        &[],
        &[CommitOp::EmitEvent {
            kind: "trace.feedback_promoted".into(),
            actor: impromptu_store::STORE_PRINCIPAL.into(),
            target: "task-fb-fb-msg-1".into(),
            payload: json!({ "feedback_id": "fb-msg-1", "task_id": "task-fb-fb-msg-1" }),
        }],
    )
    .unwrap();
    flush_cron(&st).await;
    assert!(
        delivered_targets(&st.events_since(before_upd, None).unwrap()).is_empty(),
        "v2/v3 updates and trace.feedback_promoted on channel feedback must not re-wake"
    );

    // 3. Title-only feedback message projects its formatted `text` via `ConversationMessage`.
    let fb_node = st.node_get("fb-msg-1").unwrap().unwrap();
    assert_eq!(ConversationMessage::from_node(&fb_node).unwrap().body, fb_text);

    // 4. Auto-audit feedback messages, standalone feedback (no `message` tag), and `[task]` audit
    //    posts in `channel:imp::flywheel` (agent or human) do NOT wake `agent:lead`.
    let before_noise = st.head_seq().unwrap();
    put_node(
        &st,
        &human("owner"),
        "fb-audit-1",
        &["channel:imp::flywheel", "feedback", "message", "status:open"],
        json!({
            "title": "Auto check failed",
            "text": "**Feedback: Auto check failed**",
            "channel": "imp::flywheel",
            "context": { "source": "auto_audit", "check_id": "c1" },
        }),
    );
    put_node(
        &st,
        &human("owner"),
        "fb-standalone-1",
        &["feedback", "status:open"],
        json!({ "title": "Standalone", "text": "**Feedback: Standalone**" }),
    );
    put_node(
        &st,
        &agent("worker1"),
        "fw-audit-agent",
        &["channel:imp::flywheel", "message"],
        json!({ "body": "[task] task-9 updated by agent:worker1", "channel": "imp::flywheel" }),
    );
    put_node(
        &st,
        &human("owner"),
        "fw-audit-human",
        &["channel:imp::flywheel", "message"],
        json!({ "body": "[task] task-9 created by human:owner", "channel": "imp::flywheel" }),
    );
    flush_cron(&st).await;
    assert!(
        delivered_targets(&st.events_since(before_noise, None).unwrap()).is_empty(),
        "auto-audit, standalone feedback, and [task] audit posts must not wake lead"
    );

    assert_no_after_errors(&st);
}

#[tokio::test]
async fn r2_wake_router_routes_task_needs_decision_and_decided_signals() {
    let st = immediate_store();
    register_agent(&st, "worker1", &["worker"], None);
    register_agent(&st, "lead", &["lead"], None);
    let created = task_create(
        &st,
        &agent("lead"),
        TaskCreateReq {
            title: "Decision wake task".into(),
            owner: Some("worker1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let tid = created.task.id;

    let before_dec = st.head_seq().unwrap();
    st.commit_as(
        &agent("lead"),
        &[],
        &[impromptu_store::CommitOp::EmitEvent {
            kind: "task.needs_decision".into(),
            target: tid.clone(),
            payload: json!({
                "task_id": tid,
                "requested_by": "agent:lead",
                "question": "Pick option?"
            }),
            actor: "agent:lead".into(),
        }],
    )
    .unwrap();
    let evs_nd = st.events_since(before_dec, None).unwrap();
    assert_eq!(delivered_targets(&evs_nd), vec!["agent:worker1"]);

    let before_res = st.head_seq().unwrap();
    st.commit_as(
        &human("owner"),
        &[],
        &[impromptu_store::CommitOp::EmitEvent {
            kind: "task.decided".into(),
            target: tid.clone(),
            payload: json!({
                "task_id": tid,
                "resolved_by": "human:owner",
                "answer": "option A"
            }),
            actor: "human:owner".into(),
        }],
    )
    .unwrap();
    let evs_dec = st.events_since(before_res, None).unwrap();
    assert_eq!(delivered_targets(&evs_dec), vec!["agent:lead", "agent:worker1"]);
    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mention_parity_corpus_and_linear_scan_match_across_wake_router_and_reply_summary() {
    use impromptu_store::{CommitOp, Handle, IncomingSummary, IncomingSummarySpec};
    use impromptu_swarm::{
        enrich_reply_summaries, extract_mentions_and_roles, ReplySummaryEnrichOpts,
        MAX_REPLY_SUMMARY_ENTRIES, MAX_REPLY_SUMMARY_PAGE_NODES,
    };

    let cases: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("fixtures/mention_parity_corpus.json")).unwrap();
    assert!(!cases.is_empty());

    // Collect every kept direct mention, role, and suppressed decoy across the corpus and
    // register live wakeable actors so end-to-end WakeRouter commits verify zero phantom wakes.
    let mut all_direct = std::collections::BTreeSet::new();
    let mut all_roles = std::collections::BTreeSet::new();
    for case in &cases {
        for key in ["mentions", "suppressed"] {
            for m in case[key].as_array().unwrap().iter().filter_map(serde_json::Value::as_str) {
                let low = m.to_ascii_lowercase();
                if let Some(r) = low.strip_prefix("role:") {
                    all_roles.insert(r.to_string());
                } else {
                    all_direct.insert(low);
                }
            }
        }
    }

    let st = immediate_store();
    let poster = agent("parity-poster");
    register_agent(&st, "parity-poster", &[], None);
    for id in &all_direct {
        register_agent(&st, id, &[], None);
    }
    for role in &all_roles {
        register_agent(&st, &format!("role-holder-{role}"), &[role.as_str()], None);
    }
    put_node(&st, &poster, "parity-root", &["message", "channel:main"], json!({"body": "root"}));

    let spec = IncomingSummarySpec {
        edge_kinds: vec!["replies_to".into()],
        max_owners: 8,
        exclusion: impromptu_store::TagExclusion::default(),
        max_descendants: None,
    };

    for (idx, case) in cases.iter().enumerate() {
        let name = case["name"].as_str().unwrap();
        let text = case["text"].as_str().unwrap();
        let want_all: Vec<String> = case["mentions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_ascii_lowercase())
            .collect();
        let want_direct_ordered: Vec<String> =
            want_all.iter().filter(|m| !m.starts_with("role:")).cloned().collect();
        let want_set: std::collections::BTreeSet<String> = want_all.iter().cloned().collect();

        // 1. `wake_router::extract_mentions_and_roles` matches unified direct + `role:*` set.
        let (got_direct, got_roles) = extract_mentions_and_roles(text, &json!({}));
        let mut got_set: std::collections::BTreeSet<String> =
            got_direct.into_iter().map(|d| d.to_ascii_lowercase()).collect();
        got_set.extend(got_roles.into_iter().map(|r| format!("role:{r}")));
        assert_eq!(got_set, want_set, "extract_mentions_and_roles mismatch on case '{name}'");

        // 2. Live WakeRouter store commit delivers strictly to kept targets (0 phantom wakes).
        let reply_id = format!("parity-reply-{idx}");
        let before = st.head_seq().unwrap();
        st.commit_as(
            &poster,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(reply_id.clone()),
                    tags: vec!["message".into(), "channel:main".into(), "priority:0".into()],
                    owner: "agent:parity-poster".into(),
                    body: json!({"body": text, "needs_decision": true}),
                },
                CommitOp::PutEdge {
                    actor: "agent:parity-poster".into(),
                    src: reply_id.clone(),
                    dst: Handle::Node("parity-root".into()),
                    kind: Some("replies_to".into()),
                },
            ],
        )
        .unwrap();
        let mut want_wakes: Vec<String> = want_all
            .iter()
            .map(|m| match m.strip_prefix("role:") {
                Some(r) => format!("agent:role-holder-{r}"),
                None => format!("agent:{m}"),
            })
            .collect();
        want_wakes.sort();
        want_wakes.dedup();
        assert_eq!(
            delivered_targets(&st.events_since(before, None).unwrap()),
            want_wakes,
            "WakeRouter live delivery mismatch on case '{name}'"
        );

        // 3. `reply_summary::enrich_reply_summaries` matches exact ordered direct mentions.
        let raw_summary = IncomingSummary {
            count: idx + 1,
            last_created_at: Some(idx as i64 + 1),
            last_id: Some(reply_id.clone()),
            owners: vec!["agent:parity-poster".into()],
        };
        let enriched = enrich_reply_summaries(
            &st,
            &[("parity-root", &raw_summary)],
            &ReplySummaryEnrichOpts {
                spec: &spec,
                exclude_channels: &[],
                max_entries_per_thread: MAX_REPLY_SUMMARY_ENTRIES,
                max_page_nodes: MAX_REPLY_SUMMARY_PAGE_NODES,
            },
        )
        .unwrap();
        let entry = enriched["parity-root"]
            .replies
            .as_ref()
            .unwrap()
            .iter()
            .find(|r| r.id == reply_id)
            .unwrap();
        assert_eq!(
            entry.mentions, want_direct_ordered,
            "reply_summary::enrich_reply_summaries mismatch on case '{name}'"
        );
    }

    // 3b. Non-`role:` namespaced `@ns:id` tokens stay intact in `wake_router` (for
    // `resolve_actor_ref`) while `reply_summary` skips them instead of emitting bare `agent`/`user`.
    let ns_text = "ping @agent:foo @human:alice @user:foo and @keep:";
    let (ns_direct, ns_roles) = extract_mentions_and_roles(ns_text, &json!({}));
    assert_eq!(
        ns_direct,
        ["agent:foo", "human:alice", "keep", "user:foo"]
            .into_iter()
            .map(str::to_string)
            .collect()
    );
    assert!(ns_roles.is_empty());
    put_node(&st, &poster, "parity-ns-root", &["message", "channel:main"], json!({"body": "root"}));
    st.commit_as(
        &poster,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("parity-ns-reply".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "agent:parity-poster".into(),
                body: json!({"body": ns_text}),
            },
            CommitOp::PutEdge {
                actor: "agent:parity-poster".into(),
                src: "parity-ns-reply".into(),
                dst: Handle::Node("parity-ns-root".into()),
                kind: Some("replies_to".into()),
            },
        ],
    )
    .unwrap();
    let ns_summary = IncomingSummary {
        count: 1,
        last_created_at: Some(1),
        last_id: Some("parity-ns-reply".into()),
        owners: vec!["agent:parity-poster".into()],
    };
    let ns_enriched = enrich_reply_summaries(
        &st,
        &[("parity-ns-root", &ns_summary)],
        &ReplySummaryEnrichOpts {
            spec: &spec,
            exclude_channels: &[],
            max_entries_per_thread: MAX_REPLY_SUMMARY_ENTRIES,
            max_page_nodes: MAX_REPLY_SUMMARY_PAGE_NODES,
        },
    )
    .unwrap();
    assert_eq!(
        ns_enriched["parity-ns-root"].replies.as_ref().unwrap()[0].mentions,
        vec!["keep".to_string()]
    );

    // 4. Linear O(n) adversarial inputs (unclosed tags, quoted attrs, overlapping alternating-quote
    // chains, deep nesting, varied backtick runs, multi-line tilde, dense `@` URL tokens) complete
    // well within budget without swallowing trailing `@keep`.
    let varied_ticks: String = (1..=220).map(|k| format!("{} ", "`".repeat(k))).collect();
    let adversarial = [
        ("unclosed_code_10k", format!("{} @keep", "<code>".repeat(10_000))),
        (
            "unclosed_widget_quoted_gt_5k",
            format!("{} @keep", "<html-widget title=\"a>b\">".repeat(5_000)),
        ),
        ("unclosed_script_10k", format!("{} @keep", "<script>".repeat(10_000))),
        (
            "deep_nested_code_5k",
            format!("{}@drop{} @keep", "<code>".repeat(5_000), "</code>".repeat(5_000)),
        ),
        ("unclosed_attr_quotes_10k", format!("{} @keep", "<code a=\"".repeat(10_000))),
        ("unclosed_many_attrs_10k", format!("<html-widget {} @keep", "a=\">\" ".repeat(10_000))),
        ("alt_quote_chain_code_8k", format!("{} @keep", "<code a='\"x' b=\"".repeat(8_000))),
        (
            "alt_quote_chain_nested_pre_8k",
            format!("<code>{} @keep", "<pre a='\"x' b=\"".repeat(8_000)),
        ),
        (
            "alt_quote_chain_closed_pre_8k",
            format!("<code>{}\"> @keep", "<pre a='\"x' b=\"".repeat(8_000)),
        ),
        (
            "alt_quote_chain_unclosed_script_8k",
            format!("<code>{}\"> @keep", "<script a='\"x' b=\"".repeat(8_000)),
        ),
        ("tilde_multiline_no_tick_80k", format!("~\n{}@keep", "a\n".repeat(80_000))),
        (
            "tilde_multiline_utf8_trailing_tick_80k",
            format!("~\n{}`@drop` @keep", "🎉\n".repeat(80_000)),
        ),
        ("varied_unclosed_backticks", format!("{varied_ticks}@keep")),
        ("dense_url_at_tokens_10k", format!("https://ex.test/{} @keep", "(@drop)".repeat(10_000))),
    ];
    let want_keep: std::collections::BTreeSet<String> = ["keep".to_string()].into_iter().collect();
    let start = std::time::Instant::now();
    for (label, payload) in &adversarial {
        let (direct, roles) = extract_mentions_and_roles(payload, &json!({}));
        assert_eq!(direct, want_keep, "adversarial '{label}' direct mismatch");
        assert!(roles.is_empty(), "adversarial '{label}' roles mismatch");
    }
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "adversarial O(n) mention scan exceeded budget: {:?}",
        start.elapsed()
    );
    assert_no_after_errors(&st);
}

#[tokio::test]
async fn source_view_tag_routes_wakes_and_enforces_commit_before_contract() {
    use impromptu_store::{CommitOp, NodeQuery, TagPredicate};
    use impromptu_swarm::{
        is_valid_source_view, load_node_thread_json, query_conversation, reply_in_store,
        source_view_from_tags, source_view_tag, validate_source_view, ConversationMessage,
        ConversationQuery, ReplyReq,
    };

    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&impromptu_swarm::Swarm {
        attention_cap: AttentionCap {
            enabled: true,
            window_ms: 0,
            deliver_leading_edge: true,
        },
        ..impromptu_swarm::Swarm::default()
    })
    .unwrap();
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "worker", &["worker"], None);
    let alice = human("alice");
    let worker = agent("worker");

    for ok in ["a", "chat", "tasks", "flywheel", "settings", "drafts", "v_ops", "v_ops-1_a"] {
        assert!(is_valid_source_view(ok), "expected valid: {ok}");
        assert_eq!(validate_source_view(ok).unwrap(), ok);
        assert_eq!(source_view_tag(ok).unwrap(), format!("view:{ok}"));
    }
    let max_ok = format!("v_{}", "a".repeat(30));
    assert!(is_valid_source_view(&max_ok));
    let too_long = "a".repeat(33);
    for bad in [
        "", " ", " chat", "chat ", "Chat", "1chat", "_chat", "-chat", "chat-",
        "class:foo", "slug:foo", "collection:foo", "surface:page", "workspace:w",
        "instance:i", "target:t", "view:chat", "view:class:foo", "a/b",
        "chat?token=1", "chat#x", "chat\n", "chat\0", "https://example.com",
        "constructor", "prototype", "__proto__", too_long.as_str(),
    ] {
        assert!(!is_valid_source_view(bad), "expected invalid: {bad:?}");
        let err = reply_in_store(
            &st,
            &alice,
            ReplyReq {
                body: "hello".into(),
                source_view: Some(bad.into()),
                ..Default::default()
            },
        );
        assert!(err.is_err(), "reply_in_store must reject source_view={bad:?}");
    }

    // Valid source_view stamps view:<slug> tag only (no body duplication) and wakes @worker cleanly.
    let before = st.events_since(0, None).unwrap().last().map_or(0, |e| e.seq);
    let r_vops = reply_in_store(
        &st,
        &alice,
        ReplyReq {
            body: "Check @worker from custom view".into(),
            source_view: Some("v_ops".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r_vops.message.has_tag("view:v_ops"));
    assert!(r_vops.message.body.get("source_view").is_none());
    assert_eq!(r_vops.event.payload["source_view"], "v_ops");
    assert_eq!(source_view_from_tags(&r_vops.message.tags).as_deref(), Some("v_ops"));
    assert_eq!(
        ConversationMessage::from_node(&r_vops.message).unwrap().source_view.as_deref(),
        Some("v_ops")
    );
    let evs = st.events_since(before, None).unwrap();
    assert!(delivered_targets(&evs).contains(&"agent:worker".to_string()), "evs={evs:?}");

    // Non-UI / agent reply without source_view omits view:* and source_view in projection.
    let r_agent = reply_in_store(
        &st,
        &worker,
        ReplyReq {
            body: "Agent reply".into(),
            thread_id: Some(r_vops.message.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!r_agent.message.tags.iter().any(|t| t.starts_with("view:")));
    let cm_agent = ConversationMessage::from_node(&r_agent.message).unwrap();
    assert_eq!(cm_agent.source_view, None);
    assert!(serde_json::to_value(&cm_agent).unwrap().get("source_view").is_none());

    // store_reply tool schema hides source_view so agent store_reply stays 1:1 with plugin.toml,
    // and calling store_reply without source_view omits view:*.
    {
        let mut tctx = impromptu_core::Context::new();
        let router = impromptu_store::StoreRouter::new(st.clone(), worker.clone());
        impromptu_swarm::register_swarm_domain_tools(&mut tctx, &router);
        let reply_fn = tctx.funcs.iter().find(|f| f.name == "store_reply").expect("store_reply");
        let params = &reply_fn.meta["tool_schema"]["parameters"];
        assert!(params["properties"].get("body").is_some(), "meta={}", reply_fn.meta);
        assert!(params["properties"].get("source_view").is_none(), "meta={}", reply_fn.meta);
    }

    // node_query, query_conversation(tags.all), and load_node_thread_json resolve view:<slug>.
    let nq = st
        .node_query(NodeQuery {
            tags: vec!["message".into(), "view:v_ops".into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(nq.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), vec![r_vops.message.id.as_str()]);
    let cq = query_conversation(
        &st,
        ConversationQuery {
            tags: TagPredicate { all: vec!["view:v_ops".into()], ..Default::default() },
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(cq.len(), 1);
    assert_eq!(cq[0].id, r_vops.message.id);
    assert_eq!(cq[0].source_view.as_deref(), Some("v_ops"));

    let (_, thread_rows) = load_node_thread_json(&st, &r_vops.message, Some(r_vops.message.id.clone()), 20);
    assert_eq!(thread_rows[0]["source_view"], "v_ops");
    assert!(thread_rows[1].get("source_view").is_none());

    // Existing Swarm store.commit.before rejects malformed/reserved/duplicate view:* on message/post,
    // while allowing two-colon view:* tags on non-message nodes (e.g. view_instance).
    for bad_tag in [
        "view:class:vc_1", "view:slug:x", "view:collection:c", "view:surface:page",
        "view:workspace:w", "view:instance:i", "view:target:t", "view:Chat", "VIEW:chat",
        "view:a/b", "view:ops-", "view:chat ", "view:constructor",
    ] {
        let res = st.commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg-bad-view".into()),
                tags: vec!["message".into(), bad_tag.into()],
                owner: "human:alice".into(),
                body: json!({ "body": "bad" }),
            }],
        );
        assert!(res.is_err(), "PutNode message must reject {bad_tag:?}");
        let add_res = st.commit_as(
            &alice,
            &[],
            &[CommitOp::AddTags {
                id: r_agent.message.id.clone(),
                tags: vec![bad_tag.into()],
                actor: "human:alice".into(),
            }],
        );
        assert!(add_res.is_err(), "AddTags on message must reject {bad_tag:?}");
    }
    let dup_res = st.commit_as(
        &alice,
        &[],
        &[CommitOp::PutNode {
            id: Some("msg-dup-view".into()),
            tags: vec!["message".into(), "view:chat".into(), "view:tasks".into()],
            owner: "human:alice".into(),
            body: json!({ "body": "dup" }),
        }],
    );
    assert!(dup_res.is_err(), "multiple view:<slug> tags on one message must fail closed");
    let dup_add = st.commit_as(
        &alice,
        &[],
        &[CommitOp::AddTags {
            id: r_vops.message.id.clone(),
            tags: vec!["view:chat".into()],
            actor: "human:alice".into(),
        }],
    );
    assert!(dup_add.is_err(), "adding a second view:<slug> tag to a message must fail closed");
    // Non-message node keeps two-colon view:* tags untouched; adding `message` to it is rejected.
    st.commit_as(
        &alice,
        &[],
        &[CommitOp::PutNode {
            id: Some("vi_ok".into()),
            tags: vec!["view_instance".into(), "view:surface:page".into(), "view:class:vc_1".into()],
            owner: "human:alice".into(),
            body: json!({ "class_id": "vc_1" }),
        }],
    )
    .unwrap();
    let promote_bad = st.commit_as(
        &alice,
        &[],
        &[CommitOp::AddTags {
            id: "vi_ok".into(),
            tags: vec!["message".into()],
            actor: "human:alice".into(),
        }],
    );
    assert!(promote_bad.is_err(), "adding message tag to node with view:class:* must fail closed");
    assert_no_after_errors(&st);
}

#[tokio::test]
async fn btw_side_question_atomic_branch_cutoff_waits_and_wake_isolation() {
    use impromptu_store::{Handle, NodePutReq, TagPredicate};
    use impromptu_swarm::activity::resolve_thread_root_id;
    use impromptu_swarm::{
        branch_lineage, is_side_question_branch, list_child_branches_json, query_conversation,
        reply_in_store, ConversationQuery, ReplyAttachment, ReplyReq, BRANCH_TAG,
        EDGE_KIND_FORKED_FROM,
    };

    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&impromptu_swarm::Swarm {
        attention_cap: AttentionCap {
            enabled: true,
            window_ms: 0,
            deliver_leading_edge: true,
        },
        ..impromptu_swarm::Swarm::default()
    })
    .unwrap();
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "worker", &["worker"], None);
    register_agent(&st, "watcher", &["observer"], Some(json!({ "wake_mode": "hybrid" })));
    let alice = human("alice");
    let lead = agent("lead");
    let watcher = agent("watcher");

    // Subscribe `watcher` to both channel:main and parent thread `t-parent`.
    st.edge_put_kind(&watcher, "agent:watcher", &Handle::Node("channel:main".into()), "subscribes")
        .unwrap();
    let parent = reply_in_store(
        &st,
        &lead,
        ReplyReq {
            body: "Parent root discussion".into(),
            waiting_on: vec!["human:alice".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let pid = parent.message.id.clone();
    st.edge_put_kind(&watcher, "agent:watcher", &Handle::Node(pid.clone()), "subscribes").unwrap();
    let m1 = reply_in_store(
        &st,
        &lead,
        ReplyReq {
            body: "Before cutoff reply".into(),
            thread_id: Some(pid.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(st.node_get(&pid).unwrap().unwrap().has_tag("waiting:human:alice"));

    // Reject non-human side_question, branch_id without side_question, and non-empty waiting_on.
    assert!(reply_in_store(
        &st,
        &lead,
        ReplyReq { body: "nope".into(), side_question: true, ..Default::default() },
    )
    .is_err());
    assert!(reply_in_store(
        &st,
        &alice,
        ReplyReq { body: "nope".into(), branch_id: Some("branch-x".into()), ..Default::default() },
    )
    .is_err());
    assert!(reply_in_store(
        &st,
        &alice,
        ReplyReq {
            body: "nope".into(),
            side_question: true,
            waiting_on: vec!["human:alice".into()],
            ..Default::default()
        },
    )
    .is_err());

    // 1. Atomic /btw from open parent thread with view:<slug>, attachment, and P0 text (non-urgent).
    let before = st.events_since(0, None).unwrap().last().map_or(0, |e| e.seq);
    let blob = "a".repeat(64);
    let btw = reply_in_store(
        &st,
        &alice,
        ReplyReq {
            body: "P0 quick question?\nline 2".into(),
            thread_id: Some(pid.clone()),
            source_view: Some("chat".into()),
            side_question: true,
            branch_id: Some("branch-btw-1".into()),
            attachments: vec![ReplyAttachment {
                blob_id: blob.clone(),
                name: "shot.png".into(),
                mime: "image/png".into(),
                size: Some(42),
                width: Some(10),
                height: Some(20),
            }],
            ..Default::default()
        },
    )
    .unwrap();
    let br = btw.branch.expect("side_question must return created branch");
    assert_eq!(br.id, "branch-btw-1");
    assert_eq!(br.tags, vec![BRANCH_TAG.to_string()]);
    assert!(is_side_question_branch(&br));
    assert_eq!(br.body["isolated"], true);
    assert_eq!(br.body["read_only"], true);
    assert_eq!(br.body["origin_channel"], "main");
    assert_eq!(br.body["parent_id"], pid);
    assert_eq!(br.body["anchor_cutoff_id"], m1.message.id);
    assert_eq!(btw.message.body["thread_id"], "branch-btw-1");
    assert_eq!(btw.message.body["attachments"][0]["blobId"], blob);
    assert!(btw.message.has_tag("view:chat"));
    assert!(!btw.message.tags.iter().any(|t| t.starts_with("channel:")));
    let fork_edges = st.edge_list_kind(Some("branch-btw-1"), None, Some(EDGE_KIND_FORKED_FROM)).unwrap();
    assert_eq!(fork_edges.len(), 1);
    assert_eq!(fork_edges[0].dst, format!("node:{pid}"));

    // Parent waiting:* untouched; activity root stops at branch-btw-1 (never parent).
    assert!(st.node_get(&pid).unwrap().unwrap().has_tag("waiting:human:alice"));
    assert_eq!(resolve_thread_root_id(&st, "branch-btw-1").as_deref(), Some("branch-btw-1"));
    assert_eq!(resolve_thread_root_id(&st, &btw.message.id).as_deref(), Some("branch-btw-1"));

    // Wakes strictly lead (non-urgent), NEVER channel/parent subscriber `watcher`.
    let evs = st.events_since(before, None).unwrap();
    let targets = delivered_targets(&evs);
    assert_eq!(targets, vec!["agent:lead".to_string()], "evs={evs:?}");
    for ev in evs.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER) {
        assert_ne!(ev.payload["urgent"], true, "/btw must never emit urgent wake: {ev:?}");
        let wake_tid = ev.payload["thread_id"]
            .as_str()
            .or_else(|| ev.payload.pointer("/items/0/thread_id").and_then(|v| v.as_str()));
        assert_eq!(
            wake_tid,
            Some("branch-btw-1"),
            "/btw wake thread_id must stop at branch, never parent {pid}: {ev:?}"
        );
    }

    // Duplicate branch_id fails closed.
    assert!(reply_in_store(
        &st,
        &alice,
        ReplyReq {
            body: "dup".into(),
            side_question: true,
            branch_id: Some("branch-btw-1".into()),
            ..Default::default()
        },
    )
    .is_err());

    // Later parent reply does NOT leak into B's ancestor lineage; B excluded from channel="main".
    let _m2 = reply_in_store(
        &st,
        &lead,
        ReplyReq {
            body: "After cutoff secret".into(),
            thread_id: Some(pid.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let with_anc = query_conversation(
        &st,
        ConversationQuery {
            thread_id: Some("branch-btw-1".into()),
            include_ancestors: true,
            ..Default::default()
        },
    )
    .unwrap();
    let bodies: Vec<&str> = with_anc.iter().map(|m| m.body.as_str()).collect();
    assert!(bodies.contains(&"Before cutoff reply"), "{bodies:?}");
    assert!(bodies.contains(&"P0 quick question?\nline 2"), "{bodies:?}");
    assert!(!bodies.contains(&"After cutoff secret"), "{bodies:?}");
    let main_msgs = query_conversation(
        &st,
        ConversationQuery { channel: Some("main".into()), ..Default::default() },
    )
    .unwrap();
    assert!(!main_msgs.iter().any(|m| m.id == btw.message.id), "btw leaked into channel=main");
    let by_view = query_conversation(
        &st,
        ConversationQuery {
            tags: TagPredicate { all: vec!["view:chat".into()], ..Default::default() },
            ..Default::default()
        },
    )
    .unwrap();
    assert!(by_view.iter().any(|m| m.id == btw.message.id));

    // Non-human reply into B rejects non-empty waiting_on; empty waiting_on succeeds.
    assert!(reply_in_store(
        &st,
        &lead,
        ReplyReq {
            body: "Should I proceed?".into(),
            thread_id: Some("branch-btw-1".into()),
            waiting_on: vec!["human:alice".into()],
            ..Default::default()
        },
    )
    .is_err());
    let ans = reply_in_store(
        &st,
        &lead,
        ReplyReq {
            body: "Because of caching.".into(),
            thread_id: Some("branch-btw-1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!ans.message.tags.iter().any(|t| t.starts_with("channel:")));

    // Human follow-up in B wakes strictly lead, not watcher, and leaves parent wait intact.
    let before_fu = st.events_since(0, None).unwrap().last().map_or(0, |e| e.seq);
    reply_in_store(
        &st,
        &alice,
        ReplyReq {
            body: "One more follow-up".into(),
            thread_id: Some("branch-btw-1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let fu_evs = st.events_since(before_fu, None).unwrap();
    assert_eq!(delivered_targets(&fu_evs), vec!["agent:lead".to_string()]);
    assert!(st.node_get(&pid).unwrap().unwrap().has_tag("waiting:human:alice"));

    // 2. @mention in /btw wakes @worker once (branch title must not double-wake) and not lead/watcher.
    let before_m = st.events_since(0, None).unwrap().last().map_or(0, |e| e.seq);
    let btw_m = reply_in_store(
        &st,
        &alice,
        ReplyReq {
            body: "@worker how does this parse?".into(),
            thread_id: Some("branch-btw-1".into()),
            side_question: true,
            ..Default::default()
        },
    )
    .unwrap();
    let m_evs = st.events_since(before_m, None).unwrap();
    assert_eq!(delivered_targets(&m_evs), vec!["agent:worker".to_string()], "evs={m_evs:?}");
    let nested_lin = branch_lineage(&st, &btw_m.branch.unwrap().id).unwrap();
    assert_eq!(nested_lin.root_id, pid);
    assert_eq!(nested_lin.hops.len(), 2);

    // 3. /btw from task node links forked_from -> task and inherits task thread up to cutoff.
    st.node_put(
        &alice,
        NodePutReq {
            id: Some("task-99".into()),
            tags: vec!["task".into(), "status:in_progress".into(), "waiting:human:alice".into()],
            body: json!({ "title": "Fix cache", "thread_id": pid }),
            expected_version: None,
        },
    )
    .unwrap();
    let btw_task = reply_in_store(
        &st,
        &alice,
        ReplyReq {
            body: "Why is TTL 60s?".into(),
            node_id: Some("task-99".into()),
            thread_id: Some(pid.clone()),
            channel: Some("main".into()),
            source_view: Some("tasks".into()),
            side_question: true,
            ..Default::default()
        },
    )
    .unwrap();
    let tbr = btw_task.branch.unwrap();
    assert_eq!(tbr.body["parent_id"], "task-99");
    assert_eq!(tbr.body["parent_kind"], "task");
    assert_eq!(tbr.body["context_thread_id"], pid);
    assert!(btw_task.message.body.get("node_id").is_none());
    assert!(st.node_get("task-99").unwrap().unwrap().has_tag("waiting:human:alice"));
    let task_anc = query_conversation(
        &st,
        ConversationQuery {
            thread_id: Some(tbr.id.clone()),
            include_ancestors: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(task_anc.iter().any(|m| m.body == "After cutoff secret"));

    // 4. Standalone /btw from non-Chat view has no parent_id / forked_from edge.
    let btw_solo = reply_in_store(
        &st,
        &alice,
        ReplyReq {
            body: "What is the default timeout?".into(),
            channel: Some("main".into()),
            source_view: Some("settings".into()),
            side_question: true,
            ..Default::default()
        },
    )
    .unwrap();
    let sbr = btw_solo.branch.unwrap();
    assert!(sbr.body.get("parent_id").is_none());
    assert!(st.edge_list_kind(Some(&sbr.id), None, Some(EDGE_KIND_FORKED_FROM)).unwrap().is_empty());
    let solo_lin = branch_lineage(&st, &sbr.id).unwrap();
    assert_eq!(solo_lin.root_id, sbr.id);
    assert!(solo_lin.hops.is_empty());
    assert_eq!(list_child_branches_json(&st, &pid).unwrap().len(), 1);

    // 5. store_reply JSON schema stays byte-clean (hides side_question, branch_id, attachments).
    {
        let mut tctx = impromptu_core::Context::new();
        let router = impromptu_store::StoreRouter::new(st.clone(), lead.clone());
        impromptu_swarm::register_swarm_domain_tools(&mut tctx, &router);
        let reply_fn = tctx.funcs.iter().find(|f| f.name == "store_reply").expect("store_reply");
        let props = reply_fn.meta["tool_schema"]["parameters"]["properties"].as_object().unwrap();
        for hidden in ["source_view", "side_question", "branch_id", "attachments"] {
            assert!(!props.contains_key(hidden), "ReplyReq schema leaked {hidden}");
        }
    }
    assert_no_after_errors(&st);
}

#[test]
fn typed_tags_only_wake_urgency_ignores_freeform_urgent_and_p0_tags() {
    let st = immediate_store();
    register_agent(&st, "w1", &["worker"], None);
    register_agent(&st, "w2", &["worker"], None);
    let sender = agent("w1");

    let cases: [(&str, &[&str], Value, bool); 6] = [
        (
            "m-free-urgent",
            &["message", "urgent"],
            json!({ "text": "ping @w2", "priority": 2 }),
            false,
        ),
        (
            "m-free-p0",
            &["message", "p0"],
            json!({ "text": "ping @w2", "priority": 2 }),
            false,
        ),
        (
            "t-free-both",
            &["task", "status:todo", "urgent", "p0"],
            json!({ "title": "ping @w2", "priority": 2, "notify": ["w2"] }),
            false,
        ),
        (
            "m-typed-prio0",
            &["message", "priority:0"],
            json!({ "text": "ping @w2", "priority": 2 }),
            true,
        ),
        (
            "m-body-urgent",
            &["message"],
            json!({ "text": "ping @w2", "priority": 2, "urgent": true }),
            true,
        ),
        (
            "m-body-prio0",
            &["message"],
            json!({ "text": "ping @w2", "priority": 0 }),
            true,
        ),
    ];

    for (id, tags, body, want_urgent) in cases {
        let before = st.head_seq().unwrap();
        put_node(&st, &sender, id, tags, body);
        let evs = st.events_since(before, None).unwrap();
        let wakes: Vec<_> = evs
            .iter()
            .filter(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w2")
            .collect();
        assert_eq!(wakes.len(), 1, "case {id}: evs={evs:?}");
        assert_eq!(
            wakes[0].payload["urgent"],
            json!(want_urgent),
            "case {id}: payload={}",
            wakes[0].payload
        );
    }
    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changes_requested_fallback_skips_human_creator_for_pool_dispatched_tasks() {
    use impromptu_swarm::review_gate::{ReviewGate, ReviewMode};
    use impromptu_swarm::Swarm;
    use impromptu_tasks::{review_task_in_store as task_review, ReviewVerdict, TaskReviewReq};

    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&Swarm {
        review_gate: ReviewGate {
            default_required_approvals: 1,
            mode: ReviewMode::Pool,
            ..Default::default()
        },
        attention_cap: AttentionCap {
            enabled: true,
            window_ms: 0,
            deliver_leading_edge: true,
        },
        ..Default::default()
    })
    .unwrap();
    register_human(&st, "alice", &[], None);
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "worker1", &["worker"], None);
    register_agent(&st, "rev1", &["reviewer"], None);
    register_agent(&st, "pm-goal-1", &["pm"], None);

    let review_changes = |tid: &str| {
        task_review(
            &st,
            &agent("rev1"),
            TaskReviewReq {
                task_id: tid.into(),
                verdict: ReviewVerdict::Changes,
                comment: Some("Please address review comment".into()),
                store: None,
                defect_class: None,
            },
        )
        .unwrap();
    };

    // (a) Human-created non-manual task with auto_dispatched + dispatched_worker (no assigned_to
    //     or working_on) -> wakes worker1, never human:alice.
    put_node(
        &st,
        &human("alice"),
        "t-wr-dispatched",
        &["task", "status:in_review"],
        json!({
            "title": "Auto-dispatched task",
            "owner": null,
            "auto_dispatched": true,
            "dispatched_worker": "worker1",
        }),
    );
    let before = st.head_seq().unwrap();
    review_changes("t-wr-dispatched");
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:worker1"],
        "auto_dispatched task with dispatched_worker must wake worker1, not human creator: {evs:?}"
    );

    // (b1) Human-created auto_dispatched task with cleared dispatched_worker and no shepherd
    //      -> wakes nobody (never human:alice).
    put_node(
        &st,
        &human("alice"),
        "t-wr-cleared-no-pm",
        &["task", "status:in_review"],
        json!({
            "title": "Cleared worker, no shepherd",
            "owner": null,
            "auto_dispatched": true,
        }),
    );
    let before = st.head_seq().unwrap();
    review_changes("t-wr-cleared-no-pm");
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert!(
        delivered_targets(&evs).is_empty(),
        "cleared auto_dispatched task without shepherd must not wake human creator: {evs:?}"
    );

    // (b2) Human-created task with non-empty dispatched_workers, cleared dispatched_worker, and
    //      an active PM shepherd (multi-child parent) -> wakes active shepherd, never human:alice.
    put_node(
        &st,
        &agent("lead"),
        "goal-wr-1",
        &["task", "status:in_progress"],
        json!({ "title": "Parent goal", "owner": "agent:pm-goal-1" }),
    );
    put_node(
        &st,
        &agent("lead"),
        "t-wr-sibling",
        &["task", "status:todo"],
        json!({ "title": "Sibling subtask" }),
    );
    st.edge_put_kind(
        &agent("lead"),
        "t-wr-sibling",
        &Handle::Node("goal-wr-1".into()),
        "subtask_of",
    )
    .unwrap();
    put_node(
        &st,
        &human("alice"),
        "t-wr-cleared-with-pm",
        &["task", "status:in_review"],
        json!({
            "title": "Cleared worker with active shepherd",
            "owner": null,
            "dispatched_workers": ["worker1"],
        }),
    );
    st.edge_put_kind(
        &agent("lead"),
        "t-wr-cleared-with-pm",
        &Handle::Node("goal-wr-1".into()),
        "subtask_of",
    )
    .unwrap();
    let before = st.head_seq().unwrap();
    review_changes("t-wr-cleared-with-pm");
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:pm-goal-1"],
        "cleared pool-dispatched task must fall back to active shepherd, not human creator: {evs:?}"
    );

    // (c1) Manual task with human:alice creator -> still wakes human:alice.
    put_node(
        &st,
        &human("alice"),
        "t-wr-manual",
        &["task", "status:in_review", "manual"],
        json!({
            "title": "Manual human task",
            "auto_dispatched": true,
            "dispatched_worker": "worker1",
        }),
    );
    let before = st.head_seq().unwrap();
    review_changes("t-wr-manual");
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["human:alice"],
        "manual task must still wake human creator: {evs:?}"
    );

    // (c2) Non-dispatched human-created task -> still wakes human:alice.
    put_node(
        &st,
        &human("alice"),
        "t-wr-nondispatched",
        &["task", "status:in_review"],
        json!({ "title": "Non-dispatched human task" }),
    );
    let before = st.head_seq().unwrap();
    review_changes("t-wr-nondispatched");
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["human:alice"],
        "non-dispatched human task must still wake human creator: {evs:?}"
    );

    // (c3) Explicit body.owner = human:alice -> wakes human:alice.
    put_node(
        &st,
        &agent("lead"),
        "t-wr-body-owner",
        &["task", "status:in_review"],
        json!({
            "title": "Explicit human body owner",
            "owner": "human:alice",
            "auto_dispatched": true,
            "dispatched_worker": "worker1",
        }),
    );
    let before = st.head_seq().unwrap();
    review_changes("t-wr-body-owner");
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["human:alice"],
        "explicit human body.owner must wake human:alice: {evs:?}"
    );

    // (d) agent:lead-created task with dispatched_worker -> wakes worker1, not lead.
    put_node(
        &st,
        &agent("lead"),
        "t-wr-lead-dispatched",
        &["task", "status:in_review"],
        json!({
            "title": "Lead-created dispatched task",
            "owner": null,
            "dispatched_worker": "worker1",
        }),
    );
    let before = st.head_seq().unwrap();
    review_changes("t-wr-lead-dispatched");
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:worker1"],
        "lead-created dispatched task must wake worker1, not lead: {evs:?}"
    );

    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_promoted_wakes_primary_lead_only_for_unshepherded_human_originated_tasks() {
    use impromptu_swarm::EVENT_TASK_PROMOTED;

    let st = immediate_store();
    register_human(&st, "owner", &["owner"], None);
    register_human(&st, "alice", &[], None);
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "worker1", &["worker"], None);
    register_agent(&st, "reviewer", &["reviewer"], None);
    register_agent(&st, "promoter", &["supervisor"], None);
    register_agent(
        &st,
        "pm-goal-1",
        &["pm"],
        Some(json!({ "role": "pm", "shepherd_scope_id": "goal-prom-1" })),
    );

    // Seed human, agent, review, synthetic, feedback, and auto_audit origin nodes.
    put_node(
        &st,
        &human("alice"),
        "msg-human-root",
        &["message", "channel:main"],
        json!({ "author": "human:alice", "body": "Please fix the layout overflow" }),
    );
    put_node(
        &st,
        &agent("worker1"),
        "msg-worker-handoff",
        &["message", "channel:main"],
        json!({
            "author": "agent:worker1",
            "thread_id": "msg-human-root",
            "body": "Follow-up cleanup spotted during handoff",
        }),
    );
    put_node(
        &st,
        &agent("reviewer"),
        "rev-note-1",
        &["review", "channel:main"],
        json!({ "author": "agent:reviewer", "body": "Review follow-up item" }),
    );
    put_node(
        &st,
        &human("owner"),
        "msg-synth-fw-author",
        &["message", "channel:imp::flywheel"],
        json!({ "author": "flywheel", "body": "promoted rev/10; closed status:done" }),
    );
    put_node(
        &st,
        &human("owner"),
        "msg-synth-store-author",
        &["message", "channel:imp::flywheel"],
        json!({ "author": "store", "body": "automated status sync" }),
    );
    put_node(
        &st,
        &human("owner"),
        "msg-synth-fw-prefix",
        &["message", "channel:imp::flywheel"],
        json!({ "body": "[flywheel] promoted rev/11; closed status:done" }),
    );
    put_node(
        &st,
        &human("owner"),
        "msg-synth-task-prefix",
        &["message", "channel:imp::flywheel"],
        json!({ "body": "[task] t-auto created" }),
    );
    put_node(
        &st,
        &human("alice"),
        "fb-human-1",
        &["feedback", "status:resolved"],
        json!({ "title": "Search box clips on mobile", "body": "Clipped at 375px", "status": "resolved" }),
    );
    // Bump feedback node version > 1 to mirror post-triage/resolved state at promotion time.
    put_node(
        &st,
        &human("owner"),
        "fb-human-1",
        &["feedback", "status:resolved"],
        json!({
            "title": "Search box clips on mobile",
            "body": "Clipped at 375px",
            "author": "human:alice",
            "status": "resolved",
        }),
    );
    put_node(
        &st,
        &human("owner"),
        "fb-auto-audit",
        &["feedback", "source:auto_audit", "status:resolved"],
        json!({
            "title": "Automated layout check",
            "auto_audit": true,
            "context": { "check_id": "layout.overflow" },
        }),
    );

    // 1. Unshepherded human-originated task (created by lead fork with `origin_message_id`),
    //    `target = "<task_id>"` (PromoteTrain shape).
    put_node(
        &st,
        &agent("lead-f-1"),
        "t-prom-human-msg",
        &["task", "status:done"],
        json!({
            "title": "Fix layout overflow",
            "status": "done",
            "origin_message_id": "msg-human-root",
            "origin_thread_id": "msg-human-root",
        }),
    );
    let before = st.head_seq().unwrap();
    st.emit_event(
        &human("owner"),
        EVENT_TASK_PROMOTED,
        "t-prom-human-msg",
        Some(json!({ "task_id": "t-prom-human-msg", "promoted_rev": 42, "tier": "fast" })),
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    let wakes: Vec<&StoreEvent> = evs.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER).collect();
    assert_eq!(wakes.len(), 1, "expected 1 lead wake for human-originated task: {wakes:?}");
    assert_eq!(wakes[0].target, "agent:lead");
    assert_eq!(wakes[0].payload["reason"], json!("event:task.promoted"));
    assert_eq!(wakes[0].payload["urgent"], json!(false));
    assert_eq!(wakes[0].payload["node_id"], json!("t-prom-human-msg"));
    assert!(
        wakes[0].payload["summary"].as_str().is_some_and(|s| s.contains("t-prom-human-msg")),
        "summary must reference task_id: {:?}",
        wakes[0].payload
    );

    // 2. Unshepherded human-originated task with `origin_thread_id` only and `target = "node:<id>"`
    //    (TaskDispatcher shape, even when payload omits `task_id`).
    put_node(
        &st,
        &agent("lead-f-f"),
        "t-prom-human-thread",
        &["task", "status:done"],
        json!({
            "title": "Close out human thread",
            "status": "done",
            "origin_thread_id": "msg-human-root",
        }),
    );
    let before = st.head_seq().unwrap();
    st.emit_event(&agent("promoter"), EVENT_TASK_PROMOTED, "node:t-prom-human-thread", Some(json!({})))
        .unwrap();
    let evs = st.events_since(before, None).unwrap();
    let wakes: Vec<&StoreEvent> = evs.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER).collect();
    assert_eq!(wakes.len(), 1, "expected 1 lead wake for node:<id> target: {wakes:?}");
    assert_eq!(wakes[0].target, "agent:lead");
    assert_eq!(wakes[0].payload["reason"], json!("event:task.promoted"));
    assert_eq!(wakes[0].payload["urgent"], json!(false));
    assert_eq!(wakes[0].payload["node_id"], json!("t-prom-human-thread"));
    assert!(
        wakes[0].payload["summary"].as_str().is_some_and(|s| s.contains("t-prom-human-thread")),
        "summary must reference task_id: {:?}",
        wakes[0].payload
    );

    // 3. Direct human-owned task (no origin fields) and human-submitted `source:feedback` tasks
    //    each wake `agent:lead` once.
    put_node(
        &st,
        &human("alice"),
        "t-prom-human-owner",
        &["task", "status:done"],
        json!({ "title": "Direct human task", "status": "done" }),
    );
    put_node(
        &st,
        &agent("lead"),
        "t-prom-fb-human",
        &["task", "source:feedback", "status:done"],
        json!({
            "title": "Search box clips on mobile",
            "status": "done",
            "source": "feedback",
            "feedback_id": "fb-human-1",
        }),
    );
    put_node(
        &st,
        &human("owner"),
        "t-prom-fb-origin",
        &["task", "source:feedback", "status:done"],
        json!({
            "title": "Search box clips on mobile (origin_message_id)",
            "status": "done",
            "source": "feedback",
            "origin_message_id": "fb-human-1",
        }),
    );
    for (tid, target) in [
        ("t-prom-human-owner", "t-prom-human-owner"),
        ("t-prom-fb-human", "node:t-prom-fb-human"),
        ("t-prom-fb-origin", "t-prom-fb-origin"),
    ] {
        let before = st.head_seq().unwrap();
        st.emit_event(
            &Caller::store(),
            EVENT_TASK_PROMOTED,
            target,
            Some(json!({ "task_id": tid })),
        )
        .unwrap();
        let evs = st.events_since(before, None).unwrap();
        let wakes: Vec<&StoreEvent> = evs.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER).collect();
        assert_eq!(wakes.len(), 1, "expected 1 lead wake for {tid}: {wakes:?}");
        assert_eq!(wakes[0].target, "agent:lead");
        assert_eq!(wakes[0].payload["reason"], json!("event:task.promoted"));
        assert_eq!(wakes[0].payload["node_id"], json!(tid));
    }

    // 4. Internal/agent-originated, synthetic `[flywheel]`/`[task]`, and `auto_audit` tasks emit 0 wakes.
    let silent_tasks: Vec<(&str, Caller, Vec<&str>, Value)> = vec![
        (
            "t-prom-agent-handoff",
            agent("lead"),
            vec!["task", "status:done"],
            json!({
                "title": "Worker handoff task",
                "origin_message_id": "msg-worker-handoff",
                "origin_thread_id": "msg-human-root",
            }),
        ),
        (
            "t-prom-review-origin",
            agent("lead"),
            vec!["task", "status:done"],
            json!({ "title": "Review follow-up", "origin_message_id": "rev-note-1" }),
        ),
        (
            "t-prom-no-origin-agent",
            agent("lead"),
            vec!["task", "status:done"],
            json!({ "title": "Internal chore" }),
        ),
        (
            "t-prom-synth-fw-author",
            human("owner"),
            vec!["task", "status:done"],
            json!({ "title": "Synthetic fw author", "origin_message_id": "msg-synth-fw-author" }),
        ),
        (
            "t-prom-synth-store-author",
            human("owner"),
            vec!["task", "status:done"],
            json!({ "title": "Synthetic store author", "origin_message_id": "msg-synth-store-author" }),
        ),
        (
            "t-prom-synth-fw-prefix",
            human("owner"),
            vec!["task", "status:done"],
            json!({ "title": "Synthetic fw prefix", "origin_message_id": "msg-synth-fw-prefix" }),
        ),
        (
            "t-prom-synth-task-prefix",
            human("owner"),
            vec!["task", "status:done"],
            json!({ "title": "Synthetic task prefix", "origin_message_id": "msg-synth-task-prefix" }),
        ),
        (
            "t-prom-auto-audit-task",
            human("owner"),
            vec!["task", "source:auto_audit", "status:done"],
            json!({ "title": "Auto audit task", "auto_audit": true }),
        ),
        (
            "t-prom-auto-audit-fb",
            human("owner"),
            vec!["task", "source:feedback", "status:done"],
            json!({ "title": "Auto audit fb task", "feedback_id": "fb-auto-audit" }),
        ),
        (
            "t-prom-auto-audit-origin",
            agent("lead"),
            vec!["task", "status:done"],
            json!({ "title": "Auto audit origin", "origin_message_id": "fb-auto-audit" }),
        ),
    ];
    for (tid, owner, tags, body) in silent_tasks {
        put_node(&st, &owner, tid, &tags, body);
        let before = st.head_seq().unwrap();
        st.emit_event(
            &Caller::store(),
            EVENT_TASK_PROMOTED,
            tid,
            Some(json!({ "task_id": tid })),
        )
        .unwrap();
        assert!(
            delivered_targets(&st.events_since(before, None).unwrap()).is_empty(),
            "{tid} must emit 0 wakes on task.promoted"
        );
    }

    // 5. Missing/deleted task and missing/deleted origin nodes return cleanly with 0 wakes.
    put_node(
        &st,
        &agent("lead"),
        "t-prom-missing-origin",
        &["task", "status:done"],
        json!({ "title": "Missing origin", "origin_message_id": "msg-nonexistent" }),
    );
    put_node(
        &st,
        &human("alice"),
        "msg-to-delete",
        &["message", "channel:main"],
        json!({ "body": "Will be deleted" }),
    );
    put_node(
        &st,
        &human("owner"),
        "t-prom-deleted-origin",
        &["task", "status:done"],
        json!({ "title": "Deleted origin", "origin_message_id": "msg-to-delete" }),
    );
    st.node_delete(&human("alice"), "msg-to-delete", None).unwrap();
    put_node(
        &st,
        &human("alice"),
        "t-prom-deleted-task",
        &["task", "status:done"],
        json!({ "title": "Deleted task" }),
    );
    st.node_delete(&human("alice"), "t-prom-deleted-task", None).unwrap();

    for target in [
        "t-does-not-exist",
        "node:t-does-not-exist",
        "t-prom-deleted-task",
        "t-prom-missing-origin",
        "t-prom-deleted-origin",
    ] {
        let before = st.head_seq().unwrap();
        st.emit_event(&Caller::store(), EVENT_TASK_PROMOTED, target, Some(json!({}))).unwrap();
        assert!(
            delivered_targets(&st.events_since(before, None).unwrap()).is_empty(),
            "{target} must emit 0 wakes cleanly"
        );
    }

    // 6. Active PM shepherd receives `event:task.promoted` alone (never double-waking `lead`);
    //    once the shepherd is offline/retired, fallback wakes primary `agent:lead`.
    put_node(
        &st,
        &agent("lead"),
        "goal-prom-1",
        &["task", "status:in_progress"],
        json!({ "title": "Shepherded parent", "owner": "agent:pm-goal-1" }),
    );
    put_node(
        &st,
        &agent("lead"),
        "t-prom-shep-a",
        &["task", "status:done"],
        json!({
            "title": "Shepherded child A",
            "status": "done",
            "origin_message_id": "msg-human-root",
        }),
    );
    put_node(
        &st,
        &agent("lead"),
        "t-prom-shep-b",
        &["task", "status:todo"],
        json!({ "title": "Shepherded child B" }),
    );
    for child in ["t-prom-shep-a", "t-prom-shep-b"] {
        st.edge_put_kind(&agent("lead"), child, &Handle::Node("goal-prom-1".into()), "subtask_of")
            .unwrap();
    }
    let before = st.head_seq().unwrap();
    st.emit_event(
        &Caller::store(),
        EVENT_TASK_PROMOTED,
        "node:t-prom-shep-a",
        Some(json!({ "task_id": "t-prom-shep-a" })),
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:pm-goal-1"],
        "active shepherd must receive task.promoted alone without double-waking lead: {evs:?}"
    );
    let pm_wake = evs.iter().find(|e| e.kind == EVENT_WAKE_DELIVER).unwrap();
    assert_eq!(pm_wake.payload["reason"], json!("event:task.promoted"));
    assert_eq!(pm_wake.payload["node_id"], json!("t-prom-shep-a"));

    mark_actor_offline(&st, "pm-goal-1");
    let before = st.head_seq().unwrap();
    st.emit_event(
        &Caller::store(),
        EVENT_TASK_PROMOTED,
        "t-prom-shep-a",
        Some(json!({ "task_id": "t-prom-shep-a" })),
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:lead"],
        "offline/retired shepherd must fall back to primary lead: {evs:?}"
    );

    // 7. Self-suppression (`is_same_actor`) and explicit `raw_targets` dedup.
    let before = st.head_seq().unwrap();
    st.emit_event(
        &agent("lead"),
        EVENT_TASK_PROMOTED,
        "t-prom-human-msg",
        Some(json!({ "task_id": "t-prom-human-msg" })),
    )
    .unwrap();
    assert!(
        delivered_targets(&st.events_since(before, None).unwrap()).is_empty(),
        "agent:lead emitting task.promoted must self-suppress"
    );

    for explicit_target in ["agent:lead", "role:lead"] {
        let before = st.head_seq().unwrap();
        st.emit_event(
            &human("owner"),
            EVENT_TASK_PROMOTED,
            explicit_target,
            Some(json!({ "task_id": "t-prom-human-msg" })),
        )
        .unwrap();
        let evs = st.events_since(before, None).unwrap();
        let wakes: Vec<&StoreEvent> =
            evs.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:lead").collect();
        assert_eq!(
            wakes.len(),
            1,
            "explicit target '{explicit_target}' must dedup to 1 lead wake: {wakes:?}"
        );
        assert_eq!(wakes[0].payload["reason"], json!("event:task.promoted"));
        assert_eq!(wakes[0].payload["node_id"], json!("t-prom-human-msg"));
    }

    assert_no_after_errors(&st);
}

fn register_ephemeral_agent(
    st: &Store,
    id: &str,
    roles: &[&str],
    extra_tags: &[&str],
    meta: Option<Value>,
) {
    let mut handles = vec![format!("agent:{id}")];
    handles.extend(roles.iter().map(|r| format!("role:{r}")));
    actor_upsert(
        st,
        &Caller::store(),
        ActorUpsertReq {
            id: Some(id.into()),
            handles,
            tags: extra_tags.iter().map(|t| (*t).to_string()).collect(),
            meta,
            ..Default::default()
        },
    )
    .unwrap();
}

fn assert_no_wake_or_swarm_state_writes(evs: &[StoreEvent], actor_id: &str, label: &str) {
    assert!(
        !evs.iter().any(|e| e.kind == EVENT_WAKE_DELIVER && e.target == actor_id),
        "{label}: unexpected wake.deliver for {actor_id}: {evs:?}"
    );
    let bare = actor_id.strip_prefix("agent:").unwrap_or(actor_id);
    let state_writes: Vec<&StoreEvent> = evs
        .iter()
        .filter(|e| {
            e.kind == "node.put"
                && (e.target.starts_with("state:store:swarm.wake.cursor.")
                    || e.target.starts_with("state:store:swarm.attention.pending.")
                    || e.target.starts_with("state:store:swarm.attention.wake."))
                && (e.target.contains(actor_id) || e.target.contains(bare))
        })
        .collect();
    assert!(
        state_writes.is_empty(),
        "{label}: unexpected swarm state writes for {actor_id}: {state_writes:?}"
    );
}

#[tokio::test]
async fn scoped_role_expansion_excludes_unrelated_ephemeral_actors_across_all_sites() {
    let st = immediate_store();
    register_agent(&st, "lead", &["lead"], None);
    register_ephemeral_agent(
        &st,
        "worker-a-s1",
        &["worker"],
        &["ephemeral", "ephemeral_for:task-a"],
        Some(json!({ "ephemeral": true, "scope_id": "task-a", "task_id": "task-a" })),
    );
    register_ephemeral_agent(
        &st,
        "worker-a-s2",
        &["worker"],
        &["ephemeral", "ephemeral_for:task-a"],
        Some(json!({ "ephemeral": true, "scope_id": "task-a", "task_id": "task-a" })),
    );
    register_ephemeral_agent(
        &st,
        "worker-thread-a",
        &["worker"],
        &["ephemeral", "ephemeral_for:thread-task-a"],
        Some(json!({ "ephemeral": true, "scope_kind": "thread", "scope_id": "thread-task-a" })),
    );
    register_ephemeral_agent(
        &st,
        "reviewer-a",
        &["reviewer"],
        &["ephemeral", "ephemeral_for:task-a"],
        Some(json!({ "ephemeral": true, "scope_id": "task-a", "task_id": "task-a" })),
    );
    register_ephemeral_agent(
        &st,
        "worker-b",
        &["worker"],
        &["ephemeral", "ephemeral_for:task-b"],
        Some(json!({ "ephemeral": true, "scope_id": "task-b", "task_id": "task-b" })),
    );
    register_ephemeral_agent(
        &st,
        "reviewer-b",
        &["reviewer"],
        &["ephemeral", "ephemeral_for:task-b"],
        Some(json!({ "ephemeral": true, "scope_id": "task-b", "task_id": "task-b" })),
    );

    put_node(
        &st,
        &agent("lead"),
        "task-a",
        &["task", "status:in_progress", "channel:imp::flywheel"],
        json!({ "title": "Task A", "thread_id": "thread-task-a" }),
    );
    put_node(
        &st,
        &agent("lead"),
        "task-b",
        &["task", "status:in_progress", "channel:imp::flywheel"],
        json!({ "title": "Task B" }),
    );
    put_node(
        &st,
        &Caller::store(),
        "thread-task-a",
        &["message", "channel:imp::flywheel"],
        json!({
            "body": "[task] task-a created",
            "node_id": "task-a",
            "task_id": "task-a",
            "thread_id": "thread-task-a",
            "channel": "imp::flywheel",
        }),
    );

    // 1. Custom `message` event via `reply_in_store` omitting `node_id` (only `thread_id`):
    //    reviewer-a -> role:worker + role:lead wakes task-a seats + thread-a actor + lead only.
    let before = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &agent("reviewer-a"),
        ReplyReq {
            body: "changes requested".into(),
            thread_id: Some("thread-task-a".into()),
            node_id: None,
            to: vec!["role:worker".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:lead", "agent:worker-a-s1", "agent:worker-a-s2", "agent:worker-thread-a"],
        "store_reply to role:worker must wake only matching task/thread actors: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-b", "store_reply role:worker");
    assert_no_wake_or_swarm_state_writes(&evs, "agent:reviewer-b", "store_reply role:worker");

    //    worker-a-s1 -> role:reviewer + role:lead wakes reviewer-a + lead only.
    let before = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &agent("worker-a-s1"),
        ReplyReq {
            body: "ready for review".into(),
            thread_id: Some("thread-task-a".into()),
            node_id: None,
            to: vec!["role:reviewer".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:lead", "agent:reviewer-a"],
        "store_reply to role:reviewer must wake only matching reviewer + lead: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:reviewer-b", "store_reply role:reviewer");
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-b", "store_reply role:reviewer");

    // 2. Explicit `notify` / `agents_to_notify` on a reply omitting `node_id`.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "msg-notify-a",
        &["message", "channel:imp::flywheel"],
        json!({
            "body": "pinging task-a seats",
            "thread_id": "thread-task-a",
            "notify": ["role:worker"],
            "agents_to_notify": ["role:reviewer"],
        }),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec![
            "agent:reviewer-a",
            "agent:worker-a-s1",
            "agent:worker-a-s2",
            "agent:worker-thread-a",
        ],
        "explicit notify/agents_to_notify must stay scoped to task-a/thread-task-a: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-b", "explicit notify");
    assert_no_wake_or_swarm_state_writes(&evs, "agent:reviewer-b", "explicit notify");

    // 3. Prose `@role:worker` and `@role:reviewer` on a reply omitting `node_id`.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "msg-prose-a",
        &["message", "channel:imp::flywheel"],
        json!({
            "body": "handoff @role:worker and @role:reviewer",
            "thread_id": "thread-task-a",
        }),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec![
            "agent:reviewer-a",
            "agent:worker-a-s1",
            "agent:worker-a-s2",
            "agent:worker-thread-a",
        ],
        "prose @role:<r> must stay scoped to task-a/thread-task-a: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-b", "prose @role");
    assert_no_wake_or_swarm_state_writes(&evs, "agent:reviewer-b", "prose @role");

    // 4. `wait.opened` targeting `role:worker` on a thread reply (omitting `node_id`) and on `task-a`.
    let before = st.head_seq().unwrap();
    st.emit_event(
        &agent("lead"),
        "wait.opened",
        "msg-prose-a",
        Some(json!({ "node_id": "msg-prose-a", "wait_target": "role:worker" })),
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:worker-a-s1", "agent:worker-a-s2", "agent:worker-thread-a"],
        "wait.opened on thread reply must wake only task-a + thread-a workers: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-b", "wait.opened reply");

    let before = st.head_seq().unwrap();
    st.emit_event(
        &agent("lead"),
        "wait.opened",
        "task-a",
        Some(json!({ "node_id": "task-a", "wait_target": "role:reviewer" })),
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:reviewer-a"],
        "wait.opened on task-a must wake only task-a reviewer: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:reviewer-b", "wait.opened task");

    // 5. Missing/deleted thread roots and isolated branches fail closed to no extra task match.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "msg-missing-root",
        &["message", "channel:imp::flywheel"],
        json!({ "body": "ping @role:worker", "thread_id": "thread-missing" }),
    );
    let evs = st.events_since(before, None).unwrap();
    assert!(
        delivered_targets(&evs).is_empty(),
        "missing thread root must fail closed: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-a-s1", "missing root");
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-b", "missing root");

    put_node(
        &st,
        &Caller::store(),
        "thread-deleted-a",
        &["message", "channel:imp::flywheel"],
        json!({ "body": "[task] task-a deleted root", "node_id": "task-a", "task_id": "task-a" }),
    );
    st.node_delete(&Caller::store(), "thread-deleted-a", None).unwrap();
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "msg-deleted-root",
        &["message", "channel:imp::flywheel"],
        json!({ "body": "ping @role:worker", "thread_id": "thread-deleted-a" }),
    );
    let evs = st.events_since(before, None).unwrap();
    assert!(
        delivered_targets(&evs).is_empty(),
        "deleted thread root must fail closed: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-a-s1", "deleted root");

    put_node(
        &st,
        &agent("lead"),
        "branch-iso-a",
        &["branch"],
        json!({
            "isolated": true,
            "node_id": "task-a",
            "task_id": "task-a",
            "parent_id": "thread-task-a",
        }),
    );
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "msg-iso-reply",
        &["message"],
        json!({
            "body": "private @role:worker",
            "thread_id": "branch-iso-a",
            "notify": ["role:worker"],
        }),
    );
    let evs = st.events_since(before, None).unwrap();
    assert!(
        delivered_targets(&evs).is_empty(),
        "reply inside isolated branch must not match parent task-a workers: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-a-s1", "isolated branch");

    let before = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &human("owner"),
        ReplyReq {
            body: "side question".into(),
            node_id: Some("task-a".into()),
            to: vec!["role:worker".into()],
            side_question: true,
            ..Default::default()
        },
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-a-s1", "side_question branch");
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-b", "side_question branch");

    assert_no_after_errors(&st);
}

#[tokio::test]
async fn scoped_role_expansion_preserves_standing_unscoped_pm_fork_direct_and_meta_fallbacks() {
    let st = immediate_store();
    register_agent(&st, "lead", &["lead"], None);
    // Standing worker carrying `meta.task_id` (not ephemeral) must still match broad `role:worker`.
    register_agent(
        &st,
        "worker-standing",
        &["worker"],
        Some(json!({ "task_id": "task-b" })),
    );
    // Unscoped ephemeral worker (no `ephemeral_for` / `task_id` / `scope_id`) must still match.
    register_ephemeral_agent(&st, "worker-unscoped-eph", &["worker"], &["ephemeral"], None);
    // Multi-tag ephemeral worker bound to task-a and task-c.
    register_ephemeral_agent(
        &st,
        "worker-multi",
        &["worker"],
        &["ephemeral", "ephemeral_for:task-a", "ephemeral_for:task-c"],
        None,
    );
    // Case-insensitive prefix in `meta.tags`.
    register_ephemeral_agent(
        &st,
        "worker-ci-prefix",
        &["worker"],
        &["ephemeral"],
        Some(json!({ "tags": ["EPHEMERAL_FOR:task-a"] })),
    );
    // Meta fallbacks: `meta.ephemeral_for`, `meta.task_id`, `meta.scope_id`.
    register_ephemeral_agent(
        &st,
        "worker-meta-ephfor",
        &["worker"],
        &["ephemeral"],
        Some(json!({ "ephemeral_for": "task-a" })),
    );
    register_ephemeral_agent(
        &st,
        "worker-meta-taskid",
        &["worker"],
        &["ephemeral"],
        Some(json!({ "task_id": "task-a" })),
    );
    register_ephemeral_agent(
        &st,
        "worker-meta-scopeid",
        &["worker"],
        &["ephemeral"],
        Some(json!({ "scope_id": "thread-meta-a" })),
    );
    // Unrelated scoped worker for task-b.
    register_ephemeral_agent(
        &st,
        "worker-b",
        &["worker"],
        &["ephemeral", "ephemeral_for:task-b"],
        Some(json!({ "ephemeral": true, "task_id": "task-b" })),
    );
    // Prefix-forked actor carrying `role:worker` and `ephemeral_for:task-a` stays excluded.
    register_ephemeral_agent(
        &st,
        "worker-fork",
        &["worker"],
        &["ephemeral", "ephemeral_for:task-a", "fork_of:worker-standing"],
        Some(json!({ "fork_of": "agent:worker-standing" })),
    );
    // Scoped PM shepherds for goal-a and goal-b.
    register_ephemeral_agent(
        &st,
        "pm-goal-a",
        &["pm"],
        &["ephemeral", "ephemeral_for:goal-a"],
        Some(json!({ "ephemeral": true, "scope_id": "goal-a", "goal_id": "goal-a" })),
    );
    register_ephemeral_agent(
        &st,
        "pm-goal-b",
        &["pm"],
        &["ephemeral", "ephemeral_for:goal-b"],
        Some(json!({ "ephemeral": true, "scope_id": "goal-b", "goal_id": "goal-b" })),
    );

    put_node(&st, &agent("lead"), "task-a", &["task", "status:in_progress"], json!({ "title": "A" }));
    put_node(&st, &agent("lead"), "task-c", &["task", "status:in_progress"], json!({ "title": "C" }));
    put_node(
        &st,
        &agent("lead"),
        "thread-meta-a",
        &["message", "channel:main"],
        json!({ "body": "meta scope thread", "node_id": "task-a", "channel": "main" }),
    );
    put_node(
        &st,
        &agent("lead"),
        "goal-a",
        &["task", "status:in_progress"],
        json!({ "title": "Goal A", "owner": "agent:pm-goal-a" }),
    );
    put_node(
        &st,
        &agent("lead"),
        "child-a1",
        &["task", "status:in_progress"],
        json!({ "title": "Child A1" }),
    );
    put_node(
        &st,
        &agent("lead"),
        "child-a2",
        &["task", "status:todo"],
        json!({ "title": "Child A2" }),
    );
    for child in ["child-a1", "child-a2"] {
        st.edge_put_kind(&agent("lead"), child, &Handle::Node("goal-a".into()), "subtask_of")
            .unwrap();
    }

    // 1. Reply on `thread-meta-a` with `@role:worker`: wakes standing, unscoped ephemeral,
    //    task-a multi-tag/CI/meta fallbacks, and thread-meta-a scope_id fallback; excludes worker-b and fork.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "msg-meta-a",
        &["message", "channel:main"],
        json!({ "body": "check @role:worker", "thread_id": "thread-meta-a" }),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec![
            "agent:worker-ci-prefix",
            "agent:worker-meta-ephfor",
            "agent:worker-meta-scopeid",
            "agent:worker-meta-taskid",
            "agent:worker-multi",
            "agent:worker-standing",
            "agent:worker-unscoped-eph",
        ],
        "role:worker on thread-meta-a must include standing, unscoped, and task-a/thread-meta-a actors only: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-b", "thread-meta-a");
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-fork", "thread-meta-a");

    // 2. Multi-tag actor also matches `task-c`; task-a-only actors do not.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "msg-task-c",
        &["message", "channel:main"],
        json!({ "body": "check @role:worker", "node_id": "task-c" }),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:worker-multi", "agent:worker-standing", "agent:worker-unscoped-eph"],
        "multi-tag actor must match task-c while excluding task-a/task-b actors: {evs:?}"
    );

    // 3. Direct `agent:worker-b` mention on `task-a` still wakes `worker-b`.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "msg-direct-b",
        &["message", "channel:main"],
        json!({ "body": "direct ping @worker-b", "node_id": "task-a" }),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:worker-b"],
        "direct @worker-b mention must still wake worker-b across tasks: {evs:?}"
    );

    // 4. `role:pm` routes strictly through `shepherd.pm_id` on `goal-a` and never leaks on general channel.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "msg-pm-goal-a",
        &["message", "channel:main"],
        json!({ "body": "status @role:pm", "node_id": "child-a1" }),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:pm-goal-a"],
        "role:pm on shepherded task must wake only its shepherd pm-goal-a: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:pm-goal-b", "role:pm on goal-a");

    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "msg-pm-general",
        &["message", "channel:main"],
        json!({ "body": "status @role:pm", "channel": "main" }),
    );
    let evs = st.events_since(before, None).unwrap();
    assert!(
        delivered_targets(&evs).is_empty(),
        "role:pm on general channel must never fan out to scoped pm-* shepherds: {evs:?}"
    );

    assert_no_after_errors(&st);
}

#[tokio::test]
async fn scoped_role_expansion_human_to_lead_fallback_and_collect_reviewers() {
    let st = immediate_store();
    register_human(&st, "owner", &["owner"], None);
    register_agent(&st, "lead", &["lead"], None);
    register_ephemeral_agent(
        &st,
        "worker-b",
        &["worker"],
        &["ephemeral", "ephemeral_for:task-b"],
        Some(json!({ "ephemeral": true, "scope_id": "task-b", "task_id": "task-b" })),
    );
    register_ephemeral_agent(
        &st,
        "reviewer-a",
        &["reviewer"],
        &["ephemeral", "ephemeral_for:task-a"],
        Some(json!({ "ephemeral": true, "scope_id": "task-a", "task_id": "task-a" })),
    );
    register_ephemeral_agent(
        &st,
        "reviewer-b",
        &["reviewer"],
        &["ephemeral", "ephemeral_for:task-b"],
        Some(json!({ "ephemeral": true, "scope_id": "task-b", "task_id": "task-b" })),
    );

    put_node(&st, &agent("lead"), "task-a", &["task", "status:in_progress"], json!({ "title": "A" }));
    put_node(&st, &agent("lead"), "task-b", &["task", "status:in_progress"], json!({ "title": "B" }));
    put_node(
        &st,
        &Caller::store(),
        "thread-task-b",
        &["message", "channel:main"],
        json!({
            "body": "[task] task-b created",
            "node_id": "task-b",
            "task_id": "task-b",
            "thread_id": "thread-task-b",
            "channel": "main",
        }),
    );

    // 1. Human message with `to: ["role:worker"]` on a general channel when only `ephemeral_for:task-b`
    //    exists must NOT treat `worker-b` as resolved, so channel-lead fallback wakes `agent:lead`.
    let before = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &human("owner"),
        ReplyReq {
            body: "anyone available?".into(),
            channel: Some("main".into()),
            to: vec!["role:worker".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:lead"],
        "unmatched human to=[role:worker] on general channel must fall back to channel lead: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:worker-b", "human general to=[role:worker]");

    // 2. Same human `to: ["role:worker"]` on `task-b` resolves `worker-b` and suppresses lead fallback.
    let before = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &human("owner"),
        ReplyReq {
            body: "status on task-b?".into(),
            node_id: Some("task-b".into()),
            to: vec!["role:worker".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:worker-b"],
        "human to=[role:worker] on task-b must resolve worker-b without lead fallback: {evs:?}"
    );

    // 3. Same human `to: ["role:worker"]` on `task-b`'s thread (omitting `node_id`) also resolves `worker-b`.
    let before = st.head_seq().unwrap();
    reply_in_store(
        &st,
        &human("owner"),
        ReplyReq {
            body: "follow-up on thread-task-b?".into(),
            thread_id: Some("thread-task-b".into()),
            node_id: None,
            to: vec!["role:worker".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:worker-b"],
        "human to=[role:worker] on task-b thread must resolve worker-b without lead fallback: {evs:?}"
    );

    // 4. `review_by` edge targeting `role:reviewer` on `task-a` (`collect_reviewers` + `edge.put`)
    //    wakes `reviewer-a` and never wakes `reviewer-b`.
    st.edge_put_kind(&agent("lead"), "task-a", &Handle::Role("reviewer".into()), "review_by")
        .unwrap();
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("lead"),
        "task-a",
        &["task", "status:in_review"],
        json!({ "title": "A", "status": "in_review" }),
    );
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:reviewer-a"],
        "collect_reviewers on task-a must wake only task-a reviewer: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:reviewer-b", "collect_reviewers node.put");

    // Re-attaching a `review_by` edge while already `in_review` (`collect_edge_put`) stays scoped too.
    let before = st.head_seq().unwrap();
    st.edge_put_kind(&agent("lead"), "task-a", &Handle::Role("reviewer".into()), "review_by")
        .unwrap();
    let evs = st.events_since(before, None).unwrap();
    assert_eq!(
        delivered_targets(&evs),
        vec!["agent:reviewer-a"],
        "collect_edge_put review_by on task-a must wake only task-a reviewer: {evs:?}"
    );
    assert_no_wake_or_swarm_state_writes(&evs, "agent:reviewer-b", "collect_edge_put review_by");

    assert_no_after_errors(&st);
}

fn m1_3e_store_members_spec() -> impromptu_store::TableSpec {
    use impromptu_store::{ColSpec, ColType, TableSpec};
    TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
            ColSpec::new("joined_at_ms", ColType::Int),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn m1_3e_seed_store_members(st: &Store, rows: &[(&str, &str, &str)]) {
    use impromptu_store::{CommitOp, SqlVal, STORE_PRINCIPAL};
    use std::collections::BTreeMap;
    st.backend().ensure_table_spec(&m1_3e_store_members_spec()).unwrap();
    if rows.is_empty() {
        return;
    }
    let ops: Vec<CommitOp> = rows
        .iter()
        .map(|(principal, role, status)| CommitOp::TablePut {
            actor: STORE_PRINCIPAL.into(),
            table: "store_members".into(),
            pk: SqlVal::Text((*principal).into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text((*principal).into())),
                ("role".into(), SqlVal::Text((*role).into())),
                ("status".into(), SqlVal::Text((*status).into())),
                ("joined_at_ms".into(), SqlVal::Int(1)),
                ("updated_at_ms".into(), SqlVal::Int(1)),
            ]),
            silent: false,
        })
        .collect();
    st.commit_as(&Caller::store(), &[], &ops).unwrap();
}

fn m1_3e_raw_put_node(st: &Store, actor: &str, id: &str, tags: &[&str], body: Value) -> StoreEvent {
    let res = st
        .backend()
        .commit(
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some(id.into()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                owner: actor.into(),
                body,
            }],
        )
        .unwrap();
    let ev = res.events.into_iter().find(|e| e.kind == "node.put" && e.target == id).unwrap();
    assert!(ev.payload.get("provenance").is_none(), "raw node.put must be unstamped: {ev:?}");
    assert!(
        ev.payload.get("initiating_principal").is_none(),
        "raw node.put must omit initiating_principal: {ev:?}"
    );
    ev
}

fn m1_3e_extract_router_payloads(out: &impromptu_core::Output) -> (Vec<Value>, Vec<Value>) {
    use impromptu_store::{CommitOp, StoreAfterCommit, EVENT_STORE_COMMIT_APPLY};
    let mut dispatches = Vec::new();
    let mut previews = Vec::new();
    for em in &out.emit {
        if em.kind == EVENT_WAKE_DISPATCH {
            dispatches.push(em.payload.clone());
        } else if em.kind == EVENT_STORE_COMMIT_APPLY {
            let req: StoreAfterCommit = serde_json::from_value(em.payload.clone()).unwrap();
            for op in req.ops {
                if let CommitOp::EmitEvent { kind, payload, .. } = op {
                    if kind == EVENT_WAKE_PREVIEW {
                        previews.push(payload);
                    }
                }
            }
        }
    }
    (dispatches, previews)
}

async fn m1_3e_invoke_wake_router(
    ev: Event,
    sf: impromptu_core::StateFn,
) -> impromptu_core::Output {
    use impromptu_core::{Context, Input, Plugin};
    let mut ctx = Context::new();
    WakeRouter::default().register(&mut ctx).unwrap();
    let func = ctx.funcs.iter().find(|f| f.name == impromptu_swarm::WAKE_ROUTER_NAME).unwrap();
    func.invoke(Input::new(&func.name, ev, 1), Some(sf)).await.unwrap()
}

type StateOverlay =
    std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, Option<Value>>>>;

fn m1_3e_counting_member_state_fn(
    st: &Store,
    fail_prefix: Option<&'static str>,
) -> (impromptu_core::StateFn, std::sync::Arc<std::sync::Mutex<Vec<String>>>, StateOverlay) {
    use impromptu_store::{store_read_state_fn, STORE_PRINCIPAL};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    let base = store_read_state_fn(Arc::clone(st.backend()), STORE_PRINCIPAL);
    let reads = Arc::new(Mutex::new(Vec::new()));
    let overlay: StateOverlay = Arc::new(Mutex::new(BTreeMap::new()));
    let reads_c = Arc::clone(&reads);
    let overlay_c = Arc::clone(&overlay);
    let sf: impromptu_core::StateFn = Arc::new(move |key: String| {
        if let Some(staged) = overlay_c.lock().unwrap().get(&key).cloned() {
            return Box::pin(async move { Ok(staged) });
        }
        if key.starts_with("table:store_members") {
            reads_c.lock().unwrap().push(key.clone());
            if let Some(prefix) = fail_prefix {
                if key.starts_with(prefix) {
                    return Box::pin(async move { Err(format!("injected read error for {key}")) });
                }
            }
        }
        base(key)
    });
    (sf, reads, overlay)
}

async fn m1_3e_flush_wake_batch(st: &Store, items: Vec<Value>, t0: i64) -> StoreEvent {
    let before = st.head_seq().unwrap();
    for mut item in items {
        item["now_ms"] = json!(t0);
        st.dispatch_store_event(Event::new(EVENT_WAKE_DISPATCH, item)).await.unwrap();
    }
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({"now_ms": t0 + 30_000})))
        .await
        .unwrap();
    let evs = st.events_since(before, None).unwrap();
    let dels: Vec<StoreEvent> = evs
        .into_iter()
        .filter(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w2")
        .collect();
    assert_eq!(dels.len(), 1, "expected 1 flushed wake.deliver, got {dels:?}");
    dels.into_iter().next().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m1_3e_wake_router_propagates_clamped_provenance_and_initiator_to_dispatch_and_preview() {
    use impromptu_store::{
        store_read_state_fn, CommitMeta, CommitOp, CommitProvenance, STORE_PRINCIPAL,
    };
    use std::sync::Arc;

    let st = immediate_store();
    register_human(&st, "alice", &[], None);
    register_agent(&st, "lead", &["lead"], Some(json!({"wake_mode": "hybrid"})));
    register_agent(&st, "w1", &["worker"], None);
    register_agent(&st, "w2", &["worker"], None);
    put_node(&st, &agent("lead"), "t-prov", &["task", "status:in_progress"], json!({}));

    // 1. SingleUser unstamped commits omit both keys (and ignore spoofed fields inside node.body).
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &human("alice"),
        "su-msg-1",
        &["message"],
        json!({
            "text": "hi @w1",
            "provenance": "directive",
            "initiating_principal": "human:bob",
        }),
    );
    put_node(
        &st,
        &agent("w1"),
        "su-prev-1",
        &["message"],
        json!({"text": "FYI @role:lead compiled", "thread_id": "t-prov"}),
    );
    let evs = st.events_since(before, None).unwrap();
    let su_del =
        evs.iter().find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w1").unwrap();
    assert!(su_del.payload.get("provenance").is_some(), "{su_del:?}");
    assert!(su_del.payload["items"][0].get("provenance").is_some(), "{su_del:?}");
    let su_prev = evs.iter().find(|e| e.kind == EVENT_WAKE_PREVIEW).unwrap();
    assert!(su_prev.payload.get("provenance").is_none(), "{su_prev:?}");
    assert!(su_prev.payload.get("initiating_principal").is_none(), "{su_prev:?}");

    // 2. Live `commit_with_meta` propagates to both `wake.deliver` (top-level + item) and `wake.preview`.
    let before = st.head_seq().unwrap();
    st.commit_with_meta(
        &agent("w1"),
        &[],
        &[CommitOp::PutNode {
            id: Some("meta-msg-1".into()),
            tags: vec!["message".into()],
            owner: "agent:w1".into(),
            body: json!({"text": "FYI @role:lead, check @w2", "thread_id": "t-prov"}),
        }],
        CommitMeta {
            provenance: Some(CommitProvenance::Request),
            initiating_principal: Some("human:alice".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    let del = evs.iter().find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w2").unwrap();
    assert_eq!(del.payload["provenance"], json!("request"));
    assert_eq!(del.payload["initiating_principal"], json!("human:alice"));
    assert_eq!(del.payload["items"][0]["provenance"], json!("request"));
    assert_eq!(del.payload["items"][0]["initiating_principal"], json!("human:alice"));
    let prev = evs.iter().find(|e| e.kind == EVENT_WAKE_PREVIEW).unwrap();
    assert_eq!(prev.payload["provenance"], json!("request"));
    assert_eq!(prev.payload["initiating_principal"], json!("human:alice"));

    // 3. Direct `store.commit.after` clamping matrix across `meta` and `ev.payload` (incl. `null`).
    let base_ev = m1_3e_raw_put_node(
        &st,
        "agent:w1",
        "matrix-msg",
        &["message"],
        json!({"text": "FYI @role:lead, ping @w2", "thread_id": "t-prov"}),
    );
    let sf = store_read_state_fn(Arc::clone(st.backend()), STORE_PRINCIPAL);
    let cases: Vec<(Option<Value>, Option<Value>, Option<&str>)> = vec![
        (None, None, None),
        (Some(json!("directive")), None, Some("directive")),
        (None, Some(json!("request")), Some("request")),
        (Some(json!("directive")), Some(json!("request")), Some("request")),
        (Some(json!("request")), Some(json!("directive")), Some("request")),
        (Some(json!("directive")), Some(json!("untrusted_data")), Some("untrusted_data")),
        (Some(json!("request")), Some(json!("bogus")), Some("untrusted_data")),
        (Some(json!("request")), Some(json!(123)), Some("untrusted_data")),
        (Some(json!("request")), Some(Value::Null), Some("untrusted_data")),
        (Some(json!("bogus")), Some(json!("directive")), Some("untrusted_data")),
        (Some(json!(123)), None, Some("untrusted_data")),
        (Some(Value::Null), None, Some("untrusted_data")),
        (Some(json!(true)), None, Some("untrusted_data")),
    ];
    for (idx, (meta_p, payload_p, expected)) in cases.into_iter().enumerate() {
        let mut ev = base_ev.clone();
        ev.seq = 10_000 + idx as u64;
        if let Some(p) = payload_p.clone() {
            ev.payload["provenance"] = p;
        }
        let mut meta = json!({});
        if let Some(p) = meta_p.clone() {
            meta["provenance"] = p;
        }
        let after = Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&ev).unwrap())
            .with_meta(meta);
        let out = m1_3e_invoke_wake_router(after, Arc::clone(&sf)).await;
        let (dispatches, previews) = m1_3e_extract_router_payloads(&out);
        assert_eq!(dispatches.len(), 1, "case {idx}: {dispatches:?}");
        assert_eq!(previews.len(), 1, "case {idx}: {previews:?}");
        for pl in [&dispatches[0], &previews[0]] {
            match expected {
                Some(exp) => assert_eq!(
                    pl.get("provenance"),
                    Some(&json!(exp)),
                    "case {idx} meta={meta_p:?} payload={payload_p:?}: {pl}"
                ),
                None => assert!(pl.get("provenance").is_none(), "case {idx}: {pl}"),
            }
        }
    }

    // 4. `initiating_principal`: prefer trimmed `meta`, fall back to `ev.payload`, omit invalid.
    let init_cases: Vec<(Option<Value>, Option<Value>, Option<&str>)> = vec![
        (Some(json!("  human:alice ")), Some(json!("human:bob")), Some("human:alice")),
        (None, Some(json!(" human:bob ")), Some("human:bob")),
        (Some(json!("   ")), None, None),
        (Some(Value::Null), Some(json!(42)), None),
        (None, Some(json!("")), None),
    ];
    for (idx, (meta_i, payload_i, expected)) in init_cases.into_iter().enumerate() {
        let mut ev = base_ev.clone();
        ev.seq = 20_000 + idx as u64;
        if let Some(i) = payload_i {
            ev.payload["initiating_principal"] = i;
        }
        let mut meta = json!({});
        if let Some(i) = meta_i {
            meta["initiating_principal"] = i;
        }
        let after = Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&ev).unwrap())
            .with_meta(meta);
        let out = m1_3e_invoke_wake_router(after, Arc::clone(&sf)).await;
        let (dispatches, previews) = m1_3e_extract_router_payloads(&out);
        for pl in [&dispatches[0], &previews[0]] {
            assert_eq!(
                pl.get("initiating_principal").and_then(Value::as_str),
                expected,
                "init case {idx}: {pl}"
            );
            if expected.is_none() {
                assert!(pl.get("initiating_principal").is_none(), "init case {idx}: {pl}");
            }
        }
    }

    // 5. `task.approved` signal also clamps `meta` + `payload` provenance and carries initiator.
    st.edge_put_kind(&agent("w2"), "agent:w2", &Handle::Node("t-prov".into()), "assigned_to")
        .unwrap();
    let sig = Event::new(
        impromptu_swarm::EVENT_TASK_APPROVED,
        json!({
            "task_id": "t-prov",
            "reviewer": "human:bob",
            "source_seq": 30_001,
            "provenance": "request",
            "initiating_principal": "human:bob",
        }),
    )
    .with_meta(json!({"provenance": "directive"}));
    let out = m1_3e_invoke_wake_router(sig, Arc::clone(&sf)).await;
    let (dispatches, _) = m1_3e_extract_router_payloads(&out);
    assert!(
        dispatches.iter().any(|d| d["target"] == json!("agent:w2")),
        "expected agent:w2 wake: {dispatches:?}"
    );
    for pl in &dispatches {
        assert_eq!(pl["provenance"], json!("request"));
        assert_eq!(pl["initiating_principal"], json!("human:bob"));
    }

    // 6. Multi-candidate collapse for one target (`notify` + `@lead` + `@role:lead` preview +
    //    `subscription`) emits one `wake.dispatch` keeping the clamped `min` provenance.
    st.edge_put_kind(&agent("lead"), "agent:lead", &Handle::Node("t-prov".into()), EDGE_SUBSCRIBES)
        .unwrap();
    let mut collapse_ev = m1_3e_raw_put_node(
        &st,
        "agent:w1",
        "collapse-prov",
        &["message"],
        json!({
            "text": "FYI @role:lead and @lead",
            "notify": ["lead"],
            "thread_id": "t-prov",
        }),
    );
    collapse_ev.payload["provenance"] = json!("untrusted_data");
    let after = Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&collapse_ev).unwrap())
        .with_meta(json!({"provenance": "request", "initiating_principal": "human:guest"}));
    let out = m1_3e_invoke_wake_router(after, sf).await;
    let (dispatches, previews) = m1_3e_extract_router_payloads(&out);
    assert!(previews.is_empty(), "direct wake must win over preview: {previews:?}");
    assert_eq!(dispatches.len(), 1, "{dispatches:?}");
    assert_eq!(dispatches[0]["target"], json!("agent:lead"));
    assert_eq!(dispatches[0]["delivery"], json!("wake"));
    assert_eq!(dispatches[0]["provenance"], json!("untrusted_data"));
    assert_eq!(dispatches[0]["initiating_principal"], json!("human:guest"));

    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m1_3e_wake_router_store_members_fallback_memoizes_and_skips_hot_path() {
    use impromptu_store::adapter::StoreProfile;
    use impromptu_store::watcher::{
        build_wake_origin_for_profile, WakeOriginContext, WakeProvenance,
    };
    use impromptu_store::CommitOp;
    use std::sync::Arc;

    let st = immediate_store();
    register_human(&st, "guest", &[], None);
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "w1", &["worker"], None);
    register_agent(&st, "w2", &["worker"], None);
    put_node(&st, &agent("lead"), "t-fb", &["task", "status:in_progress"], json!({}));

    let guest_ev = m1_3e_raw_put_node(
        &st,
        "human:guest",
        "fb-guest",
        &["message"],
        json!({"text": "hello @w1"}),
    );
    let owned_ev = m1_3e_raw_put_node(
        &st,
        "agent:alice--bot",
        "fb-owned",
        &["message"],
        json!({"text": "hello @w1"}),
    );

    // Phase A: absent `store_members` table omits `provenance`.
    let (sf, reads, _) = m1_3e_counting_member_state_fn(&st, None);
    for ev in [&guest_ev, &owned_ev] {
        let out = m1_3e_invoke_wake_router(
            Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(ev).unwrap()),
            Arc::clone(&sf),
        )
        .await;
        let (dispatches, _) = m1_3e_extract_router_payloads(&out);
        assert_eq!(dispatches.len(), 1);
        assert_eq!(dispatches[0].get("provenance").and_then(Value::as_str), Some("untrusted_data"), "absent table: {:?}", dispatches[0]);
    }

    // Phase B: empty `store_members` table omits `provenance`.
    m1_3e_seed_store_members(&st, &[]);
    for ev in [&guest_ev, &owned_ev] {
        let out = m1_3e_invoke_wake_router(
            Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(ev).unwrap()),
            Arc::clone(&sf),
        )
        .await;
        let (dispatches, _) = m1_3e_extract_router_payloads(&out);
        assert_eq!(dispatches.len(), 1);
        assert_eq!(dispatches[0].get("provenance").and_then(Value::as_str), Some("untrusted_data"), "empty table: {:?}", dispatches[0]);
    }

    // Phase C: populated `store_members` fallback matrix (absent `meta` and absent `payload`).
    m1_3e_seed_store_members(
        &st,
        &[
            ("human:alice", "owner", "active"),
            ("human:carol", "admin", "active"),
            ("human:bob", "member", "active"),
            ("human:guest", "guest", "active"),
            ("human:susp", "owner", "suspended"),
            ("human:rev", "member", "revoked"),
            ("human:badrole", "superuser", "active"),
            ("human:owner", "owner", "active"),
        ],
    );
    let actor_cases = [
        ("human:alice", "directive"),
        ("human:carol", "request"),
        ("human:bob", "request"),
        ("human:guest", "untrusted_data"),
        ("human:susp", "untrusted_data"),
        ("human:rev", "untrusted_data"),
        ("human:badrole", "untrusted_data"),
        ("human:stranger", "untrusted_data"),
        ("human:owner", "directive"),
        ("agent:alice--bot", "request"),
        ("agent:bob--bot", "request"),
        ("agent:guest--bot", "untrusted_data"),
        ("agent:susp--bot", "untrusted_data"),
        ("agent:rev--bot", "untrusted_data"),
        ("agent:stranger--bot", "untrusted_data"),
        ("agent:owner--bot", "request"),
    ];
    for (idx, (actor, expected)) in actor_cases.into_iter().enumerate() {
        let ev = m1_3e_raw_put_node(
            &st,
            actor,
            &format!("fb-actor-{idx}"),
            &["message"],
            json!({"text": "ping @w1"}),
        );
        reads.lock().unwrap().clear();
        let out = m1_3e_invoke_wake_router(
            Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&ev).unwrap()),
            Arc::clone(&sf),
        )
        .await;
        let (dispatches, _) = m1_3e_extract_router_payloads(&out);
        assert_eq!(dispatches.len(), 1, "actor {actor}: {dispatches:?}");
        assert_eq!(
            dispatches[0].get("provenance"),
            Some(&json!(expected)),
            "actor {actor}: {:?}",
            dispatches[0]
        );
        assert!(
            dispatches[0].get("initiating_principal").is_none(),
            "fallback must not synthesize initiating_principal for {actor}: {:?}",
            dispatches[0]
        );
        if actor == "human:guest" {
            assert_eq!(
                *reads.lock().unwrap(),
                vec!["table:store_members?pk=human%3Aguest".to_string()]
            );
        }
    }

    // End-to-end `dispatch_store_event` of unstamped `human:guest` `node.put` persists `wake.deliver`
    // with `untrusted_data` and feeds `StoreWatcher::build_wake_origin_for_profile`.
    let before = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(
        EVENT_STORE_COMMIT_AFTER,
        serde_json::to_value(&guest_ev).unwrap(),
    ))
    .await
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    let gdel = evs.iter().find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w1").unwrap();
    assert_eq!(gdel.payload["actor"], json!("human:guest"));
    assert_eq!(gdel.payload["provenance"], json!("untrusted_data"));
    assert_eq!(gdel.payload["items"][0]["provenance"], json!("untrusted_data"));
    let wo = build_wake_origin_for_profile(
        gdel,
        WakeOriginContext {
            store_alias: Some("team"),
            store_uid: "uid-team",
            recipient_principal: "agent:w1",
            primary: false,
            origin_remote: true,
            profile: StoreProfile::Shared,
        },
        false,
    );
    assert_eq!(wo.provenance, WakeProvenance::UntrustedData);
    assert_eq!(wo.initiating_principal, "human:guest");

    // Unstamped `agent:guest--bot` task-thread `@role:lead` stamps `wake.preview`.
    let prev_ev = m1_3e_raw_put_node(
        &st,
        "agent:guest--bot",
        "fb-guest-prev",
        &["message"],
        json!({"text": "FYI @role:lead note", "thread_id": "t-fb"}),
    );
    let out = m1_3e_invoke_wake_router(
        Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&prev_ev).unwrap()),
        Arc::clone(&sf),
    )
    .await;
    let (dispatches, previews) = m1_3e_extract_router_payloads(&out);
    assert!(dispatches.is_empty());
    assert_eq!(previews.len(), 1);
    assert_eq!(previews[0]["provenance"], json!("untrusted_data"));

    // Divergent `ev.actor` vs candidate `actor` (`wait.opened` `requester`) takes `min` and
    // memoizes the shared human controller key.
    for (seq, ev_actor, requester, expected, expected_reads) in [
        (40_001, "human:guest", "human:alice", "untrusted_data", None),
        (40_002, "store", "human:guest", "untrusted_data", Some(1usize)),
        (40_003, "agent:alice--bot", "human:alice", "request", Some(1usize)),
    ] {
        let wev = StoreEvent {
            seq,
            kind: impromptu_swarm::waiting::EVENT_WAIT_OPENED.into(),
            actor: ev_actor.into(),
            target: "t-fb".into(),
            payload: json!({
                "node_id": "t-fb",
                "wait_target": "agent:w1",
                "requester": requester,
                "reason": "check",
            }),
            created_at: now_epoch_ms(),
            client_op_id: None,
        };
        reads.lock().unwrap().clear();
        let out = m1_3e_invoke_wake_router(
            Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&wev).unwrap()),
            Arc::clone(&sf),
        )
        .await;
        let (dispatches, _) = m1_3e_extract_router_payloads(&out);
        assert_eq!(dispatches.len(), 1, "seq {seq}: {dispatches:?}");
        assert_eq!(dispatches[0]["provenance"], json!(expected), "seq {seq}");
        if let Some(n) = expected_reads {
            assert_eq!(reads.lock().unwrap().len(), n, "seq {seq}: {:?}", *reads.lock().unwrap());
        }
    }

    // Phase D: per-commit memoization and 0 reads on hot paths / 0 emitted candidates.
    let (sf_memo, memo_reads, overlay) = m1_3e_counting_member_state_fn(&st, None);
    let fanout_guest = m1_3e_raw_put_node(
        &st,
        "human:guest",
        "fb-fanout-guest",
        &["message"],
        json!({"text": "hi @w1 @w2 @lead"}),
    );
    let out = m1_3e_invoke_wake_router(
        Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&fanout_guest).unwrap()),
        Arc::clone(&sf_memo),
    )
    .await;
    let (dispatches, _) = m1_3e_extract_router_payloads(&out);
    assert_eq!(dispatches.len(), 3);
    assert!(dispatches.iter().all(|d| d["provenance"] == json!("untrusted_data")));
    assert_eq!(
        *memo_reads.lock().unwrap(),
        vec!["table:store_members?pk=human%3Aguest".to_string()]
    );

    // Cursor-deduped replay emits 0 candidates and performs 0 `store_members` reads.
    overlay.lock().unwrap().extend(out.state_patch);
    memo_reads.lock().unwrap().clear();
    let dup_out = m1_3e_invoke_wake_router(
        Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&fanout_guest).unwrap()),
        Arc::clone(&sf_memo),
    )
    .await;
    assert!(m1_3e_extract_router_payloads(&dup_out).0.is_empty());
    assert!(memo_reads.lock().unwrap().is_empty(), "{:?}", *memo_reads.lock().unwrap());

    // Unlisted human fanout reads `pk` + `limit=1` once (2 reads, not 4).
    let fanout_stranger = m1_3e_raw_put_node(
        &st,
        "human:stranger",
        "fb-fanout-stranger",
        &["message"],
        json!({"text": "hi @w1 @w2"}),
    );
    memo_reads.lock().unwrap().clear();
    let out = m1_3e_invoke_wake_router(
        Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&fanout_stranger).unwrap()),
        Arc::clone(&sf_memo),
    )
    .await;
    assert_eq!(m1_3e_extract_router_payloads(&out).0.len(), 2);
    assert_eq!(
        *memo_reads.lock().unwrap(),
        vec![
            "table:store_members?pk=human%3Astranger".to_string(),
            "table:store_members?limit=1".to_string(),
        ]
    );

    // Explicit `meta["provenance"]` skips `store_members` reads.
    memo_reads.lock().unwrap().clear();
    let stamped_out = m1_3e_invoke_wake_router(
        Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&fanout_stranger).unwrap())
            .with_meta(json!({"provenance": "untrusted_data"})),
        Arc::clone(&sf_memo),
    )
    .await;
    assert_eq!(m1_3e_extract_router_payloads(&stamped_out).0.len(), 2);
    assert!(memo_reads.lock().unwrap().is_empty(), "{:?}", *memo_reads.lock().unwrap());

    // 0 candidates (state node by human, unprefixed agent heartbeat) and unprefixed `agent:*` /
    // `store` wakes all perform 0 `store_members` reads.
    let human_state =
        m1_3e_raw_put_node(&st, "human:guest", "fb-state", &["state"], json!({"k": 1}));
    let hb_ev = m1_3e_raw_put_node(
        &st,
        "agent:w3",
        "agent:w3",
        &["actor", "agent", "role:worker"],
        json!({"status": "online", "heartbeat_ms": now_epoch_ms()}),
    );
    let agent_msg =
        m1_3e_raw_put_node(&st, "agent:w1", "fb-agent", &["message"], json!({"text": "hi @w2"}));
    let store_msg =
        m1_3e_raw_put_node(&st, "store", "fb-store", &["message"], json!({"text": "hi @w2"}));
    for (label, ev, expect_count) in [
        ("human_state", &human_state, 0usize),
        ("agent_heartbeat", &hb_ev, 0),
        ("unprefixed_agent", &agent_msg, 1),
        ("store_actor", &store_msg, 1),
    ] {
        memo_reads.lock().unwrap().clear();
        let out = m1_3e_invoke_wake_router(
            Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(ev).unwrap()),
            Arc::clone(&sf_memo),
        )
        .await;
        let (dispatches, _) = m1_3e_extract_router_payloads(&out);
        assert_eq!(dispatches.len(), expect_count, "{label}: {dispatches:?}");
        for d in &dispatches {
            assert!(d.get("provenance").is_none(), "{label}: {d}");
        }
        assert!(
            memo_reads.lock().unwrap().is_empty(),
            "{label} must do 0 store_members reads, got {:?}",
            *memo_reads.lock().unwrap()
        );
    }

    // Phase E: `store_members` read errors fail closed to `untrusted_data` without dropping wakes.
    let alice_ev = m1_3e_raw_put_node(
        &st,
        "human:alice",
        "fb-alice-err",
        &["message"],
        json!({"text": "hi @w2"}),
    );
    let (err_sf, _, _) = m1_3e_counting_member_state_fn(&st, Some("table:store_members?"));
    for ev in [&alice_ev, &owned_ev] {
        let out = m1_3e_invoke_wake_router(
            Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(ev).unwrap()),
            Arc::clone(&err_sf),
        )
        .await;
        let (dispatches, _) = m1_3e_extract_router_payloads(&out);
        assert_eq!(dispatches.len(), 1);
        assert_eq!(dispatches[0]["provenance"], json!("untrusted_data"));
    }
    let (limit_err_sf, _, _) =
        m1_3e_counting_member_state_fn(&st, Some("table:store_members?limit=1"));
    let out = m1_3e_invoke_wake_router(
        Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&fanout_stranger).unwrap()),
        limit_err_sf,
    )
    .await;
    let (dispatches, _) = m1_3e_extract_router_payloads(&out);
    assert_eq!(dispatches.len(), 2);
    assert!(dispatches.iter().all(|d| d["provenance"] == json!("untrusted_data")));

    // Phase F: live hooked commits on populated `store_members` stamp persisted `wake.deliver`.
    for (caller, id, exp_prov, exp_init) in [
        (human("guest"), "live-guest", "untrusted_data", "human:guest"),
        (agent("alice--bot"), "live-alice-bot", "request", "human:alice"),
    ] {
        let before = st.head_seq().unwrap();
        st.commit_as(
            &caller,
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec!["message".into()],
                owner: caller.principal.clone(),
                body: json!({"text": "ping @w2"}),
            }],
        )
        .unwrap();
        let evs = st.events_since(before, None).unwrap();
        let del =
            evs.iter().find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w2").unwrap();
        assert_eq!(del.payload["provenance"], json!(exp_prov), "{id}: {del:?}");
        assert_eq!(del.payload["initiating_principal"], json!(exp_init), "{id}: {del:?}");
        assert_eq!(del.payload["items"][0]["provenance"], json!(exp_prov), "{id}: {del:?}");
    }

    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m1_3e_attention_cap_coalesces_min_provenance_and_guards_initiating_principal() {
    use impromptu_store::adapter::StoreProfile;
    use impromptu_store::watcher::{
        build_wake_origin_for_profile, WakeOriginContext, WakeProvenance,
    };
    use impromptu_store::{format_state_node_id, STORE_PRINCIPAL};
    use impromptu_swarm::attention_cap::{
        PendingWakeBucket, PendingWakeIndex, WakeProjectionIndex,
    };
    use std::collections::BTreeMap;

    let st = in_memory_store();
    configure_swarm_store(&st);
    st.install_hook_plugin(&WakeRouter::default()).unwrap();
    st.install_hook_plugin(&AttentionCap {
        enabled: true,
        window_ms: 30_000,
        deliver_leading_edge: false,
    })
    .unwrap();
    register_agent(&st, "w2", &["worker"], None);

    let mut clock = now_epoch_ms();
    let mut seq = 1u64;
    let wo_ctx = WakeOriginContext {
        store_alias: Some("team"),
        store_uid: "uid-team",
        recipient_principal: "agent:w2",
        primary: true,
        origin_remote: false,
        profile: StoreProfile::Personal,
    };

    let mut mk_item = |actor: &str, prov: Option<Value>, init: Option<&str>| {
        seq += 1;
        let mut pl = json!({
            "target": "agent:w2",
            "actor_kind": "agent",
            "reason": "mention",
            "urgent": false,
            "node_id": format!("n-{seq}"),
            "actor": actor,
            "source_seq": seq,
            "summary": format!("msg {seq}"),
        });
        if let Some(p) = prov {
            pl["provenance"] = p;
        }
        if let Some(i) = init {
            pl["initiating_principal"] = json!(i);
        }
        pl
    };

    // 1. `untrusted_data` then `request` (`head` is `request`): top-level stays `untrusted_data`,
    //    per-item fields intact, `actor` stays `head.actor`, disagreeing initiator omitted.
    let del = m1_3e_flush_wake_batch(
        &st,
        vec![
            mk_item("agent:guest--bot", Some(json!("untrusted_data")), Some("human:guest")),
            mk_item("agent:bob--bot", Some(json!("request")), Some("human:bob")),
        ],
        clock,
    )
    .await;
    clock += 35_000;
    assert_eq!(del.payload["coalesced_count"], json!(2));
    assert_eq!(del.payload["reason"], json!("coalesced"));
    assert_eq!(del.payload["actor"], json!("agent:bob--bot"));
    assert_eq!(del.payload["provenance"], json!("untrusted_data"));
    assert!(del.payload.get("initiating_principal").is_none(), "{del:?}");
    assert_eq!(del.payload["items"][0]["provenance"], json!("untrusted_data"));
    assert_eq!(del.payload["items"][0]["initiating_principal"], json!("human:guest"));
    assert_eq!(del.payload["items"][1]["provenance"], json!("request"));
    assert_eq!(del.payload["items"][1]["initiating_principal"], json!("human:bob"));
    let wo = build_wake_origin_for_profile(&del, wo_ctx, false);
    assert_eq!(wo.provenance, WakeProvenance::UntrustedData);
    assert_eq!(wo.initiating_principal, "agent:bob--bot");

    // 2. `request` then `untrusted_data`.
    let del = m1_3e_flush_wake_batch(
        &st,
        vec![
            mk_item("agent:bob--bot", Some(json!("request")), Some("human:bob")),
            mk_item("agent:guest--bot", Some(json!("untrusted_data")), Some("human:guest")),
        ],
        clock,
    )
    .await;
    clock += 35_000;
    assert_eq!(del.payload["provenance"], json!("untrusted_data"));
    assert_eq!(del.payload["items"][0]["provenance"], json!("request"));
    assert_eq!(del.payload["items"][1]["provenance"], json!("untrusted_data"));
    assert!(del.payload.get("initiating_principal").is_none());

    // 3. `directive` + `request` with unanimous `initiating_principal`.
    let del = m1_3e_flush_wake_batch(
        &st,
        vec![
            mk_item("agent:alice--bot", Some(json!("directive")), Some("human:alice")),
            mk_item("agent:alice--bot", Some(json!("request")), Some("human:alice")),
        ],
        clock,
    )
    .await;
    clock += 35_000;
    assert_eq!(del.payload["provenance"], json!("request"));
    assert_eq!(del.payload["initiating_principal"], json!("human:alice"));
    assert_eq!(del.payload["items"][0]["provenance"], json!("directive"));
    assert_eq!(del.payload["items"][1]["provenance"], json!("request"));

    // 4. One item missing `initiating_principal` omits top-level initiator while keeping per-item.
    let del = m1_3e_flush_wake_batch(
        &st,
        vec![
            mk_item("agent:alice--bot", Some(json!("request")), Some("human:alice")),
            mk_item("agent:w1", Some(json!("request")), None),
        ],
        clock,
    )
    .await;
    clock += 35_000;
    assert_eq!(del.payload["provenance"], json!("request"));
    assert!(del.payload.get("initiating_principal").is_none(), "{del:?}");
    assert_eq!(del.payload["items"][0]["initiating_principal"], json!("human:alice"));
    assert!(del.payload["items"][1].get("initiating_principal").is_none());

    // 5. Malformed / non-string (incl. `null`) values clamp top-level to `untrusted_data` while
    //    preserving each item's own `provenance`.
    for bad in [json!("bogus"), json!(123), Value::Null, json!(true)] {
        let del = m1_3e_flush_wake_batch(
            &st,
            vec![
                mk_item("agent:w1", Some(bad.clone()), None),
                mk_item("agent:alice--bot", Some(json!("directive")), Some("human:alice")),
            ],
            clock,
        )
        .await;
        clock += 35_000;
        assert_eq!(del.payload["provenance"], json!("untrusted_data"), "bad={bad}");
        assert_eq!(del.payload["items"][0].get("provenance"), Some(&bad), "bad={bad}");
        assert_eq!(del.payload["items"][1]["provenance"], json!("directive"), "bad={bad}");
        assert_eq!(
            build_wake_origin_for_profile(&del, wo_ctx, false).provenance,
            WakeProvenance::UntrustedData,
            "bad={bad}"
        );
    }

    // 6. SingleUser items without `provenance` or `initiating_principal` omit both keys.
    let del = m1_3e_flush_wake_batch(
        &st,
        vec![mk_item("agent:w1", None, None), mk_item("agent:w3", None, None)],
        clock,
    )
    .await;
    clock += 35_000;
    assert!(del.payload.get("provenance").is_none(), "{del:?}");
    assert!(del.payload.get("initiating_principal").is_none(), "{del:?}");
    assert!(del.payload["items"][0].get("provenance").is_none());
    assert!(del.payload["items"][1].get("provenance").is_none());

    // 7. Single-item (`coalesced_count == 1`) flushed and immediate human wakes stamp both keys,
    //    and preserve `swarm.attention.wake_index` registration for a live human wake.
    let del = m1_3e_flush_wake_batch(
        &st,
        vec![mk_item("agent:alice--bot", Some(json!("request")), Some("human:alice"))],
        clock,
    )
    .await;
    clock += 35_000;
    assert_eq!(del.payload["coalesced_count"], json!(1));
    assert_eq!(del.payload["provenance"], json!("request"));
    assert_eq!(del.payload["initiating_principal"], json!("human:alice"));

    let before = st.head_seq().unwrap();
    let mut human_item = mk_item("human:alice", Some(json!("request")), Some("human:alice"));
    human_item["reason"] = json!("human_post");
    human_item["now_ms"] = json!(now_epoch_ms());
    st.dispatch_store_event(Event::new(EVENT_WAKE_DISPATCH, human_item)).await.unwrap();
    let evs = st.events_since(before, None).unwrap();
    let hdel = evs.iter().find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w2").unwrap();
    assert_eq!(hdel.payload["coalesced_count"], json!(1));
    assert_eq!(hdel.payload["actor"], json!("human:alice"));
    assert_eq!(hdel.payload["provenance"], json!("request"));
    assert_eq!(hdel.payload["initiating_principal"], json!("human:alice"));
    let wake_idx: WakeProjectionIndex = serde_json::from_value(
        st.node_get("state:store:swarm.attention.wake_index").unwrap().unwrap().body,
    )
    .unwrap();
    assert!(wake_idx.targets.contains("agent:w2"));

    // 8. Seeded `PendingWakeBucket` with `human:guest` (`untrusted_data`) followed by
    //    `human:alice` (`directive`) cannot bypass `min` on flush.
    let bucket = PendingWakeBucket {
        target: "agent:w2".into(),
        last_delivered_ms: 0,
        flush_at_ms: clock,
        items: vec![
            mk_item("human:guest", Some(json!("untrusted_data")), Some("human:guest")),
            mk_item("human:alice", Some(json!("directive")), Some("human:alice")),
        ],
    };
    let idx = PendingWakeIndex { targets: BTreeMap::from([("agent:w2".into(), clock)]) };
    put_node(
        &st,
        &Caller::store(),
        &format_state_node_id(STORE_PRINCIPAL, &AttentionCap::pending_key("agent:w2")).unwrap(),
        &["state"],
        json!(bucket),
    );
    put_node(
        &st,
        &Caller::store(),
        &format_state_node_id(STORE_PRINCIPAL, "swarm.attention.pending_index").unwrap(),
        &["state"],
        json!(idx),
    );
    let before = st.head_seq().unwrap();
    st.dispatch_store_event(Event::new(EVENT_CRON_TICK, json!({"now_ms": clock}))).await.unwrap();
    let evs = st.events_since(before, None).unwrap();
    let sdel = evs.iter().find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w2").unwrap();
    assert_eq!(sdel.payload["actor"], json!("human:alice"));
    assert_eq!(sdel.payload["provenance"], json!("untrusted_data"));
    assert!(sdel.payload.get("initiating_principal").is_none());
    assert_eq!(sdel.payload["items"][0]["provenance"], json!("untrusted_data"));
    assert_eq!(sdel.payload["items"][1]["provenance"], json!("directive"));
    assert_eq!(
        build_wake_origin_for_profile(sdel, wo_ctx, false).provenance,
        WakeProvenance::UntrustedData
    );

    // 9. End-to-end `WakeRouter` + `AttentionCap` burst on populated `store_members`.
    m1_3e_seed_store_members(
        &st,
        &[("human:alice", "owner", "active"), ("human:guest", "guest", "active")],
    );
    let before = st.head_seq().unwrap();
    put_node(&st, &agent("guest--bot"), "burst-1", &["message"], json!({"text": "hi @w2"}));
    put_node(&st, &agent("alice--bot"), "burst-2", &["message"], json!({"text": "hi @w2"}));
    st.dispatch_store_event(Event::new(
        EVENT_CRON_TICK,
        json!({"now_ms": clock.max(now_epoch_ms()) + 45_000}),
    ))
    .await
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    let dels: Vec<_> =
        evs.iter().filter(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w2").collect();
    assert_eq!(dels.len(), 1, "{dels:?}");
    assert_eq!(dels[0].payload["coalesced_count"], json!(2));
    assert_eq!(dels[0].payload["provenance"], json!("untrusted_data"));
    assert!(dels[0].payload.get("initiating_principal").is_none());
    assert_eq!(dels[0].payload["items"][0]["provenance"], json!("untrusted_data"));
    assert_eq!(dels[0].payload["items"][0]["initiating_principal"], json!("human:guest"));
    assert_eq!(dels[0].payload["items"][1]["provenance"], json!("request"));
    assert_eq!(dels[0].payload["items"][1]["initiating_principal"], json!("human:alice"));

    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m1_3e_oop_impromptu_swarm_propagates_provenance_without_manifest_drift() {
    use impromptu_store::CommitOp;

    let bin = swarm_bin();
    let dir = tempfile::tempdir().unwrap();
    let plug_dir = dir.path().join("swarm");
    std::fs::create_dir_all(&plug_dir).unwrap();
    let rewritten = raw_plugin_toml()
        .replace("cmd = [\"impromptu-swarm\"]", &format!("cmd = [\"{}\"]", bin.display()));
    std::fs::write(plug_dir.join("plugin.toml"), rewritten).unwrap();

    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.swarm]\nenabled = true\ngrant_manifest = true\n",
            plug_dir.display()
        ),
    )
    .unwrap();

    let st = in_memory_store();
    configure_swarm_store(&st);
    let loaded = st
        .hooks()
        .unwrap()
        .load_oop_store_plugins(Some(&cfg_path), &[], HostContext::default())
        .await
        .expect("load OOP swarm plugin");
    assert_eq!(loaded, 1);

    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "w2", &["worker"], None);
    put_node(&st, &agent("lead"), "t-oop-prov", &["task", "status:in_progress"], json!({}));
    m1_3e_seed_store_members(
        &st,
        &[
            ("human:alice", "owner", "active"),
            ("human:bob", "member", "active"),
            ("human:guest", "guest", "active"),
        ],
    );

    // OOP `EventParams` omits `event.meta`, so `node.put` exercises `table:store_members?*` over
    // OOP `state_get` using the unmodified `plugin.toml`.
    let before = st.head_seq().unwrap();
    put_node(&st, &human("guest"), "oop-guest", &["message"], json!({"text": "hello @w2"}));
    let evs = st.events_since(before, None).unwrap();
    let gdel = evs.iter().find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w2").unwrap();
    assert_eq!(gdel.payload["provenance"], json!("untrusted_data"));
    assert_eq!(gdel.payload["items"][0]["provenance"], json!("untrusted_data"));

    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("alice--bot"),
        "oop-owned",
        &["message"],
        json!({"text": "FYI @role:lead, ping @w2", "thread_id": "t-oop-prov"}),
    );
    flush_cron(&st).await;
    let evs = st.events_since(before, None).unwrap();
    let odel = evs.iter().find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w2").unwrap();
    assert_eq!(odel.payload["provenance"], json!("request"));
    let oprev = evs.iter().find(|e| e.kind == EVENT_WAKE_PREVIEW).unwrap();
    assert_eq!(oprev.payload["provenance"], json!("request"));

    // Persisted `EmitEvent` carries server-stamped `provenance` and `initiating_principal`.
    let before = st.head_seq().unwrap();
    st.commit_as(
        &human("bob"),
        &[],
        &[CommitOp::EmitEvent {
            actor: "human:bob".into(),
            kind: "message".into(),
            target: "agent:w2".into(),
            payload: json!({"message_id": "oop-bob-msg", "body": "ping", "to": ["agent:w2"]}),
        }],
    )
    .unwrap();
    let evs = st.events_since(before, None).unwrap();
    let bdel = evs.iter().find(|e| e.kind == EVENT_WAKE_DELIVER && e.target == "agent:w2").unwrap();
    assert_eq!(bdel.payload["provenance"], json!("request"));
    assert_eq!(bdel.payload["initiating_principal"], json!("human:bob"));

    assert_no_after_errors(&st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wake_router_after_hook_prunes_cursor_on_delete_retire_with_zero_non_actor_reads_and_oop_parity()
{
    use impromptu_store::{
        format_state_node_id, store_read_state_fn, CommitOp, Precondition, StoreAfterCommit,
        EVENT_STORE_COMMIT_APPLY, STORE_PRINCIPAL,
    };
    use impromptu_swarm::{
        actor_delete, delivered_wake_node_id, mark_actor_retired_as, WakeCursorState,
    };
    use std::sync::{Arc, Mutex};

    let st = immediate_store();
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "w-ret", &["worker"], Some(json!({ "ephemeral": true })));
    register_agent(&st, "w-del", &["worker"], Some(json!({ "ephemeral": true })));
    register_agent(&st, "w-off", &["worker"], None);
    register_human(&st, "alice", &[], None);
    mark_actor_offline(&st, "w-off");

    // Seed cursors for each actor.
    for target in ["agent:lead", "agent:w-ret", "agent:w-del", "agent:w-off", "human:alice"] {
        let nid = format_state_node_id(STORE_PRINCIPAL, &WakeRouter::cursor_key(target)).unwrap();
        put_node(
            &st,
            &Caller::store(),
            &nid,
            &["state"],
            json!(WakeCursorState { last_seq: 42, recent_keys: vec!["42:m:1".into()] }),
        );
    }

    // 1. Counting StateFn proves non-actor `node.deleted` and routine agent heartbeat `node.put`
    //    do ZERO `node:state:store:swarm.wake.cursor.*` reads and emit ZERO DeleteNodes.
    let base = store_read_state_fn(Arc::clone(st.backend()), STORE_PRINCIPAL);
    let cursor_reads = Arc::new(Mutex::new(Vec::<String>::new()));
    let cr_c = Arc::clone(&cursor_reads);
    let counting_sf: impromptu_core::StateFn = Arc::new(move |key: String| {
        if key.contains("swarm.wake.cursor.") {
            cr_c.lock().unwrap().push(key.clone());
        }
        base(key)
    });

    let non_actor_del = StoreEvent {
        seq: 100,
        kind: "node.deleted".into(),
        actor: "human:alice".into(),
        target: "msg-ordinary".into(),
        payload: json!({ "id": "msg-ordinary", "tags": ["message"] }),
        created_at: now_epoch_ms(),
        client_op_id: None,
    };
    let out_non_actor = m1_3e_invoke_wake_router(
        Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&non_actor_del).unwrap()),
        Arc::clone(&counting_sf),
    )
    .await;
    assert!(
        cursor_reads.lock().unwrap().is_empty(),
        "non-actor node.deleted must not read cursor state: {:?}",
        cursor_reads.lock().unwrap()
    );
    assert!(
        !out_non_actor.emit.iter().any(|e| e.kind == EVENT_STORE_COMMIT_APPLY),
        "non-actor node.deleted must not emit cursor delete"
    );

    let heartbeat_put = StoreEvent {
        seq: 101,
        kind: "node.put".into(),
        actor: "agent:lead".into(),
        target: "agent:lead".into(),
        payload: json!({
            "id": "agent:lead",
            "tags": ["actor", "agent", "role:lead"],
            "owner": "agent:lead",
            "version": 2,
            "body": { "meta": { "heartbeat_ms": now_epoch_ms() } },
        }),
        created_at: now_epoch_ms(),
        client_op_id: None,
    };
    let out_hb = m1_3e_invoke_wake_router(
        Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&heartbeat_put).unwrap()),
        Arc::clone(&counting_sf),
    )
    .await;
    assert!(
        cursor_reads.lock().unwrap().is_empty(),
        "routine agent heartbeat node.put must not read cursor state: {:?}",
        cursor_reads.lock().unwrap()
    );
    assert!(
        !out_hb.emit.iter().any(|e| e.kind == EVENT_STORE_COMMIT_APPLY),
        "routine agent heartbeat node.put must not emit cursor delete"
    );

    // 2. Direct WakeRouter `.after` invocation on `node.deleted` for absent `agent:ghost-1` emits
    //    a single-op Precondition::NodeVersion-guarded DeleteNode commit.
    let ghost_nid =
        format_state_node_id(STORE_PRINCIPAL, &WakeRouter::cursor_key("agent:ghost-1")).unwrap();
    put_node(
        &st,
        &Caller::store(),
        &ghost_nid,
        &["state"],
        json!(WakeCursorState { last_seq: 7, recent_keys: Vec::new() }),
    );
    let ghost_ver = st.node_get(&ghost_nid).unwrap().unwrap().version;
    let ghost_del = StoreEvent {
        seq: 102,
        kind: "node.deleted".into(),
        actor: "human:alice".into(),
        target: "agent:ghost-1".into(),
        payload: json!({ "id": "agent:ghost-1", "tags": ["actor", "agent"] }),
        created_at: now_epoch_ms(),
        client_op_id: None,
    };
    let out_ghost = m1_3e_invoke_wake_router(
        Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(&ghost_del).unwrap()),
        Arc::clone(&counting_sf),
    )
    .await;
    let ghost_commits: Vec<StoreAfterCommit> = out_ghost
        .emit
        .into_iter()
        .filter(|e| e.kind == EVENT_STORE_COMMIT_APPLY)
        .map(|e| serde_json::from_value::<StoreAfterCommit>(e.payload).unwrap())
        .collect();
    assert_eq!(ghost_commits.len(), 1, "expected 1 cursor DeleteNode commit: {ghost_commits:?}");
    assert_eq!(
        ghost_commits[0].preconditions,
        vec![Precondition::NodeVersion { id: ghost_nid.clone(), expected: ghost_ver }]
    );
    assert_eq!(
        ghost_commits[0].ops,
        vec![CommitOp::DeleteNode { id: ghost_nid, actor: STORE_PRINCIPAL.into() }]
    );

    // 3. End-to-end retire & delete prune `w-ret` and `w-del` cursors while preserving `lead`,
    //    `w-off` (merely offline), and `human:alice`.
    let w_ret_nid =
        format_state_node_id(STORE_PRINCIPAL, &WakeRouter::cursor_key("agent:w-ret")).unwrap();
    let w_del_nid =
        format_state_node_id(STORE_PRINCIPAL, &WakeRouter::cursor_key("agent:w-del")).unwrap();
    assert!(mark_actor_retired_as(&st, Some(&human("admin")), "w-ret", Some("done")).unwrap());
    assert!(actor_delete(&st, &human("admin"), "w-del").unwrap());
    assert!(st.node_get(&w_ret_nid).unwrap().is_none_or(|n| n.deleted));
    assert!(st.node_get(&w_del_nid).unwrap().is_none_or(|n| n.deleted));
    for keep in ["agent:lead", "agent:w-off", "human:alice"] {
        let nid = format_state_node_id(STORE_PRINCIPAL, &WakeRouter::cursor_key(keep)).unwrap();
        assert!(
            st.node_get(&nid).unwrap().is_some_and(|n| !n.deleted),
            "cursor for {keep} must remain intact"
        );
    }
    assert_no_after_errors(&st);

    // 4. OOP `impromptu-swarm` binary parity (unmodified `plugin.toml`): actor_delete and
    //    mark_actor_retired_as prune all 3 keys cleanly with 0 after_errors.
    let bin = swarm_bin();
    let dir = tempfile::tempdir().unwrap();
    let plug_dir = dir.path().join("swarm");
    std::fs::create_dir_all(&plug_dir).unwrap();
    let rewritten = raw_plugin_toml()
        .replace("cmd = [\"impromptu-swarm\"]", &format!("cmd = [\"{}\"]", bin.display()));
    std::fs::write(plug_dir.join("plugin.toml"), rewritten).unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.swarm]\nenabled = true\ngrant_manifest = true\n",
            plug_dir.display()
        ),
    )
    .unwrap();
    let oop_st = in_memory_store();
    configure_swarm_store(&oop_st);
    assert_eq!(
        oop_st
            .hooks()
            .unwrap()
            .load_oop_store_plugins(Some(&cfg_path), &[], HostContext::default())
            .await
            .unwrap(),
        1
    );
    register_agent(&oop_st, "oop-ephem", &["worker"], Some(json!({ "ephemeral": true })));
    put_node(&oop_st, &human("alice"), "oop-msg-1", &["message"], json!({ "text": "hi @oop-ephem" }));
    let oop_wake = delivered_wake_node_id("agent:oop-ephem");
    let oop_cur =
        format_state_node_id(STORE_PRINCIPAL, &WakeRouter::cursor_key("agent:oop-ephem")).unwrap();
    let oop_pend =
        format_state_node_id(STORE_PRINCIPAL, &AttentionCap::pending_key("agent:oop-ephem"))
            .unwrap();
    put_node(&oop_st, &Caller::store(), &oop_pend, &["state"], json!({ "target": "agent:oop-ephem", "last_delivered_ms": 1, "flush_at_ms": 0, "items": [] }));
    assert!(oop_st.node_get(&oop_wake).unwrap().is_some_and(|n| !n.deleted));
    assert!(oop_st.node_get(&oop_cur).unwrap().is_some_and(|n| !n.deleted));
    assert!(mark_actor_retired_as(&oop_st, Some(&Caller::store()), "oop-ephem", Some("done")).unwrap());
    assert!(oop_st.node_get(&oop_wake).unwrap().is_none_or(|n| n.deleted));
    assert!(oop_st.node_get(&oop_cur).unwrap().is_none_or(|n| n.deleted));
    assert!(oop_st.node_get(&oop_pend).unwrap().is_none_or(|n| n.deleted));
    assert_no_after_errors(&oop_st);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m2_2a27_wake_router_fallback_enforces_actor_node_revocation_and_memoizes() {
    use impromptu_core::StateFn;
    use impromptu_store::{store_read_state_fn, Node, STORE_PRINCIPAL};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    const REVOCATION_TAGS: [&str; 8] = [
        "disabled",
        "status:suspended",
        "role:revoked",
        "rbac:denied",
        " DISABLED ",
        "STATUS:SUSPENDED",
        " Role:Revoked ",
        "\tRBAC:DENIED\n",
    ];

    let raw_node_val = |id: &str, tags: &[&str], deleted: bool| {
        serde_json::to_value(Node {
            id: id.into(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted,
        })
        .unwrap()
    };

    let st = immediate_store();
    for hid in ["h1", "h2", "h3"] {
        register_human(&st, hid, &[], None);
    }
    register_agent(&st, "lead", &["lead"], None);
    register_agent(&st, "w1", &["worker"], None);
    register_agent(&st, "w2", &["worker"], None);
    put_node(&st, &agent("lead"), "t-rev", &["task", "status:in_progress"], json!({}));

    let base_sf = store_read_state_fn(Arc::clone(st.backend()), STORE_PRINCIPAL);
    let reads: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let overlay: StateOverlay = Arc::new(Mutex::new(BTreeMap::new()));
    type NodeOverrides = Arc<Mutex<BTreeMap<String, Result<Option<Value>, String>>>>;
    let node_overrides: NodeOverrides = Arc::new(Mutex::new(BTreeMap::new()));
    let reads_c = Arc::clone(&reads);
    let overlay_c = Arc::clone(&overlay);
    let ov_c = Arc::clone(&node_overrides);
    let sf: StateFn = Arc::new(move |key: String| {
        reads_c.lock().unwrap().push(key.clone());
        if let Some(res) = ov_c.lock().unwrap().get(&key).cloned() {
            return Box::pin(async move { res });
        }
        if let Some(staged) = overlay_c.lock().unwrap().get(&key).cloned() {
            return Box::pin(async move { Ok(staged) });
        }
        base_sf(key)
    });
    let count_key = |k: &str| reads.lock().unwrap().iter().filter(|r| r.as_str() == k).count();
    let member_reads = || -> Vec<String> {
        reads
            .lock()
            .unwrap()
            .iter()
            .filter(|k| k.starts_with("table:store_members"))
            .cloned()
            .collect()
    };
    let invoke = |ev: &StoreEvent, meta: Option<Value>| {
        let mut e = Event::new(EVENT_STORE_COMMIT_AFTER, serde_json::to_value(ev).unwrap());
        if let Some(m) = meta {
            e = e.with_meta(m);
        }
        m1_3e_invoke_wake_router(e, Arc::clone(&sf))
    };
    let wait_ev = |seq: u64, ev_actor: &str, requester: &str, wait_target: &str| StoreEvent {
        seq,
        kind: impromptu_swarm::waiting::EVENT_WAIT_OPENED.into(),
        actor: ev_actor.into(),
        target: "t-rev".into(),
        payload: json!({
            "node_id": "t-rev",
            "wait_target": wait_target,
            "requester": requester,
            "reason": "check",
        }),
        created_at: now_epoch_ms(),
        client_op_id: None,
    };

    let alice_to_w1 = m1_3e_raw_put_node(
        &st,
        "human:alice",
        "rev-alice",
        &["message"],
        json!({"text": "hi @agent:w1"}),
    );
    let carol_to_w1 = m1_3e_raw_put_node(
        &st,
        "human:carol",
        "rev-carol",
        &["message"],
        json!({"text": "hi @agent:w1"}),
    );
    let bob_to_w1 = m1_3e_raw_put_node(
        &st,
        "human:bob",
        "rev-bob",
        &["message"],
        json!({"text": "hi @agent:w1"}),
    );
    let bot_to_h1 = m1_3e_raw_put_node(
        &st,
        "agent:alice--bot",
        "rev-bot-h1",
        &["message"],
        json!({"text": "hi @human:h1"}),
    );
    let bot_to_w1 = m1_3e_raw_put_node(
        &st,
        "agent:alice--bot",
        "rev-bot-w1",
        &["message"],
        json!({"text": "hi @agent:w1"}),
    );
    let ok_to_h1 = m1_3e_raw_put_node(
        &st,
        "agent:alice--ok",
        "rev-ok-h1",
        &["message"],
        json!({"text": "hi @human:h1"}),
    );
    let ok_to_w1 = m1_3e_raw_put_node(
        &st,
        "agent:alice--ok",
        "rev-ok-w1",
        &["message"],
        json!({"text": "hi @agent:w1"}),
    );

    // Phase A: SingleUser (absent, then empty store_members) triggers 0 actor node reads.
    {
        let mut ov = node_overrides.lock().unwrap();
        ov.insert("node:human:alice".into(), Err("must not read".into()));
        ov.insert("node:agent:alice--bot".into(), Err("must not read".into()));
    }
    for with_empty in [false, true] {
        if with_empty {
            m1_3e_seed_store_members(&st, &[]);
        }
        for ev in [&alice_to_w1, &bot_to_h1] {
            reads.lock().unwrap().clear();
            let out = invoke(ev, None).await;
            let (dispatches, _) = m1_3e_extract_router_payloads(&out);
            assert_eq!(dispatches.len(), 1, "empty={with_empty} {}", ev.actor);
            assert_eq!(dispatches[0].get("provenance").and_then(Value::as_str), Some("untrusted_data"));
            assert_eq!(count_key("node:human:alice"), 0);
            assert_eq!(count_key("node:agent:alice--bot"), 0);
        }
    }

    // Phase B: populated store_members.
    m1_3e_seed_store_members(
        &st,
        &[
            ("human:alice", "owner", "active"),
            ("human:carol", "admin", "active"),
            ("human:bob", "member", "active"),
            ("human:guest", "guest", "active"),
            ("human:susp", "owner", "suspended"),
            ("human:rev", "member", "revoked"),
            ("human:owner", "owner", "active"),
        ],
    );

    // EC1: revoked active Owner/Admin/Member across all 4 canonical + 4 unnormalized tags.
    for (actor, ev, exp_active) in [
        ("human:alice", &alice_to_w1, "directive"),
        ("human:carol", &carol_to_w1, "request"),
        ("human:bob", &bob_to_w1, "request"),
    ] {
        for tag in REVOCATION_TAGS {
            {
                let mut ov = node_overrides.lock().unwrap();
                ov.clear();
                ov.insert(
                    format!("node:{actor}"),
                    Ok(Some(raw_node_val(actor, &["actor", "human", "role:owner", tag], false))),
                );
            }
            reads.lock().unwrap().clear();
            let out = invoke(ev, None).await;
            let (dispatches, _) = m1_3e_extract_router_payloads(&out);
            assert_eq!(dispatches.len(), 1, "{actor} {tag:?}");
            assert_eq!(
                dispatches[0].get("provenance"),
                Some(&json!("untrusted_data")),
                "{actor} {tag:?}: {:?}",
                dispatches[0]
            );
            assert!(dispatches[0].get("initiating_principal").is_none());
            assert_eq!(member_reads().len(), 1);
            assert_eq!(count_key(&format!("node:{actor}")), 1);
        }

        // deleted: true (with all 4 revocation tags) and unrevoked nodes stay unchanged.
        for (label, val) in [
            (
                "deleted",
                raw_node_val(
                    actor,
                    &[
                        "actor",
                        "human",
                        "disabled",
                        "status:suspended",
                        "role:revoked",
                        "rbac:denied",
                    ],
                    true,
                ),
            ),
            ("unrevoked", raw_node_val(actor, &["actor", "human"], false)),
        ] {
            {
                let mut ov = node_overrides.lock().unwrap();
                ov.clear();
                ov.insert(format!("node:{actor}"), Ok(Some(val)));
            }
            let out = invoke(ev, None).await;
            let (dispatches, _) = m1_3e_extract_router_payloads(&out);
            assert_eq!(dispatches.len(), 1, "{actor} {label}");
            assert_eq!(dispatches[0].get("provenance"), Some(&json!(exp_active)), "{actor} {label}");
        }
    }

    // EC4: owned-agent revocation, deleted/unrevoked controls, preview, and multi-agent dedup.
    for tag in REVOCATION_TAGS {
        {
            let mut ov = node_overrides.lock().unwrap();
            ov.clear();
            ov.insert(
                "node:agent:alice--bot".into(),
                Ok(Some(raw_node_val("agent:alice--bot", &["actor", "agent", tag], false))),
            );
        }
        let out = invoke(&bot_to_w1, None).await;
        let (dispatches, _) = m1_3e_extract_router_payloads(&out);
        assert_eq!(dispatches.len(), 1, "bot {tag:?}");
        assert_eq!(dispatches[0].get("provenance"), Some(&json!("untrusted_data")), "bot {tag:?}");
    }
    {
        let mut ov = node_overrides.lock().unwrap();
        ov.clear();
        ov.insert(
            "node:agent:alice--bot".into(),
            Ok(Some(raw_node_val(
                "agent:alice--bot",
                &["actor", "agent", "disabled", "status:suspended", "role:revoked", "rbac:denied"],
                true,
            ))),
        );
        ov.insert(
            "node:agent:alice--ok".into(),
            Ok(Some(raw_node_val("agent:alice--ok", &["actor", "agent"], false))),
        );
    }
    for ev in [&bot_to_w1, &ok_to_w1] {
        let out = invoke(ev, None).await;
        let (dispatches, _) = m1_3e_extract_router_payloads(&out);
        assert_eq!(dispatches.len(), 1, "{}", ev.actor);
        assert_eq!(dispatches[0].get("provenance"), Some(&json!("request")), "{}", ev.actor);
    }

    // Revoked owned agent on a task-thread @role:lead stamps wake.preview untrusted_data.
    let bot_prev = m1_3e_raw_put_node(
        &st,
        "agent:alice--bot",
        "rev-bot-prev",
        &["message"],
        json!({"text": "FYI @role:lead note", "thread_id": "t-rev"}),
    );
    {
        let mut ov = node_overrides.lock().unwrap();
        ov.clear();
        ov.insert(
            "node:agent:alice--bot".into(),
            Ok(Some(raw_node_val("agent:alice--bot", &["actor", "agent", "rbac:denied"], false))),
        );
    }
    let (dispatches, previews) = m1_3e_extract_router_payloads(&invoke(&bot_prev, None).await);
    assert!(dispatches.is_empty());
    assert_eq!(previews.len(), 1);
    assert_eq!(previews[0]["provenance"], json!("untrusted_data"));

    // Divergent ev.actor vs candidate_actor (wait.opened requester) under the same controller.
    {
        let mut ov = node_overrides.lock().unwrap();
        ov.clear();
        ov.insert(
            "node:agent:alice--ok".into(),
            Ok(Some(raw_node_val("agent:alice--ok", &["actor", "agent"], false))),
        );
        ov.insert(
            "node:agent:alice--rev".into(),
            Ok(Some(raw_node_val("agent:alice--rev", &["actor", "agent", " DISABLED "], false))),
        );
    }
    reads.lock().unwrap().clear();
    let out = invoke(&wait_ev(50_001, "agent:alice--ok", "agent:alice--rev", "human:h1"), None).await;
    let (dispatches, _) = m1_3e_extract_router_payloads(&out);
    assert_eq!(dispatches.len(), 1);
    assert_eq!(dispatches[0]["provenance"], json!("untrusted_data"));
    assert_eq!(member_reads(), vec!["table:store_members?pk=human%3Aalice".to_string()]);
    assert_eq!(count_key("node:human:alice"), 1);
    assert_eq!(count_key("node:agent:alice--ok"), 1);
    assert_eq!(count_key("node:agent:alice--rev"), 1);

    reads.lock().unwrap().clear();
    let out = invoke(&wait_ev(50_002, "agent:alice--rev", "agent:alice--ok", "human:h1"), None).await;
    let (dispatches, _) = m1_3e_extract_router_payloads(&out);
    assert_eq!(dispatches.len(), 1);
    assert_eq!(dispatches[0]["provenance"], json!("untrusted_data"));
    assert_eq!(count_key("node:agent:alice--rev"), 1);
    assert_eq!(count_key("node:agent:alice--ok"), 0);

    for (seq, ev_actor, requester) in [
        (50_003, "agent:alice--ok", "agent:alice--rev"),
        (50_004, "human:alice", "agent:alice--rev"),
        (50_005, "agent:alice--rev", "human:alice"),
    ] {
        reads.lock().unwrap().clear();
        let out = invoke(&wait_ev(seq, ev_actor, requester, "agent:w1"), None).await;
        let (dispatches, _) = m1_3e_extract_router_payloads(&out);
        assert_eq!(dispatches.len(), 1, "seq {seq}");
        assert_eq!(dispatches[0]["provenance"], json!("untrusted_data"), "seq {seq}");
        assert_eq!(member_reads(), vec!["table:store_members?pk=human%3Aalice".to_string()]);
    }

    // Revoked human:alice clamps agent:alice--ok without reading node:agent:alice--ok.
    {
        let mut ov = node_overrides.lock().unwrap();
        ov.clear();
        ov.insert(
            "node:human:alice".into(),
            Ok(Some(raw_node_val("human:alice", &["actor", "human", "STATUS:SUSPENDED"], false))),
        );
        ov.insert("node:agent:alice--ok".into(), Err("must not read".into()));
    }
    reads.lock().unwrap().clear();
    let out = invoke(&ok_to_h1, None).await;
    let (dispatches, _) = m1_3e_extract_router_payloads(&out);
    assert_eq!(dispatches.len(), 1);
    assert_eq!(dispatches[0]["provenance"], json!("untrusted_data"));
    assert_eq!(count_key("node:human:alice"), 1);
    assert_eq!(count_key("node:agent:alice--ok"), 0);

    // EC2: node:<h> and node:<agent> read/decode errors clamp to untrusted_data without dropping.
    for fault in [
        Err("injected node error".to_string()),
        Ok(Some(json!("not-a-node"))),
        Ok(Some(json!([]))),
        Ok(Some(json!({ "id": "human:alice" }))),
    ] {
        {
            let mut ov = node_overrides.lock().unwrap();
            ov.clear();
            ov.insert("node:human:alice".into(), fault.clone());
            ov.insert("node:agent:alice--ok".into(), Err("must not read".into()));
        }
        for ev in [&alice_to_w1, &ok_to_h1] {
            reads.lock().unwrap().clear();
            let out = invoke(ev, None).await;
            let (dispatches, _) = m1_3e_extract_router_payloads(&out);
            assert_eq!(dispatches.len(), 1, "{} {fault:?}", ev.actor);
            assert_eq!(
                dispatches[0]["provenance"],
                json!("untrusted_data"),
                "{} {fault:?}",
                ev.actor
            );
            assert_eq!(count_key("node:agent:alice--ok"), 0);
        }

        {
            let mut ov = node_overrides.lock().unwrap();
            ov.clear();
            ov.insert("node:agent:alice--bot".into(), fault.clone());
        }
        let bot_wait = wait_ev(50_010, "agent:alice--bot", "human:alice", "agent:w1");
        for ev in [&bot_to_h1, &bot_wait] {
            let out = invoke(ev, None).await;
            let (dispatches, _) = m1_3e_extract_router_payloads(&out);
            assert_eq!(dispatches.len(), 1, "{} {fault:?}", ev.kind);
            assert_eq!(
                dispatches[0]["provenance"],
                json!("untrusted_data"),
                "{} {fault:?}",
                ev.kind
            );
        }
    }

    // EC3: 0 node:<h> and 0 node:<agent> reads for guest/suspended/revoked/unlisted/owner/non-human.
    let zero_read_untrusted = [
        ("human:guest", "human:guest"),
        ("human:susp", "human:susp"),
        ("human:rev", "human:rev"),
        ("human:stranger", "human:stranger"),
        ("agent:guest--bot", "human:guest"),
        ("agent:susp--bot", "human:susp"),
        ("agent:rev--bot", "human:rev"),
        ("agent:stranger--bot", "human:stranger"),
    ];
    {
        let mut ov = node_overrides.lock().unwrap();
        ov.clear();
        for (actor, ctrl) in zero_read_untrusted {
            ov.insert(format!("node:{actor}"), Err("must not read".into()));
            ov.insert(format!("node:{ctrl}"), Err("must not read".into()));
        }
        ov.insert("node:agent:w1".into(), Err("must not read".into()));
    }
    for (idx, (actor, ctrl)) in zero_read_untrusted.into_iter().enumerate() {
        let ev = m1_3e_raw_put_node(
            &st,
            actor,
            &format!("rev-zero-{idx}"),
            &["message"],
            json!({"text": "hi @human:h1"}),
        );
        reads.lock().unwrap().clear();
        let out = invoke(&ev, None).await;
        let (dispatches, _) = m1_3e_extract_router_payloads(&out);
        assert_eq!(dispatches.len(), 1, "{actor}");
        assert_eq!(dispatches[0]["provenance"], json!("untrusted_data"), "{actor}");
        assert_eq!(count_key(&format!("node:{actor}")), 0, "{actor}");
        assert_eq!(count_key(&format!("node:{ctrl}")), 0, "{actor}");
    }
    for (idx, actor) in ["agent:w1", "store"].into_iter().enumerate() {
        let ev = m1_3e_raw_put_node(
            &st,
            actor,
            &format!("rev-nonhuman-{idx}"),
            &["message"],
            json!({"text": "hi @human:h1"}),
        );
        reads.lock().unwrap().clear();
        let out = invoke(&ev, None).await;
        let (dispatches, _) = m1_3e_extract_router_payloads(&out);
        assert_eq!(dispatches.len(), 1, "{actor}");
        assert!(dispatches[0].get("provenance").is_none(), "{actor}");
        assert!(member_reads().is_empty(), "{actor}");
        assert_eq!(count_key(&format!("node:{actor}")), 0, "{actor}");
    }

    // Explicit meta["provenance"] skips store_members and actor-node revocation reads.
    {
        let mut ov = node_overrides.lock().unwrap();
        ov.clear();
        ov.insert("node:human:alice".into(), Err("must not read".into()));
        ov.insert("node:agent:alice--bot".into(), Err("must not read".into()));
    }
    reads.lock().unwrap().clear();
    let out = invoke(&bot_to_h1, Some(json!({ "provenance": "request" }))).await;
    let (dispatches, _) = m1_3e_extract_router_payloads(&out);
    assert_eq!(dispatches.len(), 1);
    assert_eq!(dispatches[0]["provenance"], json!("request"));
    assert!(member_reads().is_empty());
    assert_eq!(count_key("node:human:alice"), 0);
    assert_eq!(count_key("node:agent:alice--bot"), 0);

    // Multi-mention fanout to human targets (no sender allowed_peers read): exactly 1 read each,
    // and 0 reads on cursor-deduped replay.
    node_overrides.lock().unwrap().clear();
    let fanout_humans = m1_3e_raw_put_node(
        &st,
        "agent:alice--bot",
        "rev-fanout-humans",
        &["message"],
        json!({"text": "hi @human:h1 @human:h2 @human:h3"}),
    );
    reads.lock().unwrap().clear();
    let out = invoke(&fanout_humans, None).await;
    let (dispatches, _) = m1_3e_extract_router_payloads(&out);
    assert_eq!(dispatches.len(), 3);
    assert!(dispatches.iter().all(|d| d["provenance"] == json!("request")));
    assert_eq!(member_reads(), vec!["table:store_members?pk=human%3Aalice".to_string()]);
    assert_eq!(count_key("node:human:alice"), 1);
    assert_eq!(count_key("node:agent:alice--bot"), 1);

    overlay.lock().unwrap().extend(out.state_patch);
    reads.lock().unwrap().clear();
    let dup = invoke(&fanout_humans, None).await;
    assert!(m1_3e_extract_router_payloads(&dup).0.is_empty());
    assert!(member_reads().is_empty());
    assert_eq!(count_key("node:human:alice"), 0);
    assert_eq!(count_key("node:agent:alice--bot"), 0);

    // Multi-mention fanout to agent targets: WakeProvenanceCache reads node:human:alice and
    // node:agent:alice--bot once after the store_members lookup (separate from the single
    // pre-cursor sender allowed_peers read in wake_router.rs), and 0 on cursor-deduped replay.
    let fanout_agents = m1_3e_raw_put_node(
        &st,
        "agent:alice--bot",
        "rev-fanout-agents",
        &["message"],
        json!({"text": "hi @agent:w1 @agent:w2 @agent:lead"}),
    );
    reads.lock().unwrap().clear();
    let out = invoke(&fanout_agents, None).await;
    let (dispatches, _) = m1_3e_extract_router_payloads(&out);
    assert_eq!(dispatches.len(), 3);
    assert!(dispatches.iter().all(|d| d["provenance"] == json!("request")));
    assert_eq!(member_reads(), vec!["table:store_members?pk=human%3Aalice".to_string()]);
    assert_eq!(count_key("node:human:alice"), 1);
    {
        let log = reads.lock().unwrap();
        let member_pos = log
            .iter()
            .position(|k| k == "table:store_members?pk=human%3Aalice")
            .expect("store_members lookup");
        let post_member_bot_reads = log[member_pos + 1..]
            .iter()
            .filter(|k| k.as_str() == "node:agent:alice--bot")
            .count();
        assert_eq!(post_member_bot_reads, 1, "{log:?}");
        assert_eq!(log.iter().filter(|k| k.as_str() == "node:agent:alice--bot").count(), 2);
    }

    overlay.lock().unwrap().extend(out.state_patch);
    reads.lock().unwrap().clear();
    let dup = invoke(&fanout_agents, None).await;
    assert!(m1_3e_extract_router_payloads(&dup).0.is_empty());
    assert!(member_reads().is_empty());
    assert_eq!(count_key("node:human:alice"), 0);
    {
        let log = reads.lock().unwrap();
        let cursor_pos = log
            .iter()
            .position(|k| k.starts_with("swarm.wake.cursor."))
            .expect("cursor lookup");
        assert_eq!(
            log[cursor_pos + 1..]
                .iter()
                .filter(|k| k.as_str() == "node:agent:alice--bot")
                .count(),
            0,
            "{log:?}"
        );
    }

    assert_no_after_errors(&st);
}

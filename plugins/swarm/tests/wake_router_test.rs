//! Behavioral tests for `WakeRouter` (S1.2): `@role:lead` escalation filtering and non-waking
//! `wake.preview` emission, unmentioned `human:*` channel-lead routing, sticky `actor_opt_outs`
//! parity across `mentions_only` and `hybrid` modes, no auto-subscribe, self-suppression,
//! fail-closed config parsing, and OOP `impromptu-swarm` parity with unmodified `plugin.toml`.

use impromptu_core::Event;
use impromptu_host::plugin::HostContext;
use impromptu_store::{
    in_memory_store, watch_since, Caller, Handle, NodePutReq, Store, StoreEvent, StoreWatchFilter,
    EVENT_STORE_COMMIT_AFTER,
};
use impromptu_swarm::edges::{
    channel_subscribe, channel_unsubscribe, task_create, ChannelSubReq, TaskCreateReq,
};
use impromptu_swarm::wake_router::{
    parse_actor_wake_mode, WakeDelivery, WakeMode, EDGE_LEADS, EVENT_WAKE_PREVIEW,
    PREVIEW_TARGET_PREFIX,
};
use impromptu_swarm::{
    actor_upsert, configure_swarm_store, mark_actor_offline, now_epoch_ms, reply_in_store,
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
    configure_swarm_store(&st);
    st.install_hook_plugin(&WakeRouter::default()).unwrap();
    st.install_hook_plugin(&AttentionCap {
        enabled: true,
        window_ms: 0,
        max_open_ideas_per_scope: 20,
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
        &human("admin"),
        ActorUpsertReq { id: Some(id.into()), handles, meta, ..Default::default() },
    )
    .unwrap();
}

fn register_human(st: &Store, id: &str, roles: &[&str], meta: Option<Value>) {
    let mut handles = vec![format!("human:{id}")];
    handles.extend(roles.iter().map(|r| format!("role:{r}")));
    actor_upsert(
        st,
        &human(id),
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
    let created_tid = created.thread_id.clone().expect("task_create returns thread_id");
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
            thread_id: Some("th-attached".into()),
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

    let wake_cases = [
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
        let rep = impromptu_swarm::consolidate_main_channel(&st2).unwrap();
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

    // Unclosed inline `<code>` resets at paragraph end; mixed-case `@Role:lead` matches online `role:lead`.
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
        &["message", "urgent"],
        json!({"text": "urgent unmentioned", "channel": "#UI", "thread_id": "th-1"}),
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
        ("lo-ruling", json!({"text": "@role:lead need a ruling", "thread_id": "t-ui"})),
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

    // 2. Escalated `@role:lead [blocker]` wakes both leads immediately over OOP.
    let before = st.head_seq().unwrap();
    put_node(
        &st,
        &agent("w1"),
        "oop-r2",
        &["message"],
        json!({"text": "@role:lead [blocker] build broken", "thread_id": "t-oop"}),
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

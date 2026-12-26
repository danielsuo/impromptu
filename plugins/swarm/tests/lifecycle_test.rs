//! Behavioral tests for `plugins/agent` Store ORM lifecycle and tools.

use impromptu_turn::ContextTurnExt;
use agent_test_common as common;

use common::{reply_calls, reply_text, run_turn, tc, MockModel};
use impromptu_core::{Context, Event};
use impromptu_store::{Caller};
use impromptu_swarm::{actor_get, actor_upsert, agent_list, mark_actor_offline, ActorUpsertReq};
use impromptu_swarm::{
    attach_error_escalation, register_agent_spec, wire_store_agent_lifecycle, StoreAgentSpec,
    StoreWiringOpts,
};
use impromptu_turn::Turn;
use serde_json::json;
use std::sync::Arc;

#[tokio::test] // allow_core_test
async fn store_adapter_preserves_persisted_model_and_custom_handles_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("restart.db");
    let cfg = dir.path().join("c.toml");
    std::fs::write(&cfg, format!("[store]\npath = \"{}\"\n", db.display())).unwrap();
    let spec = StoreAgentSpec {
        model: Some("initial/m".into()),
        command: Some("imp".into()),
        args: vec!["--flag".into()],
        cwd: Some(dir.path().to_path_buf()),
    };
    let mut ctx1 = Context::with_model(Arc::new(MockModel::static_reply("ok")));
    let r1 = wire_store_agent_lifecycle(
        &mut ctx1,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("w-r"),
            role: Some("worker"),
            register_spec: Some(spec),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r1.resolved_model.as_deref(), Some("initial/m"));
    let st = r1.store.unwrap();
    actor_upsert(
        &st,
        &impromptu_store::human_caller(),
        ActorUpsertReq {
            id: Some("w-r".into()),
            handles: vec!["agent:w-r".into(), "role:worker".into(), "role:reviewer".into()],
            spec: Some(json!({"model": "explicit/override"})),
            ..Default::default()
        },
    )
    .unwrap();

    let mut ctx2 = Context::with_model(Arc::new(MockModel::static_reply("ok")));
    let r2 = wire_store_agent_lifecycle(
        &mut ctx2,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("w-r"),
            role: Some("worker"),
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r2.resolved_model.as_deref(), Some("explicit/override"));
    let ag2 = actor_get(&st, "w-r").unwrap().unwrap();
    assert!(ag2.has_handle("role:reviewer"));
}

#[tokio::test] // allow_core_test
async fn agent_store_tools_roundtrip_via_agents_orm() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("tools.db");
    let cfg = dir.path().join("c.toml");
    std::fs::write(&cfg, format!("[store]\npath = \"{}\"\n", db.display())).unwrap();
    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![
            tc("t1", "set_working_on", json!({"working_on": "task-7"})),
            tc("t2", "agent_list", json!({})),
        ]),
        reply_text("done"),
    ]));
    let mut ctx = Context::with_model(model);
    Turn::default().register(&mut ctx);
    let wr = wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("w-tool"),
            role: Some("worker"),
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let st = wr.store.unwrap();
    let seen_wo = Arc::new(std::sync::Mutex::new(None::<String>));
    let seen_wo2 = Arc::clone(&seen_wo);
    let st_chk = st.clone();
    ctx.on("chk-wo", ["turn.done"], move |_, _| {
        let (s, st) = (Arc::clone(&seen_wo2), st_chk.clone());
        async move {
            *s.lock().unwrap() =
                actor_get(&st, "w-tool").ok().flatten().and_then(|a| a.working_on.clone());
            Ok(Default::default())
        }
    });
    run_turn(ctx, "work").await.unwrap();
    assert_eq!(seen_wo.lock().unwrap().as_deref(), Some("task-7"));
    let ag = actor_get(&st, "w-tool").unwrap().unwrap();
    assert!(ag.offline && ag.working_on.is_none());
}

#[tokio::test]
async fn agent_crud_cas_and_liveness() {
    use impromptu_swarm::{actor_delete, actor_merge_meta, agent_list, eval_actor_liveness, set_working_on, Actor};

    let zero = Actor {
        id: "agent:stopped-zero".into(),
        tags: vec!["actor".into(), "agent".into()],
        endpoints: Vec::new(),
        working_on: None,
        spec: json!({}),
        meta: json!({}),
        heartbeat_ms: None,
        offline: false,
        version: 1,
        updated_at: 0,
    };
    let z = eval_actor_liveness(&zero, 120, 1_000_000);
    assert!(!z.0 && z.1);

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("agents_n1.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let c_solo = Caller::new("solo");
    let created = impromptu_swarm::actor_upsert_host_spawn(
        &store,
        &c_solo,
        ActorUpsertReq {
            id: Some("agent:solo".into()),
            handles: vec!["agent:solo".into(), "role:lead".into()],
            spec: Some(json!({"model": "fast/m"})),
            meta: Some(json!({"offline": true, "keep": 1})),
            ..Default::default()
        },
        &["role:lead".into()],
    )
    .unwrap();
    assert_eq!(created.id, "agent:solo");
    assert!(created.meta.get("offline").is_none() && created.meta["keep"] == json!(1));
    assert!(!created.offline);
    assert!(store.node_get("agent:solo").unwrap().is_some());
    assert!(store.node_get("solo").unwrap().is_none());

    assert!(actor_upsert(
        &store,
        &c_solo,
        ActorUpsertReq { expected_version: Some(99), ..Default::default() }
    )
    .unwrap_err()
    .contains("CAS conflict"));
    actor_merge_meta(&store, &c_solo, "custom", json!(42)).unwrap();
    let wo = set_working_on(&store, &c_solo, Some("task-1")).unwrap();
    assert_eq!(wo.working_on.as_deref(), Some("task-1"));
    assert_eq!(wo.meta["custom"], json!(42));

    assert_eq!(agent_list(&store, Some("role:lead"), Some(false)).unwrap().len(), 1);
    assert!(actor_delete(&store, &c_solo, "solo").unwrap());
    assert!(actor_get(&store, "solo").unwrap().is_none());
}

#[tokio::test]
async fn multi_store_agent_lifecycle_tools_and_role_filtering() {
    let dir = tempfile::tempdir().unwrap();
    let team_db = dir.path().join("team.db");
    let global_db = dir.path().join("global.db");
    let extra_db = dir.path().join("extra.db");
    let cfg_p = dir.path().join("agent.toml");
    std::fs::write(
        &cfg_p,
        format!(
            "[stores.team]\npath = \"{}\"\nprincipal = \"alpha-team\"\nrole = \"worker\"\nwatch = true\nprimary = true\n\n[stores.global]\npath = \"{}\"\nprincipal = \"alpha-global\"\nrole = \"observer\"\nwatch = false\n\n[roles.scoped]\nstores = [\"team\"]\n",
            team_db.display(),
            global_db.display()
        ),
    )
    .unwrap();

    // 1. Agent wired to two stores simultaneously with distinct principals & roles.
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![
            tc("1", "set_working_on", json!({"working_on": "task-team"})),
            tc("2", "set_working_on", json!({"store": "global", "working_on": "task-global"})),
            tc("3", "set_working_on", json!({"store": "bogus", "working_on": "bad"})),
            tc("4", "agent_list", json!({"store": "global"})),
        ]),
        reply_text("multi-done"),
    ])));
    Turn::default().register(&mut ctx);
    let wire = wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg_p),
            register_spec: Some(StoreAgentSpec {
                model: Some("m/multi".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wire.stores.len(), 2);
    assert_eq!(wire.effective_principal.as_deref(), Some("alpha-team"));
    assert_eq!(wire.resolved_role.as_deref(), Some("worker"));
    assert_eq!(wire.resolved_store_path.as_deref(), Some(team_db.as_path()));
    assert!(wire.watcher_bg);

    let st_team = impromptu_store::open_store_path(&team_db).unwrap();
    let st_global = impromptu_store::open_store_path(&global_db).unwrap();
    let ag_t = actor_get(&st_team, "alpha-team").unwrap().unwrap();
    let ag_g = actor_get(&st_global, "alpha-global").unwrap().unwrap();
    assert!(ag_t.has_handle("role:worker"));
    assert!(ag_g.has_handle("role:observer"));
    assert!(!ag_t.offline && !ag_g.offline);
    assert_eq!(ctx.trusted()["stores"]["team"]["principal"], json!("alpha-team"));
    assert_eq!(ctx.trusted()["stores"]["global"]["principal"], json!("alpha-global"));

    let during_turn = std::sync::Arc::new(std::sync::Mutex::new(None));
    let dt2 = Arc::clone(&during_turn);
    let st_t_cb = st_team.clone();
    let st_g_cb = st_global.clone();
    ctx.on("stop-after-turn", ["turn.done"], move |_, _| {
        let dt = Arc::clone(&dt2);
        let t_wo = actor_get(&st_t_cb, "alpha-team").unwrap().unwrap().working_on.clone();
        let g_wo = actor_get(&st_g_cb, "alpha-global").unwrap().unwrap().working_on.clone();
        *dt.lock().unwrap() = Some((t_wo, g_wo));
        async {
            Ok(impromptu_core::Output { emit: vec![Event::new("shutdown", json!({})).with_priority(1)], ..Default::default() })
        }
    });
    ctx.source(|sink, _| async move {
        sink.push(Event::new("external", json!({"text": "go"})));
    });
    let res = tokio::time::timeout(std::time::Duration::from_secs(3), ctx.run())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res.as_text(), Some("multi-done"));
    assert_eq!(
        *during_turn.lock().unwrap(),
        Some((Some("task-team".into()), Some("task-global".into())))
    );
    // After app.shutdown, agent is marked offline (and working_on cleared) in BOTH stores.
    let ag_t2 = actor_get(&st_team, "alpha-team").unwrap().unwrap();
    let ag_g2 = actor_get(&st_global, "alpha-global").unwrap().unwrap();
    assert!(ag_t2.offline && ag_g2.offline);
    assert!(ag_t2.working_on.is_none() && ag_g2.working_on.is_none());

    // 2. Role-level stores = ["team"] filters out secondary stores, and --stores CLI attaches extra store.
    let mut ctx_scoped = Context::with_model(Arc::new(MockModel::static_reply("ok")));
    let wire_scoped = wire_store_agent_lifecycle(
        &mut ctx_scoped,
        StoreWiringOpts {
            cfg_path: Some(&cfg_p),
            role: Some("scoped"),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wire_scoped.stores.len(), 1);
    assert_eq!(wire_scoped.stores[0].alias, "team");

    let overrides = vec![format!("extra:alpha-extra={}", extra_db.display())];
    let mut ctx_ov = Context::with_model(Arc::new(MockModel::static_reply("ok")));
    let wire_ov = wire_store_agent_lifecycle(
        &mut ctx_ov,
        StoreWiringOpts {
            cfg_path: Some(&cfg_p),
            store_overrides: &overrides,
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(wire_ov.stores.len(), 3);
    let st_extra = impromptu_store::open_store_path(&extra_db).unwrap();
    assert!(actor_get(&st_extra, "alpha-extra").unwrap().is_some());
}

#[tokio::test] // allow_core_test
async fn turn_lifecycle_marks_agent_active_during_turn_without_working_on() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("turn_active.db");
    let cfg = dir.path().join("c.toml");
    std::fs::write(&cfg, format!("[store]\npath = \"{}\"\n", db.display())).unwrap();
    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("c1", "agent_list", json!({"idle": false}))]),
        reply_text("routed"),
    ]));
    let mut ctx = Context::with_model(model);
    Turn::default().register(&mut ctx);
    let wr = wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("lead-live"),
            role: Some("lead"),
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let st = wr.store.unwrap();
    let mid_active = Arc::new(std::sync::Mutex::new(None::<(bool, usize, usize)>));
    let mid_done = Arc::new(std::sync::Mutex::new(None::<bool>));
    let (ma, md, st1, st2) =
        (Arc::clone(&mid_active), Arc::clone(&mid_done), st.clone(), st.clone());
    ctx.on("probe-mid", ["tool.call"], move |_, _| {
        let (ma, st1) = (Arc::clone(&ma), st1.clone());
        async move {
            let ag = actor_get(&st1, "lead-live").unwrap().unwrap();
            let active = ag.meta["active_turn"].as_bool() == Some(true);
            let busy_cnt = agent_list(&st1, None, Some(false)).unwrap().len();
            let idle_cnt = agent_list(&st1, None, Some(true)).unwrap().len();
            *ma.lock().unwrap() = Some((active, busy_cnt, idle_cnt));
            Ok(Default::default())
        }
    });
    ctx.on("probe-done", ["turn.done"], move |_, _| {
        let (md, st2) = (Arc::clone(&md), st2.clone());
        async move {
            let ag = actor_get(&st2, "lead-live").unwrap().unwrap();
            *md.lock().unwrap() = Some(ag.meta.get("active_turn").is_some());
            Ok(Default::default())
        }
    });
    run_turn(ctx, "route task-1").await.unwrap();
    assert_eq!(*mid_active.lock().unwrap(), Some((true, 1, 0)));
    assert_eq!(*mid_done.lock().unwrap(), Some(false));

    let stale_c = Caller::new("crashed-w");
    impromptu_swarm::actor_upsert_host_spawn(
        &st,
        &stale_c,
        ActorUpsertReq {
            id: Some("crashed-w".into()),
            handles: vec!["agent:crashed-w".into(), "role:worker".into()],
            meta: Some(json!({"active_turn": true})),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    mark_actor_offline(&st, "crashed-w");
    let crashed = actor_get(&st, "crashed-w").unwrap().unwrap();
    assert!(!crashed.is_turn_active());
    assert!(!agent_list(&st, None, Some(false)).unwrap().iter().any(|a| a.id == "crashed-w"));
    mark_actor_offline(&st, "crashed-w");
    let scrubbed = actor_get(&st, "crashed-w").unwrap().unwrap();
    assert!(scrubbed.meta.get("active_turn").is_none());
}

#[tokio::test] // allow_core_test
async fn talking_and_responding_e2e_routes_mentions_and_surfaces_turn_errors() {
    use impromptu_core::Output;
    use impromptu_store::{
        human_caller, Handle, NodePutReq, StoreWatchFilter, StoreWatcher, StoreWatcherConfig,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("talking.db");
    let tp = dir.path().join("talking.toml");
    std::fs::write(&tp, format!("[store]\npath = \"{}\"\n", db.display())).unwrap();
    let st = impromptu_store::open_store_path(&db).unwrap();
    let human = human_caller();

    // 1. Verify wake routing: a human post addressed to `role:lead` wakes `lead`
    //    and does NOT wake `chat` (`watch_targets = ["role:chat"]`).
    let post1 = st
        .node_put(
            &human,
            NodePutReq {
                id: None,
                tags: vec!["post".into()],
                body: json!({ "text": "Is anyone responding?", "author": "human", "channel": "general" }),
                expected_version: None,
            },
        )
        .unwrap();
    st.edge_put(&human, &post1.id, &Handle::Role("lead".into())).unwrap();

    let chat_hits = Arc::new(AtomicUsize::new(0));
    let chat_hits2 = Arc::clone(&chat_hits);
    let mut chat_ctx = Context::with_model(Arc::new(MockModel::static_reply("chat-should-not-run")));
    chat_ctx.on("count-chat-turns", ["turn.start"], move |_, _| {
        chat_hits2.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });
    StoreWatcher::new(
        st.clone(),
        StoreWatcherConfig {
            caller: Caller::new("chat"),
            filter: StoreWatchFilter {
                targets: vec!["role:chat".into(), "agent:chat".into()],
                exclude_actor: Some("chat".into()),
                ..Default::default()
            },
            since_seq: Some(0),
            ..Default::default()
        },
    )
    .register_source(&mut chat_ctx);
    chat_ctx.source(|sink, _| async move {
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        sink.push(Event::new("shutdown", json!({ "force": false })));
    });
    chat_ctx.run().await.unwrap();
    assert_eq!(chat_hits.load(Ordering::SeqCst), 0, "chat must not wake on role:lead posts");

    // 2. Real `StoreWatcher`-driven `lead` failure path (no `error_target`):
    //    `lead` wakes on `post1` via `StoreWatcher`, hits HTTP 429, posts an explicit
    //    in-thread error reply (never thinking-then-silent), and sets `meta.last_turn_error`.
    let mut lead_err_ctx = Context::with_model(Arc::new(MockModel::scripted(vec![Err(
        "[model error: cloud_a/model-alpha-high HTTP 429 RESOURCE_EXHAUSTED]".into(),
    )])));
    Turn::default().register(&mut lead_err_ctx);
    let wr_err = wire_store_agent_lifecycle(
        &mut lead_err_ctx,
        StoreWiringOpts {
            cfg_path: Some(&tp),
            principal: Some("lead"),
            role: Some("lead"),
            register_spec: Some(Default::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let _relay_err = attach_error_escalation(
        &mut lead_err_ctx,
        wr_err.store.as_ref(),
        wr_err.effective_principal.as_deref(),
        wr_err.resolved_role.as_deref(),
        None,
    );
    let err_done = Arc::new(tokio::sync::Notify::new());
    let err_done_hook = Arc::clone(&err_done);
    lead_err_ctx.on("test-err-done", ["turn.done"], move |_, _| {
        err_done_hook.notify_one();
        async { Ok(Output::default()) }
    });
    StoreWatcher::new(
        st.clone(),
        StoreWatcherConfig {
            caller: Caller::new("lead"),
            filter: StoreWatchFilter {
                targets: vec!["role:lead".into(), "agent:lead".into()],
                exclude_actor: Some("lead".into()),
                ..Default::default()
            },
            since_seq: Some(0),
            ..Default::default()
        },
    )
    .register_source(&mut lead_err_ctx);
    lead_err_ctx.source(move |sink, _| {
        let err_done_w = Arc::clone(&err_done);
        async move {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), err_done_w.notified()).await;
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            sink.push(Event::new("shutdown", json!({ "force": false })));
        }
    });
    let run_err = lead_err_ctx.run().await.expect_err("expected 429 error from failing lead turn");
    assert!(run_err.contains("429"), "unexpected run error: {run_err}");

    let replies = st
        .edge_list(None, Some(&Handle::Node(post1.id.clone()).as_str()))
        .unwrap();
    assert_eq!(replies.len(), 1, "expected exactly 1 visible error reply on post1, got: {replies:?}");
    let err_node = st.node_get(&replies[0].src).unwrap().expect("error reply node");
    assert!(err_node.has_tag("message"));
    assert_eq!(err_node.owner, "agent:lead");
    let body_txt = err_node.body["body"].as_str().unwrap_or("");
    assert!(
        body_txt.contains("@lead") && body_txt.contains("could not respond") && body_txt.contains("429"),
        "expected visible error reply text, got: {body_txt}"
    );
    let lead_agent = actor_get(&st, "lead").unwrap().expect("lead row");
    assert_eq!(lead_agent.meta["last_turn_error"]["node_id"], json!(post1.id));
    assert!(lead_agent.meta.get("active_turn").is_none());

    // 3. Real `StoreWatcher`-driven healthy wake-and-reply path:
    //    A new human post (`post2`) wakes `lead`, `lead` calls `store_reply`, persists the
    //    reply on `post2`, and clears `meta.last_turn_error`.
    let seq_before_post2 = st.events_since(0, None).unwrap().last().map_or(0, |e| e.seq);
    let post2 = st
        .node_put(
            &human,
            NodePutReq {
                id: None,
                tags: vec!["post".into()],
                body: json!({ "text": "Hello lead, please confirm!", "author": "human", "channel": "general" }),
                expected_version: None,
            },
        )
        .unwrap();
    st.edge_put(&human, &post2.id, &Handle::Role("lead".into())).unwrap();

    let p2_id = post2.id.clone();
    let step = Arc::new(AtomicUsize::new(0));
    let mut lead_ok_ctx = Context::with_model(Arc::new(MockModel::dynamic(move |_| {
        if step.fetch_add(1, Ordering::SeqCst) == 0 {
            reply_calls(vec![tc(
                "r1",
                "store_reply",
                json!({
                    "node_id": p2_id,
                    "body": "Loud and clear, human!",
                    "to": ["human:owner"]
                }),
            )])
        } else {
            reply_text("Replied on thread.")
        }
    })));
    Turn::default().register(&mut lead_ok_ctx);
    let wr_ok = wire_store_agent_lifecycle(
        &mut lead_ok_ctx,
        StoreWiringOpts {
            cfg_path: Some(&tp),
            principal: Some("lead"),
            role: Some("lead"),
            register_spec: Some(Default::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let _relay_ok = attach_error_escalation(
        &mut lead_ok_ctx,
        wr_ok.store.as_ref(),
        wr_ok.effective_principal.as_deref(),
        wr_ok.resolved_role.as_deref(),
        None,
    );
    let ok_done = Arc::new(tokio::sync::Notify::new());
    let ok_done_hook = Arc::clone(&ok_done);
    lead_ok_ctx.on("test-ok-done", ["turn.done"], move |_, _| {
        ok_done_hook.notify_one();
        async { Ok(Output::default()) }
    });
    StoreWatcher::new(
        st.clone(),
        StoreWatcherConfig {
            caller: Caller::new("lead"),
            filter: StoreWatchFilter {
                targets: vec!["role:lead".into(), "agent:lead".into()],
                exclude_actor: Some("lead".into()),
                ..Default::default()
            },
            since_seq: Some(seq_before_post2),
            ..Default::default()
        },
    )
    .register_source(&mut lead_ok_ctx);
    lead_ok_ctx.source(move |sink, _| {
        let ok_done_w = Arc::clone(&ok_done);
        async move {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), ok_done_w.notified()).await;
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            sink.push(Event::new("shutdown", json!({ "force": false })));
        }
    });
    lead_ok_ctx.run().await.unwrap();

    let replies2 = st
        .edge_list(None, Some(&Handle::Node(post2.id.clone()).as_str()))
        .unwrap();
    assert_eq!(replies2.len(), 1, "expected persisted healthy reply on post2, got: {replies2:?}");
    let ok_node = st.node_get(&replies2[0].src).unwrap().expect("healthy reply node");
    assert!(ok_node.has_tag("message"));
    assert_eq!(ok_node.owner, "agent:lead");
    assert_eq!(ok_node.body["body"], json!("Loud and clear, human!"));

    let lead_after = actor_get(&st, "lead").unwrap().expect("lead row after healthy reply");
    assert!(
        lead_after.meta.get("last_turn_error").is_none(),
        "expected last_turn_error cleared after healthy reply, got: {:?}",
        lead_after.meta
    );
    assert!(lead_after.meta.get("active_turn").is_none());
}

#[tokio::test]
async fn worker_turn_error_wakes_sleeping_lead_watcher_once_without_duplicates() {
        use impromptu_core::Output;
    use impromptu_store::{
        open_store_path, StoreWatchFilter, StoreWatcher, StoreWatcherConfig,
    };
    use serde_json::Value;

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("worker_err_wakeup.db");
    let st = open_store_path(&db).unwrap();

    // Register sleeping `lead` and active `worker1` in Store.
    let _ = register_agent_spec(
        &st,
        "lead",
        Some("lead"),
        &StoreAgentSpec::default(),
        None,
    );
    let _ = register_agent_spec(
        &st,
        "worker1",
        Some("worker"),
        &StoreAgentSpec::default(),
        None,
    );

    let baseline_seq = st
        .events_since(0, Some(500))
        .unwrap()
        .last()
        .map(|e| e.seq)
        .unwrap_or(0);

    // 1. Start a sleeping `lead` Context listening via StoreWatcher on `role:lead` / `agent:lead`.
    let mut lead_ctx = Context::default();
    let seen_worker_errors: Arc<std::sync::Mutex<Vec<Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let woke = Arc::new(tokio::sync::Notify::new());
    let seen_h = Arc::clone(&seen_worker_errors);
    let woke_h = Arc::clone(&woke);
    lead_ctx.on(
        "capture-worker-error",
        [impromptu_store::DEFAULT_STORE_EVENT_KIND],
        move |inp, _| {
        let seen_h = Arc::clone(&seen_h);
        let woke_h = Arc::clone(&woke_h);
        async move {
            if inp.event.payload["kind"].as_str() == Some("worker.error") {
                assert_eq!(
                    inp.event.payload["turn"],
                    json!(true),
                    "worker.error wakeup should be marked turn=true to wake sleeping lead"
                );
                assert!(
                    !inp.event.payload["text"].as_str().unwrap_or("").trim().is_empty(),
                    "worker.error store.event must carry non-empty text: {:?}",
                    inp.event.payload
                );
                seen_h.lock().unwrap().push(inp.event.payload.clone());
                woke_h.notify_one();
            }
            Ok(Output::default())
        }
    });
    StoreWatcher::new(
        st.clone(),
        StoreWatcherConfig {
            caller: Caller::new("lead"),
            filter: StoreWatchFilter {
                targets: vec!["role:lead".into(), "agent:lead".into(), "lead".into()],
                exclude_actor: Some("lead".into()),
                ..Default::default()
            },
            since_seq: Some(baseline_seq),
            turn: true,
            ..Default::default()
        },
    )
    .register_source(&mut lead_ctx);
    let lead_cancel = lead_ctx.cancel.clone();
    let lead_task = tokio::spawn(async move {
        let _ = lead_ctx.run().await;
    });

    // 2. Run `worker1` with `attach_error_escalation(..., Some("role:lead"))` emitting BOTH
    //    `turn.error` AND `turn.done(status="error")` for turn 1 (simulating CL-4709 + turn driver).
    let mut worker_ctx = Context::default();
    let _relay = attach_error_escalation(
        &mut worker_ctx,
        Some(&st),
        Some("worker1"),
        Some("worker"),
        Some("role:lead"),
    );
    worker_ctx.source(|sink, _| async move {
        sink.push(Event::new("turn.start", json!({ "turn": 1 })));
        sink.push(Event::new(
            "turn.error",
            json!({
                "turn": 1,
                "steps": 3,
                "status": "error",
                "error": "No space left on device (os error 28)",
            }),
        ));
        sink.push(Event::new(
            "turn.done",
            json!({
                "turn": 1,
                "steps": 3,
                "status": "error",
                "final_text": "No space left on device (os error 28)",
            }),
        ));
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        sink.push(Event::new("shutdown", json!({ "force": false })));
    });
    worker_ctx.run().await.unwrap();

    // 3. Sleeping `lead` MUST wake promptly on the `worker.error` Store event!
    tokio::time::timeout(std::time::Duration::from_secs(3), woke.notified())
        .await
        .expect("sleeping lead StoreWatcher should wake promptly on worker turn.error");
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    lead_cancel.cancel();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), lead_task).await;

    // 4. Verify strictly ONE `worker.error` event in Store (no duplicate spam from paired turn.error + turn.done)
    //    and `last_turn_error` populated on worker1!
    let evs = st.events_since(baseline_seq, Some(100)).unwrap();
    let worker_errs: Vec<_> = evs.iter().filter(|e| e.kind == "worker.error").collect();
    assert_eq!(
        worker_errs.len(),
        1,
        "expected strictly 1 deduplicated worker.error event, got: {worker_errs:?}"
    );
    assert_eq!(worker_errs[0].payload["principal"], json!("worker1"));
    assert_eq!(worker_errs[0].payload["status"], json!("error"));
    assert!(
        worker_errs[0].payload["error"]
            .as_str()
            .unwrap_or("")
            .contains("No space left on device"),
        "unexpected worker.error payload: {:?}",
        worker_errs[0].payload
    );
    assert_eq!(
        seen_worker_errors.lock().unwrap().len(),
        1,
        "sleeping lead should receive strictly 1 worker.error wakeup"
    );

    let worker_row = actor_get(&st, "worker1").unwrap().expect("worker1 row");
    assert!(
        worker_row.meta.get("last_turn_error").is_some(),
        "worker1 last_turn_error should be persisted, got: {:?}",
        worker_row.meta
    );
}

#[tokio::test]
async fn worker_turn_done_error_wakes_sleeping_lead_turn_and_turn_denied_does_not_escalate() {
        use impromptu_store::{
        open_store_path, StoreWatchFilter, StoreWatcher, StoreWatcherConfig,
    };

    let dir = tempfile::tempdir().unwrap();
    let st = open_store_path(dir.path().join("store.db")).unwrap();
    let _ = register_agent_spec(
        &st,
        "lead",
        Some("lead"),
        &StoreAgentSpec::default(),
        None,
    );
    let _ = register_agent_spec(
        &st,
        "worker1",
        Some("worker"),
        &StoreAgentSpec::default(),
        None,
    );
    let baseline_seq = st
        .events_since(0, Some(500))
        .unwrap()
        .last()
        .map(|e| e.seq)
        .unwrap_or(0);

    let seen_prompts: Arc<std::sync::Mutex<Vec<String>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let sp = seen_prompts.clone();
    let lead_model = Arc::new(MockModel::dynamic(move |msgs| {
        if let Some(last) = msgs.iter().rev().find(|m| m.role == "user") {
            sp.lock().unwrap().push(last.content.clone());
        }
        reply_text("lead acknowledged worker error")
    }));
    let mut lead_ctx = common::with_test_turn_driver(Context::with_model(lead_model));
    let lead_cancel = lead_ctx.cancel.clone();
    StoreWatcher::new(
        st.clone(),
        StoreWatcherConfig {
            caller: Caller::new("lead"),
            filter: StoreWatchFilter {
                targets: vec!["role:lead".into(), "agent:lead".into(), "lead".into()],
                exclude_actor: Some("lead".into()),
                ..Default::default()
            },
            since_seq: Some(baseline_seq),
            turn: true,
            ..Default::default()
        },
    )
    .register_source(&mut lead_ctx);
    let lead_task = tokio::spawn(async move { lead_ctx.run().await });

    let mut worker_ctx = Context::default();
    let _relay = attach_error_escalation(
        &mut worker_ctx,
        Some(&st),
        Some("worker1"),
        Some("worker"),
        Some("role:lead"),
    );
    let worker_cancel = worker_ctx.cancel.clone();
    worker_ctx.source(|sink, _| async move {
        // 1. Only turn.done(status="error") fires (simulating TurnErrorGuard-suppressed turn.error).
        sink.push(Event::new("turn.start", json!({ "turn": 1 })));
        sink.push(Event::new(
            "turn.done",
            json!({
                "turn": 1,
                "steps": 1,
                "status": "error",
                "final_text": "[model error: backend HTTP 503]"
            }),
        ));
        // 2. Leading-whitespace [turn denied: ...] must persist last_turn_error without escalating.
        sink.push(Event::new("turn.start", json!({ "turn": 2 })));
        sink.push(Event::new(
            "turn.done",
            json!({
                "turn": 2,
                "steps": 0,
                "status": "error",
                "final_text": "  [turn denied: budget exhausted]"
            }),
        ));
    });
    let worker_task = tokio::spawn(async move { worker_ctx.run().await });

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if !seen_prompts.lock().unwrap().is_empty() {
            let row = actor_get(&st, "worker1").unwrap().expect("worker1 row");
            if row
                .meta
                .get("last_turn_error")
                .and_then(|v| v["error"].as_str())
                .is_some_and(|s| s.contains("budget exhausted"))
            {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for sleeping lead turn wake; prompts={:?}",
            *seen_prompts.lock().unwrap()
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    worker_cancel.cancel();
    let _ = worker_task.await;
    lead_cancel.cancel();
    let _ = lead_task.await;

    let prompts = seen_prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1, "turn denied must not wake lead: {prompts:?}");
    assert!(
        prompts[0].contains("worker.error") && prompts[0].contains("backend HTTP 503"),
        "expected worker.error wake text in lead prompt, got: {prompts:?}"
    );
    let worker_errs: Vec<_> = st
        .events_since(baseline_seq, Some(100))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "worker.error")
        .collect();
    assert_eq!(worker_errs.len(), 1);
}

#[tokio::test]
async fn attach_error_escalation_noops_cleanly_when_store_or_target_absent() {
        use impromptu_store::open_store_path;

    // 1. Store disabled (`None`) -> returns `None` and executes turns cleanly.
    let mut no_store_ctx = Context::default();
    assert!(attach_error_escalation(
        &mut no_store_ctx,
        None,
        Some("solo"),
        Some("worker"),
        Some("role:lead"),
    )
    .is_none());

    // 2. Store enabled with `error_target = None` -> records `last_turn_error`, emits 0 `worker.error`.
    let dir = tempfile::tempdir().unwrap();
    let st = open_store_path(dir.path().join("store.db")).unwrap();
    let _ = register_agent_spec(
        &st,
        "solo",
        Some("worker"),
        &StoreAgentSpec::default(),
        None,
    );
    let baseline_seq = st
        .events_since(0, Some(500))
        .unwrap()
        .last()
        .map(|e| e.seq)
        .unwrap_or(0);

    let mut ctx = Context::default();
    let _relay = attach_error_escalation(
        &mut ctx,
        Some(&st),
        Some("solo"),
        Some("worker"),
        None,
    );
    ctx.source(|sink, _| async move {
        sink.push(Event::new("turn.start", json!({ "turn": 1 })));
        sink.push(Event::new(
            "turn.error",
            json!({ "turn": 1, "error": "local transient failure" }),
        ));
        sink.push(Event::new(
            "turn.done",
            json!({ "turn": 1, "status": "error", "final_text": "local transient failure" }),
        ));
    });
    let cancel = ctx.cancel.clone();
    let task = tokio::spawn(async move { ctx.run().await });
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if actor_get(&st, "solo")
            .unwrap()
            .and_then(|r| r.meta.get("last_turn_error").cloned())
            .is_some()
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    cancel.cancel();
    let _ = task.await;

    let worker_errs: Vec<_> = st
        .events_since(baseline_seq, Some(100))
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "worker.error")
        .collect();
    assert!(
        worker_errs.is_empty(),
        "no worker.error escalation should emit when target is None: {worker_errs:?}"
    );
}

#[tokio::test] // allow_core_test
async fn reviewer_mid_turn_crash_replays_uncommitted_wake_and_reviews_tasks() {
    use common::AsyncModel;
    use impromptu_core::Output;
    use impromptu_store::{CommitOp, Handle, RpcStoreOpener, StoreOpener, StoreTarget};
    use impromptu_swarm::edges::EDGE_KIND_APPROVES;
    use impromptu_swarm::{watcher_cursor_get, watcher_cursor_set};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("rev_crash.db");
    let cfg = dir.path().join("c.toml");
    std::fs::write(&cfg, format!("[store]\npath = \"{}\"\npoll_ms = 20\n", db.display())).unwrap();

    let st = RpcStoreOpener::default().open(&StoreTarget::Sqlite(db.clone())).unwrap();
    let lead = Caller::new("lead");
    let w1 = Caller::new("w1");
    let w2 = Caller::new("w2");
    st.commit_as(
        &lead,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("task-r1".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                owner: "agent:lead".into(),
                body: json!({"title": "First fix", "status": "in_review", "dispatched_worker": "w1"}),
            },
            CommitOp::PutNode {
                id: Some("task-r2".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                owner: "agent:lead".into(),
                body: json!({"title": "Second fix", "status": "in_review", "dispatched_worker": "w2"}),
            },
        ],
    )
    .unwrap();
    let baseline = st.head_seq().unwrap();
    watcher_cursor_set(&st, "reviewer", baseline).unwrap();

    // Worker 1 notifies `role:reviewer` before reviewer #1 starts.
    let msg1 = st
        .emit_event(&w1, "message", "role:reviewer", Some(json!({"body": "review task-r1"})))
        .unwrap();

    // Reviewer #1 wakes on `msg1` and blocks mid-turn.
    let entered = Arc::new(tokio::sync::Notify::new());
    let entered_m = Arc::clone(&entered);
    let mut ctx1 = Context::with_model(Arc::new(AsyncModel(move |_| {
        let entered_m = Arc::clone(&entered_m);
        async move {
            entered_m.notify_waiters();
            entered_m.notify_one();
            tokio::time::sleep(Duration::from_secs(30)).await;
            reply_text("unreachable")
        }
    })));
    Turn::default().register(&mut ctx1);
    let watch_targets = vec!["role:reviewer".to_string()];
    let wr1 = wire_store_agent_lifecycle(
        &mut ctx1,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("reviewer"),
            role: Some("reviewer"),
            watch_targets: &watch_targets,
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(wr1.watcher_bg);
    let cancel1 = ctx1.cancel.clone();
    let run1 = tokio::spawn(async move { ctx1.run().await });

    tokio::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .expect("reviewer #1 should wake on msg1");

    // While reviewer #1 is mid-turn, worker 2 sends a second `role:reviewer` message and 80
    // unrelated events land (exceeding `flush_cursor_on_shutdown`'s 64-event quiet threshold).
    let msg2 = st
        .emit_event(&w2, "message", "role:reviewer", Some(json!({"body": "review task-r2"})))
        .unwrap();
    for i in 0..80 {
        st.emit_event(&lead, "message", "agent:other", Some(json!({"i": i}))).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        watcher_cursor_get(&st, "reviewer").unwrap(),
        Some(baseline),
        "cursor must not advance pre-turn or mid-turn (msg1={}, msg2={})",
        msg1.seq,
        msg2.seq
    );

    // Simulate mid-turn kill/restart (cancellation -> preempted + force_stop + shutdown flush).
    cancel1.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(10), run1).await.expect("run1 exit");
    assert_eq!(
        watcher_cursor_get(&st, "reviewer").unwrap(),
        Some(baseline),
        "cursor must remain at baseline after mid-turn cancellation and shutdown flush"
    );

    // Reviewer #2 restarts from the same SQLite DB and must automatically replay both `msg1` and
    // `msg2`, recording `task_review` approvals for both tasks without manual nudging.
    let model2 = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc(
            "rev1",
            "task_review",
            json!({"task_id": "task-r1", "verdict": "approve", "comment": "lgtm r1"}),
        )]),
        reply_text("approved task-r1"),
        reply_calls(vec![tc(
            "rev2",
            "task_review",
            json!({"task_id": "task-r2", "verdict": "approve", "comment": "lgtm r2"}),
        )]),
        reply_text("approved task-r2"),
    ]));
    let mut ctx2 = Context::with_model(model2);
    Turn::default().register(&mut ctx2);
    wire_store_agent_lifecycle(
        &mut ctx2,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("reviewer"),
            role: Some("reviewer"),
            watch_targets: &watch_targets,
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    for tf in impromptu_tasks::build_task_tools(&impromptu_tasks::TaskStoreSlot::with_store(
        Arc::new(st.clone()),
        Caller::new("agent:reviewer"),
        impromptu_tasks::TasksConfig::default(),
    )) {
        ctx2.func(tf);
    }
    let done_count = Arc::new(AtomicUsize::new(0));
    let both_done = Arc::new(tokio::sync::Notify::new());
    let (dc, bd) = (Arc::clone(&done_count), Arc::clone(&both_done));
    ctx2.on("test-done-2", ["turn.done"], move |_, _| {
        if dc.fetch_add(1, Ordering::SeqCst) + 1 >= 2 {
            bd.notify_one();
        }
        async { Ok(Output::default()) }
    });
    ctx2.source(move |sink, stop| {
        let both_done = Arc::clone(&both_done);
        async move {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = both_done.notified() => {}
            }
            sink.push(Event::new("shutdown", json!({"force": false})));
        }
    });
    tokio::time::timeout(Duration::from_secs(10), ctx2.run())
        .await
        .expect("reviewer #2 should finish both replayed turns")
        .unwrap();

    for tid in ["task-r1", "task-r2"] {
        let dst = Handle::Node(tid.into()).as_str();
        let edges = st.edge_list_kind(Some("agent:reviewer"), Some(&dst), Some(EDGE_KIND_APPROVES)).unwrap();
        assert_eq!(edges.len(), 1, "expected approves edge for {tid}, got {edges:?}");
    }
    let after_seq = watcher_cursor_get(&st, "reviewer").unwrap().unwrap_or(0);
    assert!(
        after_seq >= msg2.seq,
        "cursor must advance past msg2 ({}) after clean turn.done, got {after_seq}",
        msg2.seq
    );

    // Reviewer #3 restarts after completion: must neither replay completed turns nor re-trigger
    // `in_review` reconciliation for tasks it already approved (even past the 1s startup delay).
    let hits3 = Arc::new(AtomicUsize::new(0));
    let hits3_m = Arc::clone(&hits3);
    let mut ctx3 = Context::with_model(Arc::new(AsyncModel(move |_| {
        hits3_m.fetch_add(1, Ordering::SeqCst);
        async { reply_text("unexpected") }
    })));
    Turn::default().register(&mut ctx3);
    wire_store_agent_lifecycle(
        &mut ctx3,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("reviewer"),
            role: Some("reviewer"),
            watch_targets: &watch_targets,
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    ctx3.source(|sink, stop| async move {
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_millis(1_300)) => {}
        }
        sink.push(Event::new("shutdown", json!({"force": false})));
    });
    tokio::time::timeout(Duration::from_secs(10), ctx3.run())
        .await
        .expect("reviewer #3 exit")
        .unwrap();
    assert_eq!(
        hits3.load(Ordering::SeqCst),
        0,
        "completed turns and already-approved tasks must not re-wake reviewer #3"
    );
}

#[tokio::test] // allow_core_test
async fn reviewer_restart_reconciles_orphaned_in_review_tasks_past_persisted_cursor() {
    use impromptu_core::Output;
    use impromptu_store::{CommitOp, Handle, RpcStoreOpener, StoreOpener, StoreTarget};
    use impromptu_swarm::edges::{EDGE_KIND_APPROVES, EDGE_KIND_REVIEW_BY};
    use impromptu_swarm::{
        watcher_cursor_set, IN_REVIEW_RECONCILE_PREFIX, IN_REVIEW_RECONCILE_SOURCE,
    };
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("rev_reconcile.db");
    let cfg = dir.path().join("c.toml");
    std::fs::write(&cfg, format!("[store]\npath = \"{}\"\npoll_ms = 20\n", db.display())).unwrap();

    let st = RpcStoreOpener::default().open(&StoreTarget::Sqlite(db)).unwrap();
    let lead = Caller::new("lead");
    st.commit_as(
        &lead,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("task-orphan-a".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                owner: "agent:lead".into(),
                body: json!({"title": "Unassigned orphan", "status": "in_review", "dispatched_worker": "w1"}),
            },
            CommitOp::PutNode {
                id: Some("task-orphan-b".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                owner: "agent:lead".into(),
                body: json!({"title": "Assigned orphan", "status": "in_review", "dispatched_worker": "w2"}),
            },
            CommitOp::PutEdge {
                actor: "agent:lead".into(),
                src: "task-orphan-b".into(),
                dst: Handle::Agent("reviewer".into()),
                kind: Some(EDGE_KIND_REVIEW_BY.into()),
            },
            CommitOp::PutNode {
                id: Some("task-already-ok".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                owner: "agent:lead".into(),
                body: json!({"title": "Already approved", "status": "in_review"}),
            },
            CommitOp::PutNode {
                id: Some("task-other-rev".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                owner: "agent:lead".into(),
                body: json!({"title": "For reviewer2", "status": "in_review"}),
            },
            CommitOp::PutEdge {
                actor: "agent:lead".into(),
                src: "task-other-rev".into(),
                dst: Handle::Agent("reviewer2".into()),
                kind: Some(EDGE_KIND_REVIEW_BY.into()),
            },
            CommitOp::PutNode {
                id: Some("task-done".into()),
                tags: vec!["task".into(), "status:done".into()],
                owner: "agent:lead".into(),
                body: json!({"title": "Done", "status": "done"}),
            },
        ],
    )
    .unwrap();
    st.commit_as(
        &Caller::new("reviewer"),
        &[],
        &[CommitOp::PutEdge {
            actor: "agent:reviewer".into(),
            src: "agent:reviewer".into(),
            dst: Handle::Node("task-already-ok".into()),
            kind: Some(EDGE_KIND_APPROVES.into()),
        }],
    )
    .unwrap();
    st.emit_event(&Caller::new("w1"), "message", "role:reviewer", Some(json!({"body": "old wake"})))
        .unwrap();
    // Simulate a pre-fix persisted cursor already advanced past all wake and `in_review` events.
    watcher_cursor_set(&st, "reviewer", st.head_seq().unwrap()).unwrap();

    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![
            tc("ra", "task_review", json!({"task_id": "task-orphan-a", "verdict": "approve"})),
            tc("rb", "task_review", json!({"task_id": "task-orphan-b", "verdict": "approve"})),
        ]),
        reply_text("reviewed both"),
    ]));
    let mut ctx = Context::with_model(model);
    Turn::default().register(&mut ctx);
    let watch_targets = vec!["role:reviewer".to_string()];
    wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("reviewer"),
            role: Some("reviewer"),
            watch_targets: &watch_targets,
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    for tf in impromptu_tasks::build_task_tools(&impromptu_tasks::TaskStoreSlot::with_store(
        Arc::new(st.clone()),
        Caller::new("agent:reviewer"),
        impromptu_tasks::TasksConfig::default(),
    )) {
        ctx.func(tf);
    }

    let seen_start = Arc::new(std::sync::Mutex::new(None::<(String, String)>));
    let ss = Arc::clone(&seen_start);
    ctx.on("capture-start", ["turn.start"], move |inp, _| {
        let src = inp.event.payload["source"].as_str().unwrap_or("").to_string();
        let text = inp.event.payload["user_input"].as_str().unwrap_or("").to_string();
        *ss.lock().unwrap() = Some((src, text));
        async { Ok(Output::default()) }
    });
    let done = Arc::new(tokio::sync::Notify::new());
    let done_h = Arc::clone(&done);
    ctx.on("capture-done", ["turn.done"], move |_, _| {
        done_h.notify_one();
        async { Ok(Output::default()) }
    });
    ctx.source(move |sink, stop| {
        let done = Arc::clone(&done);
        async move {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = done.notified() => {}
            }
            sink.push(Event::new("shutdown", json!({"force": false})));
        }
    });

    tokio::time::timeout(Duration::from_secs(10), ctx.run())
        .await
        .expect("restarted reviewer should reconcile orphaned in_review tasks")
        .unwrap();

    let (src, text) = seen_start.lock().unwrap().clone().expect("turn.start captured");
    assert_eq!(src, IN_REVIEW_RECONCILE_SOURCE);
    assert!(text.starts_with(IN_REVIEW_RECONCILE_PREFIX), "got: {text}");
    assert!(text.contains("task-orphan-a") && text.contains("task-orphan-b"), "got: {text}");
    assert!(!text.contains("task-already-ok"), "must skip already-approved: {text}");
    assert!(!text.contains("task-other-rev"), "must skip other reviewer's task: {text}");
    assert!(!text.contains("task-done"), "must skip done task: {text}");

    for tid in ["task-orphan-a", "task-orphan-b"] {
        let dst = Handle::Node(tid.into()).as_str();
        assert_eq!(
            st.edge_list_kind(Some("agent:reviewer"), Some(&dst), Some(EDGE_KIND_APPROVES))
                .unwrap()
                .len(),
            1,
            "expected approval edge on {tid}"
        );
    }
}

#[test]
fn in_review_reconciler_filters_verdicts_self_ownership_and_enforces_cooldown() {
    use impromptu_store::{CommitOp, Handle};
    use impromptu_swarm::edges::{
        EDGE_KIND_APPROVES, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_REQUESTS_CHANGES, EDGE_KIND_REVIEW_BY,
        EDGE_KIND_WORKING_ON,
    };
    use impromptu_swarm::{
        load_pending_in_review_cards, InReviewReconcileConfig, InReviewReconciler,
        IN_REVIEW_RECONCILE_SOURCE,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    let st = impromptu_store::in_memory_store();
    let lead = Caller::new("lead");
    let put_task = |id: &str, tags: &[&str], owner: &str, body: serde_json::Value| {
        let caller = Caller::new(owner.strip_prefix("agent:").unwrap_or("lead"));
        st.commit_as(
            &caller,
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: tags.iter().map(|s| (*s).to_string()).collect(),
                owner: owner.into(),
                body,
            }],
        )
        .unwrap();
    };
    let put_edge = |src: &str, dst: Handle, kind: &str| {
        let who = src.strip_prefix("agent:").unwrap_or("lead");
        let caller = Caller::new(who);
        st.commit_as(
            &caller,
            &[],
            &[CommitOp::PutEdge {
                actor: format!("agent:{who}"),
                src: src.into(),
                dst,
                kind: Some(kind.into()),
            }],
        )
        .unwrap();
    };

    // Eligible for `rev1` (role:reviewer):
    put_task("t-unassigned", &["task", "status:in_review"], "agent:lead", json!({"title": "U", "status": "in_review"}));
    put_task("t-assigned", &["task", "status:in_review"], "agent:lead", json!({"title": "A", "status": "in_review"}));
    put_edge("t-assigned", Handle::Agent("rev1".into()), EDGE_KIND_REVIEW_BY);
    put_task("t-role", &["task", "status:in_review"], "agent:lead", json!({"title": "R", "status": "in_review"}));
    put_edge("t-role", Handle::Role("reviewer".into()), EDGE_KIND_REVIEW_BY);
    put_task("t-quorum-2", &["task", "status:in_review"], "agent:lead", json!({"title": "Q2", "status": "in_review", "required_approvals": 2}));
    put_edge("agent:rev2", Handle::Node("t-quorum-2".into()), EDGE_KIND_APPROVES);

    // Excluded for `rev1`:
    put_task("t-other", &["task", "status:in_review"], "agent:lead", json!({"status": "in_review"}));
    put_edge("t-other", Handle::Agent("rev2".into()), EDGE_KIND_REVIEW_BY);
    put_task("t-approved-self", &["task", "status:in_review"], "agent:lead", json!({"status": "in_review"}));
    put_edge("agent:rev1", Handle::Node("t-approved-self".into()), EDGE_KIND_APPROVES);
    put_task("t-quorum-met", &["task", "status:in_review"], "agent:lead", json!({"status": "in_review", "required_approvals": 1}));
    put_edge("agent:rev2", Handle::Node("t-quorum-met".into()), EDGE_KIND_APPROVES);
    put_task("t-changes", &["task", "status:in_review"], "agent:lead", json!({"status": "in_review"}));
    put_edge("agent:rev1", Handle::Node("t-changes".into()), EDGE_KIND_REQUESTS_CHANGES);
    put_task("t-zero-req", &["task", "status:in_review"], "agent:lead", json!({"status": "in_review", "required_approvals": 0}));
    put_task("t-parked-reason", &["task", "status:in_review"], "agent:lead", json!({"status": "in_review", "parked_reason": "hold"}));
    put_task("t-parked-tag", &["task", "status:in_review", impromptu_swarm::task_dispatch::TAG_PARKED], "agent:lead", json!({"status": "in_review"}));
    put_task("t-circuit", &["task", "status:in_review", impromptu_swarm::task_dispatch::TAG_CIRCUIT_OPEN], "agent:lead", json!({"status": "in_review"}));
    put_task("t-dual", &["task", "status:in_review", "status:done"], "agent:lead", json!({"status": "in_review"}));
    put_task("t-body-approved", &["task", "status:in_review"], "agent:lead", json!({"status": "approved"}));
    put_task("t-moved-approved", &["task", "status:approved"], "agent:lead", json!({"status": "approved"}));
    put_task("t-own-node", &["task", "status:in_review"], "agent:rev1", json!({"status": "in_review"}));
    put_task("t-own-creator", &["task", "status:in_review"], "agent:lead", json!({"status": "in_review", "created_by": "rev1"}));
    put_task("t-own-worker", &["task", "status:in_review"], "agent:lead", json!({"status": "in_review", "dispatched_worker": "rev1"}));
    put_task("t-own-assigned", &["task", "status:in_review"], "agent:lead", json!({"status": "in_review"}));
    put_edge("t-own-assigned", Handle::Agent("rev1".into()), EDGE_KIND_ASSIGNED_TO);
    put_task("t-own-working", &["task", "status:in_review"], "agent:lead", json!({"status": "in_review"}));
    put_edge("agent:rev1", Handle::Node("t-own-working".into()), EDGE_KIND_WORKING_ON);

    let mut ids: Vec<String> = load_pending_in_review_cards(&st, "rev1", true)
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    ids.sort();
    assert_eq!(ids, vec!["t-assigned", "t-quorum-2", "t-role", "t-unassigned"]);

    // Non-reviewer role sees only tasks explicitly assigned via `review_by`.
    let non_role: Vec<String> = load_pending_in_review_cards(&st, "rev1", false)
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(non_role, vec!["t-assigned"]);

    // Once `t-changes` is updated at a strictly later timestamp (worker re-submitted for round 2),
    // `rev1` is eligible to re-review it.
    std::thread::sleep(Duration::from_millis(5));
    put_task("t-changes", &["task", "status:in_review"], "agent:lead", json!({"status": "in_review", "round": 2}));
    assert!(
        load_pending_in_review_cards(&st, "rev1", true)
            .unwrap()
            .iter()
            .any(|c| c.id == "t-changes"),
        "updated task after requests_changes must be eligible for re-review"
    );

    // Busy predicate skips without burning cooldown; cooldown bounds repeat wakes per task.
    let busy = Arc::new(AtomicBool::new(true));
    let busy_p = Arc::clone(&busy);
    let mut rec = InReviewReconciler::new(
        st.clone(),
        "rev1",
        true,
        InReviewReconcileConfig {
            startup_delay: Duration::ZERO,
            poll_interval: Duration::from_secs(60),
            cooldown: Duration::from_secs(300),
        },
    )
    .with_busy_predicate(move || busy_p.load(Ordering::Acquire));

    let t0 = Instant::now();
    assert!(rec.reconcile_once(t0).unwrap().is_none(), "busy reviewer must be skipped");
    busy.store(false, Ordering::Release);

    let ev1 = rec.reconcile_once(t0).unwrap().expect("initial consolidated wake");
    assert_eq!(ev1.kind, "external");
    assert_eq!(ev1.payload["source"], IN_REVIEW_RECONCILE_SOURCE);
    assert_eq!(ev1.payload["turn"], json!(true));
    assert_eq!(ev1.payload["task_ids"].as_array().unwrap().len(), 5);

    // Inside cooldown: suppressed (no tight wake loop).
    assert!(rec.reconcile_once(t0 + Duration::from_secs(10)).unwrap().is_none());

    // A brand-new `in_review` task wakes immediately while existing ones stay in cooldown.
    put_task("t-fresh", &["task", "status:in_review"], "agent:lead", json!({"status": "in_review"}));
    let ev2 = rec.reconcile_once(t0 + Duration::from_secs(20)).unwrap().expect("fresh task wake");
    assert_eq!(ev2.payload["task_ids"], json!(["t-fresh"]));

    // Leaving `in_review` and re-entering resets that task's cooldown.
    put_task("t-fresh", &["task", "status:in_progress"], "agent:lead", json!({"status": "in_progress"}));
    assert!(rec.reconcile_once(t0 + Duration::from_secs(30)).unwrap().is_none());
    put_task("t-fresh", &["task", "status:in_review"], "agent:lead", json!({"status": "in_review"}));
    let ev3 = rec.reconcile_once(t0 + Duration::from_secs(40)).unwrap().expect("re-entered wake");
    assert_eq!(ev3.payload["task_ids"], json!(["t-fresh"]));

    // After 300s cooldown elapses, the original 5 still-pending tasks are surfaced again (while
    // `t-fresh`, nudged at t0+40s, remains inside cooldown).
    let ev4 = rec.reconcile_once(t0 + Duration::from_secs(300)).unwrap().expect("post-cooldown wake");
    let ev4_ids = ev4.payload["task_ids"].as_array().unwrap();
    assert_eq!(ev4_ids.len(), 5);
    assert!(!ev4_ids.contains(&json!("t-fresh")));

    // Batch cap (16): the 17th task is not put into cooldown before being surfaced.
    let st_cap = impromptu_store::in_memory_store();
    for i in 0..17 {
        st_cap
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutNode {
                    id: Some(format!("cap-{i:02}")),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: "agent:lead".into(),
                    body: json!({"status": "in_review"}),
                }],
            )
            .unwrap();
    }
    let mut rec_cap = InReviewReconciler::new(st_cap, "rev1", true, InReviewReconcileConfig::default());
    let b1 = rec_cap.reconcile_once(t0).unwrap().unwrap();
    assert_eq!(b1.payload["task_ids"].as_array().unwrap().len(), 16);
    let b2 = rec_cap.reconcile_once(t0 + Duration::from_secs(1)).unwrap().unwrap();
    assert_eq!(b2.payload["task_ids"].as_array().unwrap().len(), 1);
    assert!(rec_cap.reconcile_once(t0 + Duration::from_secs(2)).unwrap().is_none());
}

#[tokio::test] // allow_core_test
async fn deferred_cursor_covers_chat_graceful_shutdown_lead_steer_order_and_quiet_gap() {
    use common::AsyncModel;
    use impromptu_core::Output;
    use impromptu_store::{CommitOp, RpcStoreOpener, StoreOpener, StoreTarget};
    use impromptu_swarm::{
        watcher_cursor_get, watcher_cursor_set, ActorBridge, ActorBridgeConfig, AgentStartArgs,
        Spawn, SpawnConfig,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("cursor_ec4.db");
    let cfg = dir.path().join("c.toml");
    std::fs::write(&cfg, format!("[store]\npath = \"{}\"\npoll_ms = 20\n", db.display())).unwrap();

    let st = RpcStoreOpener::default().open(&StoreTarget::Sqlite(db)).unwrap();
    let human = impromptu_store::human_caller();
    // Seed an `in_review` task so we also verify `chat` is NOT woken by reviewer reconciliation.
    st.commit_as(
        &Caller::new("lead"),
        &[],
        &[CommitOp::PutNode {
            id: Some("task-not-for-chat".into()),
            tags: vec!["task".into(), "status:in_review".into()],
            owner: "agent:lead".into(),
            body: json!({"status": "in_review"}),
        }],
    )
    .unwrap();

    // 1. `chat` interrupted mid-turn by a graceful priority-1 `shutdown` (`force: false`), which
    //    emits `turn.done` with `status = "completed"` while `shutting_down = true`.
    let chat_base = st.head_seq().unwrap();
    watcher_cursor_set(&st, "chat", chat_base).unwrap();
    let chat_msg = st
        .emit_event(&human, "message", "role:chat", Some(json!({"body": "hello chat"})))
        .unwrap();

    let chat_model1 = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("c1", "agent_list", json!({}))]),
        reply_text("should not run after priority-1 shutdown"),
    ]));
    let mut chat1 = Context::with_model(chat_model1);
    Turn::default().register(&mut chat1);
    let chat_wt = vec!["role:chat".to_string()];
    wire_store_agent_lifecycle(
        &mut chat1,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("chat"),
            role: Some("chat"),
            watch_targets: &chat_wt,
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let in_tool = Arc::new(tokio::sync::Notify::new());
    let in_tool_h = Arc::clone(&in_tool);
    chat1.on("trigger-graceful-stop", ["tool.call"], move |_, _| {
        in_tool_h.notify_one();
        async {
            tokio::time::sleep(Duration::from_millis(80)).await;
            Ok(Output::default())
        }
    });
    chat1.source(move |sink, stop| {
        let in_tool = Arc::clone(&in_tool);
        async move {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = in_tool.notified() => {}
            }
            sink.push(Event::new("shutdown", json!({"force": false})).with_priority(1));
        }
    });
    tokio::time::timeout(Duration::from_secs(10), chat1.run())
        .await
        .expect("chat1 graceful stop")
        .unwrap();
    assert_eq!(
        watcher_cursor_get(&st, "chat").unwrap(),
        Some(chat_base),
        "graceful mid-turn shutdown must not commit chat's cursor"
    );

    // Restart `chat`: replays `chat_msg`, completes cleanly, commits cursor, and also flushes a
    // subsequent 80-event quiet gap on clean idle shutdown.
    let chat_hits2 = Arc::new(AtomicUsize::new(0));
    let ch2 = Arc::clone(&chat_hits2);
    let mut chat2 = Context::with_model(Arc::new(AsyncModel(move |_| {
        ch2.fetch_add(1, Ordering::SeqCst);
        async { reply_text("hi!") }
    })));
    Turn::default().register(&mut chat2);
    wire_store_agent_lifecycle(
        &mut chat2,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("chat"),
            role: Some("chat"),
            watch_targets: &chat_wt,
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let chat2_done = Arc::new(tokio::sync::Notify::new());
    let c2d = Arc::clone(&chat2_done);
    chat2.on("chat2-done", ["turn.done"], move |_, _| {
        c2d.notify_one();
        async { Ok(Output::default()) }
    });
    let st_quiet = st.clone();
    let quiet_head = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let qh = Arc::clone(&quiet_head);
    chat2.source(move |sink, stop| {
        let chat2_done = Arc::clone(&chat2_done);
        let st_quiet = st_quiet.clone();
        let qh = Arc::clone(&qh);
        async move {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = chat2_done.notified() => {}
            }
            for i in 0..80 {
                st_quiet
                    .emit_event(&Caller::new("w1"), "message", "agent:other", Some(json!({"i": i})))
                    .unwrap();
            }
            qh.store(st_quiet.head_seq().unwrap(), Ordering::Release);
            tokio::time::sleep(Duration::from_millis(1_150)).await;
            sink.push(Event::new("shutdown", json!({"force": false})));
        }
    });
    tokio::time::timeout(Duration::from_secs(10), chat2.run())
        .await
        .expect("chat2 exit")
        .unwrap();
    assert_eq!(chat_hits2.load(Ordering::SeqCst), 1, "chat must replay once and ignore in_review");
    let chat_after = watcher_cursor_get(&st, "chat").unwrap().unwrap_or(0);
    assert!(chat_after >= chat_msg.seq);
    assert!(
        chat_after >= quiet_head.load(Ordering::Acquire),
        "idle clean shutdown should still flush quiet-gap cursor (got {chat_after}, head {})",
        quiet_head.load(Ordering::Acquire)
    );

    // 2. `lead`: `m1` and `m2` arrive in the same batch; `m3` arrives mid-turn during `m1` as a
    //    priority-1 `steer` preview. Completing `m1` (with `m3` consumed) must stop the persisted
    //    cursor at `m2.seq - 1` so queued `m2` is never skipped; completing `m2` advances >= `m3`.
    let lead_base = st.head_seq().unwrap();
    watcher_cursor_set(&st, "lead", lead_base).unwrap();
    let m1 = st.emit_event(&human, "message", "role:lead", Some(json!({"body": "m1"}))).unwrap();
    let m2 = st.emit_event(&human, "message", "role:lead", Some(json!({"body": "m2"}))).unwrap();

    let call_idx = Arc::new(AtomicUsize::new(0));
    let ci = Arc::clone(&call_idx);
    let m3_seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let m3_s = Arc::clone(&m3_seq);
    let st_lead = st.clone();
    let human_l = human.clone();
    let cursor_after_t1 = Arc::new(std::sync::Mutex::new(None::<Option<u64>>));
    let cat1 = Arc::clone(&cursor_after_t1);
    let mut lead_ctx = Context::with_model(Arc::new(AsyncModel(move |_| {
        let idx = ci.fetch_add(1, Ordering::SeqCst);
        let st_lead = st_lead.clone();
        let human_l = human_l.clone();
        let m3_s = Arc::clone(&m3_s);
        let cat1 = Arc::clone(&cat1);
        async move {
            match idx {
                0 => {
                    // Emit `m3` mid-turn and pause so `StoreWatcher` pushes it as a `steer` preview
                    // before `tool.exec` finishes and the next `model.call` runs.
                    let m3 = st_lead
                        .emit_event(&human_l, "message", "role:lead", Some(json!({"body": "m3"})))
                        .unwrap();
                    m3_s.store(m3.seq, Ordering::Release);
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    reply_calls(vec![tc("l1", "agent_list", json!({}))])
                }
                1 => reply_text("done m1+m3"),
                _ => {
                    *cat1.lock().unwrap() = Some(watcher_cursor_get(&st_lead, "lead").unwrap());
                    reply_text("done m2")
                }
            }
        }
    })));
    Turn::default().register(&mut lead_ctx);
    let lead_wt = vec!["role:lead".to_string()];
    wire_store_agent_lifecycle(
        &mut lead_ctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("lead"),
            role: Some("lead"),
            watch_targets: &lead_wt,
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let steer_seen = Arc::new(AtomicUsize::new(0));
    let ss = Arc::clone(&steer_seen);
    lead_ctx.on("count-steer", ["steer"], move |_, _| {
        ss.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });
    let lead_turns = Arc::new(AtomicUsize::new(0));
    let lead_done = Arc::new(tokio::sync::Notify::new());
    let (lt, ld) = (Arc::clone(&lead_turns), Arc::clone(&lead_done));
    lead_ctx.on("lead-done", ["turn.done"], move |_, _| {
        if lt.fetch_add(1, Ordering::SeqCst) + 1 >= 2 {
            ld.notify_one();
        }
        async { Ok(Output::default()) }
    });
    lead_ctx.source(move |sink, stop| {
        let lead_done = Arc::clone(&lead_done);
        async move {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = lead_done.notified() => {}
            }
            sink.push(Event::new("shutdown", json!({"force": false})));
        }
    });
    tokio::time::timeout(Duration::from_secs(10), lead_ctx.run())
        .await
        .expect("lead exit")
        .unwrap();
    assert_eq!(steer_seen.load(Ordering::SeqCst), 1, "m3 should be delivered as mid-turn steer");
    assert_eq!(
        *cursor_after_t1.lock().unwrap(),
        Some(Some(m2.seq - 1)),
        "after turn 1 (m1={}, m3={}), cursor must stop before queued m2={}",
        m1.seq,
        m3_seq.load(Ordering::Acquire),
        m2.seq
    );
    let lead_after = watcher_cursor_get(&st, "lead").unwrap().unwrap_or(0);
    assert!(
        lead_after >= m3_seq.load(Ordering::Acquire),
        "after turn 2 completes, cursor ({lead_after}) must advance past m3 ({})",
        m3_seq.load(Ordering::Acquire)
    );

    // 3. Respawning an existing actor that has a `watcher_cursors` row and no legacy `meta.last_seq`
    //    must preserve its cursor instead of jumping `meta.last_seq` to `head_seq()`.
    let mem = impromptu_store::in_memory_store();
    actor_upsert(
        &mem,
        &human,
        ActorUpsertReq {
            id: Some("rev-legacy".into()),
            handles: vec!["agent:rev-legacy".into(), "role:reviewer".into()],
            meta: Some(json!({})),
            ..Default::default()
        },
    )
    .unwrap();
    watcher_cursor_set(&mem, "rev-legacy", 1).unwrap();
    for i in 0..5 {
        mem.emit_event(&human, "message", "role:reviewer", Some(json!({"i": i}))).unwrap();
    }
    let mut parent = Context::with_model(Arc::new(MockModel::static_reply("ok")));
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: impromptu_swarm::INPROC_SCHEME.into(),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    parent.install(&spawn).unwrap();
    parent.install(&ActorBridge::new(ActorBridgeConfig::new(mem.clone(), sh.clone()))).unwrap();
    let started = sh
        .tool_start_with_ctx(
            AgentStartArgs {
                principal: "rev-legacy".into(),
                role: Some("reviewer".into()),
                ..Default::default()
            },
            Some(&parent),
        )
        .await;
    assert!(started.is_ok(), "tool_start_with_ctx should succeed: {started:?}");
    let rev_row = actor_get(&mem, "rev-legacy").unwrap().expect("rev-legacy actor row");
    assert_eq!(
        rev_row.meta.get("last_seq").and_then(|v| v.as_u64()),
        Some(1),
        "respawning an existing actor without meta.last_seq must seed from watcher_cursors, not head_seq"
    );
    assert_eq!(
        watcher_cursor_get(&mem, "rev-legacy").unwrap(),
        Some(1),
        "respawning an existing actor without meta.last_seq must not jump past watcher_cursors"
    );
    sh.shutdown_all().await;
}

#[tokio::test]
async fn interrupted_wake_preserves_consumed_seq_and_bounds_crash_loop() {
    use common::AsyncModel;
    use impromptu_core::Output;
    use impromptu_store::{RpcStoreOpener, StoreOpener, StoreTarget};
    use impromptu_swarm::{
        actor_get, watcher_cursor_get, watcher_cursor_set, EVENT_WAKE_RETRY_EXHAUSTED,
        MAX_WAKE_CRASH_ATTEMPTS, META_CONSUMED_WAKE_SEQ,
    };
    use serde_json::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("wake_crash_bound.db");
    let cfg = dir.path().join("c.toml");
    std::fs::write(&cfg, format!("[store]\npath = \"{}\"\npoll_ms = 20\n", db.display())).unwrap();

    let st = RpcStoreOpener::default().open(&StoreTarget::Sqlite(db)).unwrap();
    let human = impromptu_store::human_caller();
    let base = st.head_seq().unwrap();
    watcher_cursor_set(&st, "lead", base).unwrap();
    let poison = st
        .emit_event(&human, "message", "role:lead", Some(json!({ "body": "POISON_WAKE" })))
        .unwrap();
    let wt = vec!["role:lead".to_string()];

    // 1. Graceful mid-turn shutdown must NOT advance `consumed_wake_seq` and must refund the
    //    crash-attempt counter so repeated clean restarts never drop a wake.
    let graceful_model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("c1", "agent_list", json!({}))]),
        reply_text("unreachable"),
    ]));
    let mut gctx = Context::with_model(graceful_model);
    Turn::default().register(&mut gctx);
    wire_store_agent_lifecycle(
        &mut gctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("lead"),
            role: Some("lead"),
            watch_targets: &wt,
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let in_tool = Arc::new(tokio::sync::Notify::new());
    let in_tool_h = Arc::clone(&in_tool);
    gctx.on("graceful-stop", ["tool.call"], move |_, _| {
        in_tool_h.notify_one();
        async {
            tokio::time::sleep(Duration::from_millis(80)).await;
            Ok(Output::default())
        }
    });
    gctx.source(move |sink, stop| {
        let in_tool = Arc::clone(&in_tool);
        async move {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = in_tool.notified() => {}
            }
            sink.push(Event::new("shutdown", json!({ "force": false })).with_priority(1));
        }
    });
    tokio::time::timeout(Duration::from_secs(10), gctx.run()).await.unwrap().unwrap();
    assert_eq!(watcher_cursor_get(&st, "lead").unwrap(), Some(base));
    let consumed_after_graceful = actor_get(&st, "lead")
        .unwrap()
        .unwrap()
        .meta
        .get(META_CONSUMED_WAKE_SEQ)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    assert!(
        consumed_after_graceful < poison.seq,
        "graceful shutdown must not mark interrupted wake consumed ({consumed_after_graceful} vs {})",
        poison.seq
    );

    // 2. Hard crashes (aborting `ctx.run()` mid-model-call with no `turn.done`/`app.shutdown`)
    //    replay up to `MAX_WAKE_CRASH_ATTEMPTS` times and preserve `consumed_wake_seq < poison.seq`
    //    across `register_agent_spec`.
    for attempt in 1..=MAX_WAKE_CRASH_ATTEMPTS {
        let entered = Arc::new(tokio::sync::Notify::new());
        let entered_m = Arc::clone(&entered);
        let mut cctx = Context::with_model(Arc::new(AsyncModel(move |_| {
            entered_m.notify_one();
            async {
                std::future::pending::<()>().await;
                reply_text("never")
            }
        })));
        Turn::default().register(&mut cctx);
        wire_store_agent_lifecycle(
            &mut cctx,
            StoreWiringOpts {
                cfg_path: Some(&cfg),
                principal: Some("lead"),
                role: Some("lead"),
                watch_targets: &wt,
                register_spec: Some(StoreAgentSpec::default()),
                ..Default::default()
            },
        )
        .unwrap();
        let consumed_on_boot = actor_get(&st, "lead")
            .unwrap()
            .unwrap()
            .meta
            .get(META_CONSUMED_WAKE_SEQ)
            .and_then(Value::as_u64)
            .unwrap_or(0);
        assert!(
            consumed_on_boot < poison.seq,
            "attempt {attempt}: register_agent_spec must keep uncommitted wake unconsumed"
        );
        let handle = tokio::spawn(async move { cctx.run().await });
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap_or_else(|_| panic!("attempt {attempt}: poison wake should replay"));
        handle.abort();
        let _ = handle.await;
        assert_eq!(watcher_cursor_get(&st, "lead").unwrap(), Some(base));
    }

    // 3. Attempt `MAX_WAKE_CRASH_ATTEMPTS + 1` skips `poison`, emits `wake.retry_exhausted`,
    //    advances `watcher_cursor`, and delivers a subsequent healthy wake normally.
    let healthy = st
        .emit_event(&human, "message", "role:lead", Some(json!({ "body": "HEALTHY_WAKE" })))
        .unwrap();
    let seen_poison = Arc::new(AtomicUsize::new(0));
    let seen_healthy = Arc::new(AtomicUsize::new(0));
    let sp = Arc::clone(&seen_poison);
    let sh_cnt = Arc::clone(&seen_healthy);
    let done = Arc::new(tokio::sync::Notify::new());
    let done_m = Arc::clone(&done);
    let mut rctx = Context::with_model(Arc::new(AsyncModel(move |msgs| {
        let blob = serde_json::to_string(&msgs).unwrap_or_default();
        if blob.contains("POISON_WAKE") {
            sp.fetch_add(1, Ordering::SeqCst);
        }
        if blob.contains("HEALTHY_WAKE") {
            sh_cnt.fetch_add(1, Ordering::SeqCst);
            done_m.notify_one();
        }
        async { reply_text("ok") }
    })));
    Turn::default().register(&mut rctx);
    wire_store_agent_lifecycle(
        &mut rctx,
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("lead"),
            role: Some("lead"),
            watch_targets: &wt,
            register_spec: Some(StoreAgentSpec::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let stop_r = Arc::new(tokio::sync::Notify::new());
    let stop_rs = Arc::clone(&stop_r);
    rctx.source(move |sink, stop| {
        let stop_rs = Arc::clone(&stop_rs);
        async move {
            tokio::select! {
                _ = stop.cancelled() => {}
                _ = stop_rs.notified() => sink.push(Event::new("shutdown", Value::Null)),
            }
        }
    });
    let runner = tokio::spawn(async move { rctx.run().await });
    tokio::time::timeout(Duration::from_secs(5), done.notified())
        .await
        .expect("healthy wake delivered after skipping poison wake");
    let dl = std::time::Instant::now() + Duration::from_secs(5);
    while watcher_cursor_get(&st, "lead").unwrap().unwrap_or(0) < healthy.seq {
        assert!(std::time::Instant::now() < dl, "cursor did not advance past healthy wake");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    stop_r.notify_one();
    tokio::time::timeout(Duration::from_secs(5), runner).await.unwrap().unwrap().unwrap();

    assert_eq!(seen_poison.load(Ordering::SeqCst), 0, "exhausted poison wake must be skipped");
    assert_eq!(seen_healthy.load(Ordering::SeqCst), 1);
    let exhausted = st
        .events_since(base, Some(200))
        .unwrap()
        .into_iter()
        .any(|e| e.kind == EVENT_WAKE_RETRY_EXHAUSTED && e.payload["seq"] == json!(poison.seq));
    assert!(exhausted, "expected {EVENT_WAKE_RETRY_EXHAUSTED} for seq={}", poison.seq);
}

// --- Relocated from plugins/store/tests/ (task-5120 Store domain-freedom) ---
mod relocated_store_domain {
    use super::*;
    use async_trait::async_trait;
    use common::{reply_calls as mr_calls, reply_text as mr_text, run_turn, tc, MockModel};
    use impromptu_core::{Context, Event, Output};
    use impromptu_turn::{ChunkSink, ContextTurnExt, Message, Model, ModelReply};
    use impromptu_store::{
        watch_since, Caller, CommitError, CommitOp, Handle, NodePutReq, Precondition, Store,
        StoreAdapter, StoreConfig, StoreRouter, StoreWatchFilter, StoreWatcher, StoreWatcherConfig,
    };
    use impromptu_swarm::{
        branch_lineage, configure_swarm_store, fork_conversation, fork_node, is_urgent_event,
        is_urgent_event_for, register_swarm_domain_tools, with_swarm_watch_defaults,
    };
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::sync::Notify;

    fn cal(s: &str) -> Caller { Caller::new(s) }
    fn node_req(id: Option<&str>, body: Value, expected_version: Option<u64>) -> NodePutReq {
        NodePutReq {
            id: id.map(str::to_string),
            body,
            expected_version,
            ..Default::default()
        }
    }
    fn scripted(s: Vec<Result<ModelReply, String>>) -> Arc<MockModel> {
        Arc::new(MockModel::scripted(s))
    }
    fn with_swarm_rules(store: Store) -> Store {
        configure_swarm_store(&store);
        store.install_hook_plugin(&impromptu_tasks::TaskDag::default()).unwrap();
        store
    }

#[test]
fn non_post_node_tags_classify_domain_entities() {
    use impromptu_swarm::{is_non_post_tag, NON_POST_NODE_TAGS};
    for k in ["agent", "model", "window", "health", "roadmap", "project"] {
        assert!(NON_POST_NODE_TAGS.contains(&k) && is_non_post_tag(k));
    }
    for k in ["post", "note", "task", "message", ""] {
        assert!(!is_non_post_tag(k));
    }
}
#[tokio::test]
async fn store_plugin_state_io_namespace_policy_and_symmetric_human_agent_actors() {
    use impromptu_core::{state_get, Context, Event, Func, Output, Plugin};
    use impromptu_store::{in_memory_store, is_human_principal, Caller, CommitError, Handle, DEFAULT_HUMAN_PRINCIPAL};
    use impromptu_swarm::{actor_get, actor_upsert, eval_actor_liveness, Actor, ActorUpsertReq};

    // Strict `Handle::Human(id)` grammar: bare `"human"` is rejected.
    assert_eq!(DEFAULT_HUMAN_PRINCIPAL, "human:owner");
    assert!(is_human_principal("human:owner"));
    assert!(is_human_principal("human:alice"));
    assert!(!is_human_principal("human"));
    assert!(!is_human_principal("human:"));
    assert!(!is_human_principal("agent:w1"));
    assert!(Handle::parse("human").is_err());
    assert_eq!(
        Handle::parse("human:alice").unwrap(),
        Handle::Human("alice".into())
    );

    let store = in_memory_store();
    let alice = Caller::human("alice").unwrap();
    let w1 = Caller::new("agent:w1");
    let w2 = Caller::new("agent:w2");

    // Symmetric Human + Agent `Actor` nodes (`working_on` edge + heartbeat TTL only on agents).
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("t-42".into()),
                tags: vec!["task".into(), "pinned".into(), "risk:high".into()],
                owner: alice.principal.clone(),
                body: json!({ "title": "review" }),
            }],
        )
        .unwrap();
    let now = store.now_ms();
    let alice_actor: Actor = actor_upsert(
        &store,
        &alice,
        ActorUpsertReq {
            id: Some("human:alice".into()),
            tags: vec!["role:owner".into()],
            endpoints: Some(vec!["human://alice".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(alice_actor.is_human());
    // Even 10,000 seconds later without heartbeat renewal, human actors remain alive (never stale).
    let (alive, stale, _age) = eval_actor_liveness(&alice_actor, 30, now + 10_000_000);
    assert!(
        alive && !stale,
        "human actors must never flap offline on heartbeat TTL"
    );

    // Spawned worker may receive non-privileged `role:worker` via spawn allowance, but NEVER
    // `role:owner|admin|editor`.
    let priv_err = store
        .commit_with_delegated_tags(
            &w1,
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:w1".into()),
                tags: vec!["actor".into(), "agent".into(), "role:owner".into()],
                owner: "agent:w1".into(),
                body: json!({}),
            }],
            vec!["role:owner".into()],
        )
        .unwrap_err();
    assert!(matches!(priv_err, CommitError::PermissionDenied(_)));

    store
        .commit_with_delegated_tags(
            &w1,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("agent:w1".into()),
                    tags: vec!["actor".into(), "agent".into(), "role:worker".into()],
                    owner: "agent:w1".into(),
                    body: json!({
                        "heartbeat_ms": now - 120_000,
                        "endpoints": ["agent://w1"],
                    }),
                },
                CommitOp::PutEdge {
                    src: "agent:w1".into(),
                    dst: Handle::Node("t-42".into()),
                    kind: Some("working_on".into()),
                    actor: "agent:w1".into(),
                },
            ],
            vec!["role:worker".into()],
        )
        .unwrap();
    let w1_actor = actor_get(&store, "agent:w1").unwrap().unwrap();
    assert_eq!(w1_actor.working_on.as_deref(), Some("t-42"));
    let (w1_alive, w1_stale, _) = eval_actor_liveness(&w1_actor, 30, now);
    assert!(!w1_alive && w1_stale);

    // `impl core::Plugin for Store`: installs scoped `state_fn` + `state_put_fn` + `store://` emit.
    let plugin = store.clone().with_plugin_actor("agent:w1").with_plugin_tools(true);
    assert_eq!(Plugin::name(&plugin), "store");
    let mut ctx = Context::new();
    plugin.register(&mut ctx).unwrap();
    // Drive a real `core::Func` turn through `ctx.dispatch`: `state_patch` writes
    // `state:agent:w1:cursor` and `Emit` routes through `store://role:lead`.
    let driver = Func::on("probe_driver", ["probe.go"], |_, _| async move {
        let mut out = Output::default();
        out.state_patch
            .insert("cursor".into(), Some(json!({ "seq": 7 })));
        Ok(out)
    });
    ctx.func(driver);
    let q = impromptu_core::EventQueue::default();
    q.push(Event::new("probe.go", json!({})));
    ctx.event_queue = Some(q);
    ctx.run().await.unwrap();
    ctx.emit_router()
        .emit(
            Event::new("custom.ping", json!({ "ok": true })),
            Some(&["store://role:lead"]),
            1,
            ctx.state_fn(),
            None,
        )
        .await
        .unwrap();

    let get_fn = ctx.state_fn();
    assert_eq!(
        state_get(&get_fn, "cursor").await.unwrap(),
        Some(json!({ "seq": 7 }))
    );
    let state_node = store.node_get("state:agent:w1:cursor").unwrap().unwrap();
    assert_eq!(state_node.owner, "agent:w1");
    assert_eq!(state_node.tags, vec!["state"]);

    // Graph queries through `StateFn`: `node:<id>`, `nodes?tag=...`, `edges?src=...`, `events?since=0`.
    assert_eq!(
        state_get(&get_fn, "node:t-42").await.unwrap().unwrap()["body"]["title"],
        json!("review")
    );
    let tasks = state_get(&get_fn, "nodes?tag=task").await.unwrap().unwrap();
    assert_eq!(tasks.as_array().unwrap().len(), 1);
    let edges = state_get(&get_fn, "edges?src=agent:w1&dst=node:t-42&kind=working_on")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(edges.as_array().unwrap().len(), 1);
    assert!(!state_get(&get_fn, "events?since=0")
        .await
        .unwrap()
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty());

    // `store://` emit route appended `custom.ping` attributed to `agent:w1`.
    let events = store.events_since(0, None).unwrap();
    let ping = events
        .iter()
        .find(|e| e.kind == "custom.ping")
        .expect("custom.ping routed via store://");
    assert_eq!(ping.actor, "agent:w1");
    assert_eq!(ping.target, "role:lead");

    // `state:*` namespace isolation + `ProtectedWrites` actor-subject edge & protected-tag gates:
    for (bad_caller, bad_op) in [
        // `agent:w2` and even `human:alice` cannot overwrite `state:agent:w1:*`.
        (
            &w2,
            CommitOp::PutNode {
                id: Some("state:agent:w1:cursor".into()),
                tags: vec!["state".into()],
                owner: w2.principal.clone(),
                body: json!({ "hijack": true }),
            },
        ),
        (
            &alice,
            CommitOp::PutNode {
                id: Some("state:agent:w1:cursor".into()),
                tags: vec!["state".into()],
                owner: alice.principal.clone(),
                body: json!({ "hijack": true }),
            },
        ),
        // Neither agents nor humans can write `state:swarm:*` or `state:store:*` directly.
        (
            &alice,
            CommitOp::PutNode {
                id: Some("state:swarm:locks".into()),
                tags: vec!["state".into()],
                owner: alice.principal.clone(),
                body: json!({}),
            },
        ),
        (
            &w1,
            CommitOp::PutNode {
                id: Some("state:store:secret".into()),
                tags: vec!["state".into()],
                owner: w1.principal.clone(),
                body: json!({}),
            },
        ),
        // Agent cannot strip human-applied `pinned` / `risk:high` or self-grant `cap:*` / `tool:*`.
        (
            &w1,
            CommitOp::RemoveTags {
                id: "t-42".into(),
                tags: vec!["risk:high".into()],
                actor: w1.principal.clone(),
            },
        ),
        (
            &w1,
            CommitOp::AddTags {
                id: "t-42".into(),
                tags: vec!["elevation:admin".into()],
                actor: w1.principal.clone(),
            },
        ),
        (
            &w1,
            CommitOp::PutNode {
                id: Some("tool:shell".into()),
                tags: vec!["note".into()],
                owner: w1.principal.clone(),
                body: json!({}),
            },
        ),
        // Actor-subject edge `approves` requires `src == caller.principal`.
        (
            &w1,
            CommitOp::PutEdge {
                src: "agent:w2".into(),
                dst: Handle::Node("t-42".into()),
                kind: Some("approves".into()),
                actor: w1.principal.clone(),
            },
        ),
    ] {
        let err = store.commit_as(bad_caller, &[], &[bad_op]).unwrap_err();
        assert!(
            matches!(err, CommitError::PermissionDenied(_)),
            "expected PermissionDenied for {}, got {err:?}",
            bad_caller.principal
        );
    }

    // Own actor-subject edge (`src == "agent:w1"`) and entity-subject edge (`depends_on`) succeed.
    store
        .commit_as(
            &w1,
            &[],
            &[CommitOp::PutEdge {
                src: "agent:w1".into(),
                dst: Handle::Node("t-42".into()),
                kind: Some("approves".into()),
                actor: w1.principal.clone(),
            }],
        )
        .unwrap();
}

fn assert_typed_dep_and_readiness(store: &Store) {
    let lead = cal("lead");
    for id in ["n1", "n2", "n3", "n4"] {
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    body: json!({"title": id, "status": "todo"}),
                    expected_version: Some(0),
                },
            )
            .unwrap();
    }

    // Multiple typed edge kinds between the same (src, dst) coexist cleanly.
    let e_about = store.edge_put_kind(&lead, "n1", &Handle::Node("n2".into()), "about").unwrap();
    assert_eq!(e_about.kind, "about");
    let link_dep = |src: &str, dst: &str| {
        impromptu_tasks::link_task_in_store(
            store,
            &lead,
            impromptu_tasks::TaskLinkReq {
                task_id: src.into(),
                add_depends_on: vec![dst.into()],
                ..Default::default()
            },
        )
    };
    let e_dep = store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(impromptu_tasks::TASKS_DAG_EPOCH_NODE_ID.into()),
                    tags: vec!["state".into(), "task_dag_epoch".into()],
                    owner: lead.principal.clone(),
                    body: json!({"epoch": 1, "updated_at_ms": 1}),
                },
                CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "n1".into(),
                    dst: Handle::Node("n2".into()),
                    kind: Some("depends_on".into()),
                },
            ],
        )
        .unwrap()
        .edges
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(e_dep.kind, "depends_on");
    assert_eq!(store.edge_list(Some("n1"), Some("node:n2")).unwrap().len(), 2);
    assert_eq!(store.edge_list_kind(Some("n1"), None, Some("depends_on")).unwrap().len(), 1);
    assert_eq!(store.edge_list_kind(Some("n1"), None, Some("about")).unwrap().len(), 1);

    // n3 blocks n2 (i.e. n2 depends on n3); n2 depends_on n4.
    store.edge_put_kind(&lead, "n3", &Handle::Node("n2".into()), "blocks").unwrap();
    link_dep("n2", "n4").unwrap();

    // Precondition::EdgeExists respects kind.
    let err = store.commit(
        &[Precondition::EdgeExists {
            src: "n3".into(),
            dst: Handle::Node("n2".into()),
            kind: None,
            exists: true,
        }],
        &[],
    );
    assert!(matches!(err, Err(CommitError::PreconditionFailed(_))));
    store
        .commit(
            &[Precondition::EdgeExists {
                src: "n3".into(),
                dst: Handle::Node("n2".into()),
                kind: Some("blocks".into()),
                exists: true,
            }],
            &[],
        )
        .unwrap();

    // Validation & cycle guards: invalid kind, non-node target, self-loop, 2-hop, 3-hop, mixed.
    assert!(store.edge_put_kind(&lead, "n1", &Handle::Node("n4".into()), "Bad Kind").is_err());
    assert!(store.edge_put_kind(&lead, "n1", &Handle::Agent("w1".into()), "depends_on").is_err());
    let mut next_ep = 100u64;
    for (src, dst, k) in [
        ("n1", "n1", "depends_on"),
        ("n2", "n1", "depends_on"),
        ("n4", "n1", "depends_on"),
        ("n1", "n4", "blocks"),
    ] {
        next_ep += 1;
        let cyc = store.commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(impromptu_tasks::TASKS_DAG_EPOCH_NODE_ID.into()),
                    tags: vec!["state".into(), "task_dag_epoch".into()],
                    owner: "lead".into(),
                    body: json!({"epoch": next_ep, "updated_at_ms": 1}),
                },
                CommitOp::PutEdge {
                    actor: "lead".into(),
                    src: src.into(),
                    dst: Handle::Node(dst.into()),
                    kind: Some(k.into()),
                },
            ],
        );
        assert!(
            matches!(cyc, Err(CommitError::Vetoed { ref func, ref reason }) if func == "task_dag" && (reason.contains("cycle") || reason.contains("self-loop"))),
            "expected cycle error for {src} -[{k}]-> {dst}, got {cyc:?}"
        );
    }

    // Atomic DeleteEdge + reversed PutEdge in a single commit succeeds (no false cycle).
    store
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(impromptu_tasks::TASKS_DAG_EPOCH_NODE_ID.into()),
                    tags: vec!["state".into(), "task_dag_epoch".into()],
                    owner: "lead".into(),
                    body: json!({"epoch": 200, "updated_at_ms": 1}),
                },
                CommitOp::DeleteEdge {
                    actor: "lead".into(),
                    src: "n2".into(),
                    dst: Handle::Node("n4".into()),
                    kind: Some("depends_on".into()),
                },
                CommitOp::PutEdge {
                    actor: "lead".into(),
                    src: "n4".into(),
                    dst: Handle::Node("n2".into()),
                    kind: Some("depends_on".into()),
                },
            ],
        )
        .unwrap();
    // Restore n2 -> n4 for readiness check.
    store
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(impromptu_tasks::TASKS_DAG_EPOCH_NODE_ID.into()),
                    tags: vec!["state".into(), "task_dag_epoch".into()],
                    owner: "lead".into(),
                    body: json!({"epoch": 201, "updated_at_ms": 1}),
                },
                CommitOp::DeleteEdge {
                    actor: "lead".into(),
                    src: "n4".into(),
                    dst: Handle::Node("n2".into()),
                    kind: Some("depends_on".into()),
                },
                CommitOp::PutEdge {
                    actor: "lead".into(),
                    src: "n2".into(),
                    dst: Handle::Node("n4".into()),
                    kind: Some("depends_on".into()),
                },
            ],
        )
        .unwrap();

    // Missing/deleted blocker also blocks readiness (`TaskDag` rejects dangling `depends_on`
    // targets at write time, and reports soft-deleted prerequisites as `Missing`).
    assert!(link_dep("n4", "missing_node").is_err());
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("missing_node".into()),
                tags: vec!["task".into(), "status:todo".into()],
                body: json!({"title": "temp", "status": "todo"}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    link_dep("n4", "missing_node").unwrap();
    store.node_delete(&lead, "missing_node", None).unwrap();
    let r4 = impromptu_swarm::node_readiness(store, "n4").unwrap();
    assert!(!r4.ready && r4.blocking.len() == 1);
    assert_eq!(r4.blocking[0].state, impromptu_swarm::BlockingDepState::Missing);
    impromptu_tasks::link_task_in_store(
        store,
        &lead,
        impromptu_tasks::TaskLinkReq {
            task_id: "n4".into(),
            remove_depends_on: vec!["missing_node".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(impromptu_swarm::is_node_ready(store, "n4").unwrap());

    // n2 is blocked by n3 (via blocks) and n4 (via depends_on).
    let b2 = impromptu_swarm::blocking_deps(store, "n2").unwrap();
    assert_eq!(b2.len(), 2);
    assert!(!impromptu_swarm::is_node_ready(store, "n2").unwrap());

    // Custom predicate works independently of default status fields.
    let custom = impromptu_swarm::blocking_deps_with(store, "n2", |n| n.id == "n3")
        .unwrap();
    assert_eq!(custom.len(), 1);
    assert_eq!(custom[0].node_id, "n4");

    // Resolving n3 (via resolved=true) and n4 (via status="done") unblocks n2!
    store.node_put(&lead, node_req(Some("n3"), json!({"resolved": true}), Some(1))).unwrap();
    store.node_put(&lead, node_req(Some("n4"), json!({"status": "done"}), Some(1))).unwrap();
    assert!(impromptu_swarm::is_node_ready(store, "n2").unwrap());
    assert!(!impromptu_swarm::is_node_ready(store, "n1").unwrap());
    store.node_put(&lead, node_req(Some("n2"), json!({"status": "closed"}), Some(1))).unwrap();
    assert!(impromptu_swarm::is_node_ready(store, "n1").unwrap());

    // `dependent_edges_for` is the exact graph dual across incoming `depends_on` and outgoing `blocks`,
    // deduplicating duplicate pairs, ignoring non-dependency/non-node edges, and tracking deletion.
    use impromptu_swarm::{EDGE_KIND_BLOCKS, EDGE_KIND_DEPENDS_ON};
    assert_eq!(
        impromptu_swarm::dependent_edges_for(store, "n2").unwrap(),
        vec![("n1".to_string(), EDGE_KIND_DEPENDS_ON.to_string())],
    );
    assert_eq!(
        impromptu_swarm::dependent_edges_for(store, "n3").unwrap(),
        vec![("n2".to_string(), EDGE_KIND_BLOCKS.to_string())],
    );
    assert_eq!(
        impromptu_swarm::dependent_edges_for(store, "n4").unwrap(),
        vec![("n2".to_string(), EDGE_KIND_DEPENDS_ON.to_string())],
    );
    assert!(impromptu_swarm::dependent_edges_for(store, "n1").unwrap().is_empty());
    // Dual edge on same pair reports both distinct relation kinds once and removes cleanly.
    store.edge_put_kind(&lead, "n4", &Handle::Node("n2".into()), EDGE_KIND_BLOCKS).unwrap();
    assert_eq!(
        impromptu_swarm::dependent_edges_for(store, "n4").unwrap(),
        vec![
            ("n2".to_string(), EDGE_KIND_DEPENDS_ON.to_string()),
            ("n2".to_string(), EDGE_KIND_BLOCKS.to_string()),
        ],
    );
    store.edge_delete_kind(&lead, "n4", &Handle::Node("n2".into()), EDGE_KIND_BLOCKS).unwrap();
    impromptu_tasks::link_task_in_store(
        store,
        &lead,
        impromptu_tasks::TaskLinkReq {
            task_id: "n2".into(),
            remove_depends_on: vec!["n4".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(impromptu_swarm::dependent_edges_for(store, "n4").unwrap().is_empty());

    // `node.put` events carry trimmed non-empty `status` (and `title`) metadata, inline `<= 16 KiB`
    // `body` without flattening body fields to top-level, and omit `status` when absent or blank.
    let seq0 = store.head_seq().unwrap();
    store
        .node_put(&lead, node_req(Some("meta-1"), json!({"title": " T1 ", "status": "  ", "secret": "x"}), None))
        .unwrap();
    store
        .node_put(&lead, node_req(Some("meta-1"), json!({"title": "T1", "status": " blocked ", "secret": "x"}), Some(1)))
        .unwrap();
    store
        .node_put(&lead, node_req(Some("meta-1"), json!({"title": "T1", "status": "done", "secret": "x"}), Some(2)))
        .unwrap();
    let put_evs: Vec<_> = store
        .events_since(seq0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "node.put" && e.payload["id"] == "meta-1")
        .collect();
    assert_eq!(put_evs.len(), 3);
    assert!(put_evs[0].payload.get("status").is_none(), "blank status must be omitted");
    assert_eq!(put_evs[0].payload["title"], "T1");
    assert_eq!(put_evs[1].payload["status"], "blocked");
    assert_eq!(put_evs[1].payload["version"], 2);
    assert_eq!(put_evs[2].payload["status"], "done");
    assert_eq!(put_evs[2].payload["version"], 3);
    for ev in &put_evs {
        assert!(
            ev.payload.get("body").is_some()
                && ev.payload.get("body_omitted").is_none()
                && ev.payload.get("secret").is_none()
        );
    }
}

#[test]
fn typed_edge_dependencies_cycle_guard_and_readiness_backend_parity() {
    assert_typed_dep_and_readiness(&with_swarm_rules(impromptu_store::in_memory_store()));
}


fn assert_fork_lineage_parity(store: &Store) {
    let lead = Caller::new("lead");
    store
        .node_put(
            &lead,
            node_req(Some("root-1"), json!({"title": "Root"}), None),
        )
        .unwrap();
    let msg = impromptu_swarm::reply_in_store(
        store,
        &lead,
        impromptu_swarm::ReplyReq {
            body: "Initial finding".into(),
            thread_id: Some("root-1".into()),
            to: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .message;

    // Concurrent auto-allocated forks allocate unique branch_* IDs via CAS retry.
    let ids: Vec<String> = std::thread::scope(|s| {
        let mut hs = Vec::new();
        for i in 0..6 {
            let st = store.clone();
            let mid = msg.id.clone();
            hs.push(s.spawn(move || {
                fork_node(
                    &st,
                    &Caller::new(format!("w{i}")),
                    "root-1",
                    Some(&mid),
                    Some(impromptu_swarm::BranchSummary {
                        summary: format!("Branch {i}"),
                        ..Default::default()
                    }),
                )
                .unwrap()
                .branch
                .id
            }));
        }
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let uniq: std::collections::BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    assert_eq!(uniq.len(), 6, "concurrent fork_node must produce 6 unique ids: {ids:?}");

    let lineage = branch_lineage(store, &ids[0]).unwrap();
    assert_eq!(lineage.root_id, "root-1");
    assert_eq!(lineage.hops.len(), 1);
    assert_eq!(lineage.hops[0].branch_anchor, msg.id);
    let edges = store
        .edge_list_kind(
            Some(&ids[0]),
            Some("node:root-1"),
            Some(impromptu_swarm::EDGE_KIND_FORKED_FROM),
        )
        .unwrap();
    assert_eq!(edges.len(), 1);
}

#[test]
fn fork_conversation_and_lineage_backend_parity() {
    assert_fork_lineage_parity(&impromptu_store::in_memory_store());
    #[cfg(feature = "store")]
    {
        let dir = tempfile::tempdir().unwrap();
        assert_fork_lineage_parity(&impromptu_store::open_store_path(dir.path().join("fork_parity.db")).unwrap());
    }
}


struct DelayModel(
    Duration,
    Option<Arc<Notify>>,
    Option<Arc<AtomicBool>>,
    AtomicUsize,
);
#[async_trait]
impl Model for DelayModel {
    async fn complete(
        &self,
        _: &[Message],
        _: &[Value],
        _: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        if self.3.fetch_add(1, Ordering::SeqCst) > 0 {
            return mr_text("ok");
        }
        let _ = self.1.as_ref().map(|s| s.notify_one());
        tokio::time::sleep(self.0).await;
        let _ = self.2.as_ref().map(|c| c.store(false, Ordering::SeqCst));
        mr_text("finished")
    }
}

#[tokio::test] // allow_core_test
async fn store_watcher_urgent_cancel_preempts_only_target_and_blocks_unsubscribed_interrupt() {
    let st = impromptu_store::in_memory_store();
    let (root, mallory, w1) = (
        Caller::new("root"),
        Caller::new("mallory"),
        Caller::new("w1"),
    );
    let rogue = st
        .emit_event(&mallory, "interrupt", "*", Some(json!({"reason": "r"})))
        .unwrap();
    assert!(
        is_urgent_event(&rogue)
            && watch_since(&st, &w1, &StoreWatchFilter::default(), 0)
                .unwrap()
                .0
                .is_empty()
    );

    let (started, preempted) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let cancelled = Arc::new(AtomicBool::new(true));
    let m1 = DelayModel(
        Duration::from_millis(5_000),
        Some(started.clone()),
        Some(cancelled.clone()),
        AtomicUsize::new(0),
    );
    let mut ctx = Context::with_model(Arc::new(m1));
    impromptu_turn::Turn::default().register(&mut ctx);
    let cfg = StoreWatcherConfig {
        caller: w1.clone(),
        filter: StoreWatchFilter {
            targets: vec!["*".into()],
            ..Default::default()
        },
        since_seq: Some(rogue.seq),
        ..Default::default()
    };
    let mut cfg = cfg;
    cfg.filter = with_swarm_watch_defaults(cfg.filter);
    StoreWatcher::new(st.clone(), cfg).register_source(&mut ctx);
    let pre = Arc::new(Mutex::new(Vec::<String>::new()));
    let (p2, pn) = (Arc::clone(&pre), preempted.clone());
    ctx.on("cap-preempt", ["turn.done"], move |inp, _| {
        let (p2, pn) = (Arc::clone(&p2), pn.clone());
        async move {
            if inp.event.payload["status"] == "preempted" && inp.event.payload["reason"].as_str().is_some() {
                let r = inp.event.payload["interrupt"]["reason"]
                    .as_str()
                    .or_else(|| inp.event.payload["reason"].as_str())
                    .unwrap_or("")
                    .to_string();
                p2.lock().unwrap().push(r);
                pn.notify_one();
            }
            Ok(Output::default())
        }
    });
    let ws = st.clone();
    ctx.source(move |sink, _| {
        let (ws, root, started, preempted) =
            (ws.clone(), root.clone(), started.clone(), preempted.clone());
        async move {
            sink.push(Event::new(
                "external",
                json!({"source": "user", "text": "w1-work"}),
            ));
            started.notified().await;
            let c = ws
                .emit_event(&root, "cancel", "w2", Some(json!({"reason": "other"})))
                .unwrap();
            assert!(is_urgent_event_for(&c, "w2") && !is_urgent_event_for(&c, "w1"));
            ws.emit_event(
                &root,
                "interrupt",
                "w1",
                Some(json!({"reason": "abort slow job"})),
            )
            .unwrap();
            preempted.notified().await;
            sink.push(Event::new("shutdown", json!({"force": false})));
        }
    });
    tokio::time::timeout(Duration::from_secs(4), ctx.run())
        .await
        .unwrap()
        .unwrap();
    assert!(cancelled.load(Ordering::SeqCst));
    assert!(pre
        .lock()
        .unwrap()
        .iter()
        .any(|x| x.contains("abort slow job")));
}


#[tokio::test]
async fn conversation_reply_boundary_and_multi_store_tools() {
    use impromptu_store::StoreError;
    use impromptu_swarm::{query_conversation, reply_in_store, ConversationQuery, ReplyReq, MESSAGE_TAG};

    let dir = tempfile::tempdir().unwrap();
    let pri_db = dir.path().join("primary.db");
    let sec_db = dir.path().join("archive.db");
    let st_pri = impromptu_store::open_store_path(&pri_db).unwrap();
    let st_sec = impromptu_store::open_store_path(&sec_db).unwrap();
    let lead = Caller::new("lead");
    let worker = Caller::new("worker1");

    // Seed parent thread and task nodes plus a non-conversation note node.
    st_pri
        .node_put(
            &lead,
            NodePutReq {
                id: Some("thread-1".into()),
                tags: vec!["thread".into()],
                body: json!({"title": "root"}),
                expected_version: None,
            },
        )
        .unwrap();
    st_pri
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-1".into()),
                tags: vec!["task".into()],
                body: json!({"title": "item"}),
                expected_version: None,
            },
        )
        .unwrap();
    st_pri
        .node_put(
            &worker,
            NodePutReq {
                id: Some("note-internal".into()),
                tags: vec!["note".into()],
                body: json!({"body": "internal scratchpad"}),
                expected_version: None,
            },
        )
        .unwrap();

    // Validation boundary: empty, control chars, invalid target handle, and missing thread/node fail cleanly.
    assert!(matches!(
        reply_in_store(
            &st_pri,
            &worker,
            ReplyReq {
                body: "   ".into(),
                ..Default::default()
            }
        ),
        Err(StoreError::BadRequest(_))
    ));
    assert!(matches!(
        reply_in_store(
            &st_pri,
            &worker,
            ReplyReq {
                body: "bad\x07bell".into(),
                ..Default::default()
            }
        ),
        Err(StoreError::BadRequest(_))
    ));
    assert!(matches!(
        reply_in_store(
            &st_pri,
            &worker,
            ReplyReq {
                body: "hi".into(),
                to: vec!["bogus:x".into()],
                ..Default::default()
            }
        ),
        Err(StoreError::BadRequest(_))
    ));
    assert!(matches!(
        reply_in_store(
            &st_pri,
            &worker,
            ReplyReq {
                body: "hi".into(),
                thread_id: Some("missing-thread".into()),
                ..Default::default()
            }
        ),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        reply_in_store(
            &st_pri,
            &worker,
            ReplyReq {
                body: "hi".into(),
                node_id: Some("missing-node".into()),
                ..Default::default()
            }
        ),
        Err(StoreError::NotFound(_))
    ));

    // Direct reply_in_store preserves multiline Markdown, links edges, and emits `message` event.
    let r1 = reply_in_store(
        &st_pri,
        &worker,
        ReplyReq {
            body: "Line 1\n- bullet".into(),
            thread_id: Some("thread-1".into()),
            node_id: Some("task-1".into()),
            to: vec![
                "human:owner".into(),
                "lead".into(),
                "role:reviewer".into(),
                "agent:lead".into(),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r1.message.has_tag(MESSAGE_TAG));
    assert_eq!(r1.message.owner, "agent:worker1");
    assert_eq!(
        impromptu_swarm::ConversationMessage::from_node(&r1.message)
            .unwrap()
            .body,
        "Line 1\n- bullet"
    );
    assert_eq!(r1.event.kind, impromptu_swarm::EVENT_KIND_MESSAGE);
    assert_eq!(r1.event.target, "human:owner");
    assert_eq!(
        r1.event.payload["handles"],
        json!([
            "human:owner",
            "agent:lead",
            "role:reviewer",
            "node:thread-1",
            "node:task-1"
        ])
    );
    let edges = st_pri.edge_list(Some(&r1.message.id), None).unwrap();
    let dsts: Vec<&str> = edges.iter().map(|e| e.dst.as_str()).collect();
    for exp in [
        "node:thread-1",
        "node:task-1",
        "human:owner",
        "agent:lead",
        "role:reviewer",
    ] {
        assert!(dsts.contains(&exp), "missing edge {exp} in {dsts:?}");
    }
    assert_eq!(edges.len(), 5);

    // Multi-store StoreRouter routing for `store_reply` and `store_conversation`.
    let cfg = dir.path().join("multi_reply.toml");
    std::fs::write(
        &cfg,
        format!(
            "[[stores]]\nalias = \"pri\"\npath = \"{}\"\nprincipal = \"w-pri\"\nprimary = true\n\n[[stores]]\nalias = \"archive\"\npath = \"{}\"\nprincipal = \"w-sec\"\n",
            pri_db.display(),
            sec_db.display()
        ),
    )
    .unwrap();
    let sc = StoreConfig::load_from_path(Some(&cfg)).unwrap();
    let (adapter, _) = StoreAdapter::from_config(&sc).unwrap().unwrap();
    let conv_out = Arc::new(Mutex::new(String::new()));
    let conv_capture = Arc::clone(&conv_out);
    let mut ctx = Context::with_model(scripted(vec![
        mr_calls(vec![
            tc(
                "1",
                "store_reply",
                json!({
                    "body": "Primary thread update",
                    "thread_id": "thread-1",
                    "to": ["human:owner"]
                }),
            ),
            tc(
                "2",
                "store_reply",
                json!({
                    "store": "archive",
                    "body": "Secondary store message",
                    "to": null
                }),
            ),
        ]),
        mr_calls(vec![tc(
            "3",
            "store_conversation",
            json!({
                "thread_id": "thread-1",
                "to": "human:owner"
            }),
        )]),
        mr_text("done"),
    ]))
    .with(|c| {
        let slots = adapter
            .stores()
            .iter()
            .map(|s| impromptu_store::StoreSlot {
                alias: s.alias.clone(),
                store: s.store.clone(),
                default_caller: Caller::new(s.principal.as_deref().unwrap_or("agent")),
                primary: s.primary,
            })
            .collect();
        let tools = StoreRouter::from_stores(slots).unwrap();
        adapter.register(c);
        register_swarm_domain_tools(c, &tools);
    });
    ctx.on("capture-conv", ["tool.done"], move |i, _| {
        let cap = Arc::clone(&conv_capture);
        async move {
            if i.event.payload["call"]["name"] == "store_conversation" {
                *cap.lock().unwrap() = i.event.payload["result"]["output"]["Ok"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
            }
            Ok(Output::default())
        }
    });
    run_turn(ctx, "reply").await.unwrap();

    // Primary store got both thread-1 replies (r1 by worker1 + tool call by w-pri) and ignored note-internal.
    let pri_msgs = query_conversation(
        &st_pri,
        ConversationQuery {
            thread_id: Some("thread-1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(pri_msgs.len(), 2);
    assert_eq!(pri_msgs[0].author, "worker1");
    assert_eq!(pri_msgs[0].body, "Line 1\n- bullet");
    assert_eq!(pri_msgs[1].author, "w-pri");
    assert_eq!(pri_msgs[1].body, "Primary thread update");

    // Archive store got only its routed message with w-sec principal.
    let sec_msgs = query_conversation(&st_sec, ConversationQuery::default()).unwrap();
    assert_eq!(sec_msgs.len(), 1);
    assert_eq!(sec_msgs[0].author, "w-sec");
    assert_eq!(sec_msgs[0].body, "Secondary store message");
    assert!(sec_msgs[0].to.is_empty());

    // `store_conversation` tool returned JSON array containing both thread-1 replies.
    let parsed_tool: Vec<impromptu_swarm::ConversationMessage> =
        serde_json::from_str(&conv_out.lock().unwrap()).unwrap();
    assert_eq!(parsed_tool.len(), 2);

    // StoreWatcher notifies recipient agent when another principal calls `reply_in_store`.
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let seen2 = Arc::clone(&seen);
    let mut wctx = Context::with_model(scripted(vec![mr_text("ack")])).with(|c| {
        impromptu_turn::Turn::default().register(c);
        StoreAdapter::from_attached(vec![impromptu_store::AttachedStore {
            alias: "default".into(),
            store: st_pri.clone(),
            principal: Some("w-recv".into()),
            role: None,
            primary: true,
            watcher: Some(StoreWatcherConfig {
                caller: Caller::new("w-recv"),
                filter: with_swarm_watch_defaults(StoreWatchFilter {
                    targets: vec!["agent:w-recv".into()],
                    ..Default::default()
                }),
                ..Default::default()
            }),
        }])
        .unwrap()
        .register(c);
    });
    wctx.on("recv-msg", ["store.event"], move |i, _| {
        let s = Arc::clone(&seen2);
        async move {
            s.lock().unwrap().push((
                i.event.payload["kind"].as_str().unwrap_or("").to_string(),
                i.event.payload["text"].as_str().unwrap_or("").to_string(),
            ));
            Ok(Output::default())
        }
    });
    let st_send = st_pri.clone();
    wctx.source(move |_, _| {
        let st = st_send.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            reply_in_store(
                &st,
                &Caller::new("w-pri"),
                ReplyReq {
                    body: "Ping w-recv".into(),
                    to: vec!["agent:w-recv".into()],
                    ..Default::default()
                },
            )
            .unwrap();
            tokio::time::sleep(Duration::from_millis(120)).await;
            st.emit_event(
                &Caller::new("sup"),
                "shutdown",
                "w-recv",
                Some(json!("done")),
            )
            .unwrap();
        }
    });
    tokio::time::timeout(Duration::from_secs(4), wctx.run())
        .await
        .unwrap()
        .unwrap();
    let got = seen.lock().unwrap();
    assert!(
        got.iter()
            .any(|(k, t)| k == "message" && t.contains("Ping w-recv")),
        "expected message event notification, got {got:?}"
    );
}


#[tokio::test]
async fn store_fork_creates_zero_duplication_branch_lineage_and_isolates_wakes() {
    use impromptu_store::{Handle, NodeQuery};
    use impromptu_swarm::{query_conversation, reply_in_store, BranchLineage, BranchSummary, ConversationQuery, ForkReq, ReplyReq, MESSAGE_TAG};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("fork.db");
    let st = impromptu_store::open_store_path(&db).unwrap();
    let parent_owner = Caller::new("parent-owner");
    st.node_put(
        &parent_owner,
        NodePutReq {
            id: Some("thread-root".into()),
            tags: vec!["thread".into()],
            body: json!({"title": "Root investigation"}),
            expected_version: None,
        },
    )
    .unwrap();

    let m1 = reply_in_store(
        &st,
        &parent_owner,
        ReplyReq {
            body: "Step 1: baseline hypothesis".into(),
            thread_id: Some("thread-root".into()),
            to: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .message;
    let _m2 = reply_in_store(
        &st,
        &parent_owner,
        ReplyReq {
            body: "Step 2: dead-end experiment".into(),
            thread_id: Some("thread-root".into()),
            to: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .message;

    // Subscribe parent/human watchers BEFORE forking and replying on the branch.
    let pre_fork_seq = st.head_seq().unwrap();
    let mut parent_sub = st
        .subscribe(&[
            Handle::Node("thread-root".into()),
            Handle::Agent("parent-owner".into()),
            Handle::Human("owner".into()),
        ])
        .unwrap();
    let mut branch_worker_sub = st
        .subscribe(&[Handle::Agent("branch-worker".into())])
        .unwrap();

    let captured = Arc::new(Mutex::new(
        std::collections::BTreeMap::<String, String>::new(),
    ));
    let cap_clone = Arc::clone(&captured);
    let mut ctx = Context::with_model(scripted(vec![
        mr_calls(vec![tc(
            "1",
            "store_fork",
            json!({
                "parent_id": "thread-root",
                "branch_anchor": m1.id,
                "branch_id": "branch-alt",
                "title": "Alternative hypothesis",
                "summary": {
                    "summary": "Pivot away from step 2 dead-end",
                    "lessons": ["Step 1 invariant holds"],
                    "abandoned_attempts": ["Step 2 experiment"],
                    "open_questions": ["Does path B converge?"]
                },
                "wake_targets": ["agent:branch-worker"]
            }),
        )]),
        mr_calls(vec![
            tc(
                "2",
                "store_reply",
                json!({
                    "body": "Quiet branch note (no explicit to)",
                    "thread_id": "branch-alt",
                    "to": []
                }),
            ),
            tc(
                "3",
                "store_reply",
                json!({
                    "body": "Targeted branch handoff",
                    "thread_id": "branch-alt",
                    "to": ["agent:branch-worker"]
                }),
            ),
        ]),
        mr_calls(vec![tc(
            "4",
            "store_branch_lineage",
            json!({"branch_id": "branch-alt"}),
        )]),
        mr_text("done"),
    ]))
    .with(|c| {
        let tools = StoreRouter::new(st.clone(), Caller::new("branch-lead"));
        register_swarm_domain_tools(c, &tools);
        tools.register(c);
    });
    ctx.on("cap-fork", ["tool.done"], move |i, _| {
        let cap = Arc::clone(&cap_clone);
        async move {
            if let Some(name) = i.event.payload["call"]["name"].as_str() {
                if let Some(ok) = i.event.payload["result"]["output"]["Ok"].as_str() {
                    cap.lock().unwrap().insert(name.to_string(), ok.to_string());
                }
            }
            Ok(Output::default())
        }
    });
    run_turn(ctx, "fork").await.unwrap();

    // Parent/human watchers received ZERO wake notifications from fork or branch replies
    // (any late-arriving RPC watch chunk strictly at or before `pre_fork_seq` predates the fork).
    while let Some(note) = parent_sub.try_recv() {
        assert!(
            note.head_seq <= pre_fork_seq,
            "parent/human watchers must stay isolated from forked branch traffic (pre_fork_seq={pre_fork_seq}, got {note:?})"
        );
    }
    // Targeted branch-worker received BOTH the thread.forked wake and the targeted reply wake
    // (RPC watch may deliver commit events as separate chunks: 1 fork + 1..=2 reply events).
    let mut worker_notes = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while worker_notes.len() < 2 && tokio::time::Instant::now() < deadline {
        if let Some(note) = branch_worker_sub.try_recv() {
            worker_notes.push(note);
        } else {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    while let Some(note) = branch_worker_sub.try_recv() {
        worker_notes.push(note);
    }
    assert!(
        (2..=3).contains(&worker_notes.len()),
        "expected fork + targeted-reply isolated wakes for branch-worker: {worker_notes:?}"
    );

    // Post a later message on parent AFTER the fork, plus a nested child branch b2.
    reply_in_store(
        &st,
        &parent_owner,
        ReplyReq {
            body: "Step 3: parent post-fork update".into(),
            thread_id: Some("thread-root".into()),
            to: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let b2 = fork_node(
            &st,
            &Caller::new("branch-worker"),
            "branch-alt",
            None,
            Some(BranchSummary {
                summary: "Sub-branch exploration".into(),
                ..Default::default()
            }),
        )
        .unwrap();
    reply_in_store(
        &st,
        &Caller::new("branch-worker"),
        ReplyReq {
            body: "Sub-branch finding".into(),
            thread_id: Some(b2.branch.id.clone()),
            to: vec![],
            ..Default::default()
        },
    )
    .unwrap();

    // Zero history duplication: only the 6 actual `kind = "message"` nodes exist in Store.
    let all_msgs = st
        .node_query(NodeQuery {
            tags: vec![MESSAGE_TAG.into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(all_msgs.len(), 6);

    // Lineage on nested branch shows root -> branch-alt -> b2 with inherited summaries.
    let lineage_b1: BranchLineage = serde_json::from_str(
        captured
            .lock()
            .unwrap()
            .get("store_branch_lineage")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(lineage_b1.root_id, "thread-root");
    assert_eq!(lineage_b1.hops.len(), 1);
    assert_eq!(
        lineage_b1.inherited_summaries[0].summary,
        "Pivot away from step 2 dead-end"
    );

    let lineage_b2 = branch_lineage(&st, &b2.branch.id).unwrap();
    assert_eq!(lineage_b2.root_id, "thread-root");
    assert_eq!(lineage_b2.hops.len(), 2);
    assert_eq!(lineage_b2.hops[0].branch_id, "branch-alt");
    assert_eq!(lineage_b2.hops[1].branch_id, b2.branch.id);
    assert_eq!(lineage_b2.inherited_summaries.len(), 2);

    // `include_ancestors: true` stitches Step 1 (up to anchor m1) + branch-alt + b2, excluding Step 2 & Step 3!
    let stitched = query_conversation(
        &st,
        ConversationQuery {
            thread_id: Some(b2.branch.id.clone()),
            include_ancestors: true,
            ..Default::default()
        },
    )
    .unwrap();
    let bodies: Vec<&str> = stitched.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies.len(), 4, "{bodies:?}");
    assert_eq!(bodies[0], "Step 1: baseline hypothesis");
    assert_eq!(bodies[3], "Sub-branch finding");
    // tc("2") and tc("3") run concurrently in the same tool batch; both must stitch between root and b2.
    let mut mid = vec![bodies[1], bodies[2]];
    mid.sort_unstable();
    assert_eq!(
        mid,
        vec!["Quiet branch note (no explicit to)", "Targeted branch handoff"]
    );

    // Default `include_ancestors: false` shows only b2's own messages.
    let b2_only = query_conversation(
        &st,
        ConversationQuery {
            thread_id: Some(b2.branch.id),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(b2_only.len(), 1);
    assert_eq!(b2_only[0].body, "Sub-branch finding");

    // Validation & cycle protection.
    assert!(fork_conversation(
            &st,
            &parent_owner,
            ForkReq {
                parent_id: "missing-node".into(),
                ..Default::default()
            }
        )
        .is_err());
    assert!(fork_conversation(
            &st,
            &parent_owner,
            ForkReq {
                parent_id: "thread-root".into(),
                branch_id: Some("branch-alt".into()),
                ..Default::default()
            }
        )
        .is_err());
    assert!(fork_conversation(
            &st,
            &parent_owner,
            ForkReq {
                parent_id: "thread-root".into(),
                summary: Some(BranchSummary::default()),
                ..Default::default()
            }
        )
        .is_err());

    // [P1] Cross-thread MESSAGE_TAG branch_anchor must be rejected.
    st.node_put(
        &parent_owner,
        NodePutReq {
            id: Some("thread-other".into()),
            tags: vec!["thread".into()],
            body: json!({"title": "Other thread"}),
            expected_version: None,
        },
    )
    .unwrap();
    let other_msg = reply_in_store(
        &st,
        &parent_owner,
        ReplyReq {
            body: "Unrelated thread message".into(),
            thread_id: Some("thread-other".into()),
            to: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .message;
    assert!(fork_conversation(
            &st,
            &parent_owner,
            ForkReq {
                parent_id: "thread-root".into(),
                branch_anchor: Some(other_msg.id),
                ..Default::default()
            }
        )
        .is_err());

    // [P1] Non-existent thread_id with include_ancestors=true returns Ok(vec![]), not Err(NotFound).
    assert!(query_conversation(
        &st,
        ConversationQuery {
            thread_id: Some("missing-thread".into()),
            include_ancestors: true,
            ..Default::default()
        }
    )
    .unwrap()
    .is_empty());

    // [P2] Deleting an explicit branch_anchor message keeps the snapshot cutoff deterministic (no leak of m2/Step 3).
    st.node_delete(&parent_owner, &m1.id, None).unwrap();
    let after_anchor_delete = query_conversation(
        &st,
        ConversationQuery {
            thread_id: Some("branch-alt".into()),
            include_ancestors: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut after_bodies: Vec<&str> = after_anchor_delete
        .iter()
        .map(|m| m.body.as_str())
        .collect();
    // tc("2") and tc("3") run concurrently in the same tool batch (see above).
    after_bodies.sort_unstable();
    assert_eq!(
        after_bodies,
        vec![
            "Quiet branch note (no explicit to)",
            "Targeted branch handoff"
        ]
    );
}


#[test]
fn actor_handle_does_not_wake_unrelated_subscribers_and_plugin_status_is_not_wildcard() {
    use impromptu_store::{watch_since, Handle, NodePutReq, StoreWatchFilter};
    use impromptu_swarm::{reply_in_store, ReplyReq};

    let st = impromptu_store::in_memory_store();
    let human = Caller::new("human:owner");
    let lead = Caller::new("lead");

    let mut chat_sub = st
        .subscribe(&[
            Handle::Agent("chat".into()),
            Handle::Role("chat".into()),
            Handle::Human("owner".into()),
        ])
        .unwrap();
    let mut lead_sub = st
        .subscribe(&[Handle::Agent("lead".into()), Handle::Role("lead".into())])
        .unwrap();
    let _all_sub = st.subscribe_all().unwrap();

    let seq0 = st.head_seq().unwrap();

    // 1. Human posts an Omni prompt addressed solely to `agent:lead`, emits `tags.applied`,
    //    and writes a UI layout node — none of these target `chat` or `human`.
    let omni = reply_in_store(
        &st,
        &human,
        ReplyReq {
            body: "build me a new window with team chat feed of mentions".into(),
            to: vec!["agent:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    st.emit_event(
        &human,
        "tags.applied",
        &format!("node:{}", omni.message.id),
        Some(json!({"node_id": omni.message.id, "add": ["omni"]})),
    )
    .unwrap();
    st.node_put(
        &human,
        NodePutReq {
            id: Some("ui_tmux_state_default".into()),
            tags: vec!["ui_tmux_state".into()],
            body: json!({"schema_version": 1}),
            expected_version: None,
        },
    )
    .unwrap();

    // `lead` MUST wake on the Omni message addressed to `agent:lead`.
    let lead_notif = lead_sub.try_recv().expect("lead must wake on agent:lead Omni prompt");
    assert!(lead_notif.matched_handles.contains(&Handle::Agent("lead".into())));
    while lead_sub.try_recv().is_some() {}

    // `chat` MUST NOT wake on human-authored events addressed to `agent:lead` or UI state,
    // even when `chat`'s subscription includes `Handle::Human("owner".into())`.
    assert!(
        chat_sub.try_recv().is_none(),
        "human-authored Omni prompt/UI writes must not wake chat subscriber"
    );
    let chat_filter = StoreWatchFilter {
        targets: vec!["chat".into(), "role:chat".into(), "human:owner".into()],
        exclude_actor: Some("chat".into()),
        ..Default::default()
    };
    let (chat_evs, seq1) = watch_since(&st, &Caller::new("chat"), &chat_filter, seq0).unwrap();
    assert!(
        chat_evs.is_empty(),
        "watch_since for chat must not match human-authored events targeting lead/ui: {chat_evs:?}"
    );

    let lead_filter = StoreWatchFilter {
        targets: vec!["lead".into(), "role:lead".into()],
        exclude_actor: Some("lead".into()),
        ..Default::default()
    };
    let (lead_evs, _) = watch_since(&st, &lead, &lead_filter, seq0).unwrap();
    assert!(
        !lead_evs.is_empty(),
        "watch_since for lead must match Omni prompt addressed to agent:lead"
    );

    // 3. Target-based `Handle::Human("owner".into())` subscription still works when an event actually targets `human`.
    reply_in_store(
        &st,
        &lead,
        ReplyReq {
            body: "Done!".into(),
            node_id: Some(omni.message.id),
            to: vec!["human:owner".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let human_target_notif = chat_sub
        .try_recv()
        .expect("subscriber watching Handle::Human(owner) wake when target is human");
    assert!(human_target_notif.matched_handles.contains(&Handle::Human("owner".into())));
    let (chat_evs2, _) = watch_since(&st, &Caller::new("chat"), &chat_filter, seq1).unwrap();
    assert!(
        !chat_evs2.is_empty(),
        "watch_since for Handle::Human(owner) still match events addressed to human"
    );
}

#[test]
fn swarm_enforces_relocated_write_rules_and_task_dag_same_batch_cycle_and_edge_delete() {
    let st = impromptu_store::in_memory_store();
    st.install_hook_plugin(&impromptu_swarm::Swarm::default()).unwrap();
    st.install_hook_plugin(&impromptu_tasks::TaskDag::default()).unwrap();
    let w1 = Caller::new("w1");
    let w2 = Caller::new("w2");

    // 1. Actor-subject edges (`approves`, `claims`, `working_on`) require src == caller;
    //    `supervisor:<target>` events disallow cross-agent spoofing.
    assert!(st.edge_put_kind(&w1, "agent:w2", &Handle::Node("t1".into()), "approves").is_err());
    assert!(st.edge_put_kind(&w1, "t1", &Handle::Node("t2".into()), "claims").is_err());
    assert!(st.emit_event(&w1, "ping", "supervisor:w2", None).is_err());
    assert!(st.emit_event(&w1, "ping", "supervisor:w1", None).is_ok());

    // 2. TaskDag rejects a 2-edge cycle submitted in a single atomic commit.
    for (id, tags) in [("t1", vec!["task", "status:todo"]), ("t2", vec!["task", "status:blocked"])] {
        st.node_put(
            &w1,
            NodePutReq {
                id: Some(id.into()),
                tags: tags.into_iter().map(str::to_string).collect(),
                body: json!({"title": id}),
                expected_version: None,
            },
        )
        .unwrap();
    }
    let batch_cyc = st.commit_as(
        &w2,
        &[],
        &[
            CommitOp::PutNode {
                id: Some(impromptu_tasks::TASKS_DAG_EPOCH_NODE_ID.into()),
                tags: vec!["state".into(), "task_dag_epoch".into()],
                owner: "agent:w2".into(),
                body: json!({"epoch": 9999, "updated_at_ms": 1}),
            },
            CommitOp::PutEdge {
                actor: "agent:w2".into(),
                src: "t1".into(),
                dst: Handle::Node("t2".into()),
                kind: Some("depends_on".into()),
            },
            CommitOp::PutEdge {
                actor: "agent:w2".into(),
                src: "t2".into(),
                dst: Handle::Node("t1".into()),
                kind: Some("depends_on".into()),
            },
        ],
    );
    assert!(
        matches!(batch_cyc, Err(CommitError::Vetoed { ref func, ref reason }) if func == "task_dag" && reason.contains("cycle")),
        "expected same-batch cycle veto from task_dag, got {batch_cyc:?}"
    );

    // 3. Deleting the sole blocking `depends_on` edge auto-unblocks the dependent (`t2`).
    impromptu_tasks::link_task_in_store(
        &st,
        &w1,
        impromptu_tasks::TaskLinkReq {
            task_id: "t2".into(),
            add_depends_on: vec!["t1".into()],
            ..Default::default()
        },
    )
    .unwrap();
    impromptu_tasks::link_task_in_store(
        &st,
        &w1,
        impromptu_tasks::TaskLinkReq {
            task_id: "t2".into(),
            remove_depends_on: vec!["t1".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let t2 = st.node_get("t2").unwrap().unwrap();
    assert!(
        t2.tags.iter().any(|t| t == "status:todo") && !t2.tags.iter().any(|t| t == "status:blocked"),
        "deleting depends_on must auto-unblock dependent t2: {:?}",
        t2.tags
    );
}

#[tokio::test(flavor = "current_thread")]
async fn swarm_watcher_hooks_honor_filter_overrides_and_drop_untargeted_urgent_events() {
    use impromptu_core::EventQueue;
    use impromptu_store::{Caller, Store, StoreWatchFilter, StoreWatcher, StoreWatcherConfig};
    use impromptu_swarm::with_swarm_watcher_defaults;
    use tokio_util::sync::CancellationToken;

    let collect = |st: Store,
                   cfg: StoreWatcherConfig,
                   emits: Vec<(&'static str, &'static str, serde_json::Value)>,
                   want: usize| async move {
        let eq = EventQueue::default();
        let stop = CancellationToken::new();
        let h = tokio::spawn(StoreWatcher::new(st.clone(), cfg).run(eq.clone(), stop.clone()));
        tokio::time::sleep(Duration::from_millis(25)).await;
        for (kind, tgt, payload) in emits {
            st.emit_event(&Caller::new("human:owner"), kind, tgt, Some(payload)).unwrap();
        }
        let mut got = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
        while tokio::time::Instant::now() < deadline {
            if let Some(ev) = eq.try_pop() {
                got.push((
                    ev.kind,
                    ev.payload["kind"].as_str().unwrap_or("").to_string(),
                    ev.payload["target"].as_str().unwrap_or("").to_string(),
                    ev.payload.get("turn").and_then(|v| v.as_bool()),
                ));
                if got.len() >= want {
                    // Brief extra poll to catch any leaked event.
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    while let Some(extra) = eq.try_pop() {
                        got.push((
                            extra.kind,
                            extra.payload["kind"].as_str().unwrap_or("").to_string(),
                            extra.payload["target"].as_str().unwrap_or("").to_string(),
                            extra.payload.get("turn").and_then(|v| v.as_bool()),
                        ));
                    }
                    break;
                }
            } else {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        stop.cancel();
        let _ = h.await;
        got
    };

    // 1. Default Swarm watcher drops `cancel` targeted at `agent:w2` even on a wildcard `targets: ["*"]`
    //    subscription instead of leaking it as a normal `store.event`, while delivering targeted `cancel`
    //    as `interrupt` and `shutdown` as `turn: false` control.
    let st1 = impromptu_store::in_memory_store();
    let cfg1 = with_swarm_watcher_defaults(StoreWatcherConfig {
        caller: Caller::new("agent:w1"),
        filter: StoreWatchFilter { targets: vec!["*".into()], ..Default::default() },
        since_seq: Some(0),
        ..Default::default()
    });
    let got1 = collect(
        st1,
        cfg1,
        vec![
            ("cancel", "agent:w2", json!({})),
            ("cancel", "agent:w1", json!({})),
            ("shutdown", "agent:w1", json!({})),
        ],
        2,
    )
    .await;
    assert_eq!(
        got1,
        vec![
            ("interrupt".into(), "cancel".into(), "agent:w1".into(), None),
            ("store.event".into(), "shutdown".into(), "agent:w1".into(), Some(false)),
        ],
        "untargeted cancel must be dropped, not leaked as regular store.event: {got1:?}"
    );

    // 2. Explicit custom `urgent_kinds`, `urgent_fields`, and `control_kinds` (and `[]` opt-outs)
    //    are preserved even when `SwarmWatcherHooks` is attached.
    let st2 = impromptu_store::in_memory_store();
    let cfg2 = with_swarm_watcher_defaults(StoreWatcherConfig {
        caller: Caller::new("agent:w1"),
        filter: StoreWatchFilter {
            targets: vec!["agent:w1".into()],
            kinds: vec!["chat".into(), "cancel".into(), "custom.irq".into()],
            urgent_kinds: Some(vec!["custom.irq".into()]),
            urgent_fields: Some(vec!["flash".into()]),
            control_kinds: Some(vec!["custom.halt".into()]),
            ..Default::default()
        },
        since_seq: Some(0),
        ..Default::default()
    });
    let got2 = collect(
        st2,
        cfg2,
        vec![
            ("cancel", "agent:w1", json!({ "urgent": true })),
            ("custom.irq", "agent:w1", json!({})),
            ("chat", "agent:w1", json!({ "flash": true })),
            ("shutdown", "agent:w1", json!({})),
            ("custom.halt", "agent:w1", json!({})),
        ],
        4,
    )
    .await;
    // EventQueue delivers priority `interrupt` items ahead of regular `store.event` items;
    // `cancel` (+ `urgent: true`) is delivered as a regular `store.event` (NOT `interrupt`),
    // `shutdown` is suppressed (not in `kinds` or `control_kinds`), and `custom.halt` arrives
    // as a `turn: false` control event.
    assert_eq!(
        got2,
        vec![
            ("interrupt".into(), "custom.irq".into(), "agent:w1".into(), None),
            ("interrupt".into(), "chat".into(), "agent:w1".into(), None),
            ("store.event".into(), "cancel".into(), "agent:w1".into(), Some(true)),
            ("store.event".into(), "custom.halt".into(), "agent:w1".into(), Some(false)),
        ],
        "SwarmWatcherHooks must not override explicit StoreWatchFilter urgent/control config: {got2:?}"
    );
}

#[test]
fn watcher_cursor_persists_silently_without_emitting_events() {
    use impromptu_swarm::{
        actor_cursor_set, actor_upsert, swarm_watcher_hooks, watcher_cursor_get,
        watcher_cursor_set, ActorUpsertReq,
    };

    let st = impromptu_store::in_memory_store();
    st.install_hook_plugin(&impromptu_swarm::Swarm::default()).unwrap();
    let hooks = swarm_watcher_hooks();
    actor_upsert(
        &st,
        &Caller::raw("agent:w1"),
        ActorUpsertReq {
            id: Some("w1".into()),
            handles: vec!["agent:w1".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // Legacy fallback: if `watcher_cursors` has no row yet, `cursor_get` falls back to `actor_cursor_get`.
    assert!(actor_cursor_set(&st, "w1", 7).unwrap());
    assert_eq!(hooks.cursor_get(&st, "agent:w1").unwrap(), Some(7));

    let seq_before = st.head_seq().unwrap();
    for seq in [42_u64, 99, 1234] {
        hooks.cursor_set(&st, "agent:w1", seq).unwrap();
        assert_eq!(hooks.cursor_get(&st, "agent:w1").unwrap(), Some(seq));
        assert_eq!(watcher_cursor_get(&st, "w1").unwrap(), Some(seq));
    }
    watcher_cursor_set(&st, "w1", 5678).unwrap();
    assert_eq!(hooks.cursor_get(&st, "agent:w1").unwrap(), Some(5678));

    // Silent persistence: updating watcher cursors must NEVER emit `events` / `node.put` rows.
    assert_eq!(st.head_seq().unwrap(), seq_before);

    // If a legacy caller explicitly advances `actor_cursor_set` past `watcher_cursors`, `cursor_get` honors the max.
    assert!(actor_cursor_set(&st, "w1", 9999).unwrap());
    assert_eq!(hooks.cursor_get(&st, "agent:w1").unwrap(), Some(9999));

    // Cross-actor isolation: `agent:attacker` must NOT overwrite or delete `agent:w1`'s `watcher_cursors` row.
    let err = st
        .table_put(
            &Caller::raw("agent:attacker"),
            &impromptu_swarm::WatcherCursor {
                id: "agent:w1".into(),
                last_seq: 0,
                updated_at: 0,
            },
            None,
            true,
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("self-pk table"), "expected self-pk rejection, got: {err}");
    assert_eq!(hooks.cursor_get(&st, "agent:w1").unwrap(), Some(9999));

    // `actor_delete` deletes the `watcher_cursors` row atomically so respawns do not inherit stale cursors.
    assert!(impromptu_swarm::actor_delete(&st, &impromptu_store::human_caller(), "w1").unwrap());
    assert_eq!(watcher_cursor_get(&st, "w1").unwrap(), None);
}

pub(super) async fn emit_synthetic_turn_error(
    st: &impromptu_store::Store,
    principal: &str,
    role: Option<&str>,
    trigger_payload: serde_json::Value,
    err_msg: &str,
) {
    let mut ctx = Context::default();
    let _relay = attach_error_escalation(&mut ctx, Some(st), Some(principal), role, None);
    let done = Arc::new(tokio::sync::Notify::new());
    let done_hook = Arc::clone(&done);
    ctx.on("test-turn-done", ["turn.done"], move |_, _| {
        done_hook.notify_one();
        async { Ok(impromptu_core::Output::default()) }
    });
    let err_owned = err_msg.to_string();
    ctx.source(move |sink, _| {
        let trig_c = trigger_payload.clone();
        let err_c = err_owned.clone();
        async move {
            sink.push(Event::new("turn.start", trig_c));
            sink.push(Event::new("turn.error", json!({ "turn": 1, "error": err_c })));
            sink.push(Event::new(
                "turn.done",
                json!({ "turn": 1, "status": "error", "final_text": err_c }),
            ));
        }
    });
    let cancel = ctx.cancel.clone();
    let handle = tokio::spawn(async move { ctx.run().await });
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), done.notified()).await;
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    cancel.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn conversational_turn_error_threads_on_root_for_nested_reply_and_wake_deliver_items() {
    use impromptu_store::{in_memory_store, Handle, NodePutReq};
    use impromptu_swarm::{channel_create, reply_in_store, ChannelCreateReq, ReplyReq};

    let st = in_memory_store();
    st.install_hook_plugin(&impromptu_swarm::Swarm::default()).unwrap();
    let human = impromptu_store::human_caller();
    let _ = channel_create(&st, &human, ChannelCreateReq { name: "jax-native".into(), description: None });

    let root_id = "msg-01a29a13-9c20-7019-b8fb-d1eb19c5a1ff";
    let root = st
        .node_put(
            &human,
            NodePutReq {
                id: Some(root_id.into()),
                tags: vec!["message".into(), "channel:jax-native".into()],
                body: json!({
                    "body": "Root question for @lead",
                    "channel": "jax-native",
                    "author": "human"
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let r1 = reply_in_store(
        &st,
        &human,
        ReplyReq {
            body: "First reply".into(),
            node_id: Some(root.id.clone()),
            thread_id: Some(root.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    // Seed an unflattened legacy reply-to-reply (`reply_to: r1.message.id`, no `thread_id`)
    // so `walk_to_thread_root` exercises multi-hop parent walking.
    let r2 = st
        .node_put(
            &human,
            NodePutReq {
                id: Some("msg-legacy-nested-r2".into()),
                tags: vec!["message".into(), "channel:jax-native".into()],
                body: json!({
                    "body": "Nested reply @lead",
                    "channel": "jax-native",
                    "reply_to": r1.message.id,
                    "author": "human"
                }),
                expected_version: None,
            },
        )
        .unwrap();
    st.edge_put_kind(&human, &r2.id, &Handle::Node(r1.message.id.clone()), impromptu_swarm::EDGE_KIND_REPLIES_TO).unwrap();
    let goal_ignored = st
        .node_put(
            &human,
            NodePutReq {
                id: Some("goal-ignored".into()),
                tags: vec!["goal".into(), "channel:jax-native".into()],
                body: json!({ "title": "Non-conversational goal", "channel": "jax-native" }),
                expected_version: None,
            },
        )
        .unwrap();

    let _ = register_agent_spec(&st, "lead", Some("lead"), &StoreAgentSpec::default(), None);
    let _ = register_agent_spec(&st, "lead2", Some("lead"), &StoreAgentSpec::default(), None);

    // 1. Triggered by a `[store ...]` turn referencing nested reply `r2`:
    //    error must land on `root.id` (`thread_id == root.id`, `node_id == root.id`), not as a
    //    new top-level card and not attached under `r2`.
    emit_synthetic_turn_error(
        &st,
        "lead",
        Some("lead"),
        json!({
            "turn": 1,
            "user_input": format!("[store seq=42 kind=node.put] {}", json!({ "node_id": r2.id }))
        }),
        "429 RESOURCE_EXHAUSTED",
    )
    .await;

    let root_handle = Handle::Node(root.id.clone()).as_str();
    let r2_handle = Handle::Node(r2.id.clone()).as_str();
    let r2_edges = st.edge_list(None, Some(&r2_handle)).unwrap();
    assert!(r2_edges.is_empty(), "error reply must not attach directly to nested reply r2: {r2_edges:?}");

    let root_edges = st.edge_list(None, Some(&root_handle)).unwrap();
    let err_nodes: Vec<_> = root_edges
        .iter()
        .filter_map(|e| st.node_get(&e.src).ok().flatten())
        .filter(|n| n.owner == "agent:lead")
        .collect();
    assert_eq!(err_nodes.len(), 1, "expected 1 error reply on root, got: {err_nodes:?}");
    let err1 = &err_nodes[0];
    assert!(err1.has_tag("message"));
    assert!(err1.has_tag("channel:jax-native"));
    assert_eq!(err1.body["thread_id"], json!(root.id));
    assert_eq!(err1.body["node_id"], json!(root.id));
    assert_eq!(err1.body["channel"], json!("jax-native"));

    // 2. Triggered by a coalesced `wake.deliver` envelope carrying `[goal-ignored, r2]`:
    //    must skip the threadless goal item, extract `r2.id`, and resolve to `root.id`.
    emit_synthetic_turn_error(
        &st,
        "lead2",
        Some("lead"),
        json!({
            "turn": 1,
            "kind": "wake.deliver",
            "source": "store:wake.deliver",
            "items": [
                { "kind": "goal", "node_id": goal_ignored.id },
                { "kind": "reply", "node_id": r2.id, "thread_id": root.id }
            ],
            "user_input": "2 new items arrived while busy"
        }),
        "503 UNAVAILABLE",
    )
    .await;

    let lead2_errs: Vec<_> = st
        .edge_list(None, Some(&root_handle))
        .unwrap()
        .into_iter()
        .filter_map(|e| st.node_get(&e.src).ok().flatten())
        .filter(|n| n.owner == "agent:lead2")
        .collect();
    assert_eq!(lead2_errs.len(), 1, "expected lead2 error on root via coalesced wake.deliver items");
    assert_eq!(lead2_errs[0].body["thread_id"], json!(root.id));
    assert_eq!(lead2_errs[0].body["channel"], json!("jax-native"));
}

#[tokio::test]
async fn reply_in_store_auto_derives_root_thread_and_preserves_isolated_branch_containment() {
    use impromptu_store::{in_memory_store, Handle, NodePutReq};
    use impromptu_swarm::{
        channel_create, fork_conversation, reply_in_store, BranchSummary, ChannelCreateReq,
        ConversationMessage, ForkReq, ReplyReq,
    };

    let st = in_memory_store();
    st.install_hook_plugin(&impromptu_swarm::Swarm::default()).unwrap();
    let human = impromptu_store::human_caller();
    let _ = channel_create(&st, &human, ChannelCreateReq { name: "jax-native".into(), description: None });

    let root = st
        .node_put(
            &human,
            NodePutReq {
                id: Some("msg-root-branch-test".into()),
                tags: vec!["message".into(), "channel:jax-native".into()],
                body: json!({ "body": "Root post", "channel": "jax-native" }),
                expected_version: None,
            },
        )
        .unwrap();
    let r1 = reply_in_store(
        &st,
        &human,
        ReplyReq {
            body: "Parent reply".into(),
            node_id: Some(root.id.clone()),
            thread_id: Some(root.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();

    // 1. `reply_in_store(node_id: Some(r1.id), thread_id: None)` on a user channel thread
    //    auto-derives `thread_id == root.id`, preserves channel, and edges onto `root.id`.
    let r2 = reply_in_store(
        &st,
        &Caller::new("lead"),
        ReplyReq {
            body: "Reply targeting r1 without explicit thread_id".into(),
            node_id: Some(r1.message.id.clone()),
            thread_id: None,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r2.message.body["thread_id"], json!(root.id));
    assert_eq!(r2.message.body["node_id"], json!(r1.message.id));
    assert_eq!(r2.message.body["channel"], json!("jax-native"));
    assert_eq!(
        ConversationMessage::from_node(&r2.message).unwrap().thread_id.as_deref(),
        Some(root.id.as_str())
    );
    let r2_edges = st.edge_list(Some(&r2.message.id), None).unwrap();
    assert!(
        r2_edges.iter().any(|e| e.dst == Handle::Node(root.id.clone()).as_str()),
        "expected reply edge onto root.id, got: {r2_edges:?}"
    );

    // 2. Isolated branch: replying to a branch message with `thread_id: None` stays anchored to
    //    the branch (`isolated_branch = true`), with no `channel:main` leak and `ev_target = node:<branch>`.
    let branch_out = fork_conversation(
        &st,
        &human,
        ForkReq {
            parent_id: root.id.clone(),
            branch_anchor: Some(r1.message.id.clone()),
            branch_id: Some("branch-isolated-1".into()),
            title: Some("Private branch".into()),
            summary: Some(BranchSummary {
                summary: "Private investigation".into(),
                lessons: vec!["Keep isolated".into()],
                abandoned_attempts: Vec::new(),
                open_questions: Vec::new(),
            }),
            wake_targets: vec!["agent:branch-worker".into()],
            store: None,
        },
    )
    .unwrap();
    let br_m1 = reply_in_store(
        &st,
        &human,
        ReplyReq {
            body: "First branch message".into(),
            thread_id: Some(branch_out.branch.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let br_m2 = reply_in_store(
        &st,
        &human,
        ReplyReq {
            body: "Follow-up inside branch without thread_id".into(),
            node_id: Some(br_m1.message.id.clone()),
            thread_id: None,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(br_m2.message.body["thread_id"], json!(branch_out.branch.id));
    assert!(br_m2.message.body.get("channel").is_none());
    assert!(!br_m2.message.has_tag("channel:main"));
    assert_eq!(br_m2.event.target, Handle::Node(branch_out.branch.id.clone()).as_str());

    // 3. Turn failure on `br_m2` stays inside `branch-isolated-1` (no `human:owner`, no `main`).
    let _ = register_agent_spec(&st, "branch-worker", Some("worker"), &StoreAgentSpec::default(), None);
    emit_synthetic_turn_error(
        &st,
        "branch-worker",
        Some("worker"),
        json!({ "turn": 1, "kind": "wake.deliver", "items": [{ "node_id": br_m2.message.id }] }),
        "branch model error",
    )
    .await;

    let branch_errs: Vec<_> = st
        .edge_list(None, Some(&Handle::Node(branch_out.branch.id.clone()).as_str()))
        .unwrap()
        .into_iter()
        .filter_map(|e| st.node_get(&e.src).ok().flatten())
        .filter(|n| n.owner == "agent:branch-worker")
        .collect();
    assert_eq!(branch_errs.len(), 1, "expected 1 error notice inside isolated branch");
    assert_eq!(branch_errs[0].body["thread_id"], json!(branch_out.branch.id));
    assert!(branch_errs[0].body.get("channel").is_none());
    assert!(branch_errs[0].body.get("to").is_none());
    assert!(!branch_errs[0].has_tag("channel:main"));
    assert!(
        !st.edge_list(None, Some(&Handle::Node(root.id).as_str()))
            .unwrap()
            .into_iter()
            .filter_map(|e| st.node_get(&e.src).ok().flatten())
            .any(|n| n.owner == "agent:branch-worker"),
        "isolated branch error must never leak onto parent root thread"
    );
}

#[tokio::test]
async fn conversational_turn_error_routes_task_wake_to_flywheel_thread_and_skips_threadless_wakes() {
    use impromptu_store::{in_memory_store, Handle, NodePutReq, NodeQuery};
    use impromptu_swarm::{channel_create, ChannelCreateReq};

    let st = in_memory_store();
    st.install_hook_plugin(&impromptu_swarm::Swarm::default()).unwrap();
    let human = impromptu_store::human_caller();
    let _ = channel_create(&st, &human, ChannelCreateReq { name: "jax-native".into(), description: None });
    let store_caller = Caller::raw("store");
    let _ = st
        .node_put(
            &store_caller,
            NodePutReq {
                id: Some("channel:imp::flywheel".into()),
                tags: vec!["channel".into(), "plugin_channel".into()],
                body: json!({
                    "source": "plugin",
                    "plugin": "flywheel",
                    "enabled": true,
                    "show_in_chat": true
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let user_root = st
        .node_put(
            &human,
            NodePutReq {
                id: Some("user-root-1".into()),
                tags: vec!["message".into(), "channel:jax-native".into()],
                body: json!({ "body": "User thread", "channel": "jax-native" }),
                expected_version: None,
            },
        )
        .unwrap();
    let fw_root = st
        .node_put(
            &store_caller,
            NodePutReq {
                id: Some("fw-root-1".into()),
                tags: vec!["message".into(), "channel:imp::flywheel".into()],
                body: json!({ "body": "[task] task-49 created", "channel": "imp::flywheel" }),
                expected_version: None,
            },
        )
        .unwrap();
    let task_with_fw = st
        .node_put(
            &store_caller,
            NodePutReq {
                id: Some("task-49".into()),
                tags: vec!["task".into(), "channel:imp::flywheel".into()],
                body: json!({
                    "title": "Internal flywheel task",
                    "channel": "imp::flywheel",
                    "thread_id": user_root.id,
                    "flywheel_thread_id": fw_root.id
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let task_cross_leak = st
        .node_put(
            &store_caller,
            NodePutReq {
                id: Some("task-50".into()),
                tags: vec!["task".into(), "channel:imp::flywheel".into()],
                body: json!({
                    "title": "Task pointing only to user thread",
                    "channel": "imp::flywheel",
                    "thread_id": user_root.id
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let threadless_goal = st
        .node_put(
            &human,
            NodePutReq {
                id: Some("goal-1".into()),
                tags: vec!["goal".into(), "channel:jax-native".into()],
                body: json!({ "title": "Goal without thread", "channel": "jax-native" }),
                expected_version: None,
            },
        )
        .unwrap();

    let _ = register_agent_spec(&st, "worker-fw", Some("worker"), &StoreAgentSpec::default(), None);

    // 1. Task with detached `flywheel_thread_id` posts error into `imp::flywheel`, never `jax-native`.
    emit_synthetic_turn_error(
        &st,
        "worker-fw",
        Some("worker"),
        json!({ "turn": 1, "kind": "wake.deliver", "items": [{ "node_id": task_with_fw.id }] }),
        "model timeout",
    )
    .await;

    let fw_edges = st.edge_list(None, Some(&Handle::Node(fw_root.id.clone()).as_str())).unwrap();
    assert_eq!(fw_edges.len(), 1, "expected error reply inside imp::flywheel thread");
    let fw_err = st.node_get(&fw_edges[0].src).unwrap().unwrap();
    assert_eq!(fw_err.body["channel"], json!("imp::flywheel"));
    assert_eq!(fw_err.body["thread_id"], json!(fw_root.id));

    // 2. Task on `imp::flywheel` without `flywheel_thread_id` must NOT cross-post onto `user-root-1`,
    //    even when the coalesced wake envelope also carries a top-level `thread_id` hint.
    emit_synthetic_turn_error(
        &st,
        "worker-fw",
        Some("worker"),
        json!({
            "turn": 2,
            "kind": "wake.deliver",
            "thread_id": user_root.id,
            "items": [{ "node_id": task_cross_leak.id, "thread_id": user_root.id }]
        }),
        "model timeout",
    )
    .await;

    // 3. Threadless `goal` wake must not emit any orphan `message` node anywhere.
    let msgs_before = st.node_query(NodeQuery {
        tags: vec!["message".into()],
        ..Default::default()
    }).unwrap().len();
    emit_synthetic_turn_error(
        &st,
        "worker-fw",
        Some("worker"),
        json!({ "turn": 3, "kind": "wake.deliver", "items": [{ "node_id": threadless_goal.id }] }),
        "model timeout",
    )
    .await;
    let msgs_after = st.node_query(NodeQuery {
        tags: vec!["message".into()],
        ..Default::default()
    }).unwrap().len();
    assert_eq!(msgs_before, msgs_after);
    assert!(
        st.edge_list(None, Some(&Handle::Node(user_root.id).as_str())).unwrap().is_empty(),
        "internal task wakes must never leak error replies into user-root-1"
    );
}

}

const SCOPED_CHILD_PROBE_ENV: &str = "IMP_TEST_SCOPED_CHILD_PROBE";

#[tokio::test]
async fn scoped_child_resurrection_probe_entry() {
    let Ok(spec_raw) = std::env::var(SCOPED_CHILD_PROBE_ENV) else {
        return;
    };
    let cfg: serde_json::Value = serde_json::from_str(&spec_raw).unwrap();
    let db = std::path::PathBuf::from(cfg["db"].as_str().unwrap());
    let principal = cfg["principal"].as_str().unwrap();
    let role = cfg["role"].as_str();
    let mode = cfg["mode"].as_str().unwrap();
    let store = impromptu_store::open_store_path(&db).unwrap();
    impromptu_swarm::configure_swarm_store(&store);
    let agent_spec = StoreAgentSpec {
        model: Some("probe/m".into()),
        command: Some("imp".into()),
        args: vec!["--principal".into(), principal.into()],
        cwd: db.parent().map(std::path::Path::to_path_buf),
    };
    let res: Result<(), String> = match mode {
        "register_agent_spec" => {
            register_agent_spec(&store, principal, role, &agent_spec, Some("probe/m"))
        }
        "wire_lifecycle" => {
            let cfg_p = db.parent().unwrap().join(format!("probe-{principal}.toml"));
            std::fs::write(&cfg_p, format!("[store]\npath = {:?}\n", db.to_string_lossy()))
                .unwrap();
            let mut ctx = Context::default();
            wire_store_agent_lifecycle(
                &mut ctx,
                StoreWiringOpts {
                    cfg_path: Some(&cfg_p),
                    principal: Some(principal),
                    role,
                    register_spec: Some(agent_spec),
                    ..Default::default()
                },
            )
            .map(|_| ())
        }
        "agent_upsert_tool" => {
            invoke_registered_agent_tool(&store, principal, "agent_upsert", json!({ "meta": { "zombie": true } }))
                .await
                .map(|_| ())
        }
        other => panic!("unknown probe mode: {other}"),
    };
    if let Err(err) = res {
        eprintln!("{err}");
        std::process::exit(42);
    }
}

fn run_scoped_child_probe(
    db: &std::path::Path,
    principal: &str,
    role: Option<&str>,
    mode: &str,
) -> Result<(), String> {
    let payload = json!({
        "db": db.to_string_lossy(),
        "principal": principal,
        "role": role,
        "mode": mode,
    });
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "scoped_child_resurrection_probe_entry", "--nocapture"])
        .env(SCOPED_CHILD_PROBE_ENV, payload.to_string())
        .env(
            impromptu_store::STORE_AUTH_TOKEN_ENV,
            format!("agent:{principal}.{}", "a".repeat(64)),
        )
        .output()
        .unwrap();
    if out.status.success() {
        Ok(())
    } else {
        assert_eq!(
            out.status.code(),
            Some(42),
            "unexpected probe crash: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

async fn invoke_registered_agent_tool(
    store: &impromptu_store::Store,
    principal: &str,
    name: &str,
    args: serde_json::Value,
) -> Result<impromptu_core::Output, String> {
    let mut ctx = Context::new();
    let router = impromptu_store::StoreRouter::new(store.clone(), Caller::new(principal));
    impromptu_swarm::register_agent_tools(&mut ctx, &router);
    let func = ctx.funcs.into_iter().find(|f| f.name == name).unwrap();
    func.invoke(impromptu_core::Input::new(name, Event::new("tool.call", args), 1), None).await
}

async fn assert_all_late_writes_fenced(
    store: &impromptu_store::Store,
    db: &std::path::Path,
    tape: &std::path::Path,
    id: &str,
) {
    use impromptu_swarm::activity::clear_interrupted_turn;
    use impromptu_swarm::{
        actor_cursor_set, actor_merge_meta, actor_patch_meta, actor_patch_spec,
        promote_turn_activity, promote_turn_thinking, record_actor_turn_checkpoint,
        record_turn_end, record_turn_start, record_turn_tool_call, set_working_on,
        touch_actor_heartbeat, touch_actor_heartbeat_online_if, TurnCheckpoint, META_ACTIVE_TURN,
        META_LIFECYCLE, META_RETIRED,
    };

    let caller = Caller::new(id);
    touch_actor_heartbeat(store, id);
    touch_actor_heartbeat_online_if(store, id, || true);
    assert!(record_turn_start(store, id, &json!({ "node_id": "task-1" }), Some(7))
        .unwrap()
        .is_none());
    assert!(promote_turn_thinking(store, id).unwrap().is_none());
    assert!(promote_turn_activity(store, id).unwrap().is_none());
    assert!(record_turn_tool_call(store, id, Some("shell")).unwrap().is_none());
    assert!(record_turn_end(store, id, Some(9)).unwrap().is_none());
    assert!(clear_interrupted_turn(store, id).unwrap().is_none());
    let cp = TurnCheckpoint {
        status: Some("completed".into()),
        turn: Some(1),
        session_id: Some("sess-late".into()),
        tape_path: Some(tape.to_string_lossy().into_owned()),
        trace_id: None,
        prefix_path: None,
    };
    assert!(!record_actor_turn_checkpoint(store, id, &cp).unwrap());
    assert!(!actor_cursor_set(store, id, 99).unwrap());
    assert!(actor_patch_meta(
        store,
        &caller,
        id,
        [(META_ACTIVE_TURN.into(), Some(json!(true)))],
        None,
    )
    .unwrap()
    .is_none());
    if actor_get(store, id).unwrap().as_ref().is_some_and(impromptu_swarm::is_retired_actor) {
        assert!(!actor_merge_meta(store, &caller, "custom", json!("late")).unwrap());
        assert!(actor_patch_meta(
            store,
            &caller,
            id,
            [
                (META_RETIRED.into(), None),
                (META_LIFECYCLE.into(), None),
                ("status".into(), None),
                ("tags".into(), Some(json!(["standing"]))),
            ],
            None,
        )
        .unwrap()
        .is_none());
        assert!(actor_patch_spec(
            store,
            &caller,
            id,
            [("keep_alive".into(), Some(json!(true))), ("tags".into(), Some(json!(["standing"])))],
            None,
        )
        .unwrap()
        .is_none());
    }
    assert!(set_working_on(store, &caller, Some("task-1")).is_err());
    assert!(set_working_on(store, &caller, None).is_err());
    assert!(invoke_registered_agent_tool(
        store,
        id,
        "set_working_on",
        json!({ "working_on": "task-1" }),
    )
    .await
    .is_err());
    assert!(actor_upsert(
        store,
        &caller,
        ActorUpsertReq {
            id: Some(id.into()),
            tags: vec!["standing".into()],
            working_on: Some("task-1".into()),
            meta: Some(json!({ "status": "online" })),
            ..Default::default()
        },
    )
    .is_err());
    assert!(invoke_registered_agent_tool(
        store,
        id,
        "agent_upsert",
        json!({
            "id": id,
            "tags": ["standing"],
            "working_on": "task-1",
            "meta": { "status": "online" },
            "expected_version": actor_get(store, id).unwrap().map_or(0, |a| a.version),
        }),
    )
    .await
    .is_err());
    let reg_err = run_scoped_child_probe(db, id, Some("worker"), "register_agent_spec")
        .expect_err("scoped child register_agent_spec must fail closed");
    assert!(reg_err.contains("permission denied"), "got {reg_err}");
    let wire_err = run_scoped_child_probe(db, id, Some("worker"), "wire_lifecycle")
        .expect_err("scoped child wire_store_agent_lifecycle must fail closed");
    assert!(wire_err.contains("permission denied"), "got {wire_err}");
}

#[tokio::test]
async fn retired_stopped_paged_and_deleted_actors_resist_resurrection_until_authorized_respawn() {
    use impromptu_store::{
        connect_in_process_authenticated_for_test, human_caller, mint_store_auth_token,
        open_store_path, store_caller, CommitOp, MemoryStoreServerOpener, SharedStoreOpener, Store,
        StoreOpenParams, StoreServerAuth, StoreServerOpener,
    };
    use impromptu_swarm::{
        actor_delete, actor_patch_meta, actor_upsert_host_spawn, configure_swarm_store,
        eval_actor_liveness, is_retired_actor, mark_actor_retired_as, record_turn_end,
        record_turn_start, roster_agent_list, set_working_on, META_MANUALLY_STOPPED, META_RETIRED,
        META_RETIRED_AT_MS, META_RETIRED_REASON, TAG_EPHEMERAL, TAG_OFFLINE, TAG_RETIRED,
        TAG_STATUS_STARTING,
    };

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("resurrection_fence.db");
    let tape = dir.path().join("sess-late.jsonl");
    std::fs::write(
        &tape,
        "{\"id\":\"sess-late:turn-1\",\"session\":\"sess-late\",\"ts_ms\":2,\"kind\":\"turn.done\",\"input\":{\"turn\":1,\"steps\":1,\"status\":\"completed\"},\"output\":{\"reply\":\"ok\"},\"duration_ms\":0}\n",
    )
    .unwrap();

    let store = open_store_path(&db).unwrap();
    configure_swarm_store(&store);

    // Never-registered actor: `set_working_on` and scoped-child `register_agent_spec` fail closed.
    assert!(set_working_on(&store, &Caller::new("w-ghost-a1"), Some("task-1")).is_err());
    assert!(run_scoped_child_probe(&db, "w-ghost-a1", Some("worker"), "register_agent_spec").is_err());
    assert!(actor_get(&store, "w-ghost-a1").unwrap().is_none());

    // 1. Retired ephemeral worker resists all 7 late presence/self-upsert/scoped-boot paths,
    //    while preserving post-exit workspace-GC & manual-stop patches (`spawn_ext.rs:475,538`).
    let wid = "w-task-6743-a1";
    let w_caller = Caller::new(wid);
    actor_upsert_host_spawn(
        &store,
        &w_caller,
        ActorUpsertReq {
            id: Some(wid.into()),
            tags: vec![TAG_EPHEMERAL.into(), "ephemeral_for:task-1".into()],
            handles: vec!["role:worker".into()],
            spec: Some(json!({ "command": "imp", "args": ["--principal", wid] })),
            meta: Some(json!({ "ephemeral": true })),
            working_on: Some("task-1".into()),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    let spawn_hb = actor_get(&store, wid).unwrap().unwrap().heartbeat_ms.expect("spawn heartbeat");

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert!(mark_actor_retired_as(&store, Some(&w_caller), wid, Some("task_done")).unwrap());
    let retired_snap = actor_get(&store, wid).unwrap().unwrap();
    assert!(retired_snap.offline && is_retired_actor(&retired_snap));
    assert_eq!(retired_snap.heartbeat_ms, Some(spawn_hb));
    let retired_at_ms = retired_snap.meta.get(META_RETIRED_AT_MS).and_then(|v| v.as_i64()).unwrap();
    assert!(retired_at_ms > spawn_hb);
    assert!(retired_snap.working_on.is_none());

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert_all_late_writes_fenced(&store, &db, &tape, wid).await;

    let after_retire_race = actor_get(&store, wid).unwrap().unwrap();
    assert!(after_retire_race.offline && is_retired_actor(&after_retire_race));
    assert!(after_retire_race.tags.contains(&TAG_OFFLINE.to_string()));
    assert!(after_retire_race.tags.contains(&TAG_RETIRED.to_string()));
    assert_eq!(after_retire_race.heartbeat_ms, Some(spawn_hb));
    assert_eq!(after_retire_race.version, retired_snap.version);
    assert_eq!(after_retire_race.meta.get(META_RETIRED), Some(&json!(true)));
    assert_eq!(after_retire_race.meta.get(META_RETIRED_AT_MS), Some(&json!(retired_at_ms)));
    assert_eq!(after_retire_race.meta.get(META_RETIRED_REASON), Some(&json!("task_done")));
    assert!(!after_retire_race.is_turn_active());
    assert!(after_retire_race.working_on.is_none());
    assert!(!eval_actor_liveness(&after_retire_race, 120, store.now_ms()).0);
    assert!(roster_agent_list(&store, 120, store.now_ms()).unwrap().is_empty());

    // Post-exit workspace-GC & manual-stop patches still succeed without touching heartbeat/offline.
    let gc_patched = actor_patch_meta(
        &store,
        &w_caller,
        wid,
        [
            ("workspace_id".into(), Some(json!("ws-6743"))),
            ("workspace_uri".into(), Some(json!("git:///tmp/ws-6743"))),
            ("workspace_backend".into(), Some(json!("git"))),
            (META_MANUALLY_STOPPED.into(), Some(json!(true))),
        ],
        None,
    )
    .unwrap()
    .expect("workspace-GC metadata patch preserved on retired actor");
    assert_eq!(gc_patched.meta.get("workspace_id"), Some(&json!("ws-6743")));
    assert_eq!(gc_patched.meta.get(META_MANUALLY_STOPPED), Some(&json!(true)));
    assert_eq!(gc_patched.heartbeat_ms, Some(spawn_hb));
    assert!(gc_patched.offline && is_retired_actor(&gc_patched));
    assert!(actor_patch_meta(
        &store,
        &w_caller,
        wid,
        [(META_MANUALLY_STOPPED.into(), Some(json!(false)))],
        None,
    )
    .unwrap()
    .is_none());
    let unstopped = actor_patch_meta(
        &store,
        &w_caller,
        wid,
        [(META_MANUALLY_STOPPED.into(), None)],
        None,
    )
    .unwrap()
    .expect("clearing stale manually_stopped preserved on retired actor");
    assert_eq!(unstopped.meta.get(META_MANUALLY_STOPPED), None);
    assert_eq!(unstopped.heartbeat_ms, Some(spawn_hb));
    assert!(unstopped.offline && is_retired_actor(&unstopped));

    // Privileged `human:*` metadata patch still works on retired actor without flipping online.
    let human_patched = actor_patch_meta(
        &store,
        &human_caller(),
        wid,
        [("audit_note".into(), Some(json!("checked")))],
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(human_patched.meta.get("audit_note"), Some(&json!("checked")));
    assert_eq!(human_patched.heartbeat_ms, Some(spawn_hb));
    assert!(human_patched.offline && is_retired_actor(&human_patched));

    // 2. Paged-out and manually-stopped actors also stay offline with unchanged `heartbeat_ms`.
    for (id, meta, extra_tags) in [
        ("paged-worker", json!({ "paged_out": true, "status": "paged_out" }), vec!["paged_out"]),
        ("stopped-worker", json!({ META_MANUALLY_STOPPED: true }), vec![]),
    ] {
        let initial = actor_upsert_host_spawn(
            &store,
            &Caller::new(id),
            ActorUpsertReq {
                id: Some(id.into()),
                tags: extra_tags.into_iter().map(str::to_string).collect(),
                handles: vec!["role:worker".into()],
                meta: Some(meta),
                ..Default::default()
            },
            &["role:worker".into()],
        )
        .unwrap();
        mark_actor_offline(&store, id);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        assert_all_late_writes_fenced(&store, &db, &tape, id).await;
        let check = actor_get(&store, id).unwrap().unwrap();
        assert!(check.offline && !check.is_turn_active() && check.working_on.is_none());
        assert_eq!(check.heartbeat_ms, initial.heartbeat_ms);
        assert!(!eval_actor_liveness(&check, 120, store.now_ms()).0);
    }

    // Active host page-in (`before_spawn` cleared `offline` + stamped `status:starting` while
    // retaining `paged_out` until `after_started`) lets the booting scoped child register cleanly.
    actor_upsert_host_spawn(
        &store,
        &Caller::new("paged-worker"),
        ActorUpsertReq {
            id: Some("paged-worker".into()),
            tags: vec![TAG_STATUS_STARTING.into(), "paged_out".into()],
            handles: vec!["role:worker".into()],
            spec: Some(json!({ "command": "imp", "args": ["--principal", "paged-worker"] })),
            meta: Some(json!({ "paged_out": true })),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    run_scoped_child_probe(&db, "paged-worker", Some("worker"), "register_agent_spec")
        .expect("scoped child boot during active host page-in must succeed");
    let paged_in = actor_get(&store, "paged-worker").unwrap().unwrap();
    assert!(!paged_in.offline);
    assert!(!paged_in.tags.contains(&"paged_out".to_string()));
    assert!(paged_in.meta.get("paged_out").is_none());

    // Plain `TAG_OFFLINE` actor also cannot be flipped back online by a late `set_working_on`.
    mark_actor_offline(&store, "paged-worker");
    let offline_hb = actor_get(&store, "paged-worker").unwrap().unwrap().heartbeat_ms;
    assert!(set_working_on(&store, &Caller::new("paged-worker"), Some("task-1")).is_err());
    assert!(set_working_on(&store, &Caller::new("paged-worker"), None).is_err());
    let still_offline = actor_get(&store, "paged-worker").unwrap().unwrap();
    assert!(still_offline.offline && still_offline.working_on.is_none());
    assert_eq!(still_offline.heartbeat_ms, offline_hb);

    // 3. Legitimate host respawn reactivates retired `wid`; then `actor_delete` fences all paths
    //    (including forged `EmitEvent("node.put")`, scoped RPC `actor_upsert_host_spawn(..., &[])`,
    //    and >5,000-event multi-window tombstone scan), followed by clean host & human/store respawn.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let reactivated = actor_upsert_host_spawn(
        &store,
        &w_caller,
        ActorUpsertReq {
            id: Some(wid.into()),
            tags: vec![TAG_EPHEMERAL.into(), "ephemeral_for:task-1".into()],
            handles: vec!["role:worker".into()],
            spec: Some(json!({ "command": "imp", "args": ["--principal", wid] })),
            meta: Some(json!({ "ephemeral": true })),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    assert!(!reactivated.offline && !is_retired_actor(&reactivated));
    assert!(reactivated.meta.get(META_RETIRED).is_none());
    assert!(reactivated.meta.get(META_RETIRED_AT_MS).is_none());
    assert!(reactivated.meta.get(META_RETIRED_REASON).is_none());
    assert!(reactivated.heartbeat_ms.unwrap() > spawn_hb);
    run_scoped_child_probe(&db, wid, Some("worker"), "register_agent_spec").unwrap();
    assert!(record_turn_start(&store, wid, &json!({ "node_id": "task-1" }), Some(10))
        .unwrap()
        .is_some());
    assert_eq!(
        set_working_on(&store, &w_caller, Some("task-1")).unwrap().working_on.as_deref(),
        Some("task-1")
    );
    assert!(record_turn_end(&store, wid, Some(10)).unwrap().is_some());
    assert!(impromptu_swarm::record_actor_turn_checkpoint(
        &store,
        wid,
        &impromptu_swarm::TurnCheckpoint {
            status: Some("completed".into()),
            turn: Some(1),
            session_id: Some("sess-late".into()),
            tape_path: Some(tape.to_string_lossy().into_owned()),
            trace_id: None,
            prefix_path: None,
        },
    )
    .unwrap());

    // Authenticated scoped-child RPC session cannot bypass reactivation/recreation even by
    // calling `actor_upsert_host_spawn(..., &[])` directly (server rejects protected lifecycle).
    let rpc_opener: Arc<dyn StoreServerOpener> =
        Arc::new(SharedStoreOpener::new(MemoryStoreServerOpener));
    let secret = [7u8; 32];
    let srv_auth = StoreServerAuth::with_secret(secret, Some("fence-scope".into()))
        .with_primary_target(":memory:");
    let admin_tok: String = secret.iter().map(|b| format!("{b:02x}")).collect();
    let child_tok =
        mint_store_auth_token(&secret, Some("fence-scope"), &format!("agent:{wid}")).unwrap();
    let admin_rpc = Store::from_backend(Arc::new(
        connect_in_process_authenticated_for_test(
            Arc::clone(&rpc_opener),
            srv_auth.clone(),
            Some(admin_tok),
            StoreOpenParams { target: ":memory:".into(), ..Default::default() },
        )
        .unwrap(),
    ));
    configure_swarm_store(&admin_rpc);
    let child_rpc = Store::from_backend(Arc::new(
        connect_in_process_authenticated_for_test(
            Arc::clone(&rpc_opener),
            srv_auth,
            Some(child_tok),
            StoreOpenParams { target: ":memory:".into(), ..Default::default() },
        )
        .unwrap(),
    ));
    configure_swarm_store(&child_rpc);
    actor_upsert_host_spawn(
        &admin_rpc,
        &w_caller,
        ActorUpsertReq { id: Some(wid.into()), ..Default::default() },
        &["role:worker".into()],
    )
    .unwrap();
    assert!(mark_actor_retired_as(&admin_rpc, Some(&w_caller), wid, Some("r1_done")).unwrap());
    assert!(actor_upsert_host_spawn(
        &child_rpc,
        &w_caller,
        ActorUpsertReq { id: Some(wid.into()), ..Default::default() },
        &[],
    )
    .is_err());
    assert!(is_retired_actor(&actor_get(&admin_rpc, wid).unwrap().unwrap()));
    assert!(actor_delete(&admin_rpc, &human_caller(), wid).unwrap());
    assert!(actor_upsert_host_spawn(
        &child_rpc,
        &w_caller,
        ActorUpsertReq { id: Some(wid.into()), ..Default::default() },
        &[],
    )
    .is_err());
    assert!(actor_get(&admin_rpc, wid).unwrap().is_none());

    // Delete `wid` on SQLite (after pruning prior events) and verify all late writes leave `None`.
    let pre_delete_head = store.head_seq().unwrap();
    let _ = store.prune_events_through(pre_delete_head);
    assert!(actor_delete(&store, &human_caller(), wid).unwrap());
    assert!(actor_get(&store, wid).unwrap().is_none());

    // Forged `EmitEvent("node.put")` cannot clear the `node.deleted` tombstone.
    store
        .commit_as(
            &w_caller,
            &[],
            &[CommitOp::EmitEvent {
                kind: "node.put".into(),
                actor: format!("agent:{wid}"),
                target: format!("agent:{wid}"),
                payload: json!({ "id": format!("agent:{wid}"), "version": 99 }),
            }],
        )
        .unwrap();
    assert_all_late_writes_fenced(&store, &db, &tape, wid).await;
    assert!(run_scoped_child_probe(&db, wid, Some("worker"), "agent_upsert_tool").is_err());
    assert!(actor_get(&store, wid).unwrap().is_none());
    assert!(store
        .edge_list_by_kind(Some(&format!("agent:{wid}")), None, Some("working_on"))
        .unwrap()
        .is_empty());

    // Multi-window tombstone scan: >5,000 unrelated events after `node.deleted` still blocks self-recreate.
    let noise_ops: Vec<CommitOp> = (0..5_050)
        .map(|i| CommitOp::EmitEvent {
            kind: "test.noise".into(),
            actor: "human:owner".into(),
            target: "node:noise".into(),
            payload: json!({ "i": i }),
        })
        .collect();
    for chunk in noise_ops.chunks(500) {
        store.commit_as(&human_caller(), &[], chunk).unwrap();
    }
    assert!(actor_upsert(
        &store,
        &w_caller,
        ActorUpsertReq { id: Some(wid.into()), ..Default::default() },
    )
    .is_err());
    assert!(actor_get(&store, wid).unwrap().is_none());

    // Legitimate host respawn after deletion cleanly recreates & activates `wid`; deleting a second
    // time re-fences self-upserts while still allowing `human:*` and `store` callers.
    let host_reborn = actor_upsert_host_spawn(
        &store,
        &w_caller,
        ActorUpsertReq {
            id: Some(wid.into()),
            tags: vec![TAG_EPHEMERAL.into()],
            handles: vec!["role:worker".into()],
            meta: Some(json!({ "ephemeral": true })),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    assert!(!host_reborn.offline && !is_retired_actor(&host_reborn));
    assert!(eval_actor_liveness(&host_reborn, 120, store.now_ms()).0);
    invoke_registered_agent_tool(
        &store,
        wid,
        "agent_upsert",
        json!({ "meta": { "ephemeral": true, "step": 2 } }),
    )
    .await
    .unwrap();

    assert!(actor_delete(&store, &w_caller, wid).unwrap());
    assert!(actor_upsert(&store, &w_caller, ActorUpsertReq { id: Some(wid.into()), ..Default::default() }).is_err());
    assert!(actor_get(&store, wid).unwrap().is_none());

    let human_reborn = actor_upsert(
        &store,
        &human_caller(),
        ActorUpsertReq { id: Some(wid.into()), ..Default::default() },
    )
    .unwrap();
    assert!(!human_reborn.offline);
    assert!(actor_delete(&store, &human_caller(), wid).unwrap());
    // In-process `store` principal also remains privileged across both retire and delete fences.
    let mem = impromptu_store::in_memory_store();
    configure_swarm_store(&mem);
    actor_upsert(&mem, &store_caller(), ActorUpsertReq { id: Some(wid.into()), ..Default::default() })
        .unwrap();
    assert!(mark_actor_retired_as(&mem, Some(&store_caller()), wid, Some("done")).unwrap());
    assert!(!actor_upsert(&mem, &store_caller(), ActorUpsertReq { id: Some(wid.into()), ..Default::default() })
        .unwrap()
        .offline);
    assert!(actor_delete(&mem, &store_caller(), wid).unwrap());
    assert!(!actor_upsert(&mem, &store_caller(), ActorUpsertReq { id: Some(wid.into()), ..Default::default() })
        .unwrap()
        .offline);
}

#[tokio::test]
async fn error_escalation_targets_initiating_human_and_role_owner_on_multi_user_store() {
    use impromptu_store::{in_memory_store, Handle, NodePutReq};
    use impromptu_swarm::configure_swarm_store;
    use relocated_store_domain::emit_synthetic_turn_error;

    let st = in_memory_store();
    configure_swarm_store(&st);
    let bob = Caller::new("human:bob");
    let alice = Caller::new("human:alice");
    let lead = Caller::new("agent:lead");
    for (c, id) in [(&alice, "human:alice"), (&bob, "human:bob")] {
        st.node_put(
            c,
            NodePutReq {
                id: Some(id.into()),
                tags: vec!["actor".into(), "human".into()],
                body: json!({ "id": id }),
                expected_version: None,
            },
        )
        .unwrap();
    }
    let bob_post = st
        .node_put(
            &bob,
            NodePutReq {
                id: Some("msg-bob-turn".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "@lead deploy?", "author": "human:bob", "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();
    let agent_post = st
        .node_put(
            &lead,
            NodePutReq {
                id: Some("msg-agent-turn".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "Cron wake with no human initiator", "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();

    emit_synthetic_turn_error(
        &st,
        "lead",
        Some("lead"),
        json!({ "turn": 1, "source": format!("store:node:{}", bob_post.id) }),
        "HTTP 503",
    )
    .await;
    emit_synthetic_turn_error(
        &st,
        "lead",
        Some("lead"),
        json!({ "turn": 1, "source": format!("store:node:{}", agent_post.id) }),
        "HTTP 502",
    )
    .await;

    let bob_replies = st.edge_list(None, Some(&Handle::Node("msg-bob-turn".into()).as_str())).unwrap();
    assert_eq!(bob_replies.len(), 1);
    let bob_err = st.node_get(&bob_replies[0].src).unwrap().unwrap();
    assert_eq!(bob_err.body["to"], json!(["human:bob"]));
    assert!(bob_err.has_tag("waiting:human:bob"), "tags={:?}", bob_err.tags);
    assert!(!bob_err.has_tag("waiting:human:owner"), "tags={:?}", bob_err.tags);

    let ag_replies = st.edge_list(None, Some(&Handle::Node("msg-agent-turn".into()).as_str())).unwrap();
    assert_eq!(ag_replies.len(), 1);
    let ag_err = st.node_get(&ag_replies[0].src).unwrap().unwrap();
    assert_eq!(ag_err.body["to"], json!(["role:owner"]));
    assert!(ag_err.has_tag("waiting:role:owner"), "tags={:?}", ag_err.tags);
    assert!(!ag_err.has_tag("waiting:human:owner"), "tags={:?}", ag_err.tags);

    // Config-declared MultiUser (even with rbac.enabled = false and zero human actor nodes)
    // also escalates uninitiated turns to `role:owner`, never `human:owner`.
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("mu.toml");
    std::fs::write(
        &cfg_path,
        "[plugins.rbac]\nenabled = false\n[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = [\"human:alice\"]\n",
    )
    .unwrap();
    let cfg_st = in_memory_store();
    configure_swarm_store(&cfg_st);
    let cfg_post = cfg_st
        .node_put(
            &lead,
            NodePutReq {
                id: Some("msg-cfg-mu".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "Scheduled wake", "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();
    let mut cfg_ctx = Context::default();
    cfg_ctx.set_trusted(
        impromptu_core::config::TRUSTED_CONFIG_PATH,
        json!(cfg_path.to_string_lossy().to_string()),
    );
    let _relay = attach_error_escalation(&mut cfg_ctx, Some(&cfg_st), Some("lead"), Some("lead"), None);
    let done = Arc::new(tokio::sync::Notify::new());
    let done_hook = Arc::clone(&done);
    cfg_ctx.on("test-cfg-done", ["turn.done"], move |_, _| {
        done_hook.notify_one();
        async { Ok(impromptu_core::Output::default()) }
    });
    let cfg_pid = cfg_post.id.clone();
    cfg_ctx.source(move |sink, _| {
        let pid = cfg_pid.clone();
        async move {
            sink.push(Event::new("turn.start", json!({ "turn": 1, "source": format!("store:node:{pid}") })));
            sink.push(Event::new("turn.error", json!({ "turn": 1, "error": "HTTP 504" })));
            sink.push(Event::new("turn.done", json!({ "turn": 1, "status": "error", "final_text": "HTTP 504" })));
        }
    });
    let cancel = cfg_ctx.cancel.clone();
    let handle = tokio::spawn(async move { cfg_ctx.run().await });
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), done.notified()).await;
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    cancel.cancel();
    let _ = handle.await;
    let cfg_replies = cfg_st.edge_list(None, Some(&Handle::Node("msg-cfg-mu".into()).as_str())).unwrap();
    assert_eq!(cfg_replies.len(), 1);
    let cfg_err = cfg_st.node_get(&cfg_replies[0].src).unwrap().unwrap();
    assert_eq!(cfg_err.body["to"], json!(["role:owner"]));
    assert!(cfg_err.has_tag("waiting:role:owner"), "tags={:?}", cfg_err.tags);
    assert!(!cfg_err.has_tag("waiting:human:owner"), "tags={:?}", cfg_err.tags);

    // Unconfigured solo SingleUser store preserves `human:owner` fallback.
    let solo_st = in_memory_store();
    configure_swarm_store(&solo_st);
    let solo_post = solo_st
        .node_put(
            &lead,
            NodePutReq {
                id: Some("msg-solo-turn".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "Solo cron wake", "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();
    emit_synthetic_turn_error(
        &solo_st,
        "lead",
        Some("lead"),
        json!({ "turn": 1, "source": format!("store:node:{}", solo_post.id) }),
        "HTTP 500",
    )
    .await;
    let solo_replies = solo_st.edge_list(None, Some(&Handle::Node("msg-solo-turn".into()).as_str())).unwrap();
    assert_eq!(solo_replies.len(), 1);
    let solo_err = solo_st.node_get(&solo_replies[0].src).unwrap().unwrap();
    assert_eq!(solo_err.body["to"], json!(["human:owner"]));
    assert!(solo_err.has_tag("waiting:human:owner"), "tags={:?}", solo_err.tags);
}
